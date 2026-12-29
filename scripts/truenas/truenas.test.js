// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Follows docs/truenas.md and the TrueNAS part of docs/append-only.md on a real
// TrueNAS system. Run it with scripts/test-truenas.sh.

const test = require("node:test");
const assert = require("node:assert/strict");
const { mkdirSync, readFileSync } = require("node:fs");
const { join } = require("node:path");
const { Assimilate } = require("./assimilate.js");
const { ROOT, codeBlock, filledIn } = require("./docs.js");
const { TrueNas } = require("./truenas.js");
const { ADDRESS, DATA_DISK_GIB, GIB, PORTS, Vm } = require("./vm.js");
const { until } = require("./wait.js");

const DIRECTORY = process.env.TRUENAS_TEST_DIRECTORY;
const ISO = process.env.TRUENAS_TEST_ISO;
const REPOSITORY_HOST = "assimilate-test-repository-host";
const TAG = "truenas-test";
const PASSWORD = "truenas-test-admin";
const HOSTNAME = "truenas";
const REPOSITORY_PORT = 2222;
const DATASET = "tank/borg";
const SNAPSHOT_USER = "assimilate-snapshot";
const TRUENAS_PAGE = "docs/truenas.md";
const APPEND_ONLY_PAGE = "docs/append-only.md";
const DAY = 24 * 60 * 60 * 1000;

const minutes = (count) => count * 60 * Vm.patience;

const vm = new Vm(DIRECTORY);
const nas = new TrueNas(DIRECTORY);
const server = new Assimilate(`http://127.0.0.1:${PORTS.assimilate}`);

/** What a later step needs from an earlier one. */
const known = {};

/** Runs what the page says in the directory of an app. */
function inApp(app, script) {
  return nas.shell(`cd /mnt/tank/apps/${app}\n${script}`);
}

/**
 * The commands of the page that prepare the directory of an app, with the
 * compose file of this commit in place of the one they download from `main`.
 */
function prepare(app, marker) {
  const compose = readFileSync(join(ROOT, "contrib/truenas", `${app}.yaml`), "utf-8");
  const script = filledIn(codeBlock(TRUENAS_PAGE, marker), { "<pool>": "tank" });
  const download = /^curl -fsSL -o compose\.yaml \\\n\s+https:\S+\/contrib\/truenas\/(\S+)\n/m;
  assert.equal(script.match(download)?.[1], `${app}.yaml`);
  nas.shell(script.replace(download, "cat > compose.yaml\n"), { input: compose });
}

/** Installs a custom app with the YAML of the page. */
async function install(app) {
  const yaml = filledIn(codeBlock(TRUENAS_PAGE, "include:"), { "<pool>": "tank" });
  await nas.job(300, "app.create", {
    app_name: app,
    custom_app: true,
    custom_compose_config_string: yaml.replaceAll("apps/assimilate/", `apps/${app}/`),
  });
}

async function appRuns(app) {
  await until(`the app ${app} runs`, minutes(5), async () => {
    const [found] = await nas.call("app.query", [["name", "=", app]]);
    return found.state === "RUNNING";
  });
}

const createDataset = (name) =>
  nas.call("pool.dataset.create", { name, share_type: "GENERIC", create_ancestors: true });

const archive = (name) => `/repos/${known.repository}/archives/${encodeURIComponent(name)}`;
const appendOnly = () => `/repos/${known.repository}/append-only`;

async function backUp() {
  const report = await server.backUp(HOSTNAME, known.schedule, minutes(5));
  assert.equal(report.status, "success", report.error_message ?? report.warnings.join("\n"));
  return report.archive_name;
}

/** Lets the user for the snapshots take them, as the page says, or not. */
function allowSnapshots(allowed) {
  nas.shell(
    allowed
      ? codeBlock(APPEND_ONLY_PAGE, "zfs allow")
      : `zfs unallow -u ${SNAPSHOT_USER} ${DATASET}`,
  );
}

/**
 * Deletes an archive while no snapshot can be taken. The run that only deletes
 * fails, so the deletion is left to the next full one.
 */
async function deleteInVain(name) {
  const run = await server.deleteArchive(known.repository, name, minutes(10));
  assert.equal(run.kind, "deletion");
  assert.equal(run.outcome, "failed");
  assert.match(run.detail, /nothing was written/);
}

/** The steps in the order of the pages. Each one builds on those before it. */
const STEPS = {
  "TrueNAS installs and starts": async () => {
    mkdirSync(DIRECTORY, { recursive: true });
    if (!vm.isInstalled()) await vm.install(ISO);
    vm.start();
    await nas.login();
    await nas.allowShell();
  },

  "a pool holds the apps": async () => {
    const disks = await nas.call("disk.get_unused");
    const data = disks.find((disk) => disk.size === DATA_DISK_GIB * GIB);
    await nas.job(120, "pool.create", {
      name: "tank",
      encryption: false,
      topology: { data: [{ type: "STRIPE", disks: [data.name] }] },
    });
    await nas.job(300, "docker.update", { pool: "tank" });
    for (const image of [
      "postgres:19",
      `ghcr.io/alexmohr/assimilate:${TAG}`,
      `ghcr.io/alexmohr/assimilate-agent:${TAG}`,
      REPOSITORY_HOST,
    ]) {
      nas.loadImage(image);
    }
  },

  "the server installs as an app": async () => {
    await createDataset("tank/apps/assimilate");
    prepare("assimilate", "mkdir postgres ssh");
    inApp("assimilate", codeBlock(TRUENAS_PAGE, "POSTGRES_PASSWORD=$("));
    assert.equal(inApp("assimilate", "stat -c '%a %U' .env"), "600 root");
    inApp("assimilate", `printf 'ASSIMILATE_SECURE_COOKIES=false\\nASSIMILATE_TAG=${TAG}\\n' >> .env`);
    await install("assimilate");
    await appRuns("assimilate");
    await server.answers(minutes(3));
    await server.firstLogin(PASSWORD);
  },

  "an app of its own is the repository host": async () => {
    await createDataset(DATASET);
    const { public_key: key } = await server.call("GET", "/system/ssh-public-key");
    nas.shell(`cat > /mnt/${DATASET}/server-key.pub`, { input: `${key}\n` });
    const compose = readFileSync(join(__dirname, "repository-host/compose.yaml"), "utf-8");
    await nas.job(120, "app.create", {
      app_name: "repository-host",
      custom_app: true,
      custom_compose_config_string: compose.replace("source: .", `source: /mnt/${DATASET}`),
    });
    await appRuns("repository-host");
    await until("its SSH server answers", minutes(1), async () => {
      await server.confirmHostKey(ADDRESS, REPOSITORY_PORT);
      return true;
    });
    const { repo } = await server.call("POST", "/repos/init", {
      name: "nas",
      repo_path: "/mnt/repos/nas",
      ssh_user: "borg",
      ssh_host: ADDRESS,
      ssh_port: REPOSITORY_PORT,
      passphrase: "truenas-test-passphrase",
      encryption: "repokey-blake2",
    });
    known.repository = repo.id;
  },

  "the agent backs up a dataset": async () => {
    await createDataset("tank/documents");
    nas.shell("echo one > /mnt/tank/documents/report.txt");
    const { token } = await server.call("POST", "/agents", { hostname: HOSTNAME });
    const { public_key: serverKey } = await server.call("GET", "/system/agent-channel-key");

    await createDataset("tank/apps/assimilate-agent");
    prepare("assimilate-agent", "mkdir home state");
    const env = filledIn(codeBlock(TRUENAS_PAGE, "BORG_AGENT_TOKEN="), {
      "<server address>": ADDRESS,
      "<token>": token,
      "<server key>": serverKey,
      "<the name you added the agent with>": HOSTNAME,
      "<pool>": "tank",
      "<dataset>": "documents",
    });
    nas.shell("cat >> /mnt/tank/apps/assimilate-agent/.env", {
      input: `${env}ASSIMILATE_TAG=${TAG}\n`,
    });
    await install("assimilate-agent");
    await appRuns("assimilate-agent");
    const agent = await server.agentConnects(HOSTNAME, minutes(2));

    const { id } = await server.call("POST", "/schedules", {
      name: "NAS",
      agent_ids: [agent.id],
      repo_id: known.repository,
      cron_expression: "0 2 * * *",
      files_mode: "own",
      keep_hourly: 0,
      keep_daily: 7,
      keep_weekly: 4,
      keep_monthly: 6,
      backup_sources: ["/mnt/tank/documents"],
    });
    known.schedule = id;
    known.first = await backUp();
  },

  "a restore goes into the folder of the agent's dataset": async () => {
    await server.call("POST", `${archive(known.first)}/restore`, {
      paths: ["mnt/tank/documents/report.txt"],
      target_path: "/var/lib/assimilate/restore",
      hostname: HOSTNAME,
    });
    const restored = "state/restore/mnt/tank/documents/report.txt";
    await until("the file is restored", minutes(2), () =>
      inApp("assimilate-agent", `cat ${restored} 2>/dev/null || true`).includes("one"),
    );
  },

  "the apps and their data survive a restart of TrueNAS": async () => {
    await nas.call("system.reboot", "the test restarts it");
    nas.close();
    await until("TrueNAS goes down", minutes(5), () =>
      server.call("GET", "/health").then(
        () => false,
        () => true,
      ),
    );
    await nas.login();
    for (const app of ["assimilate", "repository-host", "assimilate-agent"]) await appRuns(app);
    await server.answers(minutes(5));
    await server.login(PASSWORD);
    await server.agentConnects(HOSTNAME, minutes(5));
    nas.shell("echo two > /mnt/tank/documents/report.txt");
    known.second = await backUp();
    assert.deepEqual(await server.archives(known.repository), [known.first, known.second].sort());
  },

  "append-only takes effect on the repository host": async () => {
    const status = await server.call("PUT", appendOnly(), { enabled: true, password: null });
    assert.equal(status.setup_failure, null);
    assert.equal(status.check.restriction_in_place, true);
    known.maintenanceKey = status.maintenance_key.authorized_keys_line;
  },

  "a user of TrueNAS may take snapshots, and nothing else": async () => {
    // The table of step 1.
    const task = await nas.call("pool.snapshottask.create", {
      dataset: DATASET,
      recursive: true,
      lifetime_value: 2,
      lifetime_unit: "WEEK",
      naming_schema: codeInTable("Naming Schema"),
      schedule: { minute: "00", hour: "00" },
    });
    assert.equal(task.enabled, true);

    const line = filledIn(codeBlock(APPEND_ONLY_PAGE, "zfs snapshot -r"), {
      "ssh-ed25519 AAAA...": known.maintenanceKey,
    });
    assert.ok(line.startsWith(offeredLine()), line);
    await createDataset("tank/home");
    await nas.call("user.create", {
      username: SNAPSHOT_USER,
      full_name: "Assimilate snapshots",
      group_create: true,
      password_disabled: true,
      smb: false,
      home: "/mnt/tank/home",
      home_create: true,
      shell: "/usr/bin/sh",
      sshpubkey: line,
    });
    const login = { ssh_host: ADDRESS, ssh_port: 22, ssh_user: SNAPSHOT_USER };
    known.snapshotLogin = login;
    await server.confirmHostKey(ADDRESS, 22);

    // Without the permission of step 5 the storage refuses, and says so.
    await assert.rejects(
      server.call("POST", `${appendOnly()}/maintenance/snapshot`, login),
      /permission denied/,
    );
    nas.shell(codeBlock(APPEND_ONLY_PAGE, "zfs allow"));
    await server.call("POST", `${appendOnly()}/maintenance/snapshot`, login);
    const status = await server.call("PUT", `${appendOnly()}/maintenance/snapshot`, { login });
    assert.deepEqual(status.maintenance.snapshot, login);

    const [{ name }] = await nas.snapshots(DATASET);
    for (const command of [
      `zfs destroy ${DATASET}@${name}`,
      `zfs rollback ${DATASET}@${name}`,
      `zfs hold keep ${DATASET}@${name}`,
      `zfs set readonly=on ${DATASET}`,
    ]) {
      const why = nas.shellRefuses(`sudo -u ${SNAPSHOT_USER} /usr/sbin/${command}`);
      assert.match(why, /permission denied/i, command);
    }
  },

  "TrueNAS removes the snapshots by itself": async () => {
    // One with the time it was taken in its name, which the page warns of.
    const wrong = "assimilate-2020-01-01_12-34-000001";
    const old = "assimilate-2020-01-01_00-00-000001";
    nas.shell(`zfs snapshot ${DATASET}@${wrong}; zfs snapshot ${DATASET}@${old}`);
    const snapshots = await nas.snapshots(DATASET);
    const removal = (name) => {
      const { retention } = snapshots.find((snapshot) => snapshot.name === name);
      return retention === null ? null : retention.datetime.$date;
    };
    const taken = snapshots.map(({ name }) => name).filter((name) => ![wrong, old].includes(name));
    assert.equal(taken.length, 1);
    const days = (removal(taken[0]) - Date.now()) / DAY;
    assert.ok(days > 12 && days < 15, `it is kept for ${days} days`);
    assert.ok(removal(old) < Date.now(), "the old one is due");
    assert.equal(removal(wrong), null);
    nas.shell(`zfs destroy ${DATASET}@${wrong}; zfs destroy ${DATASET}@${old}`);
  },

  "maintenance takes a snapshot before it deletes": async () => {
    await server.deleteWithoutWaiting(known.repository, PASSWORD);
    allowSnapshots(false);
    await deleteInVain(known.first);
    allowSnapshots(true);
    const before = (await nas.snapshots(DATASET)).map(({ name }) => name);
    const run = await server.maintain(known.repository, minutes(10));
    assert.equal(run.outcome, "ok", run.detail);
    assert.equal(run.archives_removed, 1);
    assert.deepEqual(await server.archives(known.repository), [known.second]);
    const added = (await nas.snapshots(DATASET)).filter(({ name }) => !before.includes(name));
    assert.equal(added.length, 1);
    known.snapshot = added[0].name;
  },

  "maintenance without its snapshot writes nothing": async () => {
    allowSnapshots(false);
    const third = await backUp();
    known.third = third;
    await deleteInVain(third);
    const run = await server.maintain(known.repository, minutes(10));
    assert.equal(run.outcome, "failed");
    assert.match(run.detail, /nothing was written/);
    assert.match(run.detail, /permission denied/);
    assert.deepEqual(await server.archives(known.repository), [known.second, third].sort());
    // Keep it after all: a queued deletion would explain that it is gone below.
    await server.whenFree("DELETE", `${archive(third)}/deletion`, minutes(5));
    allowSnapshots(true);
  },

  "the repository comes back from the snapshot": async () => {
    // The last backup has started a sync, which must not see the swap below.
    await server.sync(known.repository, minutes(5));
    await nas.call("pool.snapshot.clone", {
      snapshot: `${DATASET}@${known.snapshot}`,
      dataset_dst: "tank/borg-before",
    });
    const repos = `/mnt/${DATASET}/repos`;
    nas.shell(`cp -a /mnt/tank/borg-before/repos/nas ${repos}/nas-copy`);
    const container = (app) =>
      nas.shell(`docker ps -q --filter label=com.docker.compose.project=ix-${app} --latest`);
    const agent = container("assimilate-agent");
    const host = container("repository-host");
    const borg = "docker exec -u borg -e BORG_PASSPHRASE=truenas-test-passphrase";
    const check = codeBlock(APPEND_ONLY_PAGE, "borg check /path/to/the/copy");
    const accepted = "-e BORG_RELOCATED_REPO_ACCESS_IS_OK=yes";
    nas.shell(
      `${borg} ${accepted} ${host} ${check.replace("/path/to/the/copy", "/mnt/repos/nas-copy")}`,
    );
    nas.shell(`mv ${repos}/nas ${repos}/nas-damaged; mv ${repos}/nas-copy ${repos}/nas`);

    const id = nas.shell(`sed -n 's/^id = //p' ${repos}/nas/config`);
    const forget = filledIn(codeBlock(APPEND_ONLY_PAGE, "rm -r ~/.cache/borg"), { "<id>": id });
    const main = nas.shell(
      "docker ps -q --filter label=com.docker.compose.project=ix-assimilate " +
        "--filter label=com.docker.compose.service=server",
    );
    const asBorgsUser = (user, name) =>
      nas.shell(`docker exec -u ${user} -i ${name} sh -s`, { input: forget });
    asBorgsUser("assimilate", main);
    asBorgsUser("root", agent);

    await server.sync(known.repository, minutes(5));
    // The page: the later archive is missing, and somebody has to accept that.
    const { maintenance } = await server.call("GET", appendOnly());
    assert.deepEqual(maintenance.stopped.vanished_archives, [known.third]);
    await server.whenFree("POST", `${appendOnly()}/maintenance/resume`, minutes(5));
    assert.deepEqual(await server.archives(known.repository), [known.first, known.second].sort());
    await backUp();
    const run = await server.maintain(known.repository, minutes(10));
    assert.equal(run.outcome, "ok", run.detail);
  },
};

/** The value in code marks that a settings table of the page gives `name`. */
function codeInTable(name) {
  const page = readFileSync(join(ROOT, APPEND_ONLY_PAGE), "utf-8");
  const value = page.match(new RegExp(`\\| \\*\\*${name}\\*\\* \\| \`([^\`]+)\` \\|`))?.[1];
  assert.ok(value, `no ${name} in ${APPEND_ONLY_PAGE}`);
  return value;
}

/** The start of the line that the web interface has the user copy. */
function offeredLine() {
  const file = "frontend/src/components/RepoMaintenanceSnapshot.vue";
  const source = readFileSync(join(ROOT, file), "utf-8");
  const parts = source.match(/'(command="\/usr\/sbin\/zfs [^']*)' \+\s*`(restrict )\$/);
  assert.ok(parts, `no line with zfs in ${file}`);
  return `${parts[1]}${parts[2]}`.replace("POOL/DATASET", DATASET);
}

test("Assimilate on TrueNAS", async (t) => {
  t.after(() => {
    nas.close();
    vm.kill();
  });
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
