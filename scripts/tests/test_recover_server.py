# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr

"""Tests for scripts/recover-server.sh, with a stand-in for docker.

python3 -m unittest discover -s scripts/tests
"""

import os
import re
import shutil
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "recover-server.sh"
PASSPHRASE = "correct horse battery"
SECRET = "0123456789abcdef" * 4

# Notes each call and what it was given, and answers like the server would.
FAKE_DOCKER = """#!/bin/sh
echo "$*" >> "$CALLS"
echo "$ASSIMILATE_RECOVERY_PASSPHRASE" >> "$CALLS.passphrases"
case "$*" in
*recovery-secret*)
    [ -n "$ASSIMILATE_SECRET_KEY" ] || exit 1
    cat >> "$CALLS.kits"
    printf '%s\\n' "$FAKE_SECRET" ;;
*" recover"*) cat >> "$CALLS.kits"; exit "${FAKE_RECOVER_EXIT:-0}" ;;
esac
"""


class RecoverServerTest(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        (self.root / "scripts").mkdir()
        (self.root / "bin").mkdir()
        self.script = self.root / "scripts" / SCRIPT.name
        shutil.copy(SCRIPT, self.script)
        docker = self.root / "bin" / "docker"
        docker.write_text(FAKE_DOCKER)
        docker.chmod(0o755)
        self.kit = self.root / "kit.json"
        self.kit.write_text("the kit")
        self.env_file = self.root / ".env"
        self.calls = self.root / "calls"

    def recover(
        self, *arguments: str, answers: str = f"{PASSPHRASE}\n\n", **env: str
    ) -> subprocess.CompletedProcess[str]:
        environment = {
            "PATH": f"{self.root / 'bin'}:{os.environ['PATH']}",
            "CALLS": str(self.calls),
            "FAKE_SECRET": SECRET,
            **env,
        }
        return subprocess.run(
            [self.script, *arguments],
            env=environment,
            input=answers,
            capture_output=True,
            text=True,
            check=False,
        )

    def env_lines(self) -> list[str]:
        return self.env_file.read_text().splitlines()

    def test_a_fresh_checkout_gets_its_settings_and_its_server(self) -> None:
        result = self.recover(str(self.kit), "--repository", "offsite")

        assert result.returncode == 0, result.stderr
        calls = self.calls.read_text().splitlines()
        assert len(calls) == 4
        assert "recovery-secret" in calls[0]
        assert "server --version" in calls[1]
        assert calls[2].endswith("server recover --repository offsite")
        assert calls[3] == "compose up -d"
        assert (self.root / "calls.kits").read_text() == "the kit" * 2

        assert f"ASSIMILATE_SECRET_KEY='{SECRET}'" in self.env_lines()
        password = [line for line in self.env_lines() if line.startswith("POSTGRES_PASSWORD=")]
        assert re.search(r"^POSTGRES_PASSWORD=[0-9a-f]{48}$", password[0])
        assert stat.S_IMODE(self.env_file.stat().st_mode) == 0o600

    def test_the_passphrase_and_the_secret_are_not_shown(self) -> None:
        result = self.recover(str(self.kit))

        passphrases = (self.root / "calls.passphrases").read_text().splitlines()
        assert set(passphrases) == {PASSPHRASE}
        for text in (self.calls.read_text(), result.stdout, result.stderr):
            assert PASSPHRASE not in text
            assert SECRET not in text

    def test_existing_settings_stay(self) -> None:
        self.env_file.write_text("POSTGRES_PASSWORD=mine\nASSIMILATE_SECRET_KEY=\nRUST_LOG=info\n")

        assert self.recover(str(self.kit)).returncode == 0

        assert self.env_lines() == [
            "POSTGRES_PASSWORD=mine",
            "RUST_LOG=info",
            f"ASSIMILATE_SECRET_KEY='{SECRET}'",
        ]

    def test_another_secret_key_is_not_overwritten(self) -> None:
        self.env_file.write_text("ASSIMILATE_SECRET_KEY=other\n")

        result = self.recover(str(self.kit))

        assert result.returncode == 1
        assert "another ASSIMILATE_SECRET_KEY" in result.stderr
        assert "ASSIMILATE_SECRET_KEY=other" in self.env_lines()
        assert len(self.calls.read_text().splitlines()) == 1

    def test_a_failed_recovery_starts_no_server_and_can_be_repeated(self) -> None:
        assert self.recover(str(self.kit), FAKE_RECOVER_EXIT="3").returncode == 3
        assert "compose up -d" not in self.calls.read_text()
        before = self.env_lines()

        assert self.recover(str(self.kit)).returncode == 0
        assert self.env_lines() == before

    def test_a_secret_that_cannot_be_quoted_is_left_to_the_admin(self) -> None:
        result = self.recover(str(self.kit), FAKE_SECRET="it's" + SECRET)

        assert result.returncode == 1
        assert "by hand" in result.stderr

    def test_a_missing_kit_is_reported_before_anything_is_changed(self) -> None:
        for arguments, message in (([], "usage"), (["/nowhere"], "cannot read")):
            result = self.recover(*arguments)
            assert result.returncode == 1
            assert message in result.stderr
        assert not self.env_file.exists()


if __name__ == "__main__":
    unittest.main()
