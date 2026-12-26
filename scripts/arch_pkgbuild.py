# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr

"""Writes the Arch Linux PKGBUILD for one build of the desktop app.

A PKGBUILD names the version, the download and the SHA-256 of what it
packages, and none of them is known before the .deb is built. This script fills
them into packaging/arch/desktop.pkgbuild.in, and the release carries the result next
to the .deb:

    python3 scripts/arch_pkgbuild.py --version 0.2.0 \\
        --deb dist/assimilate-desktop-0.2.0-x86_64-unknown-linux-gnu.deb \\
        --out dist/assimilate-desktop-0.2.0-arch.PKGBUILD

The .deb is downloaded from the release tagged v<version>, or with `--nightly`
from the Nightly prerelease. makepkg skips the download when the .deb lies next
to the PKGBUILD, and checks its SHA-256 either way.
"""

import argparse
import hashlib
import re
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
TEMPLATE = REPO_ROOT / "packaging" / "arch" / "desktop.pkgbuild.in"
NIGHTLY_TAG = "nightly"

VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+")
PLACEHOLDER = re.compile(r"@([A-Z0-9]+)@")


class PkgbuildError(Exception):
    """A problem that stops the script, explained for the person running it."""


def deb_name(version: str) -> str:
    """What a release calls the .deb the package is made from."""
    return f"assimilate-desktop-{version}-x86_64-unknown-linux-gnu.deb"


def render(template: str, *, version: str, nightly: bool, deb: Path) -> str:
    """`template` filled in for `version`, whose installer is `deb`."""
    if VERSION.fullmatch(version) is None:
        raise PkgbuildError(f"{version!r} is not a version such as 0.2.0")
    # The PKGBUILD downloads the .deb by this name.
    if deb.name != deb_name(version):
        raise PkgbuildError(f"{deb.name} is not {deb_name(version)}")
    with deb.open("rb") as file:
        sha256 = hashlib.file_digest(file, "sha256").hexdigest()
    values = {
        "VERSION": version,
        "TAG": NIGHTLY_TAG if nightly else f"v{version}",
        "DEB": deb.name,
        "SHA256": sha256,
    }
    unknown = set(PLACEHOLDER.findall(template)) - values.keys()
    if unknown:
        raise PkgbuildError(f"unknown placeholders in the template: {', '.join(sorted(unknown))}")
    return PLACEHOLDER.sub(lambda match: values[match[1]], template)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--version", required=True, help="the version the .deb was built with")
    parser.add_argument("--nightly", action="store_true", help="download from the Nightly release")
    parser.add_argument("--deb", type=Path, required=True, help="the x86_64 .deb")
    parser.add_argument("--out", type=Path, required=True, help="the PKGBUILD to write")
    args = parser.parse_args(argv)
    try:
        pkgbuild = render(
            TEMPLATE.read_text(encoding="utf-8"),
            version=args.version,
            nightly=args.nightly,
            deb=args.deb,
        )
        args.out.write_text(pkgbuild, encoding="utf-8")
    except (PkgbuildError, OSError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
