// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Uses a TrueNAS system: through the API its web interface is made with, and
// through the shell of its administrator.

const { execFileSync, spawnSync } = require("node:child_process");
const { existsSync, readFileSync } = require("node:fs");
const { join } = require("node:path");
const { Rpc } = require("./rpc.js");
const { ADMIN, PORTS, Vm } = require("./vm.js");
const { until } = require("./wait.js");

class TrueNas {
  #rpc;
  #key;

  /** @param directory where the administrator's SSH key goes */
  constructor(directory) {
    this.#key = join(directory, "admin-key");
  }

  /** Waits until TrueNAS has started, and logs in to its API. */
  async login() {
    this.#rpc = await until("TrueNAS answers", 600 * Vm.patience, async () => {
      const rpc = await Rpc.connect(`ws://127.0.0.1:${PORTS.http}/api/current`);
      try {
        const login = { mechanism: "PASSWORD_PLAIN", ...ADMIN };
        const { response_type: answer } = await rpc.call("auth.login_ex", login);
        if (answer !== "SUCCESS") throw new Error(`login: ${answer}`);
        if ((await rpc.call("system.state")) !== "READY") throw new Error("still starting");
        return rpc;
      } catch (error) {
        rpc.close();
        throw error;
      }
    });
  }

  /** TrueNAS closes a connection that was idle for a minute. */
  async call(method, ...params) {
    if (!this.#rpc.isOpen()) await this.login();
    return this.#rpc.call(method, ...params);
  }

  /** Starts a job, such as creating a pool, and waits for its result. */
  async job(seconds, method, ...params) {
    const id = await this.call(method, ...params);
    const job = await until(`${method} ends`, seconds * Vm.patience, async () => {
      const [found] = await this.call("core.get_jobs", [["id", "=", id]]);
      return ["SUCCESS", "FAILED", "ABORTED"].includes(found.state) && found;
    });
    if (job.state !== "SUCCESS") throw new Error(`${method}: ${job.error}`);
    return job.result;
  }

  /** Lets the administrator in over SSH with a key, and use sudo. */
  async allowShell() {
    if (!existsSync(this.#key)) {
      execFileSync("ssh-keygen", ["-q", "-t", "ed25519", "-N", "", "-f", this.#key]);
    }
    const [admin] = await this.call("user.query", [["username", "=", ADMIN.username]]);
    await this.call("user.update", admin.id, {
      sshpubkey: readFileSync(`${this.#key}.pub`, "utf-8"),
      sudo_commands_nopasswd: ["ALL"],
    });
    await this.call("service.update", "ssh", { enable: true });
    await this.job(60, "service.control", "START", "ssh");
  }

  /** Runs a script in a root shell and returns what it printed. */
  shell(script, { input } = {}) {
    const { status, stdout, stderr } = this.#ssh(script, input);
    if (status !== 0) throw new Error(`exit code ${status} from:\n${script}\n${stderr}${stdout}`);
    return stdout.trim();
  }

  /** Runs a script that has to fail, and returns its error. */
  shellRefuses(script) {
    const { status, stderr } = this.#ssh(script);
    if (status === 0) throw new Error(`this was not refused:\n${script}`);
    return stderr.trim();
  }

  /** Copies an image from this host's Docker to TrueNAS. */
  loadImage(image) {
    execFileSync("bash", [
      "-c",
      'set -o pipefail; image=$1; shift; docker save "$image" | gzip -1 | "$@"',
      "load",
      image,
      ...["ssh", ...this.#login(), "sudo docker load"],
    ]);
  }

  /** The snapshots of a dataset, each with the date TrueNAS removes it on. */
  async snapshots(dataset) {
    const found = await this.call("pool.snapshot.query", [["dataset", "=", dataset]], {
      extra: { retention: true },
      // TrueNAS wants a limit with that.
      limit: 1000,
    });
    return found.map(({ snapshot_name: name, retention }) => ({ name, retention }));
  }

  close() {
    this.#rpc?.close();
  }

  #login() {
    const options = [
      ...["-i", this.#key, "-p", String(PORTS.ssh), "-o", "IdentitiesOnly=yes"],
      ...["-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null"],
      ...["-o", "LogLevel=ERROR", "-o", "BatchMode=yes"],
    ];
    return [...options, `${ADMIN.username}@127.0.0.1`];
  }

  #ssh(script, input = "") {
    const quoted = `'${script.replaceAll("'", `'\\''`)}'`;
    const args = [...this.#login(), `sudo bash -euo pipefail -c ${quoted}`];
    return spawnSync("ssh", args, { input, encoding: "utf-8", maxBuffer: 64 * 1024 ** 2 });
  }
}

module.exports = { TrueNas };
