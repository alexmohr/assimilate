# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr

"""Tests for scripts/arch_pkgbuild.py, using only the standard library.

python3 -m unittest discover -s scripts/tests
"""

import contextlib
import hashlib
import importlib.util
import io
import tempfile
import unittest
from pathlib import Path
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[2]
_SPEC = importlib.util.spec_from_file_location(
    "arch_pkgbuild", REPO_ROOT / "scripts" / "arch_pkgbuild.py"
)
assert _SPEC is not None
assert _SPEC.loader is not None
ap = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(ap)

DEB = b"the installer"
DEB_NAME = "assimilate-desktop-0.2.0-x86_64-unknown-linux-gnu.deb"


class ArchPkgbuildTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.deb = self.dir / DEB_NAME
        self.deb.write_bytes(DEB)
        self.out = self.dir / "PKGBUILD"

    def run_main(self, *extra: str, version: str = "0.2.0") -> tuple[int, str]:
        stderr = io.StringIO()
        args = ["--version", version, "--deb", str(self.deb), "--out", str(self.out)]
        with contextlib.redirect_stderr(stderr):
            code = ap.main([*args, *extra])
        return code, stderr.getvalue()

    def test_a_release_is_pinned_to_its_tag_and_checksum(self) -> None:
        code, _ = self.run_main()

        assert code == 0
        lines = self.out.read_text(encoding="utf-8").splitlines()
        assert "pkgver=0.2.0" in lines
        assert f'source=("{DEB_NAME}::$url/releases/download/v0.2.0/{DEB_NAME}")' in lines
        assert f"sha256sums=('{hashlib.sha256(DEB).hexdigest()}')" in lines

    def test_a_nightly_is_downloaded_from_the_nightly_release(self) -> None:
        code, _ = self.run_main("--nightly")

        assert code == 0
        assert f"/releases/download/nightly/{DEB_NAME}" in self.out.read_text("utf-8")

    def test_nothing_is_left_to_fill_in(self) -> None:
        self.run_main()

        assert ap.PLACEHOLDER.search(self.out.read_text(encoding="utf-8")) is None

    def test_a_version_that_could_carry_code_is_refused(self) -> None:
        code, stderr = self.run_main(version="0.2.0$(id)")

        assert code == 1
        assert "is not a version" in stderr
        assert not self.out.exists()

    def test_the_installer_of_another_version_is_refused(self) -> None:
        code, stderr = self.run_main(version="0.3.0")

        assert code == 1
        assert f"{DEB_NAME} is not" in stderr

    def test_a_missing_installer_is_reported(self) -> None:
        self.deb.unlink()

        code, stderr = self.run_main()

        assert code == 1
        assert "No such file" in stderr

    def test_an_unknown_placeholder_is_refused(self) -> None:
        template = self.dir / "template.in"
        template.write_text("pkgname=@NAME@", encoding="utf-8")

        with mock.patch.object(ap, "TEMPLATE", template):
            code, stderr = self.run_main()

        assert code == 1
        assert "NAME" in stderr
        assert not self.out.exists()


if __name__ == "__main__":
    unittest.main()
