# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr

"""Tests for scripts/rust_notices.py. cargo and rustc are stand-ins, so these
need neither a toolchain nor the crates.

python3 -m unittest discover -s scripts/tests
"""

import contextlib
import importlib.util
import io
import json
import sys
import tempfile
import unittest
from collections.abc import Callable, Sequence
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
_SPEC = importlib.util.spec_from_file_location(
    "rust_notices", REPO_ROOT / "scripts" / "rust_notices.py"
)
assert _SPEC is not None
assert _SPEC.loader is not None
rn = importlib.util.module_from_spec(_SPEC)
sys.modules["rust_notices"] = rn
_SPEC.loader.exec_module(rn)

LINUX = "x86_64-unknown-linux-gnu"
MAC = "aarch64-apple-darwin"
# Long enough to be a license text and not only the name of one.
MIT = "Copyright (c) Somebody\n\n" + "Permission is hereby granted. " * 20
APACHE = "Apache License, Version 2.0. " * 20
STD_PAGE = """<html><head><title>not in the notices</title></head><body>
<h1>Copyright notices for The Rust Standard Library</h1>
<ul><li><a href="#x">table of contents</a></li></ul>
<p>Licensed under   <a href="x">Apache</a>
 or MIT &amp; more.</p>
<details><summary>LICENSE</summary><pre>
the license of a &lt;std&gt; dependency
  indented
</pre></details></body></html>"""


def error_of(call: Callable[..., object], *arguments: object) -> str:
    """The message of the NoticesError the call must fail with."""
    try:
        call(*arguments)
    except rn.NoticesError as error:
        return str(error)
    raise AssertionError("the call did not fail")


class NoticesTestCase(unittest.TestCase):
    """A registry with crates, a toolchain and a cargo that knows them."""

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.sysroot = self.root / "sysroot"
        for path, text in {
            rn.STD_NOTICES: STD_PAGE,
            rn.STD_LICENSES[0]: "the Apache text",
            rn.STD_LICENSES[1]: "the MIT text",
        }.items():
            self.write(self.sysroot / path, text)
        self.packages: list[dict[str, str | None]] = []
        self.commands: list[list[str]] = []
        self.tree = ""

    def write(self, path: Path, text: str) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def crate(
        self,
        name: str,
        files: dict[str, str],
        *,
        license: str = "MIT",
        license_file: str | None = None,
        source: str | None = "registry",
    ) -> object:
        """Puts version 1.0.0 of a crate into the registry and the tree."""
        directory = self.root / "registry" / f"{name}-1.0.0"
        self.write(directory / "Cargo.toml", "")
        for path, text in files.items():
            self.write(directory / path, text)
        self.packages.append(
            {
                "name": name,
                "version": "1.0.0",
                "license": license,
                "license_file": license_file,
                "source": source,
                "manifest_path": str(directory / "Cargo.toml"),
            }
        )
        own = "" if source else f" ({directory})"
        self.tree += f"{name} v1.0.0{own}\n"
        return rn.Crate(name, "1.0.0", license, directory, license_file)

    def run_command(self, command: Sequence[str]) -> str:
        self.commands.append(list(command))
        if command[0] == "rustc":
            return f"{self.sysroot}\n"
        if command[1] == "tree":
            return self.tree
        return json.dumps({"packages": self.packages})


class ShippedCratesTest(NoticesTestCase):
    def test_lists_what_cargo_tree_names_except_our_own_crates(self) -> None:
        self.crate("serde", {})
        self.crate("agent", {}, source=None)
        shipped = self.tree
        self.crate("only-in-tests", {})
        self.tree = shipped + shipped

        crates = rn.shipped_crates([rn.Binary.AGENT], [LINUX], self.run_command)

        assert [crate.key for crate in crates] == ["serde 1.0.0"]

    def test_asks_for_what_the_build_compiles_in(self) -> None:
        self.crate("serde", {})

        rn.shipped_crates(list(rn.Binary), [LINUX, MAC], self.run_command)

        trees = [command for command in self.commands if command[1] == "tree"]
        # The server and the agent share a workspace, and so their features.
        assert len(trees) == 2
        assert trees[0][-8:] == [
            *("--package", "server", "--package", "agent"),
            *("--target", LINUX, "--target", MAC),
        ]
        assert "normal,no-proc-macro" in trees[0]
        assert str(Path("desktop/Cargo.toml")) in trees[1]

    def test_a_crate_cargo_metadata_does_not_know_is_an_error(self) -> None:
        self.tree = "ghost v2.0.0\n"

        message = error_of(rn.shipped_crates, [rn.Binary.AGENT], [LINUX], self.run_command)

        assert "ghost" in message

    def test_an_empty_list_is_an_error(self) -> None:
        message = error_of(rn.shipped_crates, [rn.Binary.AGENT], [LINUX], self.run_command)

        assert "no third-party crate" in message


class LicenseTextsTest(NoticesTestCase):
    def reviewed(self, license: str = "MIT") -> list[object]:
        return [rn.ReviewedText(frozenset({"bare"}), license, "https://example.com", MIT)]

    def test_takes_every_license_and_notice_file(self) -> None:
        crate = self.crate(
            "ring",
            {
                "LICENSE-MIT": MIT,
                "license_apache.txt": APACHE,
                "NOTICE": "a notice",
                "third_party/fiat/LICENSE": "license of the code in third_party",
                "src/copying.rs": "fn copying() {}",
                "src/lib.rs": "",
            },
        )

        assert rn.license_texts(crate, []) == [
            MIT,
            APACHE,
            "a notice",
            "license of the code in third_party",
        ]

    def test_finds_a_licenses_folder_and_the_file_cargo_toml_names(self) -> None:
        folder = self.crate("folder", {"LICENSES/MIT.txt": MIT})
        named = self.crate("named", {"legal/terms.txt": MIT}, license_file="legal/terms.txt")

        assert rn.license_texts(folder, []) == [MIT]
        assert rn.license_texts(named, []) == [MIT]

    def test_a_crate_without_a_license_text_needs_a_reviewed_one(self) -> None:
        bare = self.crate("bare", {"NOTICE": MIT, "vendored/LICENSE": MIT})

        assert rn.license_texts(bare, self.reviewed()) == [
            f"(Source: https://example.com)\n\n{MIT}"
        ]
        assert "bare 1.0.0 (MIT) ships no license text" in error_of(rn.license_texts, bare, [])

    def test_a_file_that_only_names_the_licenses_is_not_enough(self) -> None:
        crate = self.crate("bare", {"COPYING": "Copyright Somebody. MIT, see LICENSE-MIT"})

        texts = rn.license_texts(crate, self.reviewed())

        assert len(texts) == 2
        assert texts[0].startswith("Copyright Somebody")
        assert "ships no license text" in error_of(rn.license_texts, crate, [])

    def test_a_reviewed_text_is_for_the_license_it_was_reviewed_with(self) -> None:
        crate = self.crate("bare", {}, license="GPL-3.0-only")

        message = error_of(rn.license_texts, crate, self.reviewed())

        assert "declares the license 'GPL-3.0-only'" in message
        assert "reviewed for 'MIT'" in message

    def test_the_checked_in_texts_load(self) -> None:
        entries = rn.load_reviewed_texts()

        assert all(entry.crates and entry.license and entry.source for entry in entries)
        assert all(len(entry.text) >= 500 for entry in entries)

    def test_a_text_is_completed_by_the_terms_it_names(self) -> None:
        listed = self.root / "texts.toml"
        entry = "[[entry]]\ncrates = ['a']\nlicense = 'MIT'\nsource = 's'\n"
        self.write(
            listed,
            "[terms]\nmit = 'the terms'\n"
            f"{entry}text = 'Copyright A'\nterms = 'mit'\n{entry}text = 'all of it'\n",
        )

        texts = [entry.text for entry in rn.load_reviewed_texts(listed)]

        assert texts == ["Copyright A\nthe terms", "all of it"]


class MainTest(NoticesTestCase):
    def main(self, *arguments: str) -> tuple[int, str]:
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            try:
                code = rn.main(
                    ["--binary", "agent", "--target", LINUX, *arguments], run=self.run_command
                )
            except SystemExit as refused:  # argparse, on arguments it does not take
                code = int(refused.code or 0)
        return code, stderr.getvalue()

    def test_writes_each_text_once_and_refers_to_it(self) -> None:
        self.crate("one", {"LICENSE": MIT})
        self.crate("two", {"LICENSE": MIT.replace("\n", "\r\n")})
        out = self.root / "new" / "notices.txt"

        assert self.main("--out", str(out)) == (0, "")

        text = out.read_text(encoding="utf-8")
        assert text.count("Copyright (c) Somebody") == 1
        for name in ("one", "two"):
            assert (
                f"{name} 1.0.0\nLicense: MIT\n"
                f"Source: https://crates.io/crates/{name}/1.0.0\nLicense text: [1]\n"
            ) in text

    def test_adds_the_standard_librarys_notices(self) -> None:
        self.crate("one", {"LICENSE": MIT})
        out = self.root / "notices.txt"

        self.main("--out", str(out))

        text = out.read_text(encoding="utf-8")
        assert (
            "Rust standard library\nLicense text: [2], [3]\n\n"
            "Copyright notices for The Rust Standard Library\n"
            "Licensed under Apache or MIT & more.\nLICENSE\nLicense text: [4]\n"
        ) in text
        assert "the license of a <std> dependency\n  indented\n" in text
        assert "the Apache text" in text
        assert "table of contents" not in text
        assert "not in the notices" not in text

    def test_appends_to_an_existing_file(self) -> None:
        self.crate("one", {"LICENSE": MIT})
        web = self.root / "third-party-licenses.txt"
        web.write_text("the web UI's notices\n", encoding="utf-8")

        assert self.main("--append-to", str(web)) == (0, "")

        text = web.read_text(encoding="utf-8")
        assert text.startswith("the web UI's notices\n\n====")
        assert "one 1.0.0" in text

    def test_refuses_to_append_to_a_missing_file(self) -> None:
        code, message = self.main("--append-to", str(self.root / "missing.txt"))

        assert code == 1
        assert "missing.txt does not exist" in message

    def test_needs_a_file_to_write_to(self) -> None:
        code, message = self.main()

        assert code == 2
        assert "one of the arguments --out --append-to is required" in message

    def test_names_every_crate_without_a_text_and_writes_nothing(self) -> None:
        self.crate("first-bare", {})
        self.crate("second-bare", {})
        out = self.root / "notices.txt"

        code, message = self.main("--out", str(out))

        assert code == 1
        assert "first-bare 1.0.0" in message
        assert "second-bare 1.0.0" in message
        assert not out.exists()

    def test_a_toolchain_without_the_standard_librarys_notices_is_an_error(self) -> None:
        self.crate("one", {"LICENSE": MIT})
        (self.sysroot / rn.STD_NOTICES).unlink()

        code, message = self.main("--out", str(self.root / "notices.txt"))

        assert code == 1
        assert "COPYRIGHT-library.html" in message


class RunCommandTest(unittest.TestCase):
    def test_returns_the_output(self) -> None:
        assert rn.run_command([sys.executable, "-c", "print('hello')"]).strip() == "hello"

    def test_a_failing_command_is_an_error_with_its_message(self) -> None:
        command = [sys.executable, "-c", "raise SystemExit('broken lockfile')"]

        assert "broken lockfile" in error_of(rn.run_command, command)


if __name__ == "__main__":
    unittest.main()
