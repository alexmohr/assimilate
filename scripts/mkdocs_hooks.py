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
* on_post_build fails the build if a page refers to a script, stylesheet,
  image or other file on another host.
"""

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


def on_files(files: Files, config: MkDocsConfig) -> Files:
    """Adds Mermaid.js from frontend/node_modules to the site."""
    source = Path(config.config_file_path).parent / MERMAID_SOURCE
    if not source.is_file():
        raise PluginError(
            f"{MERMAID_SOURCE} is missing: run `npm ci` in frontend/ before building the docs"
        )
    files.append(File.generated(config, MERMAID_DEST, abs_src_path=str(source)))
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
