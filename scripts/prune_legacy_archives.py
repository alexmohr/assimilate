#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr

"""Delete the archives named before archive names carried a schedule id.

Old archives are named <host>-<timestamp>, newer ones
<host>-s<schedule id>-<timestamp>. borg prune treats the two as separate
histories, and its keep counts never expire the last archives of a history
that no longer grows. This script applies each schedule's own retention to its
old and new archives together, as borg would have without the renaming, and
deletes the old archives that retention does not keep.

It talks to the Assimilate server only, so the server takes the repository
lock, handles append-only repositories and records each deletion in the audit
log. Nothing is deleted without --apply. Archives with a newer name are never
deleted.

    export ASSIMILATE_TOKEN=...
    python3 scripts/prune_legacy_archives.py https://backup.example.com
    python3 scripts/prune_legacy_archives.py https://backup.example.com --repo offsite --apply
"""

import argparse
import json
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import Counter, defaultdict
from collections.abc import Callable, Iterable
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from typing import Any

TIMESTAMP_FORMAT = "%Y-%m-%dT%H:%M:%S"
# What follows "<host>-" in a name the agent gave an archive.
NAME_REST = re.compile(
    r"(?:s(?P<schedule>[0-9]+)-)?(?P<time>[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2})"
)
# borg's buckets, in the order it fills them.
KEEP_PERIODS = (
    ("keep_hourly", "%Y-%m-%d %H"),
    ("keep_daily", "%Y-%m-%d"),
    ("keep_weekly", "%G-%V"),
    ("keep_monthly", "%Y-%m"),
    ("keep_yearly", "%Y"),
)
REQUEST_TIMEOUT_SECS = 60
POLL_SECS = 2
# How long an archive may stay listed while the server reports no operation on
# the repository before its deletion counts as failed. Longer than the 60
# seconds the server waits for borg's lock.
IDLE_LIMIT_SECS = 180
RATE_LIMIT_WAIT_SECS = 15
RATE_LIMIT_TRIES = 10


class CleanupError(Exception):
    """A problem that stops the run; its text is shown to the user."""


class ApiFailure(CleanupError):
    """The server refused a request."""

    def __init__(self, status: int, message: str) -> None:
        super().__init__(message)
        self.status = status


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """Refuses redirects, which would send the token on to another address."""

    def redirect_request(self, *_args: Any) -> None:
        return None


class Api:
    def __init__(self, base_url: str, token: str, sleep: Callable[[float], None] = time.sleep):
        self.base_url = base_url.rstrip("/")
        self.token = token
        self.sleep = sleep
        self.opener = urllib.request.build_opener(NoRedirect)

    def request(self, method: str, *path: object) -> Any:
        url = f"{self.base_url}/api/" + "/".join(
            urllib.parse.quote(str(part), safe="") for part in path
        )
        for _ in range(RATE_LIMIT_TRIES):
            request = urllib.request.Request(
                url, method=method, headers={"Authorization": f"Bearer {self.token}"}
            )
            try:
                with self.opener.open(request, timeout=REQUEST_TIMEOUT_SECS) as response:
                    return json.load(response)
            except urllib.error.HTTPError as error:
                if error.code == 429:
                    self.sleep(RATE_LIMIT_WAIT_SECS)
                    continue
                detail = error.read(500).decode(errors="replace")
                raise ApiFailure(
                    error.code, f"{method} {url}: HTTP {error.code} {detail}"
                ) from error
            except (OSError, ValueError) as error:
                raise CleanupError(f"{method} {url}: {error}") from error
        raise CleanupError(f"{method} {url}: still rate limited after {RATE_LIMIT_TRIES} tries")


@dataclass(frozen=True)
class Archive:
    name: str
    host: tuple[str, str]
    time: datetime
    # The id in the name; None for an old name.
    named_schedule: int | None
    # The schedule the server recorded for the run that wrote it.
    recorded_schedule: int | None

    @property
    def is_legacy(self) -> bool:
        return self.named_schedule is None


@dataclass
class Plan:
    delete: list[Archive] = field(default_factory=list)
    keep: list[Archive] = field(default_factory=list)
    # Old archives left alone because no retention can be applied to them.
    held: list[tuple[Archive, str]] = field(default_factory=list)
    unrecognised: list[str] = field(default_factory=list)


def parse_archive(entry: dict[str, Any]) -> Archive | None:
    """The archive, or None when its own host's agent did not name it.

    The name has to start with the hostname the server recorded, because the
    name alone is ambiguous: web-s1-2026-... is an old archive of web-s1 or a
    new one of web.
    """
    hostname = entry.get("agent_hostname") or ""
    name = entry["name"]
    if not hostname or not name.casefold().startswith(f"{hostname}-".casefold()):
        return None
    match = NAME_REST.fullmatch(name[len(hostname) + 1 :])
    if match is None:
        return None
    try:
        written = datetime.strptime(match["time"], TIMESTAMP_FORMAT).replace(tzinfo=UTC)
    except ValueError:
        return None
    return Archive(
        name=name,
        host=(hostname.casefold(), (entry.get("agent_domain") or "").casefold()),
        time=written,
        named_schedule=int(match["schedule"]) if match["schedule"] else None,
        recorded_schedule=entry.get("schedule_id"),
    )


def kept_by_retention(archives: Iterable[Archive], schedule: dict[str, Any]) -> set[str]:
    """The names `borg prune` would keep with the schedule's retention."""
    newest_first = sorted(archives, key=lambda a: a.time, reverse=True)
    kept: set[str] = set()
    for setting, period_format in KEEP_PERIODS:
        wanted = max(schedule[setting], 0)
        if wanted == 0:
            continue
        count = 0
        last_period = None
        for archive in newest_first:
            period = archive.time.strftime(period_format)
            if period == last_period:
                continue
            last_period = period
            if archive.name not in kept:
                kept.add(archive.name)
                count += 1
                if count == wanted:
                    break
        # borg keeps the oldest archive while a bucket is not full yet.
        if count < wanted and newest_first:
            kept.add(newest_first[-1].name)
    return kept


def held_reason(schedule: dict[str, Any] | None) -> str | None:
    """Why a schedule's retention cannot be applied, or None when it can."""
    if schedule is None:
        return "its schedule no longer writes to this repository"
    if schedule["schedule_type"] != "backup" or not schedule["enabled"]:
        return "its schedule is disabled"
    if not any(schedule[setting] > 0 for setting, _ in KEEP_PERIODS):
        return "its schedule has no retention"
    return None


def sole_schedule(
    archives: list[Archive], schedules: dict[int, dict[str, Any]], host_is_unique: bool
) -> int | None:
    """The one schedule that ever backed this host up here, if there is only one."""
    if not archives or not host_is_unique:
        return None
    hostname = archives[0].host[0]
    seen = {a.named_schedule for a in archives} | {a.recorded_schedule for a in archives}
    seen |= {
        schedule["id"]
        for schedule in schedules.values()
        if schedule["schedule_type"] == "backup"
        and hostname in {target.casefold() for target in schedule["target_hostnames"]}
    }
    seen.discard(None)
    return seen.pop() if len(seen) == 1 else None


def make_plan(
    entries: list[dict[str, Any]],
    schedules: dict[int, dict[str, Any]],
    now: datetime,
    held_older_than: int | None = None,
) -> Plan:
    """Sorts a repository's old archives into deleted, kept and held ones.

    `schedules` are the ones that write to the repository, by id.
    """
    plan = Plan()
    by_host: dict[tuple[str, str], list[Archive]] = defaultdict(list)
    for entry in entries:
        archive = parse_archive(entry)
        if archive is None:
            plan.unrecognised.append(entry["name"])
        else:
            by_host[archive.host].append(archive)

    hosts_named = Counter(hostname for hostname, _domain in by_host)
    for (hostname, _domain), archives in by_host.items():
        only = sole_schedule(archives, schedules, hosts_named[hostname] == 1)
        histories: dict[int | None, list[Archive]] = defaultdict(list)
        for archive in archives:
            owner = archive.named_schedule
            if owner is None:
                owner = archive.recorded_schedule
            if owner is None:
                owner = only
            histories[owner].append(archive)

        for schedule_id, history in histories.items():
            legacy = [a for a in history if a.is_legacy]
            if schedule_id is None:
                reason = "the schedule that wrote it is not known"
            else:
                reason = held_reason(schedules.get(schedule_id))
            if reason is None:
                kept = kept_by_retention(history, schedules[schedule_id])
                plan.keep += [a for a in legacy if a.name in kept]
                plan.delete += [a for a in legacy if a.name not in kept]
                continue
            for archive in legacy:
                if held_older_than is not None and archive.time < now - timedelta(
                    days=held_older_than
                ):
                    plan.delete.append(archive)
                else:
                    plan.held.append((archive, reason))

    # Whatever the retention says, a host keeps its newest archive.
    newest = {max(archives, key=lambda a: a.time).name for archives in by_host.values()}
    plan.keep += [a for a in plan.delete if a.name in newest]
    plan.delete = sorted(
        (a for a in plan.delete if a.name not in newest), key=lambda a: (a.host, a.time)
    )
    return plan


def hold_tagged(api: Api, repo_id: int, plan: Plan) -> None:
    """Moves archives someone tagged out of the deletions."""
    untagged = []
    for archive in plan.delete:
        try:
            tags = api.request("GET", "repos", repo_id, "archives", archive.name, "tags")
        except ApiFailure as error:
            if error.status != 403:
                raise
            raise CleanupError(
                "the token may not read archive tags, so tagged archives cannot be protected: "
                "use one with Manage Tags, or pass --ignore-tags"
            ) from error
        if tags:
            names = ", ".join(tag["tag"] for tag in tags)
            plan.held.append((archive, f"it is tagged {names}"))
        else:
            untagged.append(archive)
    plan.delete = untagged


def load_plan(api: Api, repo_id: int, held_older_than: int | None) -> Plan:
    schedules = {s["id"]: s for s in api.request("GET", "repos", repo_id, "schedules")}
    entries = api.request("GET", "repos", repo_id, "archives")
    return make_plan(entries, schedules, datetime.now(UTC), held_older_than)


def print_plan(repo_name: str, plan: Plan) -> None:
    print(f"\n{repo_name}")
    for archive in plan.delete:
        print(f"  delete  {archive.name}")
    for archive in sorted(plan.keep, key=lambda a: (a.host, a.time)):
        print(f"  keep    {archive.name}")
    for archive, reason in plan.held:
        print(f"  held    {archive.name}  ({reason})")
    print(
        f"  {len(plan.delete)} to delete, {len(plan.keep)} kept by retention, "
        f"{len(plan.held)} held, {len(plan.unrecognised)} with another name left alone"
    )


def wait_until_deleted(api: Api, repo_id: int, name: str) -> None:
    """Returns once the server has deleted the archive and finished compacting."""
    idle = 0
    while True:
        busy = api.request("GET", "repos", repo_id).get("current_op") is not None
        listed = {entry["name"] for entry in api.request("GET", "repos", repo_id, "archives")}
        if name not in listed and not busy:
            return
        idle = 0 if busy else idle + POLL_SECS
        if idle >= IDLE_LIMIT_SECS:
            raise CleanupError(
                f"{name} is still listed although the server is no longer working on the "
                "repository; the Activity log says why the deletion failed"
            )
        api.sleep(POLL_SECS)


def delete_archives(
    api: Api, repo_id: int, plan: Plan, held_older_than: int | None, ignore_tags: bool
) -> int:
    """Deletes one archive at a time and stops at the first failure."""
    done = 0
    for position, archive in enumerate(plan.delete, start=1):
        # Deleting takes a while, and backups go on: look again each time.
        current = load_plan(api, repo_id, held_older_than)
        current.delete = [a for a in current.delete if a.name == archive.name]
        if not ignore_tags:
            hold_tagged(api, repo_id, current)
        if not current.delete:
            print(f"  skipped {archive.name}: no longer up for deletion")
            continue
        response = api.request("DELETE", "repos", repo_id, "archives", archive.name)
        if response["queued"]:
            outcome = "queued for the next maintenance run"
        else:
            wait_until_deleted(api, repo_id, archive.name)
            outcome = "deleted"
        done += 1
        print(f"  [{position}/{len(plan.delete)}] {archive.name} {outcome}", flush=True)
    return done


def select_repos(repos: list[dict[str, Any]], names: list[str]) -> list[dict[str, Any]]:
    if not names:
        return repos
    selected = []
    for name in dict.fromkeys(names):
        matches = [repo for repo in repos if repo["name"] == name]
        if len(matches) != 1:
            raise CleanupError(f"{len(matches)} repositories are named {name!r}, expected one")
        selected += matches
    return selected


def positive_days(text: str) -> int:
    days = int(text)
    if not 1 <= days <= 36500:
        raise argparse.ArgumentTypeError("must be between 1 and 36500")
    return days


def parse_args(argv: list[str] | None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Delete archives named before archive names carried a schedule id, as far as "
        "their schedule's retention does not keep them. Only lists them without --apply. "
        "Reads the API token from ASSIMILATE_TOKEN."
    )
    parser.add_argument("url", help="address of the Assimilate server")
    parser.add_argument("--repo", action="append", default=[], help="only this one; repeatable")
    parser.add_argument("--all-repos", action="store_true", help="apply to every repository")
    parser.add_argument("--apply", action="store_true", help="delete, after asking")
    parser.add_argument("--yes", action="store_true", help="do not ask")
    parser.add_argument(
        "--held-older-than",
        type=positive_days,
        metavar="DAYS",
        help="also delete old archives no retention applies to, once older than this",
    )
    parser.add_argument(
        "--ignore-tags", action="store_true", help="delete archives even if they are tagged"
    )
    args = parser.parse_args(argv)
    if args.repo and args.all_repos:
        parser.error("--repo and --all-repos exclude each other")
    if args.apply and not (args.repo or args.all_repos):
        parser.error("--apply needs --repo or --all-repos")
    return args


def run(args: argparse.Namespace, api: Api) -> None:
    plans = []
    for repo in select_repos(api.request("GET", "repos"), args.repo):
        plan = load_plan(api, repo["id"], args.held_older_than)
        if not args.ignore_tags:
            hold_tagged(api, repo["id"], plan)
        print_plan(repo["name"], plan)
        plans.append((repo, plan))

    total = sum(len(plan.delete) for _, plan in plans)
    if not args.apply:
        print(f"\nDry run: nothing was deleted. --apply would delete {total} archives.")
        return
    if total == 0:
        print("\nNothing to delete.")
        return
    if not args.yes:
        answer = input(f"\nThis cannot be undone. Type {total} to delete {total} archives: ")
        if answer.strip() != str(total):
            raise CleanupError("not confirmed, nothing was deleted")

    done = 0
    for repo, plan in plans:
        if plan.delete:
            print(f"\n{repo['name']}")
            done += delete_archives(api, repo["id"], plan, args.held_older_than, args.ignore_tags)
    print(f"\n{done} of {total} archives deleted or queued.")


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    token = os.environ.get("ASSIMILATE_TOKEN", "").strip()
    # http.client puts a header value it refuses into its error message, and
    # the token must not end up on the screen.
    if not re.fullmatch(r"[!-~]+", token):
        print("error: ASSIMILATE_TOKEN is not set to an API token", file=sys.stderr)
        return 2
    try:
        run(args, Api(args.url, token))
    except (CleanupError, EOFError) as error:
        print(f"error: {error or 'no answer, nothing was deleted'}", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        print("\nInterrupted. A deletion already sent to the server still runs.", file=sys.stderr)
        return 130
    return 0


if __name__ == "__main__":
    sys.exit(main())
