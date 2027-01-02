<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- SPDX-FileCopyrightText: 2026 Alexander Mohr -->

# Contributing

This page covers how to set up a development environment, run tests, and generate coverage reports.

## Prerequisites

- [Rust](https://rustup.rs/): the pinned stable toolchain (1.100) for building, plus a nightly toolchain for formatting and linting
- [Node.js](https://nodejs.org/) 22.12+ (CI and the Docker images use Node.js 26)
- [Docker](https://docs.docker.com/get-docker/) and Docker Compose
- [uv](https://docs.astral.sh/uv/) (Python package manager, for pre-commit)

## Getting started

```bash
# Clone the repo
git clone https://github.com/alexmohr/assimilate
cd assimilate

# Install the pinned stable toolchain used for release builds
rustup toolchain install 1.100

# Install Rust nightly with the components used for formatting and linting
rustup toolchain install nightly
rustup component add rustfmt clippy --toolchain nightly

# Install frontend dependencies
npm ci --prefix frontend

# Install pre-commit hooks
uv run pre-commit install
```

## Running the demo environment

The demo environment provides a fully seeded server for manual testing and documentation screenshots.

```bash
.devcontainer/start.sh --demo
```

Or directly with Docker Compose:

```bash
docker compose -f .devcontainer/demo/docker-compose.demo.yml up --build
```

Open `http://localhost:8080` — login: `admin` / `admin`.

## Build and lint

### Rust

Release artifacts (the agent binaries and the server/agent Docker images) are
built with the pinned stable compiler, so product code must not depend on
nightly-only features. Formatting and linting stay on nightly because the
rustfmt options below are unstable.

When bumping the stable pin, update every place that names it in the same
change. Find them all with:

```bash
git grep -nE '1\.100' -- ':!*Cargo.lock' ':!frontend'
```

At the time of writing that covers the `RUST_STABLE_TOOLCHAIN` variable at the
top of `.github/workflows/ci.yml` (every job in that file reads it from there)
and the matching variables at the top of `.github/workflows/build-agent.yml`
and `.github/workflows/build-desktop.yml` (the reusable release agent and
desktop installer builds, which do not inherit the caller's env), the
`rust-builder` base image in `Dockerfile.server` and `Dockerfile.agent`, the
`chef` base image in `.devcontainer/demo/Dockerfile.demo`, the base image in
`.devcontainer/Dockerfile.dev`, this page (the
prerequisites, setup and release build commands), the prerequisites and build
command in `docs/getting-started.md`, and the validation checklist in
`skills/rust/SKILL.md`.

```bash
# Release build (matches CI and the Docker images)
cargo +1.100 build --release --locked --workspace

# Format
cargo +nightly fmt -- \
  --config error_on_unformatted=true,error_on_line_overflow=true,\
format_strings=true,group_imports=StdExternalCrate,imports_granularity=Crate

# Lint
cargo +nightly clippy --workspace -- -D warnings

# Unit and integration tests (requires PostgreSQL — see below)
cargo test --workspace
```

### Frontend

```bash
cd frontend

npm run format:check   # Prettier formatting
npm run lint           # ESLint
npm run test           # Vitest unit tests
npm run build          # Production build (must succeed before committing)
```

### Rules implemented on both sides

A few small rules exist in both Rust and TypeScript because the frontend needs them on every keystroke: the file-change pattern grammar, the notification template defaults and placeholder keys, and the hook timeout limit. Their cases live once in `testdata/parity/*.json`, and both the Rust and the Vitest suites assert against them, so changing one side without the other fails CI. When you change one of these rules, update the fixture first.

Anything that doesn't need to run offline in the browser, such as cron validation, next-run previews and notification template rendering, is not duplicated: the frontend asks the server, which answers with the code it actually uses.

## Database integration tests

Tests in `crates/server/tests/db_queries.rs` require a live PostgreSQL instance.

Start one with Docker:

```bash
docker run -d --name borg-postgres \
  -e POSTGRES_USER=borg \
  -e POSTGRES_PASSWORD=borg_dev \
  -e POSTGRES_DB=borg \
  -p 5432:5432 \
  postgres:19
```

Then run the tests:

```bash
DATABASE_URL=postgres://borg:borg_dev@localhost:5432/borg \
  cargo +nightly test -p server --test db_queries
```

The [server backup](../server-backup.md) test backs up and recovers a real server. It also needs borg, and `pg_dump` and `pg_restore` as new as the PostgreSQL instance, on the `PATH` or named by `PG_DUMP_BINARY` and `PG_RESTORE_BINARY`:

```bash
DATABASE_URL=postgres://borg:borg_dev@localhost:5432/borg \
  cargo +nightly test -p server --test server_backup -- --ignored
```

## Tests with real databases

Some of the agent's tests dump from and restore into real databases, and fail without their programs. On Debian and Ubuntu:

```bash
sudo apt-get install sqlite3 redis-server mariadb-server
```

Each test starts a server of its own in a temporary directory, so none of the installed services has to run.

## Tests with a real borg

Most tests put a script in place of borg, and such a script takes any command line. So that a command line borg refuses is noticed, some tests run the agent's and the server's own code against a real borg. They are ignored by default, and `scripts/test-real-borg.sh` runs them all:

```bash
ASSIMILATE_TEST_BORG=/path/to/borg-1.4 \
ASSIMILATE_TEST_BORG2=/path/to/borg-2 \
DATABASE_URL=postgres://borg:borg_dev@localhost:5432/borg \
  scripts/test-real-borg.sh
```

| Tests | What they run |
|-------|---------------|
| `crates/agent/src/executor/tests/real_borg.rs` | The agent's backup, check, verify, prune, compact, dry run, restore and delete, with borg 1.4 |
| `crates/server/src/real_borg_tests.rs` | The server's API for creating, reading, checking and pruning a repository, and for its key, its lock and incomplete archives, with borg 1.4 |
| `crates/agent/src/executor/tests/real_borg/borg_2.rs` | The agent's jobs on a borg 2 repository |
| `crates/server/src/real_borg_tests/borg_2.rs` | The server's API on a borg 2 repository |
| `crates/shared/src/borg/version/real_borg.rs` | That borg 2 is refused in place of borg 1.x, and the facts about it listed in [Borg 2 Readiness](borg-2.md) |

No SSH server is needed: `tests/real-borg/` holds a stand-in for `ssh` that runs the remote command locally. When you add or change a borg command line, add it to one of these tests.

Two older tests with a real borg are not ignored, so they run with the other tests and not through the script:

- `crates/server/src/api/repos/tests/real_borg.rs` checks how the server reads the times and the diff that borg prints. It does nothing without `ASSIMILATE_TEST_BORG`.
- `crates/agent/src/executor/mounts/tests/real_borg.rs` mounts an archive. On a host without borg or FUSE it checks instead that the agent says what is missing.

Borg 1.4 is the package of your distribution, or `borgbackup==1.4.5` from PyPI in a virtual environment. Borg 2 has no binary release on PyPI, so it is built from source. `.github/actions/setup-test-borg2/action.yml` lists the Ubuntu packages and the commands. It needs OpenSSL 3.2 or later.

CI runs the script in the `Rust (fmt + clippy + test)` job. The script fails when one of the borgs is not named or when the tests of one file did not run.

To move to a newer borg 2, regenerate the pinned requirements, run the tests, and correct [Borg 2 Readiness](borg-2.md) where one fails:

```bash
echo borgbackup==2.0.0b25 | uv pip compile - --universal \
  --python-version 3.13 --generate-hashes
```

The output goes into `.github/actions/setup-test-borg2/borg.txt`, below the license header. `build.txt` next to it holds what borg is built with, made the same way from `Cython`, `pkgconfig`, `setuptools`, `setuptools-scm` and `wheel`.

## Test on a real TrueNAS

`scripts/test-truenas.sh` installs TrueNAS from its ISO in a virtual machine and follows [TrueNAS](../truenas.md) and [A snapshot before each maintenance run](../append-only.md#a-snapshot-before-each-maintenance-run) on it. It takes the commands from those pages, so it fails when a page is wrong:

```bash
docker compose build server
docker build -t assimilate-agent -f Dockerfile.agent .
scripts/test-truenas.sh assimilate-server assimilate-agent /path/to/a/directory
```

It installs the server, the agent and a repository host as apps, backs up and restores a dataset, restarts TrueNAS, and has maintenance take ZFS snapshots with a user that can do nothing else. It then gets a repository back from such a snapshot.

It needs QEMU, Docker, Node.js 22, 8 GB of memory and 20 GB of disk space. Without `/dev/kvm` it takes hours. The directory keeps the ISO and the system as it was installed, so the next run with it skips the installation; delete `machine/` in it to install again.

CI runs the script in the `TrueNAS (real system)` job, on `main` and on pull requests that change a file listed in `.github/scripts/select-truenas-job.js`. The version of TrueNAS and the digest of its ISO are in the script. When you raise them, name the version in `docs/truenas.md` too.

## Test on a real Proxmox VE

`scripts/test-proxmox.sh` installs Proxmox VE from its ISO in a virtual machine and follows [Proxmox VE](../proxmox.md) on it, with the commands from that page:

```bash
docker create --name image ghcr.io/alexmohr/assimilate:nightly
docker cp image:/app app
scripts/build-linux-packages.sh app x86_64 0.0.1 0.0.1 dist
scripts/test-proxmox.sh dist /path/to/a/directory
```

It creates the server's container with the script, installs the agent on the host, dumps and backs up a virtual machine and the server's own container, restores both from the archive, and restarts the host. The server runs from the package you built, so the download of a release is not part of it. `scripts/test-proxmox-lxc.sh` tests that, and the script's options and errors, without Proxmox VE.

It needs QEMU, `xorriso`, an SSH client, Node.js 22, 6 GB of memory and 20 GB of disk space. Without `/dev/kvm` it takes an hour or more. The directory keeps the ISO and the installed system, and the next run with it starts from that installation; delete `machine/` in it to install again.

CI runs the script in the `Proxmox VE (real system)` job of `linux-packages.yml`, on pull requests that change a file listed at its top. The version of Proxmox VE and the digest of its ISO are in the script. When you raise them, name the version in `docs/proxmox.md` too.

## Test with Unraid's web interface

Unraid starts Docker only with a license, which is bound to its boot device, so CI cannot install it. `scripts/test-unraid.sh` runs the code of its web interface instead, on a Docker host in a container:

```bash
docker compose build server
docker build -t assimilate-agent -f Dockerfile.agent .
scripts/test-unraid.sh assimilate-server assimilate-agent
```

It follows [Unraid](../unraid.md): it sends the **Add Container** form for each template, backs up and restores a share, and updates the containers. The form is filled in without a browser, by `scripts/unraid/dockerman.php`. What Unraid does when it boots, and **Autostart**, are not tested.

It needs Docker, Node.js 22 and the right to run a privileged container. CI runs it in `unraid.yml`, on pull requests that change a file listed there. The version of Unraid and the commit of its web interface are in the script. When you raise them, name the version in `docs/unraid.md` too.

## E2E tests

Playwright tests live in `frontend/e2e/` and run against the demo environment.

### Run

Start the demo environment first, then:

```bash
cd frontend
npm run e2e
```

`sso-login.spec.ts` signs in through an OpenID Connect provider and needs a second server that may reach it. Both come from `.devcontainer/demo/docker-compose.sso.yml`, which the commands under [Run with coverage](#run-with-coverage) start too. It fails against the plain demo.

### Run with coverage

Istanbul instrumentation is activated by setting `VITE_COVERAGE=true` at build time. The instrumented bundle writes `window.__coverage__` in the browser; the Playwright fixture captures it after each test and saves JSON files to `frontend/.nyc_output/`.

```bash
# 1. Build with Istanbul instrumentation
cd frontend
VITE_COVERAGE=true npm run build

# 2. Start the demo, mounting the instrumented build over the container's static files
#    (the first command deletes the demo's data, see below)
cd ..
docker compose -f .devcontainer/demo/docker-compose.demo.yml down --volumes --remove-orphans
.devcontainer/demo/sso-certificate.sh
docker compose \
  -f .devcontainer/demo/docker-compose.demo.yml \
  -f .devcontainer/demo/docker-compose.coverage-override.yml \
  -f .devcontainer/demo/docker-compose.sso.yml \
  up -d

# 3. Run tests — coverage JSON files accumulate in frontend/.nyc_output/
cd frontend
VITE_COVERAGE=true npm run e2e

# 4. Generate LCOV report
npm run e2e:coverage   # writes frontend/coverage-e2e/lcov.info
```

The single sign-on test needs a new database volume: PostgreSQL creates the second server's database only when it initializes an empty one. With a volume from an earlier demo, `sso-server` never becomes healthy. `down --volumes` deletes that volume and everything else stored in the demo.

!!! note
    The instrumented build is significantly larger than the production build (Istanbul adds counter code to every statement). Use only for coverage measurement, not deployment.

## Code coverage

### Unit coverage (Rust + Vitest)

Rust coverage uses `cargo-llvm-cov`. The tests of [undoing deletes](../append-only.md#undoing-deletes) run a real repository host, so install `borgbackup` and `openssh-server` first:

```bash
# Install once
cargo install cargo-llvm-cov

DATABASE_URL=postgres://borg:borg_dev@localhost:5432/borg \
  cargo +nightly llvm-cov --workspace --lcov --output-path lcov.info \
  -- --include-ignored --test-threads=1
```

Frontend Vitest coverage:

```bash
cd frontend
npm run test:coverage   # writes frontend/coverage/lcov.info
```

### Merging all coverage

To produce a single merged LCOV file (the same way CI does):

```bash
# Rust + Vitest + e2e
sed 's|^SF:|SF:frontend/|' frontend/coverage/lcov.info > frontend-lcov-fixed.info
cat lcov.info frontend-lcov-fixed.info frontend/coverage-e2e/lcov.info > merged.info
```

### CI coverage

In CI, coverage is collected by three jobs and reported to Coveralls:

| Source | Tool | Coveralls flag |
|--------|------|----------------|
| Rust unit + integration tests | `cargo-llvm-cov` | `unit` |
| Frontend Vitest unit tests | `vitest --coverage` | `unit` |
| Playwright e2e tests | `vite-plugin-istanbul` + `nyc` | `e2e` |

The `coveralls-finish` job finalises the report after both jobs complete.

Coverage is measured with a toolchain of its own, `RUST_COVERAGE_TOOLCHAIN` at
the top of `.github/workflows/ci.yml`, which the Code Coverage job and the
instrumented demo image of the Playwright E2E job (through the
`RUST_TOOLCHAIN` build argument of `.devcontainer/demo/Dockerfile.demo`) both
use. The Coverage Diff Check compares a pull request's coverage with `main`'s
line by line, and compiler releases attribute lines differently: from 1.98 to
1.100, for example, a `.map_err(|e| ...)?` line went from counting as the call
that ran to counting as the closure that did not. Measuring the two sides with
different compilers therefore reports lines as lost that every test still
reaches, so bumping the stable pin leaves this one alone. Move it in a pull
request of its own, and expect that one pull request's Coverage Diff Check to
report the lines the new compiler attributes differently.

## Pinned actions and images

A tag can be moved to different code at any time, and the workflows hold write
tokens and secrets. Every action from another repository is therefore pinned to
a full commit SHA, with the version as a comment, and container images are
pinned to a digest:

```yaml
uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7
image: postgres:19@sha256:f8f9045d6c44914ba11f543c384de341695e210d2af440c6b82a409de20a80c6
```

`.github/scripts/__tests__/pinned-actions.test.js` fails CI on a `uses:` that
names a tag or branch. For an image, use the digest of the multi-platform index,
which `docker buildx imagetools inspect <image>:<tag>` prints first, not the
digest of one platform.

Dependabot (`.github/dependabot.yml`) opens weekly pull requests that move the
pins. It leaves these to be changed by hand:

- The Rust, Node.js and Python versions of the base images, because other files
  name them too. When you change such a tag, change its digest as well.
- The PostgreSQL major version, because a new one does not open an existing
  database volume.
- The `postgres` service in `.github/workflows/ci.yml`, and the default of
  `RUST_TOOLCHAIN` in `.devcontainer/demo/Dockerfile.demo`.
- The Fedora releases the desktop installer is tested on, in
  `.github/workflows/build-desktop.yml`; `docs/desktop.md` lists the same ones.
- The GNOME runtime of the Flatpak, in `scripts/build-flatpak.sh`. It is named
  by its version, not by a commit, because Flathub keeps a commit for only about
  two months. The libraries in `packaging/flatpak/tray-libraries.txt` are pinned by
  SHA-256.
- The cargo-deny version in `.github/workflows/advisories.yml`.
- The binaries in `desktop/bundle.toml`; see
  [New borg-windows releases](#new-borg-windows-releases) for one of them.
- The TrueNAS release in `scripts/test-truenas.sh`, see
  [Test on a real TrueNAS](#test-on-a-real-truenas).
- The Proxmox VE release in `scripts/test-proxmox.sh`, see
  [Test on a real Proxmox VE](#test-on-a-real-proxmox-ve).
- The Unraid release in `scripts/test-unraid.sh`, see
  [Test with Unraid's web interface](#test-with-unraids-web-interface).
- The borg 2 beta in `.github/actions/setup-test-borg2/`, see
  [Tests with a real borg](#tests-with-a-real-borg).
- Every action in `.github/workflows/duplicate-code-check.yml`: its checkout of
  the pull request has to stay on v6. Copy the other pins from another workflow.

## Security advisories

CI rejects a pull request while `cargo deny` reports an advisory. So that a new
advisory also shows up between pull requests, `.github/workflows/advisories.yml`
checks `Cargo.lock` and `desktop/Cargo.lock` on `main` every day and keeps one
issue per advisory, labelled `advisory`:

- a new advisory opens an issue with the affected crate, its versions, the
  dependency paths and the known solution;
- while it is still reported, the issue gets a reminder after 7 days without
  activity, and is reopened if someone closes it;
- once it is no longer reported, the issue is closed.

Nobody is assigned or mentioned; people who watch the repository are notified as
usual. Do not rename these issues: they are found by the advisory ID at the start
of the title. The check fails, without changing any issue, if `cargo deny` could
not finish. It also fails for a yanked crate, which has no advisory and so gets
no issue. npm packages are not covered.

## New borg-windows releases

The Windows agent and the Windows desktop app ship the borg of
[marcpope/borg-windows](https://github.com/marcpope/borg-windows), pinned by
version and SHA-256 in `desktop/bundle.toml`. Dependabot cannot read that file,
so `.github/workflows/borg-windows-release.yml` compares the pin with the latest
release once a week. If they differ, it opens an issue labelled `borg-windows`
with the version, the digest and the steps. It closes the issue once the pin has
moved. If you close an issue yourself, that release is not reported again.

It opens an issue rather than a pull request because the build carries no
attestation: someone has to read what the fork changed before it ships.

## CI runs and runner capacity

GitHub runs a limited number of jobs at a time, and few of them on macOS. Nine
things keep that capacity for runs that matter:

- a pull request starts the Windows, agent package and desktop installer jobs only when
  it changes a file they depend on. The `Select platform jobs` job decides that
  from the lists in `.github/scripts/select-platform-jobs.js`; a new input of
  one of those jobs belongs there. Runs on `main` start all of them, so a
  problem on one of these systems that a pull request did not look affected by
  shows up there;
- a pull request starts the macOS jobs only when it changes the macOS packaging or
  code that mentions macOS (`.github/scripts/select-macos-jobs.js`). To run them
  anyway, add the label `macos builds` and re-run the job `Select platform jobs`,
  which also re-runs the jobs that depend on it, or push again. When a macOS job
  fails on `main`, `macos-failure-issues.yml` opens an issue labelled
  `macos failure`, adds later failures to it as comments, and closes it once the job
  passes on `main`. A job that never got a runner opens no issue;
- a pull request installs TrueNAS and tests on it only when it changes something that
  test uses (`.github/scripts/select-truenas-job.js`);
- the nightly does without the macOS builds. The images don't wait for them. The
  Nightly release waits until they have ended, and is published without the files
  of one that failed or never got a runner. The run is still red, and
  re-running the macOS job publishes the release again with its files;
- one macOS job, `Build Agent (macOS)`, lints and tests the agent and builds both
  macOS packages; only the two desktop installers need further macOS runners;
- a push to a pull request cancels the CI run of its previous commit. Runs on
  `main` are never cancelled this way;
- a push to `main` cancels the unfinished CI runs of older `main` commits
  (`cancel-superseded-main-runs.yml`). A run that is publishing is left alone,
  and so is one whose coverage an open pull request still needs to compare
  with. Such a run is cancelled once its coverage is in, or once the pull request
  has a new commit, whose CI compares with a newer `main`. A cancelled run leaves its commit without `sha-<commit>` images;
- the workflows that follow a CI run do not pile up: a cancelled run starts no
  coverage check or review, and of the label syncs waiting for the same pull
  request only the newest is kept;
- a job that GitHub never gave a runner is cancelled and turns the run red.
  `rerun-unacquired-jobs.yml` re-runs such jobs, up to three attempts in total,
  if no other job failed and the pull request, or `main`, has no newer run. An
  older run of `main` is still re-run while an open pull request needs its
  coverage.

Runs on `main` can therefore finish in another order than their commits. Each
one publishes the images of its own commit (`sha-<commit>`), but moves the
`nightly` image tags and the Nightly release only if no newer run has done so
already (`.github/scripts/nightly-order.js`).

## Keeping pull requests up to date with main

A pull request whose CI passed against an older `main` can break `main`
together with one that merged in the meantime. The `main` ruleset prevents that
with **Require branches to be up to date before merging**, which only has an
effect while the ruleset also requires a status check. The repository owner
sets it under **Settings → Rules → Rulesets → main → Require status checks to
pass**: add `PR Merge Gate`, and keep the option on.

With that in place:

- Nobody merges without green checks and an approval, by hand included.
- Every merge puts the other open pull requests behind, and so does the
  screenshot commit that can follow it.
- Updating a pull request runs CI again and clears the automated approval, so
  the review runs again too.

Pull requests are brought up to date by hand. Select **Update branch** on one
approved pull request, let it merge, and go on with the next. Updating several
at once wastes their CI runs, since the first merge puts the others behind
again.

## Which approval counts

`PR Merge Gate` and the auto-merge both need an approval on top of green
checks. For a pull request from a branch of this repository, opened by its
owner, a member or a collaborator, the `claude-approved` label set by the
automated review counts as that approval. For a pull request from a fork, or
from anyone else (Dependabot included), it does not: the automated review reads
that pull request's own diff and description, which someone outside the
repository wrote and could use to steer it. Those pull requests need an
approving review from a person with write access, and the auto-merge needs
that approval to be of the current head commit. The automated review still
posts its findings on them.

While every check is green and only the approval is missing, `PR Merge Gate`
shows as pending, not failed. It still blocks the merge when it is a required
check. A red gate means that something needs fixing.

The automated reviewer cannot run `gh pr review` or `gh pr edit`. It hands its
verdict to `.github/scripts/review-verdict.js`, which accepts only the pull
request under review, only the two verdict labels and a review body without
anything shaped like a credential. A later workflow step posts it. See
"Verdict wrapper" in `skills/review/SKILL.md`.

## Pre-commit hooks

```bash
uv run pre-commit run --all-files --show-diff-on-failure
```

All hooks must pass before committing. If a hook modifies files (trailing whitespace, formatting), stage the changes and re-run.

## Agent attribution

The `No AI Check` workflow (`.github/workflows/no-ai-check.yml`) rejects commits and PR descriptions that name an AI vendor or model, carry a vendor co-author trailer, or link to a hosted agent session. Coding agents use the repository's own identity instead, as described in `AGENTS.md`. Two pieces keep vendor attribution out automatically:

- **`.claude/settings.json`** is committed (it is the only tracked file under `.claude/`) and sets the agent's attribution settings: commits get the repository's own `Co-authored-by: Alexander Mohr Agents <coding-agent@mohr.io>` trailer, and no PR attribution or session link is added.
- **The strip step.** A hosted agent environment can still append a fixed footer (a `---` rule followed by a "Generated by" line linking to that vendor's site) to every PR description it writes. Before checking the description, the workflow fetches the live PR description and removes exactly that footer when it is the last thing in the description, using `.github/scripts/strip-pr-footer.js`, then writes the cleaned description back to the PR. Any other banner, trailer or link, and the footer anywhere else, still fails the check. On a fork PR the workflow token can't edit the description, so the check runs on the original description and fails until the footer is removed by hand.
