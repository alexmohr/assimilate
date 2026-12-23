# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr

"""Tests for docker-entrypoint.sh with a real ssh-agent, outside Docker.

python3 -m unittest discover -s scripts/tests

Needs ssh-agent, ssh-add and ssh-keygen. Only what exists solely in the image is
replaced: gosu, the assimilate user and the server binary.
"""

import contextlib
import os
import signal
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SOCKET_IN_IMAGE = "/tmp/ssh-agent.sock"

# In place of the server, records the agent it was given and the keys in it.
GOSU = """#!/bin/sh
shift
if [ "$1" = /app/server ]; then
    echo "$SSH_AGENT_PID" > "$TEST_DIR/agent-pid"
    echo "$SSH_AUTH_SOCK" > "$TEST_DIR/server-started"
    exec ssh-add -L >> "$TEST_DIR/server-started"
fi
exec "$@"
"""


class EntrypointTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.started = self.dir / "server-started"
        self.keys = self.dir / "keys"
        self.keys.mkdir()
        bin_dir = self.dir / "bin"
        bin_dir.mkdir()
        for name, body in (("gosu", GOSU), ("chown", "#!/bin/sh\n")):
            stub = bin_dir / name
            stub.write_text(body)
            stub.chmod(0o755)
        self.env = {
            **os.environ,
            "PATH": f"{bin_dir}:{os.environ['PATH']}",
            "SSH_KEY_DIR": str(self.keys),
            "TEST_DIR": str(self.dir),
        }

    def run_entrypoint(self, socket: Path) -> subprocess.CompletedProcess[str]:
        """Runs the entrypoint with its socket moved out of the host's /tmp."""
        source = (REPO_ROOT / "docker-entrypoint.sh").read_text()
        assert SOCKET_IN_IMAGE in source
        script = self.dir / "docker-entrypoint.sh"
        script.write_text(source.replace(SOCKET_IN_IMAGE, str(socket)))
        self.started.unlink(missing_ok=True)
        return subprocess.run(
            ["sh", str(script)], env=self.env, capture_output=True, text=True, timeout=30
        )

    def assert_server_got_key(self, result: subprocess.CompletedProcess[str], socket: Path) -> int:
        """Checks the server's agent, and returns the pid of that agent."""
        assert result.returncode == 0, result.stderr
        pid = int((self.dir / "agent-pid").read_text())
        self.addCleanup(self.kill, pid)
        public_key = (self.keys / "id_ed25519.pub").read_text()
        assert self.started.read_text() == f"{socket}\n{public_key}"
        return pid

    @staticmethod
    def kill(pid: int) -> None:
        with contextlib.suppress(ProcessLookupError):
            os.kill(pid, signal.SIGKILL)

    def test_starts_again_after_the_agent_was_killed(self) -> None:
        socket = self.dir / "agent.sock"
        pid = self.assert_server_got_key(self.run_entrypoint(socket), socket)

        self.kill(pid)
        # The kill is asynchronous: wait until nothing listens any more.
        probe = {**self.env, "SSH_AUTH_SOCK": str(socket)}
        for _ in range(100):
            # ssh-add exits with 2 when it cannot reach the agent.
            if subprocess.run(["ssh-add", "-l"], env=probe, capture_output=True).returncode == 2:
                break
            time.sleep(0.05)
        else:
            self.fail("the killed ssh-agent still answers")
        assert socket.is_socket(), "a killed ssh-agent leaves its socket behind"

        self.assert_server_got_key(self.run_entrypoint(socket), socket)

    def test_stops_with_an_error_when_the_agent_does_not_start(self) -> None:
        result = self.run_entrypoint(self.dir / "missing" / "agent.sock")

        assert result.returncode != 0
        assert "ERROR: could not start ssh-agent" in result.stderr
        assert not self.started.exists()


if __name__ == "__main__":
    unittest.main()
