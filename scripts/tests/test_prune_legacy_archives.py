# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr

"""Tests for scripts/prune_legacy_archives.py, using only the standard library.

python3 -m unittest discover -s scripts/tests
"""

import contextlib
import importlib.util
import io
import json
import sys
import threading
import unittest
import urllib.parse
from datetime import UTC, datetime, timedelta
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parents[2]
_SPEC = importlib.util.spec_from_file_location(
    "prune_legacy_archives", REPO_ROOT / "scripts" / "prune_legacy_archives.py"
)
assert _SPEC is not None
assert _SPEC.loader is not None
pla = importlib.util.module_from_spec(_SPEC)
# dataclasses looks its module up while the script loads.
sys.modules[_SPEC.name] = pla
_SPEC.loader.exec_module(pla)

NOW = datetime(2026, 12, 21, 12, tzinfo=UTC)


def schedule(schedule_id: int = 1, hosts: tuple[str, ...] = ("web",), **changes: Any) -> dict:
    return {
        "id": schedule_id,
        "schedule_type": "backup",
        "enabled": True,
        "target_hostnames": list(hosts),
        "keep_hourly": 0,
        "keep_daily": 3,
        "keep_weekly": 0,
        "keep_monthly": 0,
        "keep_yearly": 0,
        **changes,
    }


def entry(
    name: str, host: str = "web", recorded: int | None = 1, domain: str | None = None
) -> dict:
    fields = {"name": name, "agent_hostname": host, "agent_domain": domain}
    return fields if recorded is None else {**fields, "schedule_id": recorded}


def days(prefix: str, first: str, count: int) -> list[str]:
    start = datetime.fromisoformat(first)
    return [f"{prefix}-{start + timedelta(days=n):%Y-%m-%dT%H:%M:%S}" for n in range(count)]


def names(archives: list) -> list[str]:
    return sorted(archive.name for archive in archives)


def plan_of(entries: list[dict], *schedules: dict, **options: Any) -> Any:
    return pla.make_plan(entries, {s["id"]: s for s in schedules}, NOW, **options)


class ParseArchive(unittest.TestCase):
    def test_tells_old_names_from_new_ones(self) -> None:
        assert pla.parse_archive(entry("web-2026-01-02T03:04:05")).is_legacy
        new = pla.parse_archive(entry("web-s12-2026-01-02T03:04:05"))
        assert new.named_schedule == 12

    def test_a_host_named_like_a_schedule_is_not_mistaken_for_one(self) -> None:
        name = "web-s1-2026-01-02T03:04:05"
        assert pla.parse_archive(entry(name, host="web-s1")).is_legacy
        assert not pla.parse_archive(entry(name, host="web")).is_legacy

    def test_leaves_every_other_name_alone(self) -> None:
        for name in (
            "db-2026-01-02T03:04:05",
            "web-db-2026-01-02T03:04:05",
            "web-2026-01-02",
            "web-2026-01-02T03:04:05.checkpoint",
            "web-2026-13-02T03:04:05",
            "web-s-2026-01-02T03:04:05",
            "before-upgrade",
        ):
            with self.subTest(name=name):
                assert pla.parse_archive(entry(name)) is None
        assert pla.parse_archive({"name": "web-2026-01-02T03:04:05"}) is None


class MakePlan(unittest.TestCase):
    def test_new_archives_push_old_ones_out_of_the_retention(self) -> None:
        old = days("web", "2026-12-01T02:00:00", 4)
        new = days("web-s1", "2026-12-05T02:00:00", 2)
        plan = plan_of([entry(n) for n in old + new], schedule())
        assert names(plan.keep) == old[-1:]
        assert names(plan.delete) == old[:-1]

    def test_history_the_new_archives_do_not_reach_yet_is_kept(self) -> None:
        old = ["web-2026-09-30T02:00:00", "web-2026-10-31T02:00:00", "web-2026-11-30T02:00:00"]
        new = days("web-s1", "2026-12-01T02:00:00", 20)
        monthly = schedule(keep_monthly=6)
        plan = plan_of([entry(n) for n in old + new], monthly)
        assert names(plan.keep) == old
        assert plan.delete == []

    def test_another_schedules_archives_do_not_replace_old_ones(self) -> None:
        old = days("web", "2026-01-01T02:00:00", 3)
        new = days("web-s2", "2026-12-01T02:00:00", 9)
        entries = [entry(n) for n in old] + [entry(n, recorded=2) for n in new]
        plan = plan_of(entries, schedule(1), schedule(2))
        assert names(plan.keep) == old
        assert plan.delete == []

    def test_an_unrecorded_schedule_is_only_assumed_when_there_is_one(self) -> None:
        old = days("web", "2026-01-01T02:00:00", 3)
        new = days("web-s1", "2026-12-01T02:00:00", 9)
        entries = [entry(n, recorded=None) for n in old + new]
        assert names(plan_of(entries, schedule()).delete) == old
        both = plan_of(entries, schedule(1), schedule(2))
        assert both.delete == []
        assert names([a for a, _ in both.held]) == old

    def test_two_agents_of_one_hostname_are_not_mixed_up(self) -> None:
        old = days("web", "2026-01-01T02:00:00", 3)
        new = days("web-s1", "2026-12-01T02:00:00", 9)
        entries = [entry(n, recorded=None, domain="a") for n in old]
        entries += [entry(n, domain="b") for n in new]
        plan = plan_of(entries, schedule())
        assert plan.delete == []
        assert len(plan.held) == 3

    def test_holds_old_archives_without_a_usable_retention(self) -> None:
        entries = [entry(n) for n in days("web", "2026-01-01T02:00:00", 9)]
        for unusable in (
            schedule(7),
            schedule(enabled=False),
            schedule(keep_daily=0),
            schedule(schedule_type="check"),
        ):
            with self.subTest(schedule=unusable):
                plan = plan_of(entries, unusable)
                assert plan.delete == []
                assert len(plan.held) == 9

    def test_held_archives_go_by_age_on_request_but_never_the_newest(self) -> None:
        old = ["web-2026-01-01T02:00:00", "web-2026-12-20T02:00:00"]
        plan = plan_of([entry(n) for n in old], held_older_than=30)
        assert names(plan.delete) == old[:1]
        assert names([a for a, _ in plan.held]) == old[1:]
        lone = plan_of([entry(old[0])], held_older_than=30)
        assert lone.delete == []
        assert names(lone.keep) == old[:1]

    def test_only_old_names_are_ever_deleted(self) -> None:
        new = days("web-s1", "2026-01-01T02:00:00", 30)
        plan = plan_of([entry(n) for n in [*new, "manual"]], schedule(), held_older_than=1)
        assert plan.delete == []
        assert plan.unrecognised == ["manual"]


class KeptByRetention(unittest.TestCase):
    def test_buckets_do_not_count_an_archive_twice_and_keep_the_oldest(self) -> None:
        # Checked against `borg prune --dry-run --list` of borg 1.2.8.
        archives = [pla.parse_archive(entry(n)) for n in days("web", "2026-01-01T02:00:00", 40)]
        kept = pla.kept_by_retention(archives, schedule(keep_daily=2, keep_monthly=3))
        assert sorted(kept) == [
            "web-2026-01-01T02:00:00",
            "web-2026-01-31T02:00:00",
            "web-2026-02-08T02:00:00",
            "web-2026-02-09T02:00:00",
        ]


class FakeServer(ThreadingHTTPServer):
    """The endpoints the script uses, over one repository."""

    daemon_threads = True

    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), FakeHandler)
        self.entries: list[dict] = []
        self.tags: dict[str, list[dict]] = {}
        self.tags_after_deletion: dict[str, list[dict]] = {}
        self.deleted: list[str] = []
        self.append_only = False
        self.deletion_fails = False
        self.tags_forbidden = False
        self.rate_limited = 0
        self.redirect = False


class FakeHandler(BaseHTTPRequestHandler):
    server: FakeServer

    def log_message(self, *_args: Any) -> None:
        pass

    def reply(self, status: int, body: Any) -> None:
        payload = json.dumps(body).encode()
        self.send_response(status)
        if status == 302:
            self.send_header("Location", "/elsewhere")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def do_GET(self) -> None:
        path = [urllib.parse.unquote(part) for part in self.path.split("/")[2:]]
        if self.headers["Authorization"] != "Bearer secret":
            self.reply(401, "unauthorized")
        elif self.server.redirect:
            self.reply(302, "")
        elif path == ["repos"]:
            self.reply(200, [{"id": 5, "name": "offsite"}])
        elif path == ["repos", "5"]:
            self.reply(200, {"id": 5, "current_op": None})
        elif path == ["repos", "5", "schedules"]:
            self.reply(200, [schedule()])
        elif path == ["repos", "5", "archives"]:
            self.reply(200, self.server.entries)
        elif path[-1] == "tags" and self.server.tags_forbidden:
            self.reply(403, "forbidden")
        elif path[-1] == "tags":
            self.reply(200, self.server.tags.get(path[3], []))
        else:
            self.reply(404, "not found")

    def do_DELETE(self) -> None:
        if self.server.rate_limited:
            self.server.rate_limited -= 1
            self.reply(429, "too many requests")
            return
        name = urllib.parse.unquote(self.path.split("/")[-1])
        self.server.deleted.append(name)
        self.server.tags.update(self.server.tags_after_deletion)
        if not self.server.append_only and not self.server.deletion_fails:
            self.server.entries = [e for e in self.server.entries if e["name"] != name]
        self.reply(202, {"archive_name": name, "queued": self.server.append_only})


class Run(unittest.TestCase):
    OLD = days("web", "2026-01-01T02:00:00", 3)
    NEW = days("web-s1", "2026-12-01T02:00:00", 9)

    def setUp(self) -> None:
        self.server = FakeServer()
        self.server.entries = [entry(n) for n in self.OLD + self.NEW]
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        sleep = mock.patch.object(pla.Api.__init__, "__defaults__", (lambda _secs: None,))
        sleep.start()
        self.addCleanup(sleep.stop)

    def run_script(self, *args: str, token: str = "secret", answer: str = "") -> tuple[int, str]:
        output = io.StringIO()
        url = f"http://127.0.0.1:{self.server.server_port}"
        with (
            mock.patch.dict("os.environ", {"ASSIMILATE_TOKEN": token, "no_proxy": "*"}),
            mock.patch("builtins.input", return_value=answer),
            contextlib.redirect_stdout(output),
            contextlib.redirect_stderr(output),
        ):
            try:
                code = pla.main([url, *args])
            except SystemExit as error:
                code = int(error.code or 0)
        return code, output.getvalue()

    def test_deletes_nothing_unless_told_to(self) -> None:
        code, output = self.run_script()
        assert (code, self.server.deleted) == (0, [])
        assert "would delete 3 archives" in output

    def test_apply_needs_a_repository_and_the_right_answer(self) -> None:
        code, output = self.run_script("--apply")
        assert (code, self.server.deleted) == (2, [])
        assert "--apply needs --repo or --all-repos" in output
        code, _ = self.run_script("--apply", "--repo", "offsite", answer="yes")
        assert (code, self.server.deleted) == (1, [])
        code, _ = self.run_script("--apply", "--repo", "offsite", answer="3")
        assert (code, self.server.deleted) == (0, self.OLD)
        assert [e["name"] for e in self.server.entries] == self.NEW

    def test_an_unknown_repository_is_refused(self) -> None:
        code, output = self.run_script("--repo", "offsit")
        assert code == 1
        assert "0 repositories are named 'offsit'" in output

    def test_tagged_archives_are_held(self) -> None:
        self.server.tags = {self.OLD[0]: [{"tag": "keep"}]}
        code, output = self.run_script("--apply", "--all-repos", "--yes")
        assert (code, self.server.deleted) == (0, self.OLD[1:])
        assert "it is tagged keep" in output

    def test_an_archive_tagged_during_the_run_is_kept(self) -> None:
        self.server.tags_after_deletion = {self.OLD[1]: [{"tag": "keep"}]}
        code, output = self.run_script("--apply", "--all-repos", "--yes")
        assert (code, self.server.deleted) == (0, [self.OLD[0], self.OLD[2]])
        assert f"skipped {self.OLD[1]}" in output

    def test_unreadable_tags_stop_the_run_unless_ignored(self) -> None:
        self.server.tags_forbidden = True
        code, output = self.run_script("--apply", "--all-repos", "--yes")
        assert (code, self.server.deleted) == (1, [])
        assert "--ignore-tags" in output
        code, _ = self.run_script("--apply", "--all-repos", "--yes", "--ignore-tags")
        assert (code, self.server.deleted) == (0, self.OLD)

    def test_append_only_repositories_queue_the_deletions(self) -> None:
        self.server.append_only = True
        code, output = self.run_script("--apply", "--all-repos", "--yes")
        assert (code, self.server.deleted) == (0, self.OLD)
        assert "queued for the next maintenance run" in output

    def test_stops_at_the_first_failed_deletion(self) -> None:
        self.server.deletion_fails = True
        code, output = self.run_script("--apply", "--all-repos", "--yes")
        assert (code, self.server.deleted) == (1, self.OLD[:1])
        assert "is still listed" in output

    def test_waits_out_the_rate_limit(self) -> None:
        self.server.rate_limited = 2
        code, _ = self.run_script("--apply", "--all-repos", "--yes")
        assert (code, self.server.deleted) == (0, self.OLD)

    def test_does_not_follow_a_redirect_with_the_token(self) -> None:
        self.server.redirect = True
        code, output = self.run_script()
        assert code == 1
        assert "HTTP 302" in output

    def test_needs_a_valid_token(self) -> None:
        for malformed in ("", "not a token", "two\nlines"):
            code, output = self.run_script(token=malformed)
            assert code == 2
            assert not malformed or malformed not in output
        code, output = self.run_script(token="wrong")
        assert code == 1
        assert "HTTP 401" in output


if __name__ == "__main__":
    unittest.main()
