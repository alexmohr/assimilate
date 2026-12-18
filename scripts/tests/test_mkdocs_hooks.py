# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr

"""Tests for scripts/mkdocs_hooks.py. Needs mkdocs (docs/requirements.txt).

python3 -m unittest discover -s scripts/tests
"""

import importlib.util
import json
import re
import shutil
import tempfile
import unittest
from collections.abc import Callable
from pathlib import Path
from types import SimpleNamespace

from mkdocs.exceptions import PluginError
from mkdocs.structure.files import Files

REPO_ROOT = Path(__file__).resolve().parents[2]
_SPEC = importlib.util.spec_from_file_location(
    "mkdocs_hooks", REPO_ROOT / "scripts" / "mkdocs_hooks.py"
)
assert _SPEC is not None
assert _SPEC.loader is not None
mkdocs_hooks = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(mkdocs_hooks)


def _config(root: Path) -> SimpleNamespace:
    """The parts of a MkDocs config the hooks read."""
    return SimpleNamespace(
        config_file_path=str(root / "mkdocs.yml"),
        docs_dir=str(root / "docs"),
        site_dir=str(root / "site"),
        use_directory_urls=True,
        plugins=SimpleNamespace(_current_plugin=None),
    )


def _package(
    directory: Path,
    name: str,
    version: str,
    dependencies: tuple[str, ...] = (),
    license: str | None = "MIT",
    license_file: str | None = "LICENSE",
) -> None:
    """Installs a fake package with a license file into `directory`."""
    directory.mkdir(parents=True, exist_ok=True)
    meta: dict[str, object] = {
        "name": name,
        "version": version,
        "dependencies": dict.fromkeys(dependencies, "*"),
    }
    if license is not None:
        meta["license"] = license
    (directory / "package.json").write_text(json.dumps(meta), encoding="utf-8")
    if license_file is not None:
        (directory / license_file).write_text(f"License text of {name} {version}", encoding="utf-8")


def _plugin_error(build: Callable[[], object]) -> str:
    """The message of the PluginError `build` raises; fails if it raises none."""
    try:
        build()
    except PluginError as err:
        return str(err)
    raise AssertionError("PluginError not raised")


class ExternalReferencesTest(unittest.TestCase):
    def test_same_origin_files_pass(self) -> None:
        html = (
            '<script src="../assets/javascripts/mermaid.min.js"></script>'
            '<link rel="stylesheet" href="/docs/assets/stylesheets/main.css">'
            '<img src="data:image/png;base64,AAAA" srcset="a.png 1x, b.png 2x">'
            '<script id="__config" type="application/json">{}</script>'
        )
        assert mkdocs_hooks.external_references(html) == []

    def test_scripts_styles_and_images_on_another_host_are_found(self) -> None:
        html = (
            '<script src="https://unpkg.com/mermaid@11/dist/mermaid.min.js"></script>'
            '<link rel="stylesheet" href="//fonts.googleapis.com/css">'
            '<img srcset="a.png 1x, https://cdn.example.com/b.png 2x">'
        )
        assert mkdocs_hooks.external_references(html) == [
            "<script src=https://unpkg.com/mermaid@11/dist/mermaid.min.js>",
            "<link href=//fonts.googleapis.com/css>",
            "<img srcset=a.png 1x, https://cdn.example.com/b.png 2x>",
        ]

    def test_links_the_reader_follows_are_allowed(self) -> None:
        html = (
            '<a href="https://github.com/alexmohr/assimilate">GitHub</a>'
            '<link rel="canonical" href="https://alexmohr.github.io/assimilate/docs/">'
        )
        assert mkdocs_hooks.external_references(html) == []


class OnFilesTest(unittest.TestCase):
    def test_adds_mermaid_from_node_modules(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / mkdocs_hooks.MERMAID_SOURCE
            source.parent.mkdir(parents=True)
            source.write_text("var mermaid = {};", encoding="utf-8")
            _package(root / mkdocs_hooks.MERMAID_PACKAGE, "mermaid", "1.0.0")

            files = mkdocs_hooks.on_files(Files([]), _config(root))

            added = files.get_file_from_path(mkdocs_hooks.MERMAID_DEST)
            assert added is not None
            assert Path(added.abs_src_path or "") == source

    def test_missing_node_modules_fails_the_build(self) -> None:
        message = ""
        with tempfile.TemporaryDirectory() as tmp:
            try:
                mkdocs_hooks.on_files(Files([]), _config(Path(tmp)))
            except PluginError as err:
                message = str(err)
        assert "run `npm ci` in frontend/" in message


class ThirdPartyNoticesTest(unittest.TestCase):
    def setUp(self) -> None:
        self.root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.root)
        self.modules = self.root / "node_modules"

    def _notices(self, corrections: dict[str, dict[str, str]] | None = None) -> str:
        return mkdocs_hooks.third_party_notices(
            self.modules / "mermaid", self.root, corrections or {}
        )

    def test_dependencies_resolve_to_the_nearest_node_modules(self) -> None:
        # mermaid needs b@2 (nested under it) and c; c needs b, which resolves
        # to the hoisted b@1 since c has no nested copy.
        _package(self.modules / "mermaid", "mermaid", "12.0.0", ("b", "c", "@types/d3"))
        _package(self.modules / "mermaid" / "node_modules" / "b", "b", "2.0.0")
        _package(self.modules / "c", "c", "1.0.0", ("b",))
        _package(self.modules / "b", "b", "1.0.0", license="ISC", license_file="licence.md")
        _package(self.modules / "unrelated", "unrelated", "1.0.0", license_file=None)

        notices = self._notices()

        for text in (
            "mermaid@12.0.0\nLicense: MIT\n\nLicense text of mermaid 12.0.0",
            "b@2.0.0\nLicense: MIT\n\nLicense text of b 2.0.0",
            "b@1.0.0\nLicense: ISC\n\nLicense text of b 1.0.0",
            "c@1.0.0\nLicense: MIT\n\nLicense text of c 1.0.0",
        ):
            assert text in notices, text
        # @types/* holds declarations only and is skipped by rule, not by
        # accident: it is not even installed here.
        assert "@types" not in notices
        assert "unrelated" not in notices

    def test_packages_are_sorted_by_name_and_version(self) -> None:
        _package(self.modules / "mermaid", "mermaid", "12.0.0", ("zeta", "alpha", "b"))
        _package(self.modules / "zeta", "zeta", "1.0.0", ("b",))
        _package(self.modules / "zeta" / "node_modules" / "b", "b", "2.0.0")
        _package(self.modules / "b", "b", "1.0.0")
        _package(self.modules / "alpha", "alpha", "1.0.0", license_file="COPYING")

        notices = self._notices()

        headings = [line for line in notices.splitlines() if line.endswith(".0.0") and "@" in line]
        assert headings == ["alpha@1.0.0", "b@1.0.0", "b@2.0.0", "mermaid@12.0.0", "zeta@1.0.0"]
        assert notices == self._notices()

    def test_a_package_without_a_license_file_fails_the_build(self) -> None:
        _package(self.modules / "mermaid", "mermaid", "12.0.0", ("bare",))
        _package(self.modules / "bare", "bare", "0.1.0", license_file=None)
        assert re.search(
            r"bare@0\.1\.0 \(node_modules/bare\) ships no", _plugin_error(lambda: self._notices())
        )

    def test_a_missing_dependency_fails_the_build(self) -> None:
        _package(self.modules / "mermaid", "mermaid", "12.0.0", ("gone",))
        assert re.search(
            r"depends on gone, which is not installed", _plugin_error(lambda: self._notices())
        )

    def test_a_correction_supplies_an_undeclared_license(self) -> None:
        _package(self.modules / "mermaid", "mermaid", "12.0.0", ("khroma",))
        _package(self.modules / "khroma", "khroma", "2.1.0", license=None, license_file="license")
        (self.modules / "khroma" / "license").write_text("The MIT License (MIT)", encoding="utf-8")
        correction = {"license": "MIT", "file": "license", "evidence": "The MIT License (MIT)"}

        notices = self._notices({"khroma@2.1.0": correction})

        assert "khroma@2.1.0\nLicense: MIT\n\nThe MIT License (MIT)" in notices
        assert re.search(
            r"khroma@2\.1\.0 declares no license",
            _plugin_error(lambda: self._notices({"khroma@2.0.0": correction})),
        )
        assert re.search(
            r"does not ship that",
            _plugin_error(
                lambda: self._notices({"khroma@2.1.0": {**correction, "evidence": "ISC License"}})
            ),
        )

    def test_a_correction_never_overrides_a_declared_license(self) -> None:
        _package(self.modules / "mermaid", "mermaid", "12.0.0")
        correction = {"license": "Apache-2.0", "file": "LICENSE", "evidence": "License"}
        notices = self._notices({"mermaid@12.0.0": correction})
        assert "mermaid@12.0.0\nLicense: MIT\n" in notices

    def test_the_committed_corrections_cite_a_license_file(self) -> None:
        corrections = mkdocs_hooks.load_license_corrections()
        assert corrections
        for key, entry in corrections.items():
            assert set(entry) == {"license", "file", "evidence"}, key


class OnPostBuildTest(unittest.TestCase):
    def _build(self, page: str) -> SimpleNamespace:
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        config = _config(root)
        (root / "site" / "architecture").mkdir(parents=True)
        (root / "site" / "architecture" / "index.html").write_text(page, encoding="utf-8")
        return config

    def test_a_clean_site_passes(self) -> None:
        mkdocs_hooks.on_post_build(self._build('<script src="../x.js"></script>'))

    def test_a_page_loading_from_another_host_fails_the_build(self) -> None:
        config = self._build('<script src="https://unpkg.com/x"></script>')
        message = ""
        try:
            mkdocs_hooks.on_post_build(config)
        except PluginError as err:
            message = str(err)
        assert "architecture/index.html: <script src=https://unpkg.com/x>" in message


if __name__ == "__main__":
    unittest.main()
