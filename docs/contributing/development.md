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

## E2E tests

Playwright tests live in `frontend/e2e/` and run against the demo environment.

### Run

Start the demo environment first, then:

```bash
cd frontend
npm run e2e
```

### Run with coverage

Istanbul instrumentation is activated by setting `VITE_COVERAGE=true` at build time. The instrumented bundle writes `window.__coverage__` in the browser; the Playwright fixture captures it after each test and saves JSON files to `frontend/.nyc_output/`.

```bash
# 1. Build with Istanbul instrumentation
cd frontend
VITE_COVERAGE=true npm run build

# 2. Start the demo, mounting the instrumented build over the container's static files
cd ..
docker compose \
  -f .devcontainer/demo/docker-compose.demo.yml \
  -f .devcontainer/demo/docker-compose.coverage-override.yml \
  up -d

# 3. Run tests — coverage JSON files accumulate in frontend/.nyc_output/
cd frontend
VITE_COVERAGE=true npm run e2e

# 4. Generate LCOV report
npm run e2e:coverage   # writes frontend/coverage-e2e/lcov.info
```

!!! note
    The instrumented build is significantly larger than the production build (Istanbul adds counter code to every statement). Use only for coverage measurement, not deployment.

## Code coverage

### Unit coverage (Rust + Vitest)

Rust coverage uses `cargo-llvm-cov`:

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
- The cargo-deny version in `.github/workflows/advisories.yml`.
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

## CI runs and runner capacity

GitHub runs a limited number of jobs at a time, and few of them on macOS. Six
things keep that capacity for runs that matter:

- a pull request starts the macOS, Windows and desktop installer jobs only when
  it changes a file they depend on. The `Select platform jobs` job decides that
  from the lists in `.github/scripts/select-platform-jobs.js`; a new input of
  one of those jobs belongs there. Runs on `main` and in the merge queue start
  all of them, so a problem on one of these systems that a pull request did not
  look affected by shows up there;
- one macOS job, `Build Agent (macOS)`, lints and tests the agent and builds both
  macOS packages; only the two desktop installers need further macOS runners;
- a push to a pull request cancels the CI run of its previous commit. Runs on
  `main` and in the merge queue are never cancelled this way;
- a push to `main` cancels the unfinished CI runs of older `main` commits
  (`cancel-superseded-main-runs.yml`). A run that is publishing is left alone,
  and so is one whose coverage an open pull request still needs to compare
  with. A cancelled run leaves its commit without `sha-<commit>` images;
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

## Merge queue

`main` merges through a merge queue of our own (`merge-queue.yml` and
`.github/scripts/merge-queue.js`). GitHub's is only available to repositories an
organization owns. Before `main` moves, the queue tests each pull request once
more on top of the current `main`. A pull request whose CI passed against an
older `main` can still break `main` in combination with one that merged in the
meantime, for example when one changes a function's signature and the other adds
a caller of the old one. The queue catches that before the merge.

The queue is off until the `MERGE_QUEUE_TOKEN` secret exists (see
[Turning the queue on](#turning-the-queue-on)). Without it, the auto-merge merges
a pull request that is ready right away, without the second test.

### What the queue does

A pull request is in the queue while it carries the `merge queue` label. The
queue handles one pull request at a time, the one that has waited longest first:

1. It creates a temporary branch `merge-queue/pr-<number>-<head>-<base>` from
   `main` and merges the pull request into it. The pull request's own branch does
   not change, so its approval and checks stay valid.
2. It starts `ci.yml` and `pre-commit.yaml` on that branch. A full CI run takes
   about 50 minutes, and it includes the macOS, Windows and installer jobs.
3. If both pass, it squash-merges the pull request, deletes its branch and starts
   with the next one.

If `main` moves during the test, the test starts over. The commit with recaptured
screenshots that follows a merge does not count, because no test depends on it.

### Queueing a pull request

- A pull request that reaches `ready to merge` is queued automatically, unless
  auto-merge leaves it to a person: it changes a file that defines a check (see
  "Auto-merge" in `skills/review/SKILL.md`), or `AUTO_MERGE_ENABLED` is off.
- Someone with write access can queue those by adding the `merge queue` label. It
  counts for the commit that was the newest at that time; a push removes it.
  Added earlier, the label waits until the pull request is `ready to merge`.
- Removing the label takes the pull request out and stops its test. It is not
  queued again until someone adds the label back.

The queue merges only a commit that `PR Merge Gate` passed and that has an
approval of its own. It checks both again right before the merge.

### When a test fails

The queue removes the label, comments with a link to the failed run, and adds a
failed `Merge Queue` check to the commit. Push a fix, or add the label again to
retry the same commit. If `main` itself is broken, every pull request fails until
the fix is merged by hand.

Jobs that never got a runner are started again as in any other CI run. A test
that takes longer than six hours counts as failed. The queue also runs every 30
minutes, in case an event was missed; to start it at once, run the "Merge Queue"
workflow from the Actions tab.

A merge by hand is still possible. It skips the queue and makes a running test
start over.

### Turning the queue on

1. As the owner of the repository, create a fine-grained personal access token
   (Settings → Developer settings → Personal access tokens → Fine-grained tokens)
   with access to this repository only and these permissions, each **Read and
   write**: Actions, Contents, Pull requests, Workflows.
2. Add it as the repository secret `MERGE_QUEUE_TOKEN` (Settings → Secrets and
   variables → Actions).
3. In the `main` ruleset, leave the list of required status checks empty or turn
   "Require branches to be up to date before merging" off. The queue tests a
   branch of its own, so GitHub would refuse to merge a pull request that is
   behind `main`.

The workflow's own token cannot do this: GitHub starts no workflows on `main` for
a merge made with it, so there would be no nightly build and no new screenshots,
and it may not change workflow files. Merges appear under the name of the token's
owner. When the token expires, the "Merge Queue" workflow fails and nothing
merges until the secret is replaced. Delete the secret to turn the queue off.

### Security

A test runs the pull request's code on a branch of this repository, with the
token permissions that CI has there. That is why the queue only starts a test for
an approved commit. `MERGE_QUEUE_TOKEN` is only given to `merge-queue.yml`, which
runs scripts from `main` and never code from a pull request.

### Moving to GitHub's merge queue

`ci.yml`, `pre-commit.yaml` and `no-ai-check.yml` also run on the `merge_group`
event of GitHub's own queue. It never fires while a user account owns the
repository. If the repository moves to an organization, turn on "Require merge
queue" in the `main` ruleset, require the checks of those three workflows, and
delete the `MERGE_QUEUE_TOKEN` secret. `PR Merge Gate`, `Coverage Diff Check`,
`Duplicate Code Check` and `Review PR` must not be required then: they never
report on a queue commit, and would hold the queue until it times out.

### Which approval counts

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
