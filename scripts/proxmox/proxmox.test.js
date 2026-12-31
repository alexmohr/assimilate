// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Follows docs/proxmox.md on a real Proxmox VE host. Run it with
// scripts/test-proxmox.sh.

const test = require("node:test");
const assert = require("node:assert/strict");
const { mkdirSync, readFileSync, readdirSync } = require("node:fs");
const { join } = require("node:path");
const { Assimilate } = require("../truenas/assimilate.js");
const { ROOT, codeBlock, codeBlocks, filledIn } = require("../truenas/docs.js");
const { until } = require("../truenas/wait.js");
const { ADDRESS, PORTS, Proxmox, SERVER_ADDRESS } = require("./proxmox.js");

const DIRECTORY = process.env.PROXMOX_TEST_DIRECTORY;
const ISO = process.env.PROXMOX_TEST_ISO;
const PACKAGES = process.env.PROXMOX_TEST_PACKAGES;
const PAGE = "docs/proxmox.md";
const HOSTNAME = "pve";
const DUMPS = "/var/lib/vz/assimilate";
/** The IDs the page has in its commands for restoring a guest. */
const GUEST = 100;
const SERVER = 101;
const RESTORED = { guest: 200, server: 201 };
const MARKER = "written before the backup";

const minutes = (count) => count * 60 * Proxmox.patience;

const host = new Proxmox(DIRECTORY);
const server = new Assimilate(`http://127.0.0.1:${PORTS.server}`);

/** What a later step needs from an earlier one. */
const known = {};

/** The only code block of the page that is this one line. */
function command(line) {
  const found = codeBlocks(readFileSync(join(ROOT, PAGE), "utf-8")).filter(
    (code) => code.trim() === line,
  );
  assert.equal(found.length, 1, `${PAGE} does not have the command once: ${line}`);
  return found[0].trim();
}

/** The paths the page has as the sources of the schedule. */
function sources() {
  const page = readFileSync(join(ROOT, PAGE), "utf-8");
  const [, table] = page.match(/\| Source \| Content \|\n\|[-| ]+\|\n((?:\|.*\n)+)/);
  return [...table.matchAll(/^\| `([^`]+)`/gm)].map((match) => match[1]);
}

function copyPackage(name) {
  const file = readdirSync(PACKAGES).find((entry) => entry.match(`^${name}-.*x86_64\\.deb$`));
  assert.ok(file, `no ${name} package in ${PACKAGES}`);
  host.copy(join(PACKAGES, file), `/root/${file}`);
  return `/root/${file}`;
}

const inServer = (id, script) => host.shell(`pct exec ${id} -- ${script}`);

async function healthy(id) {
  await until(`the server in ${id} is healthy`, minutes(5), () =>
    inServer(id, "curl -fsS http://127.0.0.1:8080/api/health"),
  );
}

async function backUp() {
  const report = await server.backUp(HOSTNAME, known.schedule, minutes(20));
  assert.equal(report.status, "success", report.error_message ?? report.warnings.join("\n"));
  return report.archive_name;
}

/** The steps in the order of the page. Each one builds on those before it. */
const STEPS = {
  "Proxmox VE installs and starts": async () => {
    mkdirSync(DIRECTORY, { recursive: true });
    if (!host.installed) await host.install(ISO);
    await host.start();
  },

  "a virtual machine is there already": () => {
    // It never runs, so it needs no KVM inside this machine.
    host.shell(`qm create ${GUEST} --name guest --memory 128 --kvm 0 --scsi0 local-lvm:1`);
    host.shell(`dd of=/dev/pve/vm-${GUEST}-disk-0 conv=fsync status=none`, { input: MARKER });
  },

  "the script creates a container with the server": async () => {
    const download = codeBlock(PAGE, "curl -fsSLO https://raw.githubusercontent.com");
    assert.match(download, /\/main\/contrib\/proxmox\/assimilate-lxc\.sh\n/);
    host.copy(join(ROOT, "contrib/proxmox/assimilate-lxc.sh"), "/root/assimilate-lxc.sh");
    // The package of this commit in place of the one of the latest release.
    const deb = copyPackage("assimilate-server");
    const output = host.shell(`cd /root; ${command("bash assimilate-lxc.sh")} --deb ${deb}`);
    const printed = (name) => output.match(new RegExp(`^ {2}${name}: +(\\S+)$`, "m"))?.[1];
    assert.equal(printed("URL"), `http://${SERVER_ADDRESS}:8080`);
    assert.ok(output.includes(`pct enter ${SERVER}`), output);
    known.password = printed("Password");
    await server.login(known.password);
  },

  "the container is what the page describes": () => {
    const config = host.shell(`pct config ${SERVER}`);
    for (const line of [/^unprivileged: 1$/m, /^onboot: 1$/m, /^features: nesting=1$/m]) {
      assert.match(config, line);
    }
    const key = codeBlock(PAGE, "grep ^ASSIMILATE_SECRET_KEY=");
    const line = host.shell(filledIn(key, { "<id>": String(SERVER) }));
    assert.match(line, /^ASSIMILATE_SECRET_KEY=[0-9a-f]{64}$/);
    assert.equal(inServer(SERVER, "systemctl is-system-running"), "running");
  },

  "the agent installs on the host": async () => {
    const { token } = await server.call("POST", "/agents", { hostname: HOSTNAME });
    const { public_key: key } = await server.call("GET", "/system/agent-channel-key");
    const deb = copyPackage("assimilate-agent");
    // Without a subscription, the enterprise repository refuses the update.
    host.shell(`apt-get update || true; DEBIAN_FRONTEND=noninteractive apt-get install -y ${deb}`);
    const settings = {
      BORG_SERVER_URL: `http://${SERVER_ADDRESS}:8080`,
      BORG_SERVER_KEY: key,
      BORG_AGENT_TOKEN: token,
    };
    for (const [name, value] of Object.entries(settings)) {
      // The script comes from the input: an argument would show the token in the process list.
      host.shell("sed -i -f - /etc/assimilate/agent.env", { input: `s|^${name}=.*|${name}=${value}|\n` });
    }
    host.shell("systemctl enable --now assimilate-agent");
    known.agent = await server.agentConnects(HOSTNAME, minutes(2));
  },

  "the guests are dumped and backed up": async () => {
    // The host is the repository host as well, which spares a second machine.
    const { public_key: key } = await server.call("GET", "/system/ssh-public-key");
    host.shell("cat >> /root/.ssh/authorized_keys", { input: `${key}\n` });
    await server.confirmHostKey(ADDRESS, 22);
    const { repo } = await server.call("POST", "/repos/init", {
      name: "guests",
      repo_path: "/var/lib/test-repository",
      ssh_user: "root",
      ssh_host: ADDRESS,
      ssh_port: 22,
      passphrase: "proxmox-test-passphrase",
      encryption: "repokey-blake2",
    });
    known.repository = repo.id;
    const after = command(`find ${DUMPS} -name 'vzdump-*' -delete`);
    const hook = (script) => [{ command: script, timeout_seconds: minutes(15) }];
    const { id } = await server.call("POST", "/schedules", {
      name: "Proxmox",
      agent_ids: [known.agent.id],
      repo_id: known.repository,
      cron_expression: "0 2 * * *",
      files_mode: "own",
      keep_hourly: 0,
      keep_daily: 7,
      keep_weekly: 4,
      keep_monthly: 6,
      backup_sources: sources(),
      pre_backup_commands: hook(codeBlock(PAGE, "vzdump --all 1")),
      post_backup_commands: hook(after),
    });
    known.schedule = id;
    known.archive = await backUp();
    assert.equal(host.shell(`ls ${DUMPS}`), "", "the dumps are deleted after the backup");
    assert.equal(host.shell(`stat -c '%a %U' ${DUMPS}`), "700 root");
    // The page: snapshot mode leaves the server running.
    const log = host.shell("cat /var/log/vzdump/lxc-*.log");
    assert.match(log, /backup mode: snapshot/);
    assert.doesNotMatch(log, /suspend/);
  },

  "the guests come back from the archive": async () => {
    const archive = `/repos/${known.repository}/archives/${encodeURIComponent(known.archive)}`;
    await server.call("POST", `${archive}/restore`, {
      paths: [DUMPS.slice(1)],
      target_path: "/",
      hostname: HOSTNAME,
    });
    const dumped = (pattern) => host.shell(`cd ${DUMPS}; ls ${pattern} 2>/dev/null || true`);
    const [guest, container] = codeBlock(PAGE, "qmrestore").trim().split("\n");
    const time = (line) => {
      const [, start, end] = line.match(/\/([^/]+)<time>(\.\w+) /);
      return dumped(`${start}*${end}`).slice(start.length, -end.length);
    };
    await until("the dumps are restored", minutes(10), () => time(guest) && time(container));
    // borg writes a file in place, so wait for the end of the restore.
    await until("borg is done", minutes(10), () =>
      host.shell("pgrep -x borg >/dev/null && echo busy || echo done") === "done",
    );
    const restore = (line, id) =>
      host.shell(
        `${filledIn(line, { "<time>": time(line), "<id>": String(id), "<storage>": "local-lvm" })} --unique 1`,
      );
    restore(guest, RESTORED.guest);
    const disk = host.shell(`pvesm path local-lvm:vm-${RESTORED.guest}-disk-0`);
    host.shell(`lvchange -ay ${disk}`);
    assert.equal(host.shell(`head -c ${MARKER.length} ${disk}`), MARKER);

    restore(container, RESTORED.server);
    host.shell(`pct start ${RESTORED.server}`);
    await healthy(RESTORED.server);
    const env = "cat /etc/assimilate/server.env";
    assert.equal(inServer(RESTORED.server, env), inServer(SERVER, env));
    host.shell(`pct stop ${RESTORED.server}; pct destroy ${RESTORED.server}`);
  },

  "the server and the agent are back after a restart of the host": async () => {
    await host.reboot();
    await server.answers(minutes(5));
    await server.login(known.password);
    await server.agentConnects(HOSTNAME, minutes(5));
    assert.deepEqual(await server.archives(known.repository), [known.archive]);
  },
};

test("Assimilate on Proxmox VE", async (t) => {
  t.after(() => host.kill());
  for (const [name, step] of Object.entries(STEPS)) {
    let failed = true;
    await t.test(name, async () => {
      await step();
      failed = false;
    });
    // The steps after it would only fail for the same reason.
    if (failed) return;
  }
});
