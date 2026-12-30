// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// A TrueNAS system in a virtual machine: installed from its ISO the way its
// web installer does it, then started from its disk.

const { execFileSync, spawn } = require("node:child_process");
const { constants, accessSync } = require("node:fs");
const { join } = require("node:path");
const { Rpc } = require("./rpc.js");
const { until } = require("./wait.js");

const GIB = 1024 ** 3;
const BOOT_DISK_GIB = 20;
const DATA_DISK_GIB = 12;

/** The address of the machine in QEMU's user network. */
const ADDRESS = "10.0.2.15";
/** Where the machine's ports are on this host's loopback address. */
const PORTS = { http: 18080, ssh: 18022, assimilate: 18090 };

const ADMIN = { username: "truenas_admin", password: "truenas-test-admin" };

function hasKvm() {
  try {
    accessSync("/dev/kvm", constants.R_OK | constants.W_OK);
    return true;
  } catch {
    return false;
  }
}

class Vm {
  #directory;
  #process;

  /** @param directory where the disks and the log of the console go */
  constructor(directory) {
    this.#directory = directory;
  }

  /** How much longer than with KVM things may take. */
  static patience = hasKvm() ? 1 : 10;

  async install(iso) {
    const image = (name, size) =>
      execFileSync("qemu-img", ["create", "-q", "-f", "qcow2", this.#path(name), `${size}G`]);
    image("boot.qcow2", BOOT_DISK_GIB);
    image("data.qcow2", DATA_DISK_GIB);
    this.#start("install", ["-cdrom", iso, "-boot", "d", "-no-reboot"]);

    await this.#installer("the installer answers", 300, (rpc) => rpc.call("system_info"));
    const disks = await this.#installer("the disks", 30, (rpc) => rpc.call("list_disks"));
    const boot = disks.find((disk) => disk.size === BOOT_DISK_GIB * GIB);
    const rpc = await Rpc.connect(this.#installerUrl);
    // The web server in front of the installer drops a connection on which
    // nothing was said for a minute. The installation goes on without it.
    let refused;
    rpc
      .call("install", { disks: [boot.name], set_pmbr: false, authentication: ADMIN })
      .catch((error) => {
        if (error.message.startsWith("install:")) refused = error;
      });
    await this.#installer("the installation is complete", 900, async (other) => {
      const info = await other.call("system_info");
      return refused || info.installation_error || info.installation_completed;
    }).then((outcome) => {
      if (outcome !== true) throw new Error("TrueNAS was not installed", { cause: outcome });
    });
    rpc.close();
    await this.#installer("the shutdown", 30, (other) => {
      other.call("shutdown").catch(() => {});
      return true;
    });
    await this.stopped(120);
  }

  start() {
    this.#start("run", []);
  }

  async stopped(seconds) {
    await until("the machine is off", seconds * Vm.patience, () => this.#process === undefined);
  }

  /** Ends the machine as a power failure would. */
  kill() {
    this.#process?.kill("SIGKILL");
  }

  #path(name) {
    return join(this.#directory, name);
  }

  #installerUrl = `ws://127.0.0.1:${PORTS.http}/ws`;

  #installer(what, seconds, ask) {
    return until(what, seconds * Vm.patience, async () => {
      const rpc = await Rpc.connect(this.#installerUrl);
      try {
        return await ask(rpc);
      } finally {
        rpc.close();
      }
    });
  }

  #start(name, extra) {
    const forwards = [
      `hostfwd=tcp:127.0.0.1:${PORTS.http}-:80`,
      `hostfwd=tcp:127.0.0.1:${PORTS.ssh}-:22`,
      `hostfwd=tcp:127.0.0.1:${PORTS.assimilate}-:8080`,
    ];
    const disk = (file, port) => [
      "-drive",
      `if=none,id=${file},format=qcow2,cache=unsafe,file=${this.#path(`${file}.qcow2`)}`,
      "-device",
      `scsi-hd,drive=${file},bus=scsi.0,scsi-id=${port},serial=${file}`,
    ];
    const machine = spawn(
      "qemu-system-x86_64",
      [
        ...(hasKvm() ? ["-accel", "kvm", "-cpu", "host"] : ["-accel", "tcg", "-cpu", "max"]),
        ...["-machine", "q35", "-smp", "4", "-m", "8G", "-display", "none"],
        ...["-serial", `file:${this.#path(`console-${name}.log`)}`],
        ...["-device", "virtio-scsi-pci,id=scsi", ...disk("boot", 0), ...disk("data", 1)],
        ...["-nic", `user,model=virtio-net-pci,${forwards.join(",")}`],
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

module.exports = { ADDRESS, ADMIN, DATA_DISK_GIB, GIB, PORTS, Vm, hasKvm };
