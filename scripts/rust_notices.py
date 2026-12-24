# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr

"""Writes the third-party notices of the Rust binaries.

The licenses of the crates compiled into the server, the agent and the desktop
app require their copyright and permission notices to go with every copy. This
script writes one text file with the name, version, license and license texts of
every crate the given binaries contain on the given targets, and of the Rust
standard library.

    python3 scripts/rust_notices.py --binary server --binary agent \\
        --target x86_64-unknown-linux-gnu --out notices.txt

`cargo tree` says which crates those are: only normal dependencies, so no
development or build dependencies and no procedural macros, which run in the
compiler. `cargo metadata` says where their sources are, and the license files
come from there. Run it with the toolchain the binaries are built with
(RUSTUP_TOOLCHAIN): the standard library's notices are that toolchain's.

A crate that ships no license text needs an entry in
scripts/rust-license-texts.toml, and the script fails without one.

`--append-to` adds the notices to the end of a file that must already exist. The
server image and the desktop app use it to put them into the web UI's
third-party-licenses.txt, so the UI links one file for everything.
"""

import argparse
import json
import re
import subprocess
import sys
import tomllib
from collections.abc import Callable, Iterable, Sequence
from dataclasses import dataclass, field
from enum import Enum
from html.parser import HTMLParser
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
REVIEWED_TEXTS = REPO_ROOT / "scripts" / "rust-license-texts.toml"

# A license text: LICENSE, LICENCE, COPYING or UNLICENSE in any case, with or
# without an extension or suffix (LICENSE-MIT, LICENSE_APACHE, license.txt).
_LICENSE_FILE = re.compile(r"^(?:(?:un)?licen[cs]e|copying)(?:[._-].*)?$", re.IGNORECASE)
# Files that add to a license text but do not replace one.
_NOTICE_FILE = re.compile(r"^(?:notice|copyright)(?:[._-].*)?$", re.IGNORECASE)
# The folder the REUSE specification keeps license texts in.
_LICENSES_DIR = re.compile(r"^licen[cs]es$", re.IGNORECASE)
# Source files that only look like one, such as copying.rs.
_CODE_SUFFIXES = frozenset({".c", ".cc", ".h", ".json", ".py", ".rs", ".sh", ".stderr", ".toml"})

# Where a toolchain keeps the standard library's notices, below its sysroot.
STD_NOTICES = Path("share/doc/rust/COPYRIGHT-library.html")
# The two licenses of the standard library, which those notices only link to.
STD_LICENSES = (
    Path("share/doc/rust/licenses/Apache-2.0.txt"),
    Path("share/doc/rust/licenses/MIT.txt"),
)

# A file shorter than this only names the licenses ("MIT OR Apache-2.0", "see
# LICENSE-MIT"). The shortest license, 0BSD, has over 600 characters.
_SHORTEST_LICENSE = 500

_RULE = "=" * 79


class NoticesError(Exception):
    """A problem that stops the notices, explained for the person building."""


class Binary(Enum):
    """A binary we ship: its name here, its package and its workspace."""

    SERVER = ("server", "server", Path("Cargo.toml"))
    AGENT = ("agent", "agent", Path("Cargo.toml"))
    DESKTOP = ("desktop", "assimilate-desktop", Path("desktop/Cargo.toml"))

    def __init__(self, label: str, package: str, manifest: Path) -> None:
        self.label = label
        self.package = package
        self.manifest = manifest


@dataclass(frozen=True, order=True)
class Crate:
    """One third-party crate, with the folder its source is in."""

    name: str
    version: str
    license: str = field(compare=False)
    directory: Path = field(compare=False)
    # The license file its Cargo.toml names, for one not called LICENSE.
    license_file: str | None = field(compare=False, default=None)

    @property
    def key(self) -> str:
        return f"{self.name} {self.version}"

    @property
    def url(self) -> str:
        return f"https://crates.io/crates/{self.name}/{self.version}"


@dataclass(frozen=True)
class ReviewedText:
    """A license text from rust-license-texts.toml, for the crates named."""

    crates: frozenset[str]
    license: str
    source: str
    text: str


class Texts:
    """The license texts of a notices file. Each is printed once, however many
    crates share it, and referred to by its number."""

    def __init__(self) -> None:
        self._numbers: dict[str, int] = {}

    def add(self, text: str) -> int:
        lines = [line.rstrip() for line in text.lstrip("\ufeff").splitlines()]
        return self._numbers.setdefault("\n".join(lines).strip("\n"), len(self._numbers) + 1)

    def render(self) -> str:
        return "\n".join(
            f"{_RULE}\nLicense text [{number}]\n{_RULE}\n\n{text}\n"
            for text, number in self._numbers.items()
        )


Run = Callable[[Sequence[str]], str]


def run_command(command: Sequence[str]) -> str:
    """The output of `command`, run in the repository."""
    result = subprocess.run(
        command, cwd=REPO_ROOT, capture_output=True, text=True, encoding="utf-8", check=False
    )
    if result.returncode != 0:
        raise NoticesError(f"`{' '.join(command)}` failed:\n{result.stderr.strip()}")
    return result.stdout


def shipped_crates(binaries: Iterable[Binary], targets: Sequence[str], run: Run) -> list[Crate]:
    """Every third-party crate the binaries contain on any of the targets.

    Binaries of one workspace are asked for together, as one `cargo build` of
    both also shares their crates' features."""
    packages: dict[Path, list[str]] = {}
    for binary in binaries:
        packages.setdefault(binary.manifest, []).append(binary.package)
    crates: set[Crate] = set()
    for manifest, names in packages.items():
        workspace = ["--locked", "--manifest-path", str(manifest)]
        tree = run(
            [
                *("cargo", "tree", *workspace, "--edges", "normal,no-proc-macro"),
                *("--prefix", "none", "--no-dedupe", "--format", "{p}"),
                *(argument for name in names for argument in ("--package", name)),
                *(argument for target in targets for argument in ("--target", target)),
            ]
        )
        # "serde v1.0.0", followed by a path for one of our own crates.
        shipped = {tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()}
        metadata = json.loads(
            run(
                [
                    *("cargo", "metadata", *workspace, "--format-version", "1"),
                    *(arg for target in targets for arg in ("--filter-platform", target)),
                ]
            )
        )
        found = {
            (package["name"], f"v{package['version']}"): package for package in metadata["packages"]
        }
        missing = shipped - found.keys()
        if missing:
            raise NoticesError(f"cargo metadata does not know {sorted(missing)}")
        crates.update(
            Crate(
                name=package["name"],
                version=package["version"],
                license=package["license"] or "see the license text",
                directory=Path(package["manifest_path"]).parent,
                license_file=package["license_file"],
            )
            for key, package in found.items()
            # A package without a source is one of our own.
            if key in shipped and package["source"] is not None
        )
    if not crates:
        raise NoticesError("cargo tree lists no third-party crate")
    return sorted(crates)


def _terms(entry: dict[str, str], shared: dict[str, str]) -> list[str]:
    return [shared[entry["terms"]]] if "terms" in entry else []


def load_reviewed_texts(path: Path = REVIEWED_TEXTS) -> list[ReviewedText]:
    """The entries of rust-license-texts.toml. A `file` is relative to the
    repository; `terms` names a shared text that follows the entry's own."""
    listed = tomllib.loads(path.read_text(encoding="utf-8"))
    return [
        ReviewedText(
            crates=frozenset(entry["crates"]),
            license=entry["license"],
            source=entry["source"],
            text=(
                (REPO_ROOT / entry["file"]).read_text(encoding="utf-8")
                if "file" in entry
                else "\n".join([entry["text"], *_terms(entry, listed["terms"])])
            ),
        )
        for entry in listed["entry"]
    ]


def _own_texts(crate: Crate) -> list[str]:
    """The license and notice files in the crate's source, those of code from
    others that it carries in a subfolder included. Empty if the crate itself
    has none."""
    root = crate.directory
    licenses: list[Path] = []
    others: list[Path] = []
    for path in sorted(root.rglob("*")):
        if not path.is_file() or path.suffix.lower() in _CODE_SUFFIXES:
            continue
        relative = path.relative_to(root)
        depth = len(relative.parts)
        is_license = _LICENSE_FILE.match(path.name) is not None
        if (
            relative.as_posix() == crate.license_file
            or (depth == 1 and is_license)
            or (depth == 2 and _LICENSES_DIR.match(relative.parts[0]))
        ):
            licenses.append(path)
        elif is_license or _NOTICE_FILE.match(path.name):
            others.append(path)
    if not licenses:
        return []
    return [path.read_text(encoding="utf-8", errors="replace") for path in [*licenses, *others]]


def license_texts(crate: Crate, reviewed: Iterable[ReviewedText]) -> list[str]:
    """The crate's own license texts. A crate that has none, or only a file that
    names its licenses, gets the reviewed ones added."""
    own = _own_texts(crate)
    if any(len(text) >= _SHORTEST_LICENSE for text in own):
        return own
    entries = [entry for entry in reviewed if crate.name in entry.crates]
    if not entries:
        raise NoticesError(
            f"{crate.key} ({crate.license}) ships no license text and has no entry in "
            f"{REVIEWED_TEXTS.name}: {crate.url}"
        )
    for entry in entries:
        if entry.license != crate.license:
            raise NoticesError(
                f"{crate.key} declares the license {crate.license!r}, but its entry in "
                f"{REVIEWED_TEXTS.name} was reviewed for {entry.license!r}"
            )
    return [*own, *(f"(Source: {entry.source})\n\n{entry.text}" for entry in entries)]


class _HtmlText(HTMLParser):
    """The text of the standard library's notices page. The license texts in it
    go to `texts` and leave their number behind."""

    _BLOCKS = frozenset({"h1", "h2", "h3", "p", "div", "summary"})
    # The page's <head>, and the only list in it, the table of contents.
    _SKIPPED = frozenset({"head", "ul"})

    def __init__(self, texts: Texts) -> None:
        super().__init__()
        self.lines: list[str] = [""]
        self._texts = texts
        self._pre: list[str] | None = None
        self._skipping = False

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        if tag in self._SKIPPED:
            self._skipping = True
        elif tag == "pre":
            self._pre = []
        elif tag in self._BLOCKS:
            self.lines.append("")

    def handle_endtag(self, tag: str) -> None:
        if tag in self._SKIPPED:
            self._skipping = False
        elif tag == "pre" and self._pre is not None:
            self.lines.append(f"License text: [{self._texts.add(''.join(self._pre))}]")
            self.lines.append("")
            self._pre = None
        elif tag in self._BLOCKS:
            self.lines.append("")

    def handle_data(self, data: str) -> None:
        if self._pre is not None:
            self._pre.append(data)
        elif not self._skipping:
            self.lines[-1] += re.sub(r"\s+", " ", data)

    def text(self) -> str:
        return "\n".join(line.strip() for line in self.lines if line.strip())


def standard_library(sysroot: Path, texts: Texts) -> str:
    """The entry for the Rust standard library, which every binary contains."""
    for path in (STD_NOTICES, *STD_LICENSES):
        if not (sysroot / path).is_file():
            raise NoticesError(
                f"the Rust toolchain in {sysroot} has no {path.as_posix()}, "
                "which holds the standard library's notices"
            )
    numbers = [texts.add((sysroot / path).read_text(encoding="utf-8")) for path in STD_LICENSES]
    page = _HtmlText(texts)
    page.feed((sysroot / STD_NOTICES).read_text(encoding="utf-8"))
    page.close()
    return f"Rust standard library\n{_references(numbers)}\n\n{page.text()}\n"


def _references(numbers: Iterable[int]) -> str:
    unique = list(dict.fromkeys(numbers))
    return f"License text: {', '.join(f'[{number}]' for number in unique)}"


def notices(
    binaries: Sequence[Binary],
    targets: Sequence[str],
    crates: Iterable[Crate],
    reviewed: Sequence[ReviewedText],
    sysroot: Path,
) -> str:
    """The notices file. Reports every crate without a license text at once."""
    texts = Texts()
    entries = []
    problems = []
    for crate in crates:
        try:
            numbers = [texts.add(text) for text in license_texts(crate, reviewed)]
        except NoticesError as error:
            problems.append(str(error))
            continue
        entries.append(
            f"{crate.key}\nLicense: {crate.license}\nSource: {crate.url}\n{_references(numbers)}\n"
        )
    if problems:
        raise NoticesError("\n".join(problems))
    names = ", ".join(binary.label for binary in binaries)
    header = (
        f"{_RULE}\nThird-party notices: Rust programs ({names})\n{_RULE}\n\n"
        "These programs contain the Rust crates listed below and the Rust standard\n"
        "library. The numbers refer to the license texts at the end. Some texts cover\n"
        "parts of a crate that are not compiled into the programs.\n\n"
        f"Platforms: {', '.join(targets)}\n"
    )
    return "\n".join([header, *entries, standard_library(sysroot, texts), texts.render()])


def main(argv: list[str] | None = None, run: Run = run_command) -> int:
    labels = {binary.label: binary for binary in Binary}
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--binary", action="append", choices=sorted(labels), required=True)
    parser.add_argument("--target", action="append", required=True, help="Rust target triple")
    output = parser.add_mutually_exclusive_group(required=True)
    output.add_argument("--out", type=Path, help="write the notices to this file")
    output.add_argument("--append-to", type=Path, help="add the notices to this existing file")
    args = parser.parse_args(argv)
    binaries = [labels[label] for label in args.binary]
    try:
        if args.append_to is not None and not args.append_to.is_file():
            raise NoticesError(f"{args.append_to} does not exist, so nothing can be added to it")
        text = notices(
            binaries,
            args.target,
            shipped_crates(binaries, args.target, run),
            load_reviewed_texts(),
            Path(run(["rustc", "--print", "sysroot"]).strip()),
        )
    except NoticesError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    if args.out is not None:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(text, encoding="utf-8", newline="\n")
    if args.append_to is not None:
        with args.append_to.open("a", encoding="utf-8", newline="\n") as existing:
            existing.write(f"\n{text}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
