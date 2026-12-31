// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

const test = require("node:test");
const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const { mkdtempSync, readFileSync, rmSync, writeFileSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { join } = require("node:path");

/**
 * What install.ps1 does with an agent service that is there already. The
 * script runs as it is, apart from its check for an administrator, with
 * functions in place of the commands that reach Windows or the network.
 */
const INSTALL = join(__dirname, "../../../crates/server/src/api/install/install.ps1");

const FAKES = `
# The default view wraps an error at the width of the terminal.
$ErrorView = 'NormalView'
function Get-Service { if ($env:TEST_SERVICE) { [pscustomobject]@{ Status = $env:TEST_SERVICE } } }
function Stop-Service { [Console]::WriteLine('did: stop') }
function Start-Service { [Console]::WriteLine('did: start') }
function Get-FileHash { [pscustomobject]@{ Hash = 'AB' } }
function Invoke-WebRequest([string]$Uri, [string]$OutFile, [switch]$UseBasicParsing) {
    Set-Content $OutFile 'ab  assimilate-agent-1.2.3-x86_64-pc-windows-msvc.zip'
}
function Expand-Archive([string]$Path, [string]$DestinationPath, [switch]$Force) {
    if ($env:TEST_FAILS -eq 'unpacking') { throw 'the disk is full' }
    [Console]::WriteLine('did: unpack')
    $folder = New-Item -ItemType Directory -Force (Join-Path $DestinationPath 'assimilate-agent')
    $agent = Join-Path $folder 'assimilate-agent.exe'
    Set-Content $agent @'
#!/bin/sh
if [ "$1" = service ]; then step=service; else step=enrolling; fi
[ "$TEST_FAILS" != "$step" ] || exit 1
if [ "$step" = service ]; then echo 'did: service install'; else echo token; fi
'@
    chmod +x $agent
}
`;

const hasPowerShell = spawnSync("pwsh", ["-Version"]).status === 0;
// CI has PowerShell, and must not skip these.
const options = { skip: !hasPowerShell && !process.env.CI && "needs pwsh" };

/** Runs the script and returns its exit code and what it did, in order. */
function install(t, { service = "", fails = "", flags = "-Force" }) {
  const directory = mkdtempSync(join(tmpdir(), "install-ps1-"));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const isAdministrator = /^\$principal = .*\n(if \(-not \$principal\.[^\n]*\n[^\n]*\n\}\n)/m;
  const script = readFileSync(INSTALL, "utf-8");
  assert.match(script, isAdministrator);
  writeFileSync(
    join(directory, "install.ps1"),
    script.replace(isAdministrator, "").replace("'@VERSION@'", "'1.2.3'"),
  );
  const command = `${FAKES}
& '${directory}/install.ps1' -Server https://backup.test -Token enr -ServerKey key ${flags}
exit $LASTEXITCODE`;
  const run = spawnSync("pwsh", ["-NoProfile", "-NonInteractive", "-Command", command], {
    encoding: "utf-8",
    env: {
      ...process.env,
      ProgramFiles: directory,
      SystemRoot: directory,
      PROCESSOR_ARCHITECTURE: "AMD64",
      TEST_SERVICE: service,
      TEST_FAILS: fails,
    },
  });
  const did = [...run.stdout.matchAll(/^did: (.*)$/gm)].map(([, step]) => step);
  return { failed: run.status !== 0, did, output: run.stdout + run.stderr };
}

test("a running agent is stopped to replace it, and started by the service install", options, (t) => {
  const { failed, did, output } = install(t, { service: "Running" });
  assert.deepEqual(did, ["stop", "unpack", "service install"], output);
  assert.equal(failed, false, output);
});

test("a running agent is started again when the service is skipped", options, (t) => {
  const { failed, did, output } = install(t, { service: "Running", flags: "-Force -SkipService" });
  assert.deepEqual(did, ["stop", "unpack", "start"], output);
  assert.equal(failed, false, output);
});

test("a running agent is started again when a step fails", options, (t) => {
  const steps = { unpacking: ["stop", "start"], enrolling: ["stop", "unpack", "start"] };
  for (const [fails, expected] of Object.entries({ ...steps, service: steps.enrolling })) {
    const { failed, did, output } = install(t, { service: "Running", fails });
    assert.deepEqual(did, expected, output);
    assert.equal(failed, true, output);
  }
});

test("an agent that was stopped stays stopped", options, (t) => {
  for (const fails of ["", "enrolling"]) {
    const { did, output } = install(t, { service: "Stopped", flags: "-Force -SkipService", fails });
    assert.deepEqual(did, ["unpack"], output);
  }
});

test("an installed agent is left alone without -Force", options, (t) => {
  const { failed, did, output } = install(t, { service: "Running", flags: "" });
  assert.deepEqual(did, [], output);
  assert.match(output, /use -Force to install again/);
  assert.equal(failed, true);
});
