<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Frontend Skill

Use when:

* modifying any `frontend/**/*.{vue,ts,tsx,js,css}` file
* adding or upgrading a frontend dependency

## Required

* All functions must have explicit return type annotations.
* Never use `any` — use proper types or `unknown` with narrowing.
* Use `type` imports for type-only values (`import type { Foo } from '...'`).
* No `console.log` in production code (use sparingly; the linter warns).
* No `debugger` statements.
* Vue templates must use single attribute per line for elements with multiple attributes.
* Never compare a wide `string`-typed value to a literal for control flow (`===`, `!==`, `switch`) — see the `local/no-string-literal-control-flow` ESLint rule below.
* Never add an entry to `frontend/.npm-audit-allowlist.json` without explicit human approval. If CI fails due to a new advisory or a deprecated package, report it to the user and suggest a fix (upgrade or replacement) — do not suppress it. Every `audit` entry is `{ "package", "issue" }` and must link an open issue in this repo that tracks removing it; CI (`.github/scripts/check-npm-audit.js`) rejects entries without one.
* npm packages share the Rust license policy: `.github/scripts/check-npm-licenses.js` holds every package in `frontend/package-lock.json` and `.github/jscpd/package-lock.json` (dev dependencies included) to the `[licenses] allow` list in `deny.toml`. Never add a license to that list without explicit human approval. Its `LICENSE_CORRECTIONS` table, kept in `scripts/license-corrections.json` and also read by the docs build for Mermaid's third-party notices, is the only exception mechanism, and it is narrow: it maps an exact `name@version` to the SPDX id of the license file that version ships, for a package whose lockfile entry declares no license at all. A correction never overrides a declared license, is still checked against the allow list, and stops applying when the package is upgraded. Each entry must cite the package's shipped license file (`file`, and an `evidence` line from it) and needs human approval like any other policy change.
* **Build verification is MANDATORY.** After ANY change to frontend code, run `npm run build` in `frontend/` and confirm it exits successfully before considering the task complete. A broken production build is never acceptable.
* **Never submit template expressions that contain syntax errors.** Common mistakes: unbalanced quotes in attribute bindings, invalid JavaScript in `v-if`/`v-for`/`:prop` expressions, missing commas in object literals inside templates. If unsure, run `npm run build` to verify.
* Write or update unit/component tests for any non-trivial frontend logic change.
* **Use the design tokens and the shared components.** Never write a literal `font-size`, `border-radius` or transition duration, and never re-declare a class `frontend/src/style.css` already owns — see `skills/ui-design/SKILL.md`.

## Workflow

1. Format: `npm run format:check` (verify) / `npm run format` (auto-fix) — Prettier.
2. Lint: `npm run lint` (verify) / `npm run lint:fix` (auto-fix) — ESLint. CI runs with `--max-warnings=0`, so any warning fails CI, not just errors.
3. Build: `npm run build` — mandatory after any change, not optional.
4. Test: `npm run test` (if available), or at minimum `npm run build`, to validate.

For end-to-end tests (Playwright, `frontend/e2e/`), see `skills/testing/SKILL.md`.

## Validation checklist

* [ ] `npm run format:check` clean
* [ ] `npm run lint` clean (zero warnings)
* [ ] `npm run build` succeeds
* [ ] `npm run test` passes (or build validated if no test target applies)
* [ ] No `.npm-audit-allowlist.json` entries added without human approval
* [ ] Non-trivial logic changes have unit/component test coverage

## Design and reuse

The design tokens, the shared classes in `frontend/src/style.css` and the
component catalogue live in `skills/ui-design/SKILL.md`. Read it before writing
CSS or building anything a user sees — most of what you need already exists,
and `design-tokens.test.ts`, `shared-components.test.ts` and
`ui-conventions.test.ts` fail CI when it is rebuilt instead of reused.

## `local/no-string-literal-control-flow` ESLint rule

The "no string comparisons for control flow" rule is enforced for the frontend by a type-aware custom ESLint rule at `frontend/eslint-rules/no-string-literal-control-flow.js`, wired into `frontend/eslint.config.js` as `local/no-string-literal-control-flow`. Unlike a syntax-only `no-restricted-syntax` rule, it uses the TypeScript checker (via type-aware parsing, `parserOptions.projectService`) to flag a comparison or `switch` only when the non-literal operand's type is the *wide* `string` — not when it's already a narrow string-literal union/enum being compared to one of its own members. That distinction matters because TypeScript's idiomatic "enum" (a `type Foo = 'a' | 'b'` union) is itself expressed via string literals, so a syntax-only rule can't tell a real violation from already-correct code.

* Exempt inside functions with a TS type-predicate return type (`function isFoo(x): x is Foo`) or a return type that is itself a narrow string-literal union — the direct equivalent of Rust's `from`/`from_str`/`try_from`/`deserialize` exemption.
* Also exempt for `typeof` checks and `KeyboardEvent.key` comparisons (a DOM API contract, like Rust's `tracing::field::Field::name()` case), and for comparisons against the empty string literal (presence checks, not domain state).
* A few remaining sites are legitimately string-based (env var/localStorage boolean flags, `window.location.protocol`) and carry a `// eslint-disable-next-line local/no-string-literal-control-flow -- reason` comment.
* Backend response fields the Rust side serializes as plain strings (e.g. `status: string` on report/activity rows) are normalized once via shared helpers like `frontend/src/utils/backupStatus.ts` rather than compared ad hoc at each call site.
* Run it locally with `npm run lint` in `frontend/`; it runs alongside the existing ESLint rules, no separate command needed.
