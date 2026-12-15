# Dependency Manifest

New dependencies required by the product documentation system.
This manifest was reviewed and approved before any dependencies were added.

## Rust (Cargo.toml — crates/server)

| Crate | Version | License | Justification |
|-------|---------|---------|---------------|
| utoipa | ^6 | MIT/Apache-2.0 | OpenAPI 3.0 spec generation from #[utoipa::path] annotations on axum handlers |

### Compatibility check

- Current axum version: check `crates/server/Cargo.toml` for the `axum` version line
- utoipa 6.x annotates axum 0.8 handlers directly; the routes are registered with plain axum
- Note if the current version differs

## Python (new toolchain — docs only)

| Package | Version | License | Justification |
|---------|---------|---------|---------------|
| mkdocs-material | >=9.5,<10 | MIT | MkDocs Material theme with built-in Mermaid, search, dark/light mode |

Install: `pip install -r docs/requirements.txt` (venv only, not a cargo/npm dependency)

## Node.js (frontend/package.json devDependency)

| Package | Version | License | Justification |
|---------|---------|---------|---------------|
| @playwright/test | ^1.43 | Apache-2.0 | Automated screenshot capture of all UI pages for embedding in docs |
| tsx | ^4 | MIT | Execute TypeScript files directly (used by seed-data.ts script) |

## Node.js (frontend/package.json dependency)

Shipped to the browser, so a runtime dependency: CI's production `npm audit` gate covers it.

| Package | Version | License | Justification |
|---------|---------|---------|---------------|
| rapidoc | 15.0.0 (exact) | MIT | The API reference viewer at /api/docs, bundled into the frontend build so the page loads nothing from another host |
| mermaid | 12.4.1 (exact) | MIT | Draws the diagrams in the documentation at /docs. Not imported by the web UI: the docs build copies `dist/mermaid.min.js` into the site, with its third-party notices in `mermaid.min.js.LICENSE.txt`, so neither the build nor a reader's browser fetches it from unpkg.com |

### Licenses accepted for the docs' Mermaid bundle

`mermaid.min.js` bundles code of Mermaid's own dependencies, but not all of their license notices. The docs build therefore writes [`mermaid.min.js.LICENSE.txt`](assets/javascripts/mermaid.min.js.LICENSE.txt) next to the bundle: the name, version, license and full license text of every package in Mermaid's production dependency tree (`@types/*` packages, which hold no code, excepted). The build fails if one of them ships no license file. The license gate (`deny.toml`'s `[licenses] allow` list, which `.github/scripts/check-npm-licenses.js` applies to the npm lockfiles) accepts them as follows:

| Package | Version | License used | Note |
|---------|---------|--------------|------|
| elkjs | 0.12.2 | EPL-2.0 | Dual-licensed "EPL-2.0 OR GPL-3.0-or-later"; used under EPL-2.0, the non-GPL side. Unmodified, as compiled into Mermaid's release bundle; its source is at github.com/kieler/elkjs. Its license text ships in `mermaid.min.js.LICENSE.txt` |
| robust-predicates | 3.0.3 | Unlicense | |
| khroma | 2.1.0 | MIT | Its lockfile entry declares no license; the package's `license` file is MIT, recorded for this version only in `scripts/license-corrections.json`, which the license gate and the docs build both read |

## What Each Replaces

All dependencies listed above are NEW additions with no existing equivalent in the project, except `rapidoc`, which replaces `utoipa-scalar` as the API reference viewer. Scalar's page loaded its script from a CDN; RapiDoc is bundled and served by the server itself. `mermaid` replaces the copy the documentation theme would otherwise load from unpkg.com.

<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->
