# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr

"""Tests for scripts/mkdocs_hooks.py. Needs mkdocs (docs/requirements.txt).

python3 -m unittest discover -s scripts/tests
"""

import importlib.util
import shutil
import tempfile
import unittest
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
