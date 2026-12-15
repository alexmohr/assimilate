# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr

"""MkDocs hooks that keep the documentation free of other hosts.

The server serves the docs under a Content-Security-Policy that allows files
from its own origin only (docs/security.md), and the build itself downloads
nothing either:

* on_files adds Mermaid.js, pinned in frontend/package.json, to the site from
  frontend/node_modules, so `npm ci` in frontend/ has to run first. The theme
  loads Mermaid from unpkg.com only while no global `mermaid` exists, and
  extra_javascript in mkdocs.yml defines it before any diagram is drawn.
  Next to it, it writes mermaid.min.js.LICENSE.txt: the license and full
  license text of every package in Mermaid's production dependency tree,
  since the bundle carries code of those packages but not all their notices.
* on_post_build fails the build if a page refers to a script, stylesheet,
  image or other file on another host.
"""

import json
import re
from html.parser import HTMLParser
from pathlib import Path

from mkdocs.config.defaults import MkDocsConfig
from mkdocs.exceptions import PluginError
from mkdocs.structure.files import File, Files

# Where the site serves Mermaid.js; extra_javascript in mkdocs.yml names it.
MERMAID_DEST = "assets/javascripts/mermaid.min.js"
# Where `npm ci` in frontend/ installs it, relative to mkdocs.yml.
MERMAID_SOURCE = Path("frontend/node_modules/mermaid/dist/mermaid.min.js")
# The third-party notices for the bundle, served next to it.
MERMAID_NOTICES_DEST = MERMAID_DEST + ".LICENSE.txt"
# The installed mermaid package, whose dependency tree the notices cover.
MERMAID_PACKAGE = Path("frontend/node_modules/mermaid")
# Licenses for exact package versions whose package.json declares none; the
# npm license gate (.github/scripts/check-npm-licenses.js) reads it too.
LICENSE_CORRECTIONS = Path(__file__).resolve().parent / "license-corrections.json"

# A package's license file: LICENSE, LICENCE or COPYING in any case, with or
# without an extension or suffix (LICENSE.md, LICENSE-MIT, license.txt).
_LICENSE_FILE = re.compile(r"^(?:licen[cs]e|copying)(?:[.-].*)?$", re.IGNORECASE)
# Dependencies that cannot be in the bundle and are left out of the notices:
# @types/* packages hold TypeScript declarations only, which compile to no
# JavaScript, so nothing of them ships in mermaid.min.js.
_TYPES_ONLY = "@types/"

# The attributes a browser fetches on its own while it loads a page. Links
# (<a href>) are left out: the reader follows them, and the docs link to
# GitHub and the project website on purpose.
_FETCHED = {
    "script": ("src",),
    "img": ("src", "srcset"),
    "source": ("src", "srcset"),
    "iframe": ("src",),
    "link": ("href",),
}
# <link> relations a browser does not fetch while it loads the page.
_LINK_NOT_FETCHED = {"canonical", "alternate", "author", "license", "help", "search"}
_EXTERNAL = re.compile(r"^\s*(?:[a-zA-Z][a-zA-Z0-9+.-]*:)?//")


def _is_external(value: str) -> bool:
    """Whether a URL, or any URL in a srcset, names a host."""
    return any(_EXTERNAL.match(part) for part in value.split(","))


class _ExternalReferences(HTMLParser):
    """Collects the URLs on another host that a page makes the browser fetch."""

    def __init__(self) -> None:
        super().__init__()
        self.found: list[str] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        names = _FETCHED.get(tag)
        if names is None:
            return
        values = {name: value or "" for name, value in attrs}
        if tag == "link" and set(values.get("rel", "").lower().split()) & _LINK_NOT_FETCHED:
            return
        self.found.extend(
            f"<{tag} {name}={values[name]}>"
            for name in names
            if name in values and _is_external(values[name])
        )


def external_references(html: str) -> list[str]:
    """The tags in `html` that make the browser fetch from another host."""
    parser = _ExternalReferences()
    parser.feed(html)
    parser.close()
    return parser.found


def _read_package(directory: Path) -> dict:
    """The parsed package.json of an installed package."""
    manifest = directory / "package.json"
    if not manifest.is_file():
        raise PluginError(
            f"{manifest} is missing: run `npm ci` in frontend/ before building the docs"
        )
    return json.loads(manifest.read_text(encoding="utf-8"))


def _resolve(name: str, requirer: Path, root: Path) -> Path:
    """Finds dependency `name` of the package in `requirer` the way Node does:
    in the nearest node_modules from `requirer` upwards, but not above `root`."""
    for directory in (requirer, *requirer.parents):
        if directory.name != "node_modules":
            candidate = directory / "node_modules" / name
            if (candidate / "package.json").is_file():
                return candidate
        if directory == root:
            break
    raise PluginError(
        f"{requirer.relative_to(root)} depends on {name}, which is not installed: "
        "run `npm ci` in frontend/ before building the docs"
    )


def _dependency_tree(package: Path, root: Path) -> list[Path]:
    """`package` and every package its `dependencies` pull in, transitively."""
    seen: dict[Path, None] = {}
    pending = [package]
    while pending:
        directory = pending.pop()
        if directory in seen:
            continue
        seen[directory] = None
        pending.extend(
            _resolve(name, directory, root)
            for name in _read_package(directory).get("dependencies", {})
            if not name.startswith(_TYPES_ONLY)
        )
    return list(seen)


def load_license_corrections(path: Path = LICENSE_CORRECTIONS) -> dict[str, dict[str, str]]:
    """The license corrections, keyed by "name@version"."""
    return json.loads(path.read_text(encoding="utf-8"))


def _license(directory: Path, meta: dict, corrections: dict[str, dict[str, str]]) -> str:
    """The package's declared license, or else its correction, which must
    cite a license file the package ships."""
    declared = meta.get("license")
    if isinstance(declared, str) and declared.strip():
        return declared
    key = f"{meta.get('name')}@{meta.get('version')}"
    correction = corrections.get(key)
    if correction is None:
        raise PluginError(
            f"{key} declares no license and has no entry in {LICENSE_CORRECTIONS.name}"
        )
    cited = directory / correction["file"]
    if not cited.is_file() or correction["evidence"] not in cited.read_text(encoding="utf-8"):
        raise PluginError(
            f"{key}: {LICENSE_CORRECTIONS.name} cites {correction['file']} "
            f"containing {correction['evidence']!r}, but the package does not ship that"
        )
    return correction["license"]


def third_party_notices(package: Path, root: Path, corrections: dict[str, dict[str, str]]) -> str:
    """The license and license text of `package` and its production
    dependencies, sorted by name and version. Fails if one ships no license
    file."""
    entries = []
    for directory in _dependency_tree(package, root):
        meta = _read_package(directory)
        key = f"{meta['name']}@{meta['version']}"
        files = sorted(
            path
            for path in directory.iterdir()
            if path.is_file() and _LICENSE_FILE.match(path.name)
        )
        if not files:
            raise PluginError(
                f"{key} ({directory.relative_to(root)}) ships no LICENSE, LICENCE or COPYING "
                "file, so the docs cannot carry its license notice"
            )
        texts = "\n\n".join(path.read_text(encoding="utf-8").strip() for path in files)
        entries.append(
            (
                meta["name"],
                meta["version"],
                f"{key}\nLicense: {_license(directory, meta, corrections)}\n\n{texts}\n",
            )
        )
    separator = "\n" + "=" * 79 + "\n\n"
    header = (
        "Third-party notices for mermaid.min.js\n\n"
        "mermaid.min.js is Mermaid's release bundle, unmodified. It contains code of\n"
        "Mermaid and of the packages in its production dependency tree, listed below\n"
        "with their licenses and license texts.\n"
    )
    return separator.join([header, *(text for _, _, text in sorted(entries))])


def on_files(files: Files, config: MkDocsConfig) -> Files:
    """Adds Mermaid.js from frontend/node_modules to the site, with the
    license notices of everything in its bundle."""
    source = Path(config.config_file_path).parent / MERMAID_SOURCE
    if not source.is_file():
        raise PluginError(
            f"{MERMAID_SOURCE} is missing: run `npm ci` in frontend/ before building the docs"
        )
    files.append(File.generated(config, MERMAID_DEST, abs_src_path=str(source)))
    root = Path(config.config_file_path).parent
    notices = third_party_notices(
        root / MERMAID_PACKAGE, root / "frontend", load_license_corrections()
    )
    files.append(File.generated(config, MERMAID_NOTICES_DEST, content=notices))
    return files


def on_post_build(config: MkDocsConfig) -> None:
    """Fails the build if any page loads something from another host."""
    problems = [
        f"{page.relative_to(config.site_dir)}: {reference}"
        for page in sorted(Path(config.site_dir).rglob("*.html"))
        for reference in external_references(page.read_text(encoding="utf-8"))
    ]
    if problems:
        raise PluginError(
            "Pages load files from another host, which the server's "
            "Content-Security-Policy blocks:\n  " + "\n  ".join(problems)
        )
