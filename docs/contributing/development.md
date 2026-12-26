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

`main` merges through GitHub's merge queue. Before `main` moves, the queue
tests each pull request once more on top of the current `main` plus every pull
request queued ahead of it. A pull request whose CI passed against an older
`main` can still break `main` in combination with one that merged in the
meantime, for example when one changes a function's signature and the other
adds a caller of the old one. The queue catches that before the merge.

The workflows that gate a merge (`ci.yml`, `pre-commit.yaml` and
`no-ai-check.yml`) run on the `merge_group` event as well as on pull requests.
On a queue run:

- the nightly and publish jobs, the screenshot commit, the demo image's build
  cache export and the Coveralls upload are skipped, as on pull requests;
- `No AI Banners` checks the messages of the commits between the queue's base
  and head. The author and PR description steps only run on the pull request;
- the coverage artifact records no `coverage-base.sha`, because no pull request
  is compared against a queue run. The queue moves `main` to the commit it
  tested, so the Coverage Diff Check uses a queue run as `main`'s baseline for
  that commit when `main`'s own push run has no coverage for it yet (see
  `.github/scripts/lib/coverage-baseline.js`).

The workflows that only make sense on a pull request (`pr-event.yml`,
`pr-status-labels.yml`, `claude-review.yml`, `coverage-diff-check.yml` and
`duplicate-code-check.yml`) do not run in the queue. Their checks
(`PR Merge Gate`, `Coverage Diff Check`, `Duplicate Code Check`, `Review PR`
and the label sync) never report on a queue commit, so none of them may be a
required status check. A required check that never reports holds the queue
until it times out.

Once the queue has moved `main`, `merge-conflict-labels.yml` re-checks the open
pull requests and corrects their `merge conflict` label.

The auto-merge in `.github/scripts/sync-pr-labels.js` merges through the REST
merge endpoint, which GitHub refuses once the merge queue is required. That
refusal is logged and ignored, so a `ready to merge` pull request then needs a
maintainer to add it to the queue ("Merge when ready").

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

### Ruleset settings

These are the settings for the `main` branch ruleset (Settings → Rules →
Rulesets → `main`). The existing rules stay as they are, and so does the deploy
key bypass, which the Screenshot capture job uses to push recaptured images to
`main`.

**Require merge queue:**

| Setting | Value |
|---|---|
| Merge method | Rebase (the ruleset requires linear history, so Squash also works; Merge does not) |
| Build concurrency (`max_entries_to_build`) | 5 |
| Minimum group size (`min_entries_to_merge`) | 1 |
| Maximum group size (`max_entries_to_merge`) | 5 |
| Wait time to meet minimum group size (`min_entries_to_merge_wait_minutes`) | 5 |
| Require all queue entries to pass required checks (`grouping_strategy`) | On (`ALLGREEN`) |
| Status check timeout (`check_response_timeout_minutes`) | 120 |

A full CI run takes about 50 minutes, and every queued entry runs it, so the
timeout leaves room for a busy runner pool.

**Require status checks to pass**, with "Require branches to be up to date
before merging" off (the queue does that), each check from the GitHub Actions
app:

- `Rust (fmt + clippy + test)`
- `Frontend (fmt + lint + test + build)`
- `CI tooling audit (jscpd)`
- `Database Integration Tests`
- `Nightly Tests (no coverage)`
- `Documentation (mkdocs build)`
- `Screenshot coverage`
- `Demo image`
- `Codespaces demo`
- `Screenshot capture`
- `CI Scripts (node --test)`
- `Desktop app (fmt + clippy + test + deny)`
- `Rust Dependency Audit (cargo-deny)`
- `Code Coverage`
- `Playwright E2E`
- `Coveralls Finish`
- `Build Agent / Build Agent (x86_64)`
- `Build Agent / Build Agent (aarch64)`
- `Platform jobs`
- `Docker Compose (build + start)`
- `Install script (Debian 13)`
- `pre-commit`
- `No AI Banners`

`Platform jobs` stands for the macOS, Windows and desktop installer jobs and
the agent builds: it fails when one of them fails. They are not listed
themselves, because a pull request that skips them never reports some of their
names.

A new job in one of these three workflows needs adding to this list, and a
renamed job needs renaming here and in the ruleset. Until then the old name
is never reported and holds every merge.

## Pre-commit hooks

```bash
uv run pre-commit run --all-files --show-diff-on-failure
```

All hooks must pass before committing. If a hook modifies files (trailing whitespace, formatting), stage the changes and re-run.

## Agent attribution

The `No AI Check` workflow (`.github/workflows/no-ai-check.yml`) rejects commits and PR descriptions that name an AI vendor or model, carry a vendor co-author trailer, or link to a hosted agent session. Coding agents use the repository's own identity instead, as described in `AGENTS.md`. Two pieces keep vendor attribution out automatically:

- **`.claude/settings.json`** is committed (it is the only tracked file under `.claude/`) and sets the agent's attribution settings: commits get the repository's own `Co-authored-by: Alexander Mohr Agents <coding-agent@mohr.io>` trailer, and no PR attribution or session link is added.
- **The strip step.** A hosted agent environment can still append a fixed footer (a `---` rule followed by a "Generated by" line linking to that vendor's site) to every PR description it writes. Before checking the description, the workflow fetches the live PR description and removes exactly that footer when it is the last thing in the description, using `.github/scripts/strip-pr-footer.js`, then writes the cleaned description back to the PR. Any other banner, trailer or link, and the footer anywhere else, still fails the check. On a fork PR the workflow token can't edit the description, so the check runs on the original description and fails until the footer is removed by hand.
