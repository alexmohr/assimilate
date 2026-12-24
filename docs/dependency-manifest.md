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

## Third-party license notices

Most licenses of the packages we ship ask for their copyright and permission notice to go with every copy. The builds write these notices from the packages themselves:

| What ships | Where its notices are |
|------------|-----------------------|
| Server image | `/third-party-licenses.txt` on the server, linked under **System** > **Version**: the web UI, the server and the agents in the image. In the image it is `/app/static/third-party-licenses.txt` |
| Desktop app | The same link and path, for the web UI, the server, the agent and the app itself. PostgreSQL, borg and libxml2 have theirs in the app's `licenses` folder |
| Windows and macOS agent packages | `licenses/third-party-licenses.txt`, next to borg's |
| Agent image | `/app/third-party-licenses.txt` |
| Linux packages (`.deb` and `.rpm`) | `/usr/share/doc/<package>/third-party-licenses.txt`, copied from the server image |
| Documentation | `mermaid.min.js.LICENSE.txt`, see above |

The file is plain text and loads nothing from another host. A server run from a source checkout serves only the web UI's part, which every `npm run build` writes.

### Web UI

Vite's own `build.license` option lists the npm packages that have a module in the bundle. `frontend/vite.licenses.ts` turns that list into `third-party-licenses.txt` and adds what Vite does not see: Tailwind CSS, whose styles are no JavaScript module, and the notices RapiDoc ships for the libraries inside its own bundle. The build fails if a package has no license or no license text.

### Rust programs

`scripts/rust_notices.py` asks `cargo tree` for the crates that are compiled into the given programs on the given platforms. Development dependencies, build dependencies and procedural macros are left out, because none of them end up in the program. It copies the license files from the crates' sources and adds the notices of the Rust standard library, which come with the toolchain. Identical texts are printed once. It needs no tool besides Python and cargo:

```bash
python3 scripts/rust_notices.py --binary server --binary agent \
  --target x86_64-unknown-linux-gnu --out notices.txt
```

The build fails if a crate ships no license text, or only a file that names its licenses, unless `scripts/rust-license-texts.toml` has a text for it. A person reviews every entry there:

- Take the text from the project's own repository, at the commit the crate was published from, and name that place as the `source`.
- For a crate that can be used under Apache-2.0, the license itself is enough.
- Never write a copyright line the project doesn't have.
- Set `license` to what the crate declares. The build fails when a later version declares another license, so the entry is looked at again.

System packages in the container images, such as borg and OpenSSL, keep their notices under `/usr/share/doc`, where Debian puts them.

## What Each Replaces

All dependencies listed above are NEW additions with no existing equivalent in the project, except `rapidoc`, which replaces `utoipa-scalar` as the API reference viewer. Scalar's page loaded its script from a CDN; RapiDoc is bundled and served by the server itself. `mermaid` replaces the copy the documentation theme would otherwise load from unpkg.com.

<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->
