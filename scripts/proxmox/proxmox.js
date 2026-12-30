// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// A Proxmox VE host in a virtual machine: installed from its ISO by its own
// automated installer, then started from its disk.

const { execFileSync, spawn, spawnSync } = require("node:child_process");
const { existsSync, readFileSync, renameSync, rmSync, writeFileSync } = require("node:fs");
const { join } = require("node:path");
const { hasKvm } = require("../truenas/vm.js");
const { until } = require("../truenas/wait.js");

const DISK_GIB = 32;

/** The address of the host in QEMU's user network, which it gets by DHCP. */
const ADDRESS = "10.0.2.15";
/** The first address the network gives out later: the server's container. */
const SERVER_ADDRESS = "10.0.2.50";
/** Where they are on the loopback address of this machine. */
const PORTS = { ssh: 18122, server: 18190 };

class Proxmox {
  #directory;
  #process;

  /** @param directory where the disk, the SSH key and the consoles' logs go */
  constructor(directory) {
    this.#directory = directory;
  }

  /** How much longer than with KVM things may take. */
  static patience = hasKvm() ? 1 : 10;

  get installed() {
    return existsSync(this.#path("disk.qcow2"));
  }

  async install(iso) {
    // An installation that was interrupted leaves these.
    for (const file of ["key", "key.pub", "auto.iso"]) rmSync(this.#path(file), { force: true });
    execFileSync("ssh-keygen", ["-q", "-t", "ed25519", "-N", "", "-f", this.#path("key")]);
    const key = readFileSync(this.#path("key.pub"), "utf-8").trim();
    const answer = readFileSync(join(__dirname, "answer.toml"), "utf-8");
    writeFileSync(this.#path("answer.toml"), answer.replace("SSH_KEY", key));
    // What "proxmox-auto-install-assistant prepare-iso" adds to an ISO.
    writeFileSync(this.#path("mode.toml"), 'mode = "iso"\npartition_label = "proxmox-ais"\n');
    const xorriso = (...args) =>
      execFileSync("xorriso", ["-report_about", "FAILURE", "-indev", iso, ...args]);
    xorriso(
      ...["-outdev", this.#path("auto.iso"), "-boot_image", "any", "keep"],
      ...["-map", this.#path("answer.toml"), "/answer.toml"],
      ...["-map", this.#path("mode.toml"), "/auto-installer-mode.toml"],
    );
    // Started without the ISO's boot loader, the installer logs to the
    // serial console.
    xorriso(
      ...["-osirrox", "on", "-extract", "/boot/linux26", this.#path("linux26")],
      ...["-extract", "/boot/initrd.img", this.#path("initrd.img")],
    );
    const disk = this.#path("installing.qcow2");
    execFileSync("qemu-img", ["create", "-q", "-f", "qcow2", disk, `${DISK_GIB}G`]);
    this.#start("install", disk, "user,model=virtio-net-pci", [
      ...["-cdrom", this.#path("auto.iso"), "-no-reboot"],
      ...["-kernel", this.#path("linux26"), "-initrd", this.#path("initrd.img")],
      ...["-append", "ro ramdisk_size=16777216 rw proxmox-start-auto-installer console=ttyS0"],
    ]);
    const log = () => readFileSync(this.#path("console-install.log"), "utf-8");
    // After an error the installer waits at a prompt instead of ending.
    const ended = () => !this.#process || log().includes("Installation aborted");
    await until("Proxmox VE is installed", 1200 * Proxmox.patience, ended);
    if (!log().includes("Installation finished")) {
      throw new Error(`Proxmox VE was not installed:\n${log().slice(-3000)}`);
    }
    renameSync(disk, this.#path("disk.qcow2"));
    for (const file of ["auto.iso", "linux26", "initrd.img"]) rmSync(this.#path(file));
  }

  /** Starts the installed host and waits until it runs its guests. */
  async start() {
    // What the test changes goes to a disk of its own, so the next run can
    // start from the same installation.
    const disk = this.#path("run.qcow2");
    execFileSync("qemu-img", [
      ...["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b", "disk.qcow2", disk],
    ]);
    const forwards = [
      `hostfwd=tcp:127.0.0.1:${PORTS.ssh}-${ADDRESS}:22`,
      `hostfwd=tcp:127.0.0.1:${PORTS.server}-${SERVER_ADDRESS}:8080`,
    ].join(",");
    const network = `user,model=virtio-net-pci,dhcpstart=${SERVER_ADDRESS},${forwards}`;
    this.#start("run", disk, network, []);
    await this.#ready();
  }

  async reboot() {
    const boot = () => this.shell("cat /proc/sys/kernel/random/boot_id");
    const before = boot();
    this.shell("systemctl reboot");
    await until("the host restarts", 300 * Proxmox.patience, () => boot() !== before);
    await this.#ready();
  }

  /** Ends the machine as a power failure would. */
  kill() {
    this.#process?.kill("SIGKILL");
  }

  /** Runs commands as root on the host and returns what they print. */
  shell(script, { input } = {}) {
    // The script is an argument, so that commands in it can read the input.
    const command = `bash -ec '${script.replaceAll("'", "'\\''")}'`;
    const { status, stdout, stderr } = this.#ssh([command], { input: input ?? "" });
    if (status !== 0) throw new Error(`${script}\nended with ${status}:\n${stderr}${stdout}`);
    return stdout.trim();
  }

  /** Copies a file of this machine to the host. */
  copy(from, to) {
    this.shell(`cat > '${to}'`, { input: readFileSync(from) });
  }

  #ssh(args, options) {
    return spawnSync(
      "ssh",
      [
        ...["-i", this.#path("key"), "-p", String(PORTS.ssh), "-o", "BatchMode=yes"],
        ...["-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null"],
        ...["-o", "LogLevel=ERROR", "-o", "ConnectTimeout=10", "root@127.0.0.1"],
        ...args,
      ],
      { encoding: "utf-8", maxBuffer: 64 * 1024 * 1024, ...options },
    );
  }

  async #ready() {
    // The last of the services a host starts, after the guests' storage.
    await until("the host has started", 300 * Proxmox.patience, () =>
      this.shell("systemctl is-active pve-guests && pvesm status >/dev/null && echo yes"),
    );
  }

  #path(name) {
    return join(this.#directory, name);
  }

  #start(name, disk, network, extra) {
    const machine = spawn(
      "qemu-system-x86_64",
      [
        ...(hasKvm() ? ["-accel", "kvm", "-cpu", "host"] : ["-accel", "tcg", "-cpu", "max"]),
        ...["-machine", "q35", "-smp", "4", "-m", "6G", "-display", "none"],
        ...["-serial", `file:${this.#path(`console-${name}.log`)}`],
        ...["-device", "virtio-scsi-pci,id=scsi", "-device", "scsi-hd,drive=disk,bus=scsi.0"],
        ...["-drive", `if=none,id=disk,format=qcow2,cache=unsafe,discard=unmap,file=${disk}`],
        ...["-nic", network],
        ...extra,
      ],
      { stdio: "inherit" },
    );
    this.#process = machine;
    machine.once("exit", () => {
      this.#process = undefined;
    });
  }
}

module.exports = { ADDRESS, PORTS, Proxmox, SERVER_ADDRESS };
