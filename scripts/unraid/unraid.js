// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// The Docker host with Unraid's web interface that scripts/unraid/Dockerfile
// describes.

const { execFileSync, spawnSync } = require("node:child_process");

const IMAGE = "assimilate-test-unraid";

class Unraid {
  #name = `assimilate-unraid-${process.pid}`;

  /** Starts the machine, with these directories of this host mounted in it. */
  start(mounts) {
    const volumes = Object.entries(mounts).flatMap(([from, to]) => ["-v", `${from}:${to}:ro`]);
    execFileSync("docker", [
      ...["run", "--detach", "--privileged", "--name", this.#name, "--hostname", "tower"],
      ...["--env", "DOCKER_TLS_CERTDIR=", "--publish", "127.0.0.1::8080", ...volumes, IMAGE],
    ]);
  }

  /** Removes it, with everything on it. */
  remove() {
    spawnSync("docker", ["rm", "--force", "--volumes", this.#name]);
  }

  /** The address its port 8080 has on this host. */
  get url() {
    const address = execFileSync("docker", ["port", this.#name, "8080/tcp"], { encoding: "utf-8" });
    return `http://${address.trim()}`;
  }

  /** Runs commands in its terminal and returns what they print. */
  shell(script, { input = "" } = {}) {
    const { status, stdout, stderr } = spawnSync(
      "docker",
      ["exec", "--interactive", this.#name, "bash", "-ec", script],
      { input, encoding: "utf-8", maxBuffer: 64 * 1024 * 1024 },
    );
    if (status !== 0) throw new Error(`${script}\nended with ${status}:\n${stderr}${stdout.slice(-2000)}`);
    return stdout.trim();
  }

  /** Gives its Docker these images that Docker has on this host. */
  loadImages(images) {
    const script = 'docker save "${@:2}" | docker exec -i "$1" docker load --quiet';
    execFileSync("bash", ["-o", "pipefail", "-c", script, "load", this.#name, ...images]);
  }

  /** Adds a container from a template, with these values typed into the form. */
  addContainer(name, values) {
    this.shell(`php /dockerman.php create my-${name}.xml`, { input: JSON.stringify(values) });
  }

  /** Recreates a container from its saved template, as an update does. */
  updateContainer(name) {
    this.shell(`php /dockerman.php update ${name}`);
  }

  /** The last lines every container on it has logged. */
  logs() {
    return this.shell(
      "for name in $(docker ps -a --format '{{.Names}}'); do echo \"== $name\"; docker logs --tail 40 $name; done 2>&1",
    );
  }

  inspect(name) {
    return JSON.parse(this.shell(`docker inspect ${name}`))[0];
  }
}

module.exports = { Unraid };
