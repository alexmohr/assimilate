<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Testing Skill

Use when:

* writing or modifying any test
* changing any Rust or frontend code: feature, bug fix or refactor (every new line needs coverage)
* a test is failing

## Required — Test Change Policy

* A failing test is an implementation error signal, not a test error signal; investigate and fix the implementation first.
* If a test failure conflicts with task instructions, stop immediately and ask a human for clarification before proceeding.
* Do not change, delete, or weaken tests to make CI pass without explicit human approval.
* Changing test assertions requires human approval when the goal is unclear or test expectations conflict with task requirements.
* New features must include tests, and every new or changed line must be covered (see "Line coverage" below).
* Every new feature **must** have at least one Playwright e2e test covering the happy path. In addition, unit tests for both frontend (Vitest) and backend (Rust `#[cfg(test)]`) must be added to cover edge cases and non-trivial logic.
* If a legitimate refactor changes observable behavior, update the tests and explain why in the commit message.
* When in doubt, stop and ask; never silently "fix" a test to unblock work.
* All CI jobs MUST pass. Never exclude or skip tests to fix CI — fix the underlying issue or provide the required infrastructure (e.g. a PostgreSQL service; see `skills/database/SKILL.md`) instead.

## Required — Line coverage

Every executable line a PR adds or changes must be run by at least one test. The "Coverage Diff Check" (`.github/scripts/analyze-coverage-diff.js`) enforces this with zero tolerance, and the PR cannot merge while it fails. It fails when:

* **any** added or changed line has no coverage. One line is enough, and a high overall percentage does not offset it. Moved or re-indented lines count as added.
* the overall percentage does not go up, and a line that `main` covers is no longer covered, even in a file the PR does not touch.
* the overall percentage does not go up, and the PR has more uncovered lines than `main`.

A line counts as covered when Rust tests, Vitest or the Playwright e2e run reaches it. Test files, e2e specs and generated types are exempt; a `#[cfg(test)]` module inside a source file is not.

A happy-path test is not enough. Go through the diff line by line and name the test that reaches each line. These are the ones usually missed:

* the closure of a `.map_err(|e| ...)`, `.ok_or_else(...)`, `.unwrap_or_else(...)` or `.inspect_err(...)` that sits on its own line; it only counts when the error happens
* `Err(e) => ...` arms, early returns, and `warn!`/`error!` calls on failure paths
* a new `match` arm that only forwards to a handler, when the tests call the handler directly
* frontend `catch` blocks, empty and error states, and event handlers

When a line is hard to reach:

* Make it testable: move the logic into a function that takes its inputs, or use a fake that returns the error.
* Remove it if it cannot happen, by letting the types rule the case out.
* Never exclude it from the report, and never fold it into a neighbouring line just to hide it. If it really cannot be tested, stop and ask a human.

### Check before pushing

Rust needs PostgreSQL running (see `skills/database/SKILL.md`), and `borg` and OpenSSH's `sshd` installed for the tests of undoing deletes. Use the toolchain that `RUST_COVERAGE_TOOLCHAIN` in `.github/workflows/ci.yml` names, because compilers attribute lines differently:

```bash
# Once: cargo install cargo-llvm-cov --locked
TOOLCHAIN=$(sed -n 's/^ *RUST_COVERAGE_TOOLCHAIN: "\(.*\)"/\1/p' .github/workflows/ci.yml)
rustup toolchain install "$TOOLCHAIN" --component llvm-tools-preview
cargo "+$TOOLCHAIN" llvm-cov --workspace --lcov --output-path target/lcov.info -- --include-ignored --test-threads=1

# Frontend: writes frontend/coverage/lcov.info
(cd frontend && npm run test:coverage)
```

In either report, `DA:<line>,0` under a file's `SF:` entry is an uncovered line. Compare those with the lines in `git diff origin/main...HEAD`. If the full run is not possible locally, still do the line-by-line pass above, and say in the PR which lines you could not measure.

## E2E Tests

Playwright e2e tests live in `frontend/e2e/` and run against the demo environment (`http://localhost:8080`).

### Run locally

Start the demo first (see `skills/documentation/SKILL.md` for the demo environment), then:

```bash
cd frontend
npm run e2e
```

The single sign-on test (`sso-login.spec.ts`) fails against the plain demo. Add the overlay from the next section, `docker-compose.sso.yml`, to run it.

### Run with coverage

The e2e tests are instrumented with Istanbul when `VITE_COVERAGE=true`. Coverage JSON files accumulate in `frontend/.nyc_output/` during the run; `nyc report` converts them to LCOV.

```bash
# 1. Build an instrumented frontend
cd frontend
VITE_COVERAGE=true npm run build

# 2. Start the demo, mounting the instrumented build over the container's static dir
#    (the first command deletes the demo's data, see below)
cd ..
docker compose -f .devcontainer/demo/docker-compose.demo.yml down --volumes --remove-orphans
.devcontainer/demo/sso-certificate.sh
docker compose \
  -f .devcontainer/demo/docker-compose.demo.yml \
  -f .devcontainer/demo/docker-compose.coverage-override.yml \
  -f .devcontainer/demo/docker-compose.sso.yml \
  up -d

# 3. Run tests (coverage JSON files land in frontend/.nyc_output/)
cd frontend
VITE_COVERAGE=true npm run e2e

# 4. Generate LCOV
npm run e2e:coverage   # writes frontend/coverage-e2e/lcov.info
```

The single sign-on test needs a new database volume: PostgreSQL creates the second server's database only when it initializes an empty one. With a volume from an earlier demo, `sso-server` never becomes healthy. `down --volumes` deletes that volume and everything else stored in the demo.

In CI the e2e job runs these steps automatically and uploads the LCOV to Coveralls as the `e2e` flag, which is merged with the `unit` flag (Rust + Vitest) by the `coveralls-finish` job.

## Validation checklist

* [ ] Any test failure was diagnosed as an implementation bug, not "fixed" by loosening the test
* [ ] No test assertion changed without human approval, where required
* [ ] New feature has a Playwright e2e happy-path test
* [ ] New feature has unit tests (Vitest and/or Rust `#[cfg(test)]`) covering edge cases
* [ ] Every new or changed executable line is covered by a test, error branches included
* [ ] No test that covered an existing line was removed or weakened
* [ ] All CI jobs pass, with no tests skipped or excluded
