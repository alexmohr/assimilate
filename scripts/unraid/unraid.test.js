// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Follows docs/unraid.md with the code of Unraid's web interface. Run it with
// scripts/test-unraid.sh.

const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { Assimilate } = require("../truenas/assimilate.js");
const { ROOT, codeBlock, filledIn } = require("../truenas/docs.js");
const { until } = require("../truenas/wait.js");
const { Unraid } = require("./unraid.js");

const PAGE = "docs/unraid.md";
const REPOSITORY_HOST = "assimilate-test-repository-host";
const REPOSITORY_PORT = 2222;
const PASSWORD = "unraid-test-admin";
const HOSTNAME = "tower";
const MINUTE = 60;
const CONTAINERS = ["assimilate-postgres", "assimilate", "assimilate-agent"];

const unraid = new Unraid();
/** What a later step needs from an earlier one. */
const known = {};

/** The fields the page has the reader fill in, from the table with `field`. */
function fieldsOfTable(field) {
  const table = readFileSync(join(ROOT, PAGE), "utf-8")
    .split(/\n\s*\n/)
    .find((block) => block.includes("| Field | Value |") && block.includes(`**${field}**`));
  assert.ok(table, `no table with ${field}`);
  return table
    .split("\n")
    .slice(2)
    .flatMap((row) => [...row.split("|")[1].matchAll(/\*\*([^*]+)\*\*/g)].map((match) => match[1]));
}

/** Fills in the form with `values`, which have to be the ones the page names. */
function addAsThePageSays(name, field, values) {
  assert.deepEqual(Object.keys(values).sort(), fieldsOfTable(field).sort());
  unraid.addContainer(name, values);
}

async function backUp() {
  const report = await known.server.backUp(HOSTNAME, known.schedule, 5 * MINUTE);
  assert.equal(report.status, "success", report.error_message ?? report.warnings.join("\n"));
  return report.archive_name;
}

/** The steps in the order of the page. Each one builds on those before it. */
const STEPS = {
  "the machine starts": async () => {
    unraid.start({ [join(ROOT, "contrib/unraid")]: "/templates" });
    await until("Docker answers", MINUTE, () => unraid.shell("docker info >/dev/null; echo yes"));
    unraid.loadImages([
      "postgres:19",
      "ghcr.io/alexmohr/assimilate:latest",
      "ghcr.io/alexmohr/assimilate-agent:latest",
      REPOSITORY_HOST,
    ]);
    known.address = unraid.shell("hostname -i");
    known.server = new Assimilate(unraid.url);
  },

  "the network and the templates are added": () => {
    unraid.shell(codeBlock(PAGE, "docker network create"));
    // The templates of this commit in place of the ones on `main`.
    const download = /^BASE=https:\S+\/contrib\/unraid$/m;
    const script = codeBlock(PAGE, "templates-user");
    assert.match(script, download);
    unraid.shell(script.replace(download, "BASE=file:///templates"));
  },

  "the server and its database are added": async () => {
    const [password, key] = unraid.shell(codeBlock(PAGE, "openssl rand")).split("\n");
    known.password = password;
    unraid.addContainer("assimilate-postgres", { "Database Password": password });
    const url = readFileSync(join(ROOT, PAGE), "utf-8").match(/`(postgres:\/\/[^`]+)`/)[1];
    addAsThePageSays("assimilate", "Secret Key", {
      "Secret Key": key,
      "Database URL": filledIn(url, { "<database password>": password }),
      "Secure Cookies": "false",
    });
    await known.server.answers(3 * MINUTE);
    await known.server.firstLogin(PASSWORD);
  },

  "the containers get what the templates say": async () => {
    // Docker asks for the first time a few seconds after the start.
    await until(
      "the database is healthy",
      MINUTE,
      () => unraid.inspect("assimilate-postgres").State.Health.Status === "healthy",
    );
    const database = unraid.inspect("assimilate-postgres");
    const server = unraid.inspect("assimilate");
    assert.deepEqual(Object.keys(database.NetworkSettings.Networks), ["assimilate"]);
    assert.deepEqual(database.HostConfig.PortBindings ?? {}, {});
    assert.equal(server.HostConfig.Privileged, false);
    assert.deepEqual(server.HostConfig.Binds, ["/mnt/user/appdata/assimilate/ssh:/app/ssh:rw"]);
    assert.ok(server.Config.Env.includes("ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS=false"));
  },

  "the database is dumped": () => {
    unraid.shell("mkdir -p /mnt/user/backups");
    unraid.shell(filledIn(codeBlock(PAGE, "pg_dump"), { "<share>": "backups" }));
    const tables = unraid.shell(
      "docker exec -i assimilate-postgres pg_restore --list < /mnt/user/backups/assimilate.pgdump",
    );
    assert.match(tables, /TABLE DATA public users /);
  },

  "a container of its own is the repository host": async () => {
    const { public_key: key } = await known.server.call("GET", "/system/ssh-public-key");
    unraid.shell("mkdir -p /mnt/user/borg && cat > /mnt/user/borg/server-key.pub", {
      input: `${key}\n`,
    });
    const port = `${REPOSITORY_PORT}:22`;
    unraid.shell(`docker run -d -p ${port} -v /mnt/user/borg:/mnt ${REPOSITORY_HOST}`);
    const host = { ssh_host: known.address, ssh_port: REPOSITORY_PORT };
    await until("its SSH server answers", MINUTE, async () => {
      await known.server.confirmHostKey(host.ssh_host, host.ssh_port);
      return true;
    });
    const { repo } = await known.server.call("POST", "/repos/init", {
      name: "nas",
      repo_path: "/mnt/repos/nas",
      ssh_user: "borg",
      ...host,
      passphrase: "unraid-test-passphrase",
      encryption: "repokey-blake2",
    });
    known.repository = repo.id;
  },

  "the agent is added and backs up a share": async () => {
    unraid.shell("mkdir -p /mnt/user/documents && echo one > /mnt/user/documents/report.txt");
    const { token } = await known.server.call("POST", "/agents", { hostname: HOSTNAME });
    const { public_key: key } = await known.server.call("GET", "/system/agent-channel-key");
    addAsThePageSays("assimilate-agent", "Agent Token", {
      "Server URL": `http://${known.address}:8080`,
      "Agent Token": token,
      "Server Key": key,
      Hostname: HOSTNAME,
    });
    const agent = await known.server.agentConnects(HOSTNAME, 2 * MINUTE);
    const { id } = await known.server.call("POST", "/schedules", {
      name: "Shares",
      agent_ids: [agent.id],
      repo_id: known.repository,
      cron_expression: "0 2 * * *",
      files_mode: "own",
      keep_hourly: 0,
      keep_daily: 7,
      keep_weekly: 4,
      keep_monthly: 6,
      backup_sources: ["/mnt/user/documents", "/boot"],
    });
    known.schedule = id;
    known.first = await backUp();
  },

  "a restore goes below the agent's appdata, and nowhere else": async () => {
    assert.throws(
      () => unraid.shell("docker exec assimilate-agent touch /mnt/user/documents/report.txt"),
      /Read-only file system/,
    );
    const path = `/repos/${known.repository}/archives/${encodeURIComponent(known.first)}`;
    await known.server.call("POST", `${path}/restore`, {
      paths: ["mnt/user/documents/report.txt"],
      target_path: "/var/lib/assimilate/restore",
      hostname: HOSTNAME,
    });
    const restored =
      "/mnt/user/appdata/assimilate-agent/state/restore/mnt/user/documents/report.txt";
    await until("the file is restored", 2 * MINUTE, () =>
      unraid.shell(`cat ${restored} 2>/dev/null || true`).includes("one"),
    );
  },

  "an update of the containers keeps settings and data": async () => {
    const before = CONTAINERS.map((name) => unraid.inspect(name).Id);
    for (const name of CONTAINERS) unraid.updateContainer(name);
    const after = CONTAINERS.map((name) => unraid.inspect(name).Id);
    before.forEach((id, index) => assert.notEqual(id, after[index], CONTAINERS[index]));
    await known.server.answers(3 * MINUTE);
    await known.server.login(PASSWORD);
    await known.server.agentConnects(HOSTNAME, 2 * MINUTE);
    unraid.shell("echo two > /mnt/user/documents/report.txt");
    const second = await backUp();
    assert.deepEqual(
      await known.server.archives(known.repository),
      [known.first, second].sort(),
    );
  },
};

test("Assimilate on Unraid's web interface", async (t) => {
  t.after(() => unraid.remove());
  for (const [name, step] of Object.entries(STEPS)) {
    let failed = true;
    await t.test(name, async () => {
      await step();
      failed = false;
    });
    // The steps after it would only fail for the same reason.
    if (failed) {
      console.error(unraid.logs());
      return;
    }
  }
});
