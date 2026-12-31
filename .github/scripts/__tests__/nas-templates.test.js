// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} = require("node:fs");
const { tmpdir } = require("node:os");
const { join } = require("node:path");

/**
 * The Unraid templates and TrueNAS compose files (#721) repeat ports, paths and
 * variables of the images. The tests that install them run on few pull requests,
 * so these compare them with the Dockerfiles, the entrypoint and the variables
 * the code reads, and check the rules both platforms put on their files.
 */
const ROOT = join(__dirname, "..", "..", "..");
const UNRAID = "contrib/unraid";
const TRUENAS = "contrib/truenas";

function read(path) {
  return readFileSync(join(ROOT, path), "utf-8");
}

/** The first group of `pattern` in a file; fails if the file has no match. */
function capture(path, pattern) {
  const match = read(path).match(pattern);
  assert.ok(match, `${path} does not match ${pattern}`);
  return match[1];
}

const ENTITIES = { "&amp;": "&", "&lt;": "<", "&gt;": ">", "&quot;": '"', "&apos;": "'" };

function decodeXml(text) {
  assert.doesNotMatch(text, /&(?!(?:amp|lt|gt|quot|apos);)/, `bare & in: ${text}`);
  return text.replace(/&\w+;/g, (entity) => ENTITIES[entity]);
}

/**
 * Parses the XML the templates use: elements, attributes, text and comments.
 * Anything else, and anything not well-formed, throws.
 */
function parseXml(source) {
  const document = { name: "", attributes: {}, children: [], text: "" };
  const open = [document];
  const token =
    /<!--(?:(?!--)[\s\S])*-->|<\/([\w-]+)\s*>|<([\w-]+)((?:\s+[\w-]+="[^"<]*")*)\s*(\/?)>|[^<]+/y;
  const body = source.replace(/^<\?xml version="1\.0"\?>\n/, "");
  while (token.lastIndex < body.length) {
    const at = token.lastIndex;
    const match = token.exec(body);
    assert.ok(match, `not well-formed: ${body.slice(at, at + 60)}`);
    const [whole, closing, opening, attributes, selfClosing] = match;
    const parent = open.at(-1);
    if (closing) {
      assert.equal(closing, parent.name, "closing tag does not match");
      open.pop();
    } else if (opening) {
      const element = { name: opening, attributes: {}, children: [], text: "" };
      for (const [, key, value] of attributes.matchAll(/([\w-]+)="([^"]*)"/g)) {
        assert.ok(!Object.hasOwn(element.attributes, key), `attribute ${key} is repeated`);
        element.attributes[key] = decodeXml(value);
      }
      parent.children.push(element);
      if (!selfClosing) open.push(element);
    } else if (!whole.startsWith("<!--")) {
      parent.text += decodeXml(whole);
    }
  }
  assert.equal(open.length, 1, `<${open.at(-1).name}> is not closed`);
  assert.equal(document.children.length, 1, "there must be one root element");
  return document.children[0];
}

function unraidTemplate(file) {
  const root = parseXml(read(`${UNRAID}/${file}`));
  const text = (name) => root.children.find((c) => c.name === name)?.text.trim();
  const configs = root.children.filter((c) => c.name === "Config").map((c) => c.attributes);
  const ofType = (type) => configs.filter((c) => c.Type === type);
  return { root, text, configs, ofType, byTarget: (t) => configs.find((c) => c.Target === t) };
}

const TEMPLATES = readdirSync(join(ROOT, UNRAID)).filter((f) => f.endsWith(".xml"));
const SERVER = unraidTemplate("assimilate.xml");
const POSTGRES = unraidTemplate("assimilate-postgres.xml");
const AGENT = unraidTemplate("assimilate-agent.xml");

/** Runs `docker compose config`, the check TrueNAS runs on a custom app too. */
function composeConfig(file, env) {
  const output = execFileSync("docker", ["compose", "-f", file, "config", "--format", "json"], {
    encoding: "utf-8",
    env: { PATH: process.env.PATH, HOME: process.env.HOME, ...env },
    stdio: ["ignore", "pipe", "pipe"],
  });
  return JSON.parse(output);
}

/** A compose file installed as docs/truenas.md says: included, with a .env. */
function installedOnTrueNas(file, env) {
  const directory = mkdtempSync(join(tmpdir(), "nas-templates-"));
  try {
    const app = join(directory, "app");
    mkdirSync(app);
    writeFileSync(join(app, "compose.yaml"), read(`${TRUENAS}/${file}`));
    const lines = Object.entries(env).map(([key, value]) => `${key}=${value}\n`);
    writeFileSync(join(app, ".env"), lines.join(""));
    const [included] = [...read("docs/truenas.md").matchAll(/^ {4}```yaml\n( {4}include:[\s\S]*?)^ {4}```$/gm)];
    assert.ok(included, "docs/truenas.md shows no include:");
    const custom = included[1].replace(/^ {4}/gm, "").replaceAll("/mnt/<pool>/apps/assimilate", app);
    writeFileSync(join(directory, "custom-app.yaml"), custom);
    return { app, config: composeConfig(join(directory, "custom-app.yaml"), {}) };
  } finally {
    rmSync(directory, { recursive: true });
  }
}

const SERVER_ENV = { POSTGRES_PASSWORD: "test-password", ASSIMILATE_SECRET_KEY: "test-key" };
const AGENT_ENV = {
  BORG_SERVER_URL: "https://backup.example.com",
  BORG_AGENT_TOKEN: "test-token",
  BORG_SERVER_KEY: "test-server-key",
  BORG_HOSTNAME: "truenas",
  BACKUP_PATH: "/mnt/tank/data",
};

/** The Rust sources of a crate, without their test modules. */
function productionSource(crate) {
  const directory = `crates/${crate}/src`;
  return readdirSync(join(ROOT, directory), { recursive: true })
    .filter((file) => file.endsWith(".rs"))
    // rustfmt puts the closing brace of a module in the first column.
    .map((f) => read(join(directory, f)).replace(/^#\[cfg\(test\)\]\nmod \w+ \{[\s\S]*?^\}$/gm, ""))
    .join("\n");
}

/** The variables the configuration reference marks as required, per section. */
function requiredVariables(heading) {
  const section = read("docs/configuration.md").split(`\n## ${heading}\n`)[1].split("\n## ")[0];
  return [...section.matchAll(/^\| `([A-Z_]+)`[^|]*\|[^|]*\| Yes \|/gm)].map((m) => m[1]);
}

function checkVariables(variables, crates, required) {
  const source = crates.map(productionSource).join("\n");
  const unread = variables.filter((name) => !source.includes(`"${name}"`));
  assert.deepEqual(unread, [], "set, but not read by the code");
  assert.ok(required.length > 0, "docs/configuration.md names no required variable");
  assert.deepEqual(required.filter((name) => !variables.includes(name)), [], "required, not set");
}

test("the XML parser refuses what is not well-formed", () => {
  for (const xml of ["<a><b></a></b>", "<a>", "<a/><b/>", '<a x="1" x="2"/>', "<a>&</a>", "<a b=c/>"]) {
    assert.throws(() => parseXml(xml), undefined, xml);
  }
  assert.equal(parseXml('<a b="&lt;">x &amp; y</a>').text, "x & y");
});

test("the templates are the ones checked here", () => {
  assert.deepEqual(TEMPLATES.sort(), [
    "assimilate-agent.xml",
    "assimilate-postgres.xml",
    "assimilate.xml",
  ]);
  const yaml = readdirSync(join(ROOT, TRUENAS)).sort();
  assert.deepEqual(yaml, ["assimilate-agent.yaml", "assimilate.yaml"]);
});

// The rules of https://ca.unraid.net/submit/help/xml-field-reference
for (const file of TEMPLATES) {
  const { root, text, configs, ofType } = unraidTemplate(file);

  test(`${file}: has the fields Community Applications asks for`, () => {
    assert.equal(root.name, "Container");
    assert.equal(root.attributes.version, "2");
    assert.equal(`${text("Name")}.xml`, file);
    for (const field of ["Repository", "Overview", "Support", "Project", "Category", "Network"]) {
      assert.ok(text(field), `<${field}> is missing`);
    }
    assert.equal(text("Privileged"), "false");
    const icon = "https://raw.githubusercontent.com/alexmohr/assimilate/main/";
    assert.ok(text("Icon").startsWith(icon));
    assert.ok(existsSync(join(ROOT, text("Icon").slice(icon.length))), "the icon does not exist");
    assert.ok(root.children.filter((c) => c.name === "Requires").length <= 1);
  });

  test(`${file}: every setting is complete`, () => {
    const modes = { Path: ["rw", "ro"], Port: ["tcp", "udp"], Variable: [""] };
    const attributes =
      ["Name", "Target", "Default", "Mode", "Description", "Type", "Display", "Required", "Mask"];
    for (const config of configs) {
      assert.deepEqual(Object.keys(config), attributes, config.Name);
      assert.ok(config.Name && config.Target && config.Description, config.Name);
      assert.ok(modes[config.Type]?.includes(config.Mode), `${config.Name}: mode ${config.Mode}`);
      assert.ok(["always", "advanced"].includes(config.Display), config.Name);
      assert.ok(["true", "false"].includes(config.Required), config.Name);
      assert.ok(["true", "false"].includes(config.Mask), config.Name);
      // The form must show a setting that only the user can fill in.
      if (config.Required === "true" && config.Default === "") {
        assert.equal(config.Display, "always", config.Name);
      }
    }
    for (const path of ofType("Path").filter((p) => p.Mode === "rw")) {
      assert.ok(path.Default.startsWith("/mnt/user/appdata/assimilate"), path.Name);
    }
  });
}

test("Unraid: secrets are masked, required and have no value", () => {
  const secrets = [
    [SERVER, "ASSIMILATE_SECRET_KEY"],
    [SERVER, "DATABASE_URL"],
    [POSTGRES, "POSTGRES_PASSWORD"],
    [AGENT, "BORG_AGENT_TOKEN"],
  ];
  for (const [template, name] of secrets) {
    const { Mask, Required, Default } = template.byTarget(name);
    assert.deepEqual({ Mask, Required, Default }, { Mask: "true", Required: "true", Default: "" });
  }
  // Optional, so not required, but as secret as the key it precedes.
  const previous = SERVER.byTarget("ASSIMILATE_PREVIOUS_SECRET_KEY");
  assert.deepEqual([previous.Mask, previous.Required, previous.Default], ["true", "false", ""]);
  for (const { root, configs } of [SERVER, POSTGRES, AGENT]) {
    // A value would be the element's text.
    const values = root.children.filter((c) => c.name === "Config").map((c) => c.text);
    assert.deepEqual(values, configs.map(() => ""));
  }
});

test("Unraid: a blank optional variable is not one the server refuses", () => {
  // Unraid passes every variable of the form, blank ones included, and the
  // server does not start with a blank ASSIMILATE_INITIAL_ADMIN_PASSWORD.
  assert.equal(SERVER.byTarget("ASSIMILATE_INITIAL_ADMIN_PASSWORD"), undefined);
});

test("Unraid: the server template matches the server image", () => {
  const port = capture("Dockerfile.server", /^EXPOSE (\d+)$/m);
  assert.deepEqual(SERVER.ofType("Port").map((c) => c.Target), [port]);
  assert.equal(SERVER.text("WebUI"), `http://[IP]:[PORT:${port}]`);
  const keys = capture("Dockerfile.server", /^ENV SSH_KEY_DIR=(\S+)$/m);
  assert.deepEqual(SERVER.ofType("Path").map((c) => c.Target), [keys]);
  assert.ok(read("docker-entrypoint.sh").includes(`\${SSH_KEY_DIR:-${keys}}`));
});

test("Unraid: the server reaches the database, and nothing else on the network does", () => {
  const image = capture("docker-compose.yml", /^\s+image: (postgres:\d+)@/m);
  const data = capture("docker-compose.yml", /^\s+- pgdata:(\S+)$/m);
  assert.equal(POSTGRES.text("Repository"), image);
  assert.deepEqual(POSTGRES.ofType("Path").map((c) => c.Target), [data]);
  assert.deepEqual(POSTGRES.ofType("Port"), []);
  const [user, database] = ["POSTGRES_USER", "POSTGRES_DB"].map((n) => POSTGRES.byTarget(n).Default);
  const url = `postgres://${user}:PASSWORD@${POSTGRES.text("Name")}:5432/${database}`;
  assert.ok(SERVER.byTarget("DATABASE_URL").Description.startsWith(`${url},`));
  // Containers find each other by name on a network of their own only.
  assert.equal(SERVER.text("Network"), POSTGRES.text("Network"));
  assert.ok(read("docs/unraid.md").includes(`docker network create ${SERVER.text("Network")}\n`));
});

test("Unraid: the variables are ones the server and the agent read", () => {
  const names = (template) => template.ofType("Variable").map((c) => c.Target);
  checkVariables(names(SERVER), ["server"], requiredVariables("Server Environment Variables"));
  checkVariables(
    names(AGENT),
    ["agent", "shared"],
    requiredVariables("Agent Environment Variables"),
  );
});

test("the agent keeps what it writes, and only reads what it backs up", () => {
  const state = capture("crates/agent/src/snapshot/record.rs", /DEFAULT_STATE_DIR: &str = "([^"]+)"/);
  const writable = AGENT.ofType("Path").filter((c) => c.Mode === "rw");
  assert.deepEqual(writable.map((c) => c.Target).sort(), ["/root", state]);

  const { app, config } = installedOnTrueNas("assimilate-agent.yaml", AGENT_ENV);
  const volumes = config.services.agent.volumes;
  assert.deepEqual(
    volumes.map((v) => [v.source, v.target, v.read_only ?? false]),
    [
      [AGENT_ENV.BACKUP_PATH, AGENT_ENV.BACKUP_PATH, true],
      [join(app, "home"), "/root", false],
      [join(app, "state"), state, false],
    ],
  );
});

test("TrueNAS: the server file matches the images and docker-compose.yml", () => {
  const { app, config } = installedOnTrueNas("assimilate.yaml", SERVER_ENV);
  const { postgres, server } = config.services;
  const reference = composeConfig(join(ROOT, "docker-compose.yml"), SERVER_ENV).services;

  assert.equal(postgres.image, reference.postgres.image.split("@")[0]);
  assert.equal(postgres.ports, undefined);
  assert.deepEqual(postgres.environment, reference.postgres.environment);
  assert.deepEqual(postgres.healthcheck, reference.postgres.healthcheck);
  assert.deepEqual(
    [postgres.volumes[0].source, postgres.volumes[0].target],
    [join(app, "postgres"), reference.postgres.volumes[0].target],
  );
  assert.equal(server.image, SERVER.text("Repository"));
  assert.deepEqual(server.ports, reference.server.ports);
  assert.equal(server.environment.DATABASE_URL, reference.server.environment.DATABASE_URL);
  assert.deepEqual(
    [server.volumes[0].source, server.volumes[0].target],
    [join(app, "ssh"), reference.server.volumes[0].target],
  );
});

test("TrueNAS: every file offers the settings of the Unraid template", () => {
  const variables = (template) => template.ofType("Variable").map((c) => c.Target).sort();
  const server = installedOnTrueNas("assimilate.yaml", SERVER_ENV).config.services.server;
  assert.deepEqual(Object.keys(server.environment).sort(), variables(SERVER));
  const agent = installedOnTrueNas("assimilate-agent.yaml", AGENT_ENV).config.services.agent;
  assert.deepEqual(Object.keys(agent.environment).sort(), variables(AGENT));
  assert.equal(agent.image, AGENT.text("Repository"));
});

test("TrueNAS: a missing directory or value stops the app", () => {
  const files = { "assimilate.yaml": SERVER_ENV, "assimilate-agent.yaml": AGENT_ENV };
  for (const [file, env] of Object.entries(files)) {
    const { services } = installedOnTrueNas(file, env).config;
    for (const { restart } of Object.values(services)) assert.equal(restart, "unless-stopped");
    // Counted in the file: versions of Compose differ in when they print this.
    const refused = read(`${TRUENAS}/${file}`).match(/^\s+create_host_path: false$/gm);
    assert.equal(refused.length, Object.values(services).flatMap((s) => s.volumes).length);
    for (const missing of Object.keys(env)) {
      assert.throws(
        () => installedOnTrueNas(file, { ...env, [missing]: "" }),
        new RegExp(`required variable ${missing} is missing a value`),
        `${file} without ${missing}`,
      );
    }
  }
});

test("the docs name template files that exist, and all of them", () => {
  const pages = { [UNRAID]: "docs/unraid.md", [TRUENAS]: "docs/truenas.md" };
  for (const [directory, page] of Object.entries(pages)) {
    const named = [...read(page).matchAll(/contrib\/[\w./-]+\.(?:xml|yaml)/g)].map((m) => m[0]);
    const files = readdirSync(join(ROOT, directory)).map((file) => `${directory}/${file}`);
    assert.deepEqual([...new Set(named)].sort(), files.sort());
  }
});
