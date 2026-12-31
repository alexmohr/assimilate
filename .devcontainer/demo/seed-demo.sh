#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
set -e

BASE_URL="http://localhost:8080"

login() {
    COOKIE=$(curl -sf -D - -X POST "$BASE_URL/api/auth/login" \
        -H "Content-Type: application/json" \
        -d '{"username":"admin","password":"admin"}' | grep -i set-cookie | head -1 | sed 's/.*: //' | cut -d';' -f1)
    AUTH_HEADER="Cookie: $COOKIE"
}

# The server allows each user 60 writes a minute, and this script makes about
# that many in its first minute. A write turned away with 429 is therefore
# waited out and sent again rather than ending the seed; anything else that
# is not a 2xx stops it, saying which call failed and why.
API_BODY=$(mktemp)
trap 'rm -f "$API_BODY"' EXIT
RATE_LIMIT_WAIT_SECS=10
RATE_LIMIT_ATTEMPTS=8

api() {
    METHOD="$1"; shift
    PATH_="$1"; shift
    for _attempt in $(seq 1 "$RATE_LIMIT_ATTEMPTS"); do
        if [ $# -gt 0 ]; then
            STATUS=$(curl -s -o "$API_BODY" -w '%{http_code}' -X "$METHOD" "$BASE_URL$PATH_" \
                -H "Content-Type: application/json" -H "$AUTH_HEADER" -d "$1")
        else
            STATUS=$(curl -s -o "$API_BODY" -w '%{http_code}' -X "$METHOD" "$BASE_URL$PATH_" -H "$AUTH_HEADER")
        fi
        case "$STATUS" in
            2??) cat "$API_BODY"; return 0 ;;
            429) sleep "$RATE_LIMIT_WAIT_SECS" ;;
            *) break ;;
        esac
    done
    echo "$METHOD $PATH_ failed with status $STATUS: $(cat "$API_BODY")" >&2
    return 22
}

# Triggers a repo sync, tolerating a 409 ("sync already in progress"). Repos
# with a sync_schedule are picked up immediately by the scheduler once
# configured (by design, so a never-synced repo starts syncing as soon as a
# schedule is set), so this explicit sync call can legitimately race with
# that scheduler-initiated sync. Either way the repo ends up syncing, which
# is all callers here actually need; wait_for_imports() below waits for
# whichever sync is in flight to finish. A 429 is waited out like api()'s.
sync_repo() {
    for _attempt in $(seq 1 "$RATE_LIMIT_ATTEMPTS"); do
        STATUS=$(curl -s -o /dev/null -w '%{http_code}' -X POST "$BASE_URL/api/repos/$1/sync" -H "$AUTH_HEADER")
        [ "$STATUS" = "429" ] || break
        sleep "$RATE_LIMIT_WAIT_SECS"
    done
    if [ "$STATUS" != "202" ] && [ "$STATUS" != "409" ]; then
        echo "sync request for repo $1 failed with status $STATUS" >&2
        exit 1
    fi
}

echo "==> Creating borg repositories on disk..."
for REPO_NAME in server-daily database-hourly media-weekly stale-report-repo offsite-imported server-self-backup; do
    REPO_DIR="/backup/repos/$REPO_NAME"
    if [ ! -d "$REPO_DIR" ]; then
        su -c "BORG_PASSPHRASE=demo-passphrase-123 borg init --encryption=repokey-blake2 $REPO_DIR" borg
    fi
done

# The append-only repository logs in as its own user, so that its login is the
# only one append-only is turned on for. Its archives follow in the
# append-only section below.
VAULT_DIR=/backup/vault/vault-offsite
rm -rf "$VAULT_DIR"
su -c "BORG_PASSPHRASE=demo-passphrase-123 borg init --encryption=repokey-blake2 $VAULT_DIR" borg-ao

# A second one with real archives, which media-store-01 writes. One of them
# vanishes at the end of this script.
VAULT_MEDIA_DIR=/backup/vault-media/vault-media
if [ ! -d "$VAULT_MEDIA_DIR" ]; then
    su -c "BORG_PASSPHRASE=demo-passphrase-123 borg init --encryption=repokey-blake2 $VAULT_MEDIA_DIR" borg-media
fi

echo "==> Cleaning up existing demo data (idempotent re-run)..."
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg <<'SQL' > /dev/null 2>&1
DELETE FROM append_only_logins WHERE ssh_user IN ('borg-ao','borg-media');
DELETE FROM repos WHERE name IN ('vault-offsite','vault-media','server-self-backup','trial-borg2');
DELETE FROM backup_reports WHERE agent_id IN (SELECT id FROM agents WHERE hostname IN ('web-server-01','db-server-01','media-store-01','old-webserver','legacy-db-prod'));
DELETE FROM schedules WHERE id IN (SELECT st.schedule_id FROM schedule_targets st JOIN agents c ON c.id = st.agent_id WHERE c.hostname IN ('web-server-01','db-server-01','media-store-01'));
DELETE FROM schedules WHERE name IN ('Stale nightly report', 'Edge proxy, two offsite copies');
DELETE FROM schedules WHERE name = 'Auto-disabled demo';
DELETE FROM schedules WHERE name = 'Missed backups warning demo';
DELETE FROM schedules WHERE name = 'Windows file server';
DELETE FROM ssh_tunnels WHERE agent_id IN (SELECT id FROM agents WHERE hostname IN ('web-server-01','db-server-01','media-store-01'));
DELETE FROM agent_hostname_patterns WHERE agent_id IN (SELECT id FROM agents WHERE hostname IN ('web-server-01','db-server-01','media-store-01'));
DELETE FROM agents WHERE hostname IN ('web-server-01','db-server-01','media-store-01','old-webserver','legacy-db-prod','unassigned-01','offline-due-01','disabled-only-01','stale-report-01','auto-disabled-01','edge-proxy','laptop-01','win-files-01');
DELETE FROM repo_quotas WHERE repo_id IN (SELECT id FROM repos WHERE name IN ('server-daily','database-hourly','media-weekly','stale-report-repo','offsite-imported','offsite-hetzner'));
DELETE FROM server_quotas WHERE ssh_host = 'localhost';
UPDATE machines SET location_id = NULL;
DELETE FROM locations;
DELETE FROM archive_tags WHERE repo_id IN (SELECT id FROM repos WHERE name IN ('server-daily','database-hourly','media-weekly','stale-report-repo','offsite-imported','offsite-hetzner'));
DELETE FROM notification_rules;
DELETE FROM notification_channels;
DELETE FROM repos WHERE name IN ('server-daily','database-hourly','media-weekly','stale-report-repo','offsite-imported','offsite-hetzner');
DELETE FROM dependency_hosts;
DELETE FROM repo_hosts h WHERE NOT EXISTS (SELECT 1 FROM repos r WHERE r.repo_host_id = h.id);
DELETE FROM system_events;
DELETE FROM audit_log;
DELETE FROM borgbase_account;
DELETE FROM oidc_provider;
DELETE FROM oidc_group_mappings;
DELETE FROM login_attempts;
DELETE FROM users WHERE username IN ('operator1','viewer1');
-- Reset admin password to 'admin' (bcrypt cost 10, pre-computed)
UPDATE users SET password_hash = '$2b$10$HvauZloS2N8QIfViDXmtp.rpWOawMeLdgWdBQQDHl3jD7Mhw7C3/e', must_change_password = false WHERE username = 'admin';
INSERT INTO users (username, password_hash, must_change_password)
VALUES ('admin', '$2b$10$HvauZloS2N8QIfViDXmtp.rpWOawMeLdgWdBQQDHl3jD7Mhw7C3/e', false)
ON CONFLICT (username) DO NOTHING;
INSERT INTO user_roles (user_id, role_id)
SELECT u.id, r.id FROM users u, roles r WHERE u.username = 'admin' AND r.name = 'admin'
ON CONFLICT DO NOTHING;
SQL

echo "==> Logging in..."
login

echo "==> Setting timezone to Europe/Berlin, configuring session idle timeout, borg query timeout and archive index retention, limiting concurrent jobs, and setting public_url for notification deep links..."
api PUT /api/system/settings '{"timezone":"Europe/Berlin","retention_days":7,"report_retention_days":365,"failed_report_retention_days":365,"system_event_retention_days":90,"notification_delivery_retention_days":30,"archive_index_retention_days":90,"borg_query_timeout_secs":600,"backup_stall_timeout_secs":3600,"dump_stall_timeout_secs":21600,"started_run_limit_hours":48,"max_concurrent_jobs":8,"session_idle_timeout_minutes":480,"public_url":"http://localhost:8080"}'

# No API token is seeded: the profile's empty token list is itself a
# documented state (e2e/settings.spec.ts), e2e/metrics.spec.ts creates the
# monitoring token it scrapes with, and e2e/restricted-token.spec.ts the
# restricted token, limited to server-daily, that it checks the scopes of.
echo "==> Enabling the Prometheus /metrics endpoint (192.0.2.0/24 may scrape without a token)..."
api PUT /api/system/metrics '{"enabled":true,"allowed_networks":["192.0.2.0/24"]}' > /dev/null

echo "==> Registering hosts for protected, unassigned, never-succeeded, and disabled-only coverage filters..."
# The agent Overview tab's verdict and per-repository rows need no seed data of
# their own; they read what the hosts below already have. web-server-01 backs
# up to two repositories (one row per repository), media-store-01 has a
# history with a failed and a warned run (the failed verdict with its View
# error jump), offline-due-01 is offline with a schedule coming due (the
# offline verdict), and unassigned-01 has never run (the neutral verdict).
WEB01_TOKEN=$(api POST "/api/agents" '{"hostname":"web-server-01","display_name":"Production Web Server"}' | jq -r '.token')
DB01_TOKEN=$(api POST "/api/agents" '{"hostname":"db-server-01","display_name":"Primary Database"}' | jq -r '.token')
# media-store-01's agent reports its hostname as MEDIA-STORE-01 (BORG_HOSTNAME
# in docker-compose.demo.yml): hostnames are compared without regard to case,
# so it still connects as this agent.
MEDIA_TOKEN=$(api POST "/api/agents" '{"hostname":"media-store-01","display_name":"Media Storage NAS"}' | jq -r '.token')
# The agent on this host cannot find borg (docs/agents.md#borg-not-installed):
# its container sets BORG_BINARY to a path that does not exist, so it connects
# and reports a missing borg. It has no schedules and no archives.
BUILD_TOKEN=$(api POST "/api/agents" '{"hostname":"build-runner-01","display_name":"Build Runner"}' | jq -r '.token')
api POST "/api/agents" '{"hostname":"unassigned-01","display_name":"Unassigned Demo Agent"}' > /dev/null
api POST "/api/agents" '{"hostname":"offline-due-01","display_name":"Offline Due Soon"}' > /dev/null
api POST "/api/agents" '{"hostname":"disabled-only-01","display_name":"Disabled Schedule Agent"}' > /dev/null
api POST "/api/agents" '{"hostname":"stale-report-01","display_name":"Stale Report Demo"}' > /dev/null
api POST "/api/agents" '{"hostname":"auto-disabled-01","display_name":"Auto-Disabled Demo"}' > /dev/null

echo "==> Registering two hosts sharing a hostname across different domains..."
# Live updates name each agent by id as well as hostname, so the Agents list
# and each agent's page show only their own host's running backups and
# connection changes (docs/security.md, "Live Updates WebSocket").
api POST "/api/agents" '{"hostname":"edge-proxy","display_name":"Edge Proxy (DC1)","domain":"dc1.example.com"}' > /dev/null
api POST "/api/agents" '{"hostname":"edge-proxy","display_name":"Edge Proxy (DC2)","domain":"dc2.example.com"}' > /dev/null

# The desktop app registers its own local agent exactly like this: the
# computer's hostname and the display name "This computer" (see
# CreateAgentRequest in crates/desktop-core/src/provision.rs), so the hosts
# list shows the record a desktop install creates. Like unassigned-01 it has
# no backing container and never connects.
echo "==> Registering the agent a desktop install creates for its own computer..."
api POST "/api/agents" '{"hostname":"laptop-01","display_name":"This computer"}' > /dev/null

# A Windows host (docs/windows.md). The demo's containers run Linux, so this
# one never connects either; its schedule is created further down, and
# start-placeholder.sh writes its one archive.
echo "==> Registering a Windows host..."
api POST "/api/agents" '{"hostname":"win-files-01","display_name":"Windows File Server"}' > /dev/null

export AGENT_TOKEN_1="$WEB01_TOKEN"
export AGENT_TOKEN_2="$DB01_TOKEN"
export AGENT_TOKEN_3="$MEDIA_TOKEN"
export AGENT_TOKEN_4="$BUILD_TOKEN"

# db-server-01's own files (Sources -> Files): every field set, so a schedule
# that takes each host's files, like "Everything on db-server-01" below, reads
# all of it, and the schedule's Sources table shows where each part came from.
echo "==> Setting db-server-01's own files..."
api PUT "/api/agents/db-server-01" '{
    "display_name": "Primary Database",
    "default_backup_paths": ["/etc", "/var/lib/postgresql"],
    "default_exclude_patterns": ["*.tmp", "/var/lib/postgresql/*/pg_wal"],
    "default_include_patterns": ["/var/lib/postgresql/16/pg_wal/archive_status"],
    "default_file_change_patterns_raw": "/var/lib/postgresql/**/*.tmp* ignore\n**/checkpoint_wal* warn"
}' > /dev/null

# Agent-level hook commands, so the host's Files section shows the read-only
# script block: a multi-line pre-backup command (which an inline <code> would
# collapse onto one line) carrying its own generous timeout, next to a
# post-backup one that inherits whatever the schedule sets. There are two
# pre-backup commands, so the edit form has an order to change; the second one's
# preview skips the shell options and the variable it starts with.
echo "==> Setting agent-level default hook commands on media-store-01 (one with its own timeout)..."
api PUT "/api/agents/media-store-01" '{
    "display_name": "Media Store",
    "default_pre_backup_commands": [
        {
            "command": "# make sure the media share is really mounted\nif ! mountpoint -q /mnt/media; then\n    mount /mnt/media || exit 1\nfi\nfind /mnt/media -name \"*.part\" -delete",
            "timeout_seconds": 7200
        },
        {
            "command": "set -eu\nSHARE=/mnt/media\ndu -sh \"$SHARE\"",
            "timeout_seconds": 600
        }
    ],
    "default_post_backup_commands": [
        {"command": "umount /mnt/media", "timeout_seconds": null}
    ]
}' > /dev/null

echo "==> Pinning the SSH host keys of the repository hosts..."
# docs/ssh-host-keys.md: the server logs in over SSH only to a host whose key
# an admin pinned. Every repository below lives on this container's own sshd,
# reached as demo, localhost and 127.0.0.1, so each of those addresses is
# pinned the way an admin would: scanned, and the key the scan found pinned.
# Any other address of the same sshd (127.0.0.2, say) stays unpinned, and asks
# for its key to be confirmed.
pin_host_key() {
    SCAN=$(api POST "/api/ssh/host-keys/scan" "{\"ssh_host\": \"$1\", \"ssh_port\": 22}")
    api POST "/api/ssh/host-keys" "$(echo "$SCAN" | jq -c '{ssh_host, ssh_port, host_key}')" > /dev/null
}
for PINNED_HOST in demo localhost 127.0.0.1; do
    pin_host_key "$PINNED_HOST"
done
# media-store-01 and web-server-01 are shut down over SSH after a backup that
# woke them (see "Configuring power management" below). That runs in the
# background, where nobody can confirm a key, so they are pinned ahead of time
# (docs/ssh-host-keys.md, "Hosts started or shut down in the background"), or
# the server refuses them and records "SSH host key unpinned" at startup. Their
# containers run no sshd to scan, so the key an admin would read off each
# host's console is stood in for by one made here, pinned as an admin would.
pin_unscanned_host_key() {
    KEY_FILE=$(mktemp -u)
    ssh-keygen -q -t ed25519 -N "" -C "" -f "$KEY_FILE"
    api POST "/api/ssh/host-keys" "$(jq -cn --arg host "$1" --arg key "$(cat "$KEY_FILE.pub")" \
        '{ssh_host: $host, ssh_port: 22, host_key: $key}')" > /dev/null
    rm -f "$KEY_FILE" "$KEY_FILE.pub"
}
for POWER_HOST in media-store-01 web-server-01; do
    pin_unscanned_host_key "$POWER_HOST"
done

echo "==> Registering repositories..."
# ssh_host is "demo" (this container's own Compose service name), not
# "localhost" like the repos below: server-daily is the one repo a real
# schedule dispatch (not just seed-time archive creation) runs against - see
# the "Run now"/cancel-backup e2e specs. Every agent container already
# reaches this host at "demo" for its own seed-time archives (start-agent.sh
# hardcodes REPO_HOST=demo), but "localhost" from an agent's own network
# namespace is itself, not this server - so a live dispatch against a repo
# seeded with ssh_host=localhost fails instantly with connection refused.
REPO_DAILY_ID=$(api POST "/api/repos" "{
    \"name\": \"server-daily\",
    \"repo_path\": \"/backup/repos/server-daily\",
    \"ssh_user\": \"borg\",
    \"ssh_host\": \"demo\",
    \"ssh_port\": 22,
    \"passphrase\": \"demo-passphrase-123\",
    \"compression\": \"lz4\"
}" | jq -r '.id')

REPO_HOURLY_ID=$(api POST "/api/repos" "{
    \"name\": \"database-hourly\",
    \"repo_path\": \"/backup/repos/database-hourly\",
    \"ssh_user\": \"borg\",
    \"ssh_host\": \"localhost\",
    \"ssh_port\": 22,
    \"passphrase\": \"demo-passphrase-123\",
    \"compression\": \"zstd,3\"
}" | jq -r '.id')

REPO_WEEKLY_ID=$(api POST "/api/repos" "{
    \"name\": \"media-weekly\",
    \"repo_path\": \"/backup/repos/media-weekly\",
    \"ssh_user\": \"borg\",
    \"ssh_host\": \"localhost\",
    \"ssh_port\": 22,
    \"passphrase\": \"demo-passphrase-123\",
    \"compression\": \"lz4\"
}" | jq -r '.id')

# Dedicated repo for the stale-report-01 demo below, never shared with a
# schedule that runs real backups and never synced. list_archive_names_for_repo
# treats every backup_reports.archive_name for a repo as a "known" archive, and
# a full/scheduled sync (sync_existing_archives, SyncMode::Existing) deletes any
# backup_reports row whose archive_name isn't found in a real `borg list` of
# that repo (see delete_archive_records_by_names in db/mod.rs). The backdated
# report seeded below has no matching real archive on disk, so if it shared a
# repo that ever gets synced (like server-daily, synced for web-server-01's
# real backups), it gets silently deleted by that reconciliation within
# minutes - this is what caused the Retry-button e2e test to fail against the
# live demo despite passing every local check.
STALE_REPORT_REPO_ID=$(api POST "/api/repos" "{
    \"name\": \"stale-report-repo\",
    \"repo_path\": \"/backup/repos/stale-report-repo\",
    \"ssh_user\": \"borg\",
    \"ssh_host\": \"localhost\",
    \"ssh_port\": 22,
    \"passphrase\": \"demo-passphrase-123\",
    \"compression\": \"lz4\"
}" | jq -r '.id')
api PUT "/api/repos/$STALE_REPORT_REPO_ID" "{
    \"repo_path\": \"/backup/repos/stale-report-repo\",
    \"ssh_user\": \"borg\",
    \"ssh_host\": \"localhost\",
    \"ssh_port\": 22,
    \"sync_schedule\": null
}" > /dev/null

PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<'SQL' > /dev/null
DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM repos r
        JOIN repo_hosts h ON h.id = r.repo_host_id
        WHERE r.name IN ('server-daily', 'database-hourly', 'media-weekly')
          AND h.ssh_host_key IS NULL
    ) THEN
        RAISE EXCEPTION 'demo repositories must have pinned SSH host keys';
    END IF;
END
$$;
SQL

# The append-only repository an archive vanishes from, at the end of this
# script. Registered while it is empty, like the others above.
VAULT_MEDIA_ID=$(api POST "/api/repos" "{
    \"name\": \"vault-media\",
    \"repo_path\": \"$VAULT_MEDIA_DIR\",
    \"ssh_user\": \"borg-media\",
    \"ssh_host\": \"127.0.0.1\",
    \"ssh_port\": 22,
    \"passphrase\": \"demo-passphrase-123\",
    \"compression\": \"zstd,3\"
}" | jq -r '.id')
api PUT "/api/repos/$VAULT_MEDIA_ID" "{
    \"repo_path\": \"$VAULT_MEDIA_DIR\",
    \"ssh_user\": \"borg-media\",
    \"ssh_host\": \"127.0.0.1\",
    \"ssh_port\": 22,
    \"compression\": \"zstd,3\",
    \"sync_schedule\": null
}" > /dev/null

echo "==> Writing agent tokens for agent containers..."
mkdir -p /seeds
echo "AGENT_TOKEN_1='$WEB01_TOKEN'" > /seeds/tokens.env
echo "AGENT_TOKEN_2='$DB01_TOKEN'" >> /seeds/tokens.env
echo "AGENT_TOKEN_3='$MEDIA_TOKEN'" >> /seeds/tokens.env
echo "AGENT_TOKEN_4='$BUILD_TOKEN'" >> /seeds/tokens.env
# Agents only connect to a server holding the key they pin; the demo's agents
# learn it from the server itself, as the demo trusts its own network.
SERVER_KEY=$(api GET "/api/system/agent-channel-key" | jq -r '.public_key')
echo "BORG_SERVER_KEY='$SERVER_KEY'" >> /seeds/tokens.env

echo "==> Signaling agent containers to start creating archives..."
touch /seeds/repos-ready

echo "==> Waiting for all agent/placeholder containers to finish creating archives..."
for HOST in web-server-01 db-server-01 media-store-01 old-webserver legacy-db-prod win-files-01; do
    while [ ! -f "/seeds/done-$HOST" ]; do
        sleep 2
    done
    echo "  [$HOST] done."
done

# Configured only now, after every placeholder/agent container has finished
# writing its archives (including legacy-db-prod's unmatched archive into
# database-hourly) - not right after the repos are registered. sync_schedule
# is immediately "due" the moment it's set (last_synced_at is still NULL), so
# setting it earlier lets the server's own background scheduler race the
# placeholder containers: it can sync database-hourly before legacy-db-prod's
# archive exists, clear importing, and update last_synced_at - after which
# nothing re-syncs the repo until the next 4-hour cron boundary, permanently
# missing the archive the "unmatched-banner" E2E test depends on. The
# explicit sync_repo calls below tolerate a 409 from a concurrent sync
# without verifying it actually saw every archive, so they can't catch this
# on their own.
echo "==> Configuring per-repo sync schedules..."
api PUT "/api/repos/$REPO_HOURLY_ID" "{
    \"repo_path\": \"/backup/repos/database-hourly\",
    \"ssh_user\": \"borg\",
    \"ssh_host\": \"localhost\",
    \"ssh_port\": 22,
    \"compression\": \"zstd,3\",
    \"sync_schedule\": \"0 */4 * * *\"
}" > /dev/null

api PUT "/api/repos/$REPO_WEEKLY_ID" "{
    \"repo_path\": \"/backup/repos/media-weekly\",
    \"ssh_user\": \"borg\",
    \"ssh_host\": \"localhost\",
    \"ssh_port\": 22,
    \"compression\": \"lz4\",
    \"sync_schedule\": null
}" > /dev/null

# Blocks until no repo reports importing == true (sync runs in the background).
# Must poll /api/repos/stats, not /api/repos: the latter returns the plain
# RepoResponse DTO, which has no `importing` field at all, so `.importing`
# is always null there and this loop would break on its very first
# iteration regardless of whether a sync is actually still running -
# exactly the bug that made every downstream step (schedule_id backfill,
# archive tagging, the dashboard's per-schedule history) silently race
# against archives that hadn't been imported yet.
wait_for_imports() {
    for _attempt in $(seq 1 120); do
        still=$(curl -sf "$BASE_URL/api/repos/stats" -H "$AUTH_HEADER" \
            | jq '[.[] | select(.importing == true)] | length' 2>/dev/null || echo 1)
        [ "$still" = "0" ] && break
        sleep 2
    done
}

# Blocks until background borg-info enrichment has populated sizes for all
# imported archives. Enrichment runs fire-and-forget after sync_existing_archives
# returns, so the importing flag clears before it completes. E2E tests must not
# start while borg info processes are still running and loading the server.
wait_for_enrichment() {
    for _attempt in $(seq 1 120); do
        pending=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
            "SELECT COUNT(*) FROM backup_reports WHERE original_size = 0 AND compressed_size = 0 AND deduplicated_size = 0 AND repo_id IN (SELECT id FROM repos WHERE name IN ('server-daily','database-hourly','media-weekly'))" 2>/dev/null || echo 1)
        [ "$pending" = "0" ] && break
        sleep 2
    done
}

echo "==> Syncing repos to import borg archives..."
sync_repo "$REPO_DAILY_ID"
sync_repo "$REPO_HOURLY_ID"
sync_repo "$REPO_WEEKLY_ID"

echo "==> Waiting for archive import to complete..."
wait_for_imports

echo "==> Waiting for background stat enrichment to complete..."
wait_for_enrichment

echo "==> Fetching agent IDs..."
WEB01_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc "SELECT id FROM agents WHERE hostname='web-server-01'")
DB01_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc "SELECT id FROM agents WHERE hostname='db-server-01'")
MEDIA_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc "SELECT id FROM agents WHERE hostname='media-store-01'")
BUILD_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc "SELECT id FROM agents WHERE hostname='build-runner-01'")
OFFLINE_DUE_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc "SELECT id FROM agents WHERE hostname='offline-due-01'")
DISABLED_ONLY_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc "SELECT id FROM agents WHERE hostname='disabled-only-01'")
STALE_REPORT_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc "SELECT id FROM agents WHERE hostname='stale-report-01'")
AUTO_DISABLED_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc "SELECT id FROM agents WHERE hostname='auto-disabled-01'")

# The Agents grid groups its cards by the agent version each host reports, so
# the demo has to span more than one: the live agent containers all run the
# build under test (the "current" group), the imported placeholders have never
# reported one at all ("Unknown"), and these two DB-only hosts stand in for a
# fleet that has not been upgraded yet ("Behind"). Written directly because no
# agent process runs for them - nothing would report an older version.
#
# 0.0.9 rather than a plausible-looking 0.1.x: the live agents report the agent
# crate's own version, which is 0.1.0, so anything in that range risks colliding
# with it and collapsing the two groups into one.
echo "==> Backdating agent versions on the never-connected hosts..."
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 -c \
    "UPDATE agents SET agent_version = '0.0.9' WHERE hostname IN ('offline-due-01', 'stale-report-01')" > /dev/null

# media-store-01 is the "not always on" host in this demo, so it's also the
# one with wake/shutdown configured - giving the agent and repository Power
# settings panes, and the run timeline they feed, real data to show. Its
# agent runs as a persistent service started by start-agent.sh, not deployed
# by the server over SSH, so last_ssh_user is never set by the normal deploy
# flow - set it directly here, standing in for "an admin has already
# verified SSH access to this host", which shutdown_after_backup requires.
echo "==> Configuring power management..."
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -c \
    "UPDATE agents SET last_ssh_user = 'borg' WHERE hostname = 'media-store-01'" > /dev/null
# Starting the agent and the SSH destination it is shut down through belong to
# the agent; waking and shutting the machine down belong to its machine
# (docs/power-management.md), set once for every role it plays. The process
# goes first: a shutdown needs the SSH destination already on file.
api PUT "/api/agents/media-store-01/process" '{
    "start_agent_enabled": false,
    "stop_agent_after_backup": false,
    "ssh_host": "media-store-01",
    "ssh_port": 22,
    "agent_service_name": "assimilate-agent"
}' > /dev/null
MEDIA_MACHINE_ID=$(api GET "/api/agents/media-store-01" | jq -r '.machine_id')
api PUT "/api/machines/$MEDIA_MACHINE_ID/power" '{
    "wake_enabled": true,
    "wake_mac_address": "3C:97:0E:2B:9A:44",
    "wake_broadcast_address": "192.168.1.255",
    "wake_timeout_seconds": 180,
    "shutdown_after_backup": true
}' > /dev/null
# Power and availability belong to the repository host's machine, not the
# repository (docs/repository-hosts.md): media-weekly lives on the "localhost"
# host with database-hourly and stale-report-repo, so the settings below are
# set once on that machine and shown read-only on each of the three
# repositories.
LOCALHOST_REPO_HOST_ID=$(api GET "/api/repos/$REPO_WEEKLY_ID" | jq -r '.repo_host.id')
LOCALHOST_MACHINE_ID=$(api GET "/api/repo-hosts/$LOCALHOST_REPO_HOST_ID" | jq -r '.machine_id')
api PUT "/api/machines/$LOCALHOST_MACHINE_ID/power" '{
    "wake_enabled": true,
    "wake_mac_address": "9C:B6:D0:1A:44:7F",
    "wake_broadcast_address": "192.168.1.255",
    "wake_timeout_seconds": 240,
    "shutdown_after_backup": true
}' > /dev/null

# web-server-01 is the "wake details on file, but waking off by default" host
# that per-schedule overrides exist for (see docs/power-management.md#
# per-schedule-overrides): nothing wakes it unless one specific job asks, so
# its Power pane shows the wake details surviving the toggle being off, and
# the note naming the schedule that wakes it anyway.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -c \
    "UPDATE agents SET last_ssh_user = 'borg' WHERE hostname = 'web-server-01'" > /dev/null
api PUT "/api/agents/web-server-01/process" '{
    "start_agent_enabled": false,
    "stop_agent_after_backup": false,
    "ssh_host": "web-server-01",
    "ssh_port": 22,
    "agent_service_name": "assimilate-agent"
}' > /dev/null
WEB01_MACHINE_ID=$(api GET "/api/agents/web-server-01" | jq -r '.machine_id')
api PUT "/api/machines/$WEB01_MACHINE_ID/power" '{
    "wake_enabled": false,
    "wake_mac_address": "A4:BB:6D:1F:22:8E",
    "wake_broadcast_address": "192.168.1.255",
    "wake_timeout_seconds": 180,
    "shutdown_after_backup": true
}' > /dev/null

# The admin's list of locations (docs/locations.md). Both hosts that store the
# demo's repositories are in the office, so what web-server-01 in Frankfurt
# backs up to them is offsite. Every other machine has no location, for the
# hosts whose protection score cannot tell, and nothing is at home, for a
# location that can be deleted.
echo "==> Configuring locations..."
OFFICE_ID=$(api POST "/api/locations" '{"name": "Office"}' | jq -r '.id')
FRANKFURT_ID=$(api POST "/api/locations" '{"name": "Frankfurt"}' | jq -r '.id')
api POST "/api/locations" '{"name": "Home"}' > /dev/null
DEMO_REPO_HOST_ID=$(api GET "/api/repos/$REPO_DAILY_ID" | jq -r '.repo_host.id')
DEMO_MACHINE_ID=$(api GET "/api/repo-hosts/$DEMO_REPO_HOST_ID" | jq -r '.machine_id')
for OFFICE_MACHINE_ID in "$DEMO_MACHINE_ID" "$LOCALHOST_MACHINE_ID"; do
    api PUT "/api/machines/$OFFICE_MACHINE_ID/location" "{\"location_id\": $OFFICE_ID}" > /dev/null
done
api PUT "/api/machines/$WEB01_MACHINE_ID/location" "{\"location_id\": $FRANKFURT_ID}" > /dev/null

# db-server-01 stands in for a virtualization host: staging enabled, a
# per-domain budget, and the domains a scan would have reported. The rows are
# written directly because a real scan needs a libvirt host behind the agent.
# start-agent.sh gives the host a policy with the same folder and domains.
echo "==> Configuring virtual machine staging..."
api PUT "/api/agents/db-server-01/vm-snapshot" '{
    "selection": "all",
    "staging_dir": "/srv/vm-staging",
    "full_interval": 7,
    "timeout_seconds": 1800,
    "default_limit_bytes": 214748364800
}' > /dev/null

PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL > /dev/null
INSERT INTO agent_vms (agent_id, name, included, limit_bytes, state, mode, disk_count,
                       disk_bytes, staged_bytes, chain_length, last_error,
                       last_scanned_at, last_staged_at)
-- `included` is deliberately three-valued here. NULL is a domain nobody has
-- decided about, which the host's selection mode answers for: under the demo's
-- "all except excluded" they are staged, and switching the host to "only
-- selected" drops them while leaving db01 and win-ci exactly as they are.
VALUES
    ($DB01_ID, 'web01', NULL, NULL, 'running', 'incremental', 1,
     45097156608, 45943046144, 4, NULL, NOW() - interval '4 minutes', NOW() - interval '3 hours'),
    ($DB01_ID, 'db01', TRUE, 536870912000, 'running', 'incremental', 2,
     472446402560, 502511173632, 6, NULL, NOW() - interval '4 minutes', NOW() - interval '3 hours'),
    -- build01 shows what a run the staging filesystem had no room for
    -- reports: refused before anything was written, with the figures.
    ($DB01_ID, 'build01', NULL, 21474836480, 'running', 'full_copy', 1,
     20401094656, 21045969715, 0,
     'not enough free space on the staging filesystem to stage build01: it needs about 19.0 GiB plus 9.3 GiB kept free, and /srv/vm-staging has 6.1 GiB free (25.7 GiB counting the previous images this run would replace). Nothing was deleted or written. Free up space there, or move the staging directory to a larger filesystem.',
     NOW() - interval '4 minutes', NOW() - interval '3 hours'),
    ($DB01_ID, 'mail01', NULL, NULL, 'shut_off', 'offline_copy', 1,
     33714665062, 33714665062, 0, NULL, NOW() - interval '4 minutes', NOW() - interval '1 day'),
    ($DB01_ID, 'win-ci', FALSE, NULL, 'paused', 'excluded', 1,
     64424509440, 0, 0, NULL, NOW() - interval '4 minutes', NULL)
ON CONFLICT (agent_id, name) DO NOTHING;
SQL

# db-server-01 also stands in for a Kubernetes node that runs a Compose stack
# and PostgreSQL and MariaDB servers of its own: database dumps allowed in all three
# runtimes, and the sources a scan would have reported. Written directly, like
# the VM rows, because a real scan needs a cluster, a container engine and a
# server behind the agent. The one demo schedule that opts in stays disabled:
# its runs would try to reach them and fail.
echo "==> Configuring database dumps..."
api PUT "/api/agents/db-server-01/database-backup" '{
    "selection": "all",
    "dump_dir": "/var/lib/assimilate/database-dumps",
    "runtimes": {
        "kubernetes": true,
        "kubeconfig_path": "/etc/assimilate/kubeconfig",
        "docker": true,
        "host": true,
        "host_port": 5432,
        "host_mysql": {
            "enabled": true,
            "engine": "mariadb",
            "socket": "/run/mysqld/mysqld.sock"
        },
        "host_sqlite": {
            "enabled": true,
            "os_user": "app",
            "files": ["/var/lib/app/app.db"]
        }
    }
}' > /dev/null

PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL > /dev/null
INSERT INTO agent_database_sources (agent_id, runtime, namespace, name, included, kind, engine,
                                    pod, container, databases, last_error, last_scanned_at)
VALUES
    ($DB01_ID, 'kubernetes', 'shop', 'orders-db', NULL, 'cnpg_cluster', 'postgresql',
     'orders-db-2', 'postgres', ARRAY['orders', 'payments'], NULL, NOW() - interval '6 minutes'),
    ($DB01_ID, 'kubernetes', 'wiki', 'wiki-postgres', NULL, 'annotated', 'postgresql',
     'wiki-postgres-0', 'postgres', ARRAY['wiki'], NULL, NOW() - interval '6 minutes'),
    ($DB01_ID, 'kubernetes', 'staging', 'scratch-db', FALSE, 'cnpg_cluster', 'postgresql',
     'scratch-db-1', 'postgres', ARRAY['scratch'], NULL, NOW() - interval '6 minutes'),
    ($DB01_ID, 'docker', 'gitea', 'db', NULL, 'container', 'postgresql',
     'gitea-db-1', '', ARRAY['gitea'], NULL, NOW() - interval '6 minutes'),
    ($DB01_ID, 'docker', '', 'wiki-db', NULL, 'container', 'mariadb',
     'wiki-db', '', ARRAY['wiki'], NULL, NOW() - interval '6 minutes'),
    ($DB01_ID, 'kubernetes', 'chat', 'mongo', NULL, 'annotated', 'mongodb',
     'mongo-0', 'mongo', ARRAY['rocket'], NULL, NOW() - interval '6 minutes'),
    ($DB01_ID, 'host', '', 'postgresql', NULL, 'host', 'postgresql',
     '', 'postgres', ARRAY['inventory', 'reports'], NULL, NOW() - interval '6 minutes'),
    ($DB01_ID, 'host', '', 'mariadb', NULL, 'host', 'mariadb',
     '/run/mysqld/mysqld.sock', 'root', ARRAY['crm'], NULL, NOW() - interval '6 minutes'),
    ($DB01_ID, 'docker', 'vault', 'vaultwarden', NULL, 'container', 'sqlite',
     'vault-vaultwarden-1', '', ARRAY['/data/db.sqlite3'], NULL, NOW() - interval '6 minutes'),
    ($DB01_ID, 'host', '', 'sqlite', NULL, 'host', 'sqlite',
     '', 'app', ARRAY['/var/lib/app/app.db'], NULL, NOW() - interval '6 minutes'),
    ($DB01_ID, 'docker', '', 'cache', NULL, 'container', 'redis',
     'cache', '', ARRAY['instance'], NULL, NOW() - interval '6 minutes'),
    ($DB01_ID, 'kubernetes', 'chat', 'sessions', NULL, 'annotated', 'valkey',
     'sessions-0', 'valkey', ARRAY['instance'], NULL, NOW() - interval '6 minutes'),
    ($DB01_ID, 'docker', '', 'metrics', NULL, 'container', 'influxdb',
     'metrics', '', ARRAY['instance'], NULL, NOW() - interval '6 minutes'),
    ($DB01_ID, 'docker', '', 'home-assistant-influx', NULL, 'container', 'influxdb1',
     'home-assistant-influx', '', ARRAY['homeassistant', 'telegraf'], NULL, NOW() - interval '6 minutes')
ON CONFLICT (agent_id, runtime, namespace, name) DO NOTHING;
SQL

echo "==> Creating schedules..."
# The one job that wakes web-server-01, whose own wake setting is off - the
# "Enabled" side of a per-schedule override.
#
# backup_sources is /etc, not /var/www or /etc/nginx (nginx's actual config
# paths, which only ever existed inside the seed-time archives' own temp
# directories - this container never has a real nginx installed) - "Run
# now"/cancel-backup e2e specs dispatch a real backup against this schedule,
# and a real borg create needs a source path that genuinely exists here, the
# same as every other demo schedule below. /tmp/tmp.web-server-01 is the
# fixed directory the seeded archives were made from; start-agent.sh leaves
# an edited nginx.conf there, so a file history can compare the archives
# with the file as it is now (docs/archives.md#file-history), which the agent
# only reads inside a configured source. The same real run is what shows
# the sync that follows every backup (docs/repositories.md#sync-after-every-backup):
# server-daily's last sync moves on once the run finishes, which
# backup-lifecycle.spec.ts checks, so no seeded data stands in for it.
#
# pre_backup_commands adds a deliberate couple-second delay before borg
# create even starts: /etc is small enough that a real create/prune/compact
# cycle against it finishes in ~1.5s, too fast for the cancel-backup e2e spec
# to reliably click Cancel before the run completes on its own. A pre-backup
# hook that takes real time (e.g. quiescing a service) is realistic, and
# gives that spec a window to cancel within. Kept short deliberately: every
# borg operation against this repo is serialized through the agent's
# per-repo queue (see executor.rs's repo_operation_queue), so a long hook
# here would make a Run Now that lands while a previous run is still mid-hook
# queue for the full remaining cycle - risking busting the e2e specs' own
# wait timeouts for the Cancel backup button to appear.
#
# The hook prints two lines, which the Backup in progress card shows live
# as script output (docs/scheduling.md#pre-and-post-backup-commands).
WEB01_DAILY_SCHEDULE_ID=$(api POST "/api/schedules" "{
    \"agent_ids\": [$WEB01_ID],
    \"repo_id\": $REPO_DAILY_ID,
    \"cron_expression\": \"0 2 * * *\",
    \"enabled\": true,
    \"wake_override\": \"enabled\",
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"backup_sources\": [\"/etc\", \"/tmp/tmp.web-server-01\"],
    \"file_change_patterns_raw\": \"/var/log/nginx/access.log* ignore\n/var/www/cache/** fatal\n/etc/nginx/nginx.conf* warn\",
    \"pre_backup_commands\": [{\"command\": \"echo Quiescing the application; sleep 1; echo Application quiesced; sleep 1\"}]
}" | jq -r '.id')

# A schedule with two target repositories: the daily repo is required, the
# weekly one is best effort - so a failure writing the second copy warns
# rather than failing the run. Covers docs/scheduling.md#backup-targets.
#
# Both repositories sit on `localhost`, because the demo serves every borg
# repository from this one container - there is no second storage host to
# point at, and inventing one would leave a target nothing could actually
# write to. So the Targets pane shows the "shares a storage host" warning on
# this schedule. That is correct and worth seeing: it is exactly what the
# warning is for, and the demo has no way to show the local+offsite pair the
# docs describe without a second host to serve it.
DUAL_TARGET_SCHEDULE_ID=$(api POST "/api/schedules" "{
    \"name\": \"Web server dual-target\",
    \"agent_ids\": [$WEB01_ID],
    \"repo_id\": $REPO_DAILY_ID,
    \"repo_targets\": [
        { \"repo_id\": $REPO_DAILY_ID, \"required\": true },
        { \"repo_id\": $REPO_WEEKLY_ID, \"required\": false }
    ],
    \"cron_expression\": \"30 3 * * *\",
    \"enabled\": true,
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"fs_snapshot\": \"best_effort\",
    \"lvm_snapshot_percent\": 15,
    \"backup_sources\": [\"/var/www\"]
}" | jq -r '.id')
# This id is spliced into SQL below, and the script runs under `set -e`
# without `pipefail` - so a failed `curl -sf` inside the pipeline above is
# masked by jq's own success, and `jq -r '.id'` prints the bare word "null"
# for a body that has no id. Postgres then reads `schedule_id = null` as the
# NULL keyword, which matches nothing, and the run-shape guard further down
# fails with a count that says nothing about the real cause. Check it here,
# where the message can name it.
if [ -z "$DUAL_TARGET_SCHEDULE_ID" ] || [ "$DUAL_TARGET_SCHEDULE_ID" = null ]; then
    echo "creating the dual-target schedule failed: no id in the response" >&2
    exit 1
fi

# The best-effort second copy goes to the NAS behind "localhost", which this
# schedule waits for rather than wakes (docs/power-management.md#waiting-for-a-machine):
# if the NAS is asleep when the run starts, the copy on "demo" is written
# first, and the one on the NAS is skipped and caught up once it is back - a
# "Backup waiting for host" notification rather than a failure. The NAS itself
# still wakes for every other schedule, so its Power & dependencies pane lists
# this one under its exceptions.
api PUT "/api/schedules/$DUAL_TARGET_SCHEDULE_ID/machines" "{
    \"machines\": [{ \"machine_id\": $LOCALHOST_MACHINE_ID, \"mode\": \"wait\" }]
}" > /dev/null

# Its runs are seeded further down and counted there, so it must not add one of
# its own meanwhile. A demo started shortly before 03:30 Berlin time would do
# that, so this night's run is left out.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL > /dev/null
UPDATE schedules
SET next_run_at = next_run_at + interval '1 day'
WHERE id = $DUAL_TARGET_SCHEDULE_ID
  AND next_run_at < NOW() + interval '1 hour';
SQL

api POST "/api/schedules" "{
    \"name\": \"Offline agent due soon\",
    \"agent_ids\": [$OFFLINE_DUE_ID],
    \"repo_id\": $REPO_DAILY_ID,
    \"cron_expression\": \"*/30 * * * *\",
    \"enabled\": true,
    \"keep_hourly\": 24,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"backup_sources\": [\"/etc\"]
}" > /dev/null

# The day and month for the yearly crons of schedules that must not fire
# during a tour: the first of a month five to six months ahead. A fixed date
# comes around once a year, and on the day before it such a schedule is due
# with all the daily ones and shows up in the overlap notices.
YEARLY_CRON_DATE=$(date -u -d '+182 days' '+1 %-m')

# What pressing Run now on a host that is offline leaves behind: a pending
# report the server holds until the agent reconnects. offline-due-01 never
# connects in the demo, so this stays queued for the life of the container and
# the schedule reads "Queued" with its Overview tab naming the host it waits
# for (docs/scheduling.md#manual-trigger). Its own schedule, on a
# yearly cron, so it neither fires during a tour nor changes the latest report
# 'Offline agent due soon' is judged by. Marked as not automatic: only a run a
# person queued is held for the reconnect, never one the scheduler started.
# Beside it, what the scheduler leaves when it finds the host offline: an
# occurrence it settled as failed there and then, with the reason, rather than
# queuing it for the reconnect (docs/scheduling.md#hosts-that-are-not-always-online). Eight days
# back and acknowledged, outside the dashboard's 7-day window and its open
# failures, so no other screen's counts move.
QUEUED_RUN_SCHEDULE_ID=$(api POST "/api/schedules" "{
    \"name\": \"Queued run demo\",
    \"agent_ids\": [$OFFLINE_DUE_ID],
    \"repo_id\": $REPO_DAILY_ID,
    \"cron_expression\": \"0 4 $YEARLY_CRON_DATE *\",
    \"enabled\": true,
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"backup_sources\": [\"/etc\"]
}" | jq -r '.id')
if [ -z "$QUEUED_RUN_SCHEDULE_ID" ] || [ "$QUEUED_RUN_SCHEDULE_ID" = null ]; then
    echo "creating the queued-run schedule failed: no id in the response" >&2
    exit 1
fi
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL > /dev/null
INSERT INTO backup_reports
    (agent_id, repo_id, schedule_id, started_at, finished_at, status, run_id,
     automatic)
VALUES (
    $OFFLINE_DUE_ID, $REPO_DAILY_ID, $QUEUED_RUN_SCHEDULE_ID,
    NOW() - interval '20 minutes',
    NOW() - interval '20 minutes',
    'pending',
    'queued-run-demo',
    false
);
INSERT INTO backup_reports
    (agent_id, repo_id, schedule_id, started_at, finished_at, status,
     error_message, acknowledged, run_id, automatic)
VALUES (
    $OFFLINE_DUE_ID, $REPO_DAILY_ID, $QUEUED_RUN_SCHEDULE_ID,
    NOW() - interval '8 days',
    NOW() - interval '8 days',
    'failed',
    'not run: agent ''offline-due-01'' was not connected when the run was due',
    true,
    'queued-run-demo-missed',
    true
);
SQL

# A schedule with two agents writes one report per agent per firing, all
# sharing the firing's run_id - the schedules list draws each firing as one
# bar split into an equal-height segment per agent (docs/scheduling.md). A
# yearly cron so it never fires during a tour; its history sits 8-10 days
# back, outside the dashboard's 7-day activity window, and the one failed
# segment is acknowledged, so no other screen's counts move. It writes into
# server-daily, which both agents already write into via the multi-host
# schedule below, so no agent gains a repository it would not otherwise list. Excluded from the
# imported-archive backfill at the end: as the lower id it would otherwise
# claim those agents' imported server-daily archives from the multi-host
# schedule and draw them as extra bars beside its own three runs.
FLEET_RUNS_SCHEDULE_ID=$(api POST "/api/schedules" "{
    \"name\": \"Fleet nightly demo\",
    \"agent_ids\": [$DB01_ID, $MEDIA_ID],
    \"repo_id\": $REPO_DAILY_ID,
    \"cron_expression\": \"0 5 $YEARLY_CRON_DATE *\",
    \"enabled\": true,
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"backup_sources\": [\"/etc\"]
}" | jq -r '.id')
if [ -z "$FLEET_RUNS_SCHEDULE_ID" ] || [ "$FLEET_RUNS_SCHEDULE_ID" = null ]; then
    echo "creating the fleet-runs schedule failed: no id in the response" >&2
    exit 1
fi
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL > /dev/null
INSERT INTO backup_reports
    (agent_id, repo_id, schedule_id, started_at, finished_at, status,
     duration_secs, error_message, acknowledged, run_id)
VALUES
    ($DB01_ID, $REPO_DAILY_ID, $FLEET_RUNS_SCHEDULE_ID,
     NOW() - interval '10 days', NOW() - interval '10 days' + interval '180 seconds',
     'success', 180, NULL, false, 'fleet-nightly-demo-1'),
    ($MEDIA_ID, $REPO_DAILY_ID, $FLEET_RUNS_SCHEDULE_ID,
     NOW() - interval '10 days' + interval '4 minutes', NOW() - interval '10 days' + interval '5 minutes',
     'failed', 42, 'Connection closed by remote host', true, 'fleet-nightly-demo-1'),
    ($DB01_ID, $REPO_DAILY_ID, $FLEET_RUNS_SCHEDULE_ID,
     NOW() - interval '9 days', NOW() - interval '9 days' + interval '175 seconds',
     'success', 175, NULL, false, 'fleet-nightly-demo-2'),
    ($MEDIA_ID, $REPO_DAILY_ID, $FLEET_RUNS_SCHEDULE_ID,
     NOW() - interval '9 days' + interval '4 minutes', NOW() - interval '9 days' + interval '9 minutes',
     'success', 300, NULL, false, 'fleet-nightly-demo-2'),
    ($DB01_ID, $REPO_DAILY_ID, $FLEET_RUNS_SCHEDULE_ID,
     NOW() - interval '8 days', NOW() - interval '8 days' + interval '190 seconds',
     'success', 190, NULL, false, 'fleet-nightly-demo-3'),
    ($MEDIA_ID, $REPO_DAILY_ID, $FLEET_RUNS_SCHEDULE_ID,
     NOW() - interval '8 days' + interval '4 minutes', NOW() - interval '8 days' + interval '9 minutes',
     'success', 310, NULL, false, 'fleet-nightly-demo-3');
SQL

api POST "/api/schedules" "{
    \"name\": \"Disabled only coverage\",
    \"agent_ids\": [$DISABLED_ONLY_ID],
    \"repo_id\": $REPO_DAILY_ID,
    \"cron_expression\": \"0 1 * * *\",
    \"enabled\": false,
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"backup_sources\": [\"/srv\"]
}" > /dev/null

api POST "/api/schedules" "{
    \"name\": \"Auto-disabled demo\",
    \"agent_ids\": [$AUTO_DISABLED_ID],
    \"repo_id\": $REPO_DAILY_ID,
    \"cron_expression\": \"0 6 * * *\",
    \"enabled\": true,
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"backup_sources\": [\"/srv/auto-disabled-demo\"]
}" > /dev/null

# Demonstrates the "Auto-disabled" status pill and its System Events entry
# (see docs/agents.md) by directly reproducing the bookkeeping the scheduler
# itself would write after 3 consecutive failures to reach this agent, rather
# than actually waiting out real backoff ticks against an agent that never
# connects.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL
UPDATE schedules
SET enabled = false,
    auto_disabled_agent_unreachable = true,
    auto_disabled_by_agent_id = $AUTO_DISABLED_ID,
    consecutive_failures = 3,
    failure_streak_pure_connectivity = true
WHERE name = 'Auto-disabled demo';

INSERT INTO system_events (event_type, hostname, message)
SELECT 'schedule_auto_disabled', 'auto-disabled-01',
       'Schedule ''Auto-disabled demo'' auto-disabled after 3 consecutive failures: agent ''auto-disabled-01'' stayed unreachable'
WHERE EXISTS (SELECT 1 FROM schedules WHERE name = 'Auto-disabled demo');
SQL

api POST "/api/schedules" "{
    \"name\": \"Stale cron demo\",
    \"agent_ids\": [$DISABLED_ONLY_ID],
    \"repo_id\": $REPO_DAILY_ID,
    \"cron_expression\": \"0 0 * * 1\",
    \"enabled\": false,
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"backup_sources\": [\"/srv/stale-cron-demo\"]
}" > /dev/null

# Demonstrates the "Invalid cron" chip and badge (docs/scheduling.md#cron-expression-builder):
# a month name in the weekday field, which earlier versions saved and ran on
# Mondays. The API refuses it now, so it is written the way an old database
# still holds it.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 -c \
    "UPDATE schedules SET cron_expression = '0 0 * * jan' WHERE name = 'Stale cron demo'" > /dev/null

api POST "/api/schedules" "{
    \"name\": \"Catch-up on reconnect demo\",
    \"agent_ids\": [$AUTO_DISABLED_ID],
    \"repo_id\": $REPO_DAILY_ID,
    \"cron_expression\": \"0 2 * * *\",
    \"enabled\": true,
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"catch_up_min_lead_minutes\": 120,
    \"backup_sources\": [\"/srv/catch-up-demo\"]
}" > /dev/null

# Whether a host is waited for is set on its machine (docs/scheduling.md#catch-up-runs):
# auto-disabled-01 is marked as not always online, so its pending run below is
# one the reconnect handler would actually honour.
AUTO_DISABLED_MACHINE_ID=$(api GET "/api/agents/auto-disabled-01" | jq -r '.machine_id')
api PUT "/api/machines/$AUTO_DISABLED_MACHINE_ID/availability" '{
    "intermittent": true,
    "catch_up_recheck_minutes": 15,
    "catch_up_give_up_minutes": 0
}' > /dev/null

# Demonstrates the "Catch-up pending" badge and the Overview tab's catch-up row
# by writing the marker the scheduler writes when it can't reach a target,
# rather than waiting out a real outage against an agent that never connects.
# Whatever the outage's length, exactly one occurrence is ever pending - that
# is the feature.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL
UPDATE schedule_targets st
SET catch_up_pending_for = NOW() - interval '35 days'
FROM schedules s
WHERE s.id = st.schedule_id AND s.name = 'Catch-up on reconnect demo';
SQL

# The seeded "not always on" pair - media-store-01 and the NAS media-weekly
# lives on, both of which already wake before a backup - marked as such on
# their Power panes (docs/scheduling.md#catch-up-runs). An always-online host
# that cannot be reached is a failed backup; these two report a skip and are
# caught up once they are back. The repository host is asked every 15 minutes
# and given three days before its wait is abandoned.
api PUT "/api/machines/$MEDIA_MACHINE_ID/availability" '{
    "intermittent": true,
    "catch_up_recheck_minutes": 15,
    "catch_up_give_up_minutes": 0
}' > /dev/null
api PUT "/api/machines/$LOCALHOST_MACHINE_ID/availability" '{
    "intermittent": true,
    "catch_up_recheck_minutes": 15,
    "catch_up_give_up_minutes": 4320
}' > /dev/null

# A weekly schedule into that NAS, with its catch-up floor in days: on a weekly
# cadence "at least 2 hours before the next run" never blocks anything.
#
# Its weekday is picked relative to seeding time - four days ahead, at 03:00 -
# rather than fixed. The seeded catch-up marker below is only run when the next
# regular run is more than the 2880-minute floor away, so a fixed weekday made
# whether e2e ever reaches that dispatch depend on which day CI ran (with
# Sunday, every run from Friday 03:00 to Sunday 03:00 skipped it). Four days
# ahead puts the next run 75-99 hours out, clear of the 48-hour floor whatever
# the hour or the server's timezone.
CATCH_UP_DEMO_WEEKDAY=$(( ($(date -u +%w) + 4) % 7 ))
api POST "/api/schedules" "{
    \"name\": \"Catch-up on an offline repository demo\",
    \"agent_ids\": [$MEDIA_ID],
    \"repo_id\": $REPO_WEEKLY_ID,
    \"cron_expression\": \"0 3 * * $CATCH_UP_DEMO_WEEKDAY\",
    \"enabled\": true,
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"catch_up_min_lead_minutes\": 2880,
    \"backup_sources\": [\"/srv/repo-catch-up-demo\"],
    \"pre_backup_commands\": [{\"command\": \"echo Preparing the media snapshot\", \"timeout_seconds\": null}]
}" > /dev/null

# The repository half of catch-up (docs/scheduling.md#catch-up-runs):
# the marker the server writes when a backup fails against a host that is not
# answering SSH. Probed once already and still waiting, so media-weekly's Power
# pane lists this schedule under "Waiting to catch up" with a last-checked time,
# a next-check time and three days of give-up window ticking down.
#
# Probed *now* rather than some minutes ago: the demo's repository host does
# answer, so the first poll pass that comes due would find it back and clear the
# marker. A fresh probe time buys the full re-check interval, which is longer
# than any demo tour or e2e run.
#
# The next run is pinned a week out for the same reason: whether "Check now"
# runs the catch-up or skips it as too close to the next run would otherwise
# depend on the weekday - the two-day floor blocks it from Friday 03:00 until
# the Sunday run - and so would the e2e run's coverage. A week out always
# leaves room, so the button always starts the catch-up.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL
UPDATE schedule_repos sr
SET catch_up_pending_for = NOW() - interval '6 hours',
    catch_up_last_probe_at = NOW()
FROM schedules s
WHERE s.id = sr.schedule_id AND s.name = 'Catch-up on an offline repository demo';

UPDATE schedules
SET next_run_at = NOW() + interval '7 days'
WHERE name = 'Catch-up on an offline repository demo';

INSERT INTO system_events (created_at, event_type, hostname, message)
VALUES (NOW() - interval '6 hours', 'backup_skipped_repo_offline', 'media-store-01',
        'Backup for schedule ''Catch-up on an offline repository demo'' failed: the host for repository ''media-weekly'' did not answer SSH');

-- A night the NAS was asleep when "Web server dual-target" ran: that schedule
-- waits for it rather than waking it, so the copy on "demo" was written and the
-- one on the NAS skipped and caught up later - its own event, distinct from a
-- machine that is simply not always online.
INSERT INTO system_events (created_at, event_type, hostname, message)
VALUES (NOW() - interval '3 days', 'backup_waiting_for_host', 'web-server-01',
        'Backup for schedule ''Web server dual-target'' on ''web-server-01'' skipped: waiting for ''localhost'', the host for repository ''media-weekly'', which this schedule never wakes');

-- A run interrupted by a server restart that never reported back within a
-- day: its hold on the NAS was dropped without shutting the NAS down
-- (docs/power-management.md#server-restarts).
INSERT INTO system_events (created_at, event_type, hostname, message)
VALUES (NOW() - interval '5 days', 'power_release_abandoned', 'localhost',
        'Run 3f9c2a7e-5b1d-4c8e-9a60-2d7b1e4f8c13 never reported back after the server restarted, so localhost was not shut down or stopped after the backup. It may still be on.');
SQL

# Dependency hosts (docs/dependency-hosts.md): machines a backup needs besides
# its agent and repository. nas-media is the SMB server whose share a
# pre-backup command mounts - the same machine as the repository host
# media-weekly lives on, so it shares that machine's wake and availability
# settings, and with them "not always online". files-01 answers on this container's own sshd and is required
# by media-store-01's backup defaults, so every schedule there shows it as
# inherited without any real run ever finding it away. viewer1, who reads
# server-daily alone, sees files-01 - media-store-01, which "Fleet nightly
# demo" backs up into server-daily, requires it - but not nas-media, which
# only "Media share nightly" needs, nor the machine it shares with the
# "localhost" repository host, which holds no repository viewer1 reads
# (docs/dependency-hosts.md#who-can-see-a-dependency, e2e/rbac.spec.ts).
NAS_MEDIA_ID=$(api POST "/api/dependency-hosts" "{
    \"name\": \"nas-media\",
    \"address\": \"nas-media.lan\",
    \"port\": 445,
    \"description\": \"Media share mounted by media-store-01's pre-backup command\",
    \"repo_host_id\": $LOCALHOST_REPO_HOST_ID
}" | jq -r '.id')
FILES_01_ID=$(api POST "/api/dependency-hosts" '{
    "name": "files-01",
    "address": "127.0.0.1",
    "port": 22,
    "description": "Project files over SSHFS"
}' | jq -r '.id')
api PUT "/api/agents/media-store-01/dependencies" "{\"dependency_host_ids\": [$FILES_01_ID]}" > /dev/null
# A repository host can require a dependency too - say, the file server its
# storage is mounted from - and then every schedule writing to it needs that
# dependency for each of its agents (docs/dependency-hosts.md). files-01
# answers, so this only adds a passing check to runs into "localhost", and
# shows on their schedules as inherited "from backup server localhost".
api PUT "/api/repo-hosts/$LOCALHOST_REPO_HOST_ID/dependencies" "{\"dependency_host_ids\": [$FILES_01_ID]}" > /dev/null

# media-store-01 has commands of its own, and this schedule has its own files:
# it runs both (docs/scheduling.md#commands-of-the-host-and-of-the-schedule),
# and the umount that both have only once. The weekly media schedule leaves the
# host's commands out, so its Sources settings warn about them.
MEDIA_SHARE_SCHEDULE_ID=$(api POST "/api/schedules" "{
    \"name\": \"Media share nightly\",
    \"agent_ids\": [$MEDIA_ID],
    \"repo_id\": $REPO_WEEKLY_ID,
    \"cron_expression\": \"0 2 * * *\",
    \"enabled\": true,
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"pre_backup_commands\": [{\"command\": \"mount /mnt/media && mountpoint -q /mnt/media\", \"timeout_seconds\": null}],
    \"post_backup_commands\": [{\"command\": \"umount /mnt/media\", \"timeout_seconds\": null}],
    \"run_host_commands_with_own_files\": true,
    \"backup_sources\": [\"/mnt/media\"]
}" | jq -r '.id')
api PUT "/api/schedules/$MEDIA_SHARE_SCHEDULE_ID/dependencies" "{
    \"dependencies\": [{\"agent_id\": $MEDIA_ID, \"dependency_host_id\": $NAS_MEDIA_ID}]
}" > /dev/null

# Two weeks of history for that schedule - clean nights, one with files changing
# mid-read, one failed - ending with last night's run, which nas-media kept from
# starting: a skipped report carrying the reason, its dependency steps on the run
# timeline, the activity entry, and the catch-up that is still waiting. No
# archive names, so a repository sync never mistakes these for archives to
# reconcile. Probed just now, so the poller leaves the wait alone for a full
# re-check interval (nas-media.lan does not resolve here, so it would stay
# waiting anyway).
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL
INSERT INTO backup_reports (agent_id, repo_id, schedule_id, run_id, status, started_at,
    finished_at, original_size, compressed_size, deduplicated_size, files_processed,
    duration_secs, error_message, warnings)
SELECT $MEDIA_ID, $REPO_WEEKLY_ID, $MEDIA_SHARE_SCHEDULE_ID, 'media-share-' || n,
    CASE WHEN n = 4 THEN 'failed' WHEN n = 9 THEN 'warning' ELSE 'success' END,
    date_trunc('day', NOW()) - make_interval(days => n) + interval '2 hours',
    date_trunc('day', NOW()) - make_interval(days => n) + interval '2 hours 12 minutes',
    CASE WHEN n = 4 THEN 0 ELSE 412000000000 - n::bigint * 900000000 END,
    CASE WHEN n = 4 THEN 0 ELSE 398000000000 - n::bigint * 900000000 END,
    CASE WHEN n = 4 THEN 0 ELSE 1200000000 END,
    CASE WHEN n = 4 THEN 0 ELSE 18420 END,
    CASE WHEN n = 4 THEN 41 ELSE 720 + n * 7 END,
    CASE WHEN n = 4 THEN 'Failed to create/acquire the lock /backup/repos/media-weekly/lock.exclusive (timeout).' END,
    CASE WHEN n = 9 THEN ARRAY['/mnt/media/incoming/cam01.mp4: file changed while we backed it up'] ELSE '{}'::text[] END
FROM generate_series(1, 13) AS n;

-- A catch-up whose agent was gone again by the time the run was sent: its
-- report is closed as failed with the reason, not left pending
-- (docs/scheduling.md#catch-up-runs).
INSERT INTO backup_reports (agent_id, repo_id, schedule_id, run_id, status, started_at,
    finished_at, original_size, compressed_size, deduplicated_size, files_processed,
    duration_secs, error_message, warnings, automatic)
VALUES ($MEDIA_ID, $REPO_WEEKLY_ID, $MEDIA_SHARE_SCHEDULE_ID, 'media-share-catch-up-unsent',
    'failed', date_trunc('day', NOW()) - interval '10 days' + interval '9 hours',
    date_trunc('day', NOW()) - interval '10 days' + interval '9 hours', 0, 0, 0, 0, 0,
    'not run: agent ''media-store-01'' was not connected when the catch-up run was sent',
    '{}'::text[], true);

INSERT INTO backup_reports (agent_id, repo_id, schedule_id, run_id, status, started_at,
    finished_at, original_size, compressed_size, deduplicated_size, files_processed,
    duration_secs, error_message, warnings)
VALUES ($MEDIA_ID, $REPO_WEEKLY_ID, $MEDIA_SHARE_SCHEDULE_ID, 'media-share-skipped', 'skipped',
    NOW() - interval '6 hours', NOW() - interval '6 hours' + interval '3 minutes', 0, 0, 0, 0, 0,
    'dependency ''nas-media'' did not answer on port 445 (nas-media.lan)', '{}'::text[]);

INSERT INTO backup_run_events (run_id, agent_id, repo_id, target, event_type, message, occurred_at)
VALUES
    ('media-share-skipped', $MEDIA_ID, $REPO_WEEKLY_ID, 'dependency', 'reachability_check',
     'Checked nas-media on port 445 -- no response', NOW() - interval '6 hours'),
    ('media-share-skipped', $MEDIA_ID, $REPO_WEEKLY_ID, 'dependency', 'wake_sent',
     'Sent Wake-on-LAN packet to nas-media (9C:B6:D0:1A:44:7F)', NOW() - interval '6 hours'),
    ('media-share-skipped', $MEDIA_ID, $REPO_WEEKLY_ID, 'dependency', 'host_unreachable',
     'nas-media did not answer on port 445', NOW() - interval '6 hours' + interval '3 minutes');

INSERT INTO dependency_catch_ups (schedule_id, agent_id, dependency_host_id, pending_for, last_probe_at)
VALUES ($MEDIA_SHARE_SCHEDULE_ID, $MEDIA_ID, $NAS_MEDIA_ID, NOW() - interval '6 hours', NOW());

UPDATE machines SET last_checked_at = NOW(), last_check_reachable = false
WHERE id = (SELECT machine_id FROM dependency_hosts WHERE id = $NAS_MEDIA_ID);

UPDATE schedules SET consecutive_failures = 1, last_run_at = NOW() - interval '6 hours'
WHERE id = $MEDIA_SHARE_SCHEDULE_ID;

INSERT INTO system_events (created_at, event_type, hostname, message)
VALUES (NOW() - interval '6 hours', 'backup_skipped_dependency_offline', 'media-store-01',
        'Backup for schedule ''Media share nightly'' on ''media-store-01'' skipped: dependency ''nas-media'' did not answer on port 445 (nas-media.lan)');
SQL

api POST "/api/schedules" "{
    \"name\": \"Missed backups warning demo\",
    \"agent_ids\": [$AUTO_DISABLED_ID],
    \"repo_id\": $REPO_DAILY_ID,
    \"cron_expression\": \"0 7 * * *\",
    \"enabled\": true,
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"missed_backup_threshold\": 3,
    \"backup_sources\": [\"/srv/missed-backups-demo\"]
}" > /dev/null

# Demonstrates the "N/threshold missed" warning chip (see
# docs/scheduling.md#missed-backup-threshold) by directly writing a below-threshold
# consecutive_failures count, the same way the fully auto-disabled schedule above
# simulates 3 consecutive failures. One miss short of this schedule's own threshold
# of 3, so it stays enabled with a warning instead of Auto-disabled.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL
UPDATE schedules
SET consecutive_failures = 2,
    failure_streak_pure_connectivity = true
WHERE name = 'Missed backups warning demo';
SQL

# next_run_at must stay within the dashboard's 2-hour "due soon" window (now..now+2h) at
# whatever wall-clock time Playwright actually visits the dashboard, not just at seed time -
# the e2e job's own image build/container startup can eat well over 30 minutes on a slow
# runner, which used to push next_run_at into the past before any test ever checked it,
# making the "host offline, due soon" dashboard finding disappear non-deterministically.
# 100 minutes leaves a comfortable margin against that startup delay while staying safely
# under the 2-hour ceiling.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg <<SQL
UPDATE schedules
SET last_run_at = NOW() - interval '45 minutes',
    next_run_at = NOW() + interval '100 minutes'
WHERE name = 'Offline agent due soon';

SQL

# Second run into the *same* repository as 'Offline agent due soon', from a
# *different* agent, starting two minutes into that schedule's run, so the
# Schedules page always has an overlap notice to show (see docs/scheduling.md).
# Neither schedule has finished runs, so both are assumed to take five minutes:
# 'Offline agent due soon' runs from +100 to +105 minutes, and this one starts
# at +102. Both move earlier together, below, when another schedule of the
# repository starts around then. It has to be the same repository, not merely the same storage host,
# and a different agent: two schedules on one agent are queued one after the
# other and never contend for the repository lock.
WEB01_COLLIDING_SCHEDULE_ID=$(api POST "/api/schedules" "{
    \"name\": \"Colliding daily window\",
    \"agent_ids\": [$WEB01_ID],
    \"repo_id\": $REPO_DAILY_ID,
    \"cron_expression\": \"10 2 * * *\",
    \"enabled\": true,
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"backup_sources\": [\"/etc\"]
}" | jq -r '.id')

PGPASSWORD=borg_demo psql -h postgres -U borg -d borg <<SQL
UPDATE schedules
SET last_run_at = NULL,
    next_run_at = NOW() + interval '102 minutes'
WHERE name = 'Colliding daily window';

SQL

api POST "/api/schedules" "{
    \"agent_ids\": [$DB01_ID],
    \"repo_id\": $REPO_HOURLY_ID,
    \"cron_expression\": \"0 * * * *\",
    \"enabled\": true,
    \"keep_hourly\": 48,
    \"keep_daily\": 14,
    \"keep_weekly\": 8,
    \"keep_monthly\": 12,
    \"pre_backup_commands\": [
        {\"command\": \"echo '-- demo pg_dump $(date)' > /tmp/mydb.sql\", \"timeout_seconds\": 1800},
        {\"command\": \"df -hP /var/lib/postgresql | tail -n1 | awk '{print \$5}' > /tmp/db-disk-usage.txt\\necho \\\"disk usage recorded: \$(cat /tmp/db-disk-usage.txt)\\\"\", \"timeout_seconds\": null}
    ],
    \"post_backup_commands\": [{\"command\": \"rm -f /tmp/mydb.sql /tmp/db-disk-usage.txt\", \"timeout_seconds\": null}],
    \"vm_snapshot_enabled\": true,
    \"backup_sources\": [\"/tmp/mydb.sql\", \"/var/lib/postgresql\"],
    \"rate_limit_kbps\": 5000,
    \"hook_timeout_seconds\": 120
}" > /dev/null

# The "Disabled" side of a per-schedule override: media-store-01 and the
# weekly repository both wake by default, and this one job leaves them alone.
api POST "/api/schedules" "{
    \"agent_ids\": [$MEDIA_ID],
    \"repo_id\": $REPO_WEEKLY_ID,
    \"cron_expression\": \"0 3 * * 0\",
    \"enabled\": true,
    \"wake_override\": \"disabled\",
    \"keep_hourly\": 0,
    \"keep_daily\": 0,
    \"keep_weekly\": 4,
    \"keep_monthly\": 12,
    \"keep_yearly\": 2,
    \"backup_sources\": [\"/mnt/media/photos\", \"/mnt/media/videos\"]
}" > /dev/null

# The multi-host schedule. db-server-01 and media-store-01 each write two
# archives into server-daily (see start-agent.sh), so this schedule's Backups
# tab has archives from more than one host - which is what makes the archive
# selector's host grouping, and its per-host totals, visible there.
#
# It is also what the Schedules page's "Group: Agent" mode is seeded for (see
# docs/scheduling.md): targeting all three demo agents, this one schedule is
# listed under each of their sections, while the single-agent schedules above
# spread across those same sections and across the three repositories the
# "Group: Repo" mode buckets by.
#
# web-server-01's include pattern demonstrates rescuing a path from its own
# broader exclude: `*.log` would otherwise drop access.log along with every
# other log file under /var/log/nginx.
api POST "/api/schedules" "{
    \"agent_ids\": [$WEB01_ID, $DB01_ID, $MEDIA_ID],
    \"repo_id\": $REPO_DAILY_ID,
    \"cron_expression\": \"0 4 * * *\",
    \"enabled\": true,
    \"execution_mode\": \"sequential\",
    \"on_failure\": \"stop\",
    \"keep_hourly\": 24,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"backup_sources\": [\"/etc\"],
    \"backup_sources_per_agent\": [
        {\"agent_id\": $WEB01_ID, \"paths\": [\"/var/www\", \"/etc/nginx\", \"/var/log/nginx\"]},
        {\"agent_id\": $DB01_ID, \"paths\": [\"/var/lib/postgresql\", \"/etc/postgresql\"]},
        {\"agent_id\": $MEDIA_ID, \"paths\": [\"/mnt/media/photos\", \"/mnt/media/videos\"]}
    ],
    \"exclude_patterns_per_agent\": [
        {\"agent_id\": $WEB01_ID, \"raw_text\": \"*.log\"},
        {\"agent_id\": $DB01_ID, \"raw_text\": \"*.tmp\"}
    ],
    \"include_patterns_per_agent\": [
        {\"agent_id\": $WEB01_ID, \"raw_text\": \"/var/log/nginx/access.log\"}
    ],
    \"file_change_patterns_raw\": \"/var/log/nginx/access.log* ignore\n/var/www/cache/** fatal\n/etc/nginx/nginx.conf* warn\",
    \"file_change_patterns_per_agent\": [
        {\"agent_id\": $WEB01_ID, \"raw_text\": \"/var/log/nginx/error.log* ignore\"}
    ]
}" > /dev/null

# The overlap between 'Offline agent due soon' and 'Colliding daily window' has
# to be the only one either of them is in, but the daily schedules above start
# at fixed times of day: a demo seeded about 100 minutes before one of those
# would show a second notice for the same agent. So now that they all exist,
# move the pair to the latest start, 100 minutes from now at most, that is
# clear of every other enabled run into the repository. Each of those is given
# 15 minutes, longer than any of their finished runs takes; the pair needs
# seven. The daily starts are half an hour apart or more, so a clear start is
# always found well before 70 minutes. The check stops the seed if it is not.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL
DO \$\$
DECLARE
    pair CONSTANT text[] := ARRAY['Offline agent due soon', 'Colliding daily window'];
    clear_start timestamptz;
BEGIN
    SELECT start INTO clear_start
    FROM generate_series(NOW() + interval '100 minutes', NOW() + interval '70 minutes',
                         interval '-1 minute') AS start
    WHERE NOT EXISTS (
        SELECT 1
        FROM schedules other
        JOIN schedule_repos target ON target.schedule_id = other.id
        WHERE target.repo_id = $REPO_DAILY_ID
          AND other.enabled
          AND other.name <> ALL (pair)
          AND other.next_run_at < start + interval '7 minutes'
          AND other.next_run_at + interval '15 minutes' > start
    )
    ORDER BY start DESC
    LIMIT 1;
    IF clear_start IS NULL THEN
        RAISE EXCEPTION 'no start for the overlap demo is clear of the other server-daily schedules';
    END IF;
    UPDATE schedules
    SET next_run_at = clear_start
        + CASE WHEN name = 'Colliding daily window' THEN interval '2 minutes' ELSE interval '0' END
    WHERE name = ANY (pair);
END
\$\$;
SQL

# A databases-only schedule (Files: Off) on three hosts, only one of which has
# database sources. web-server-01 never had its database settings saved, so the
# schedule's page and its Sources tab warn that no databases will be dumped
# there (docs/database-dumps.md, docs/scheduling.md#sources). build-runner-01
# has them saved with every runtime off: it has no databases on purpose, and is
# not named in the warning. Left disabled so it
# never runs: a run would try to reach db-server-01's database servers, which
# the demo does not have.
api PUT "/api/agents/build-runner-01/database-backup" '{
    "dump_dir": "/var/lib/assimilate/database-dumps",
    "runtimes": {}
}' > /dev/null
api POST "/api/schedules" "{
    \"name\": \"Database dumps\",
    \"agent_ids\": [$WEB01_ID, $DB01_ID, $BUILD_ID],
    \"repo_id\": $REPO_DAILY_ID,
    \"cron_expression\": \"30 1 * * *\",
    \"enabled\": false,
    \"files_mode\": \"off\",
    \"database_backup_enabled\": true,
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6
}" > /dev/null

# A schedule that takes everything db-server-01 lists under its Sources tab:
# its own files (paths, excludes, include patterns, file change patterns), its
# virtual machines and its database sources. Disabled for the same reason as
# "Database dumps" above.
api POST "/api/schedules" "{
    \"name\": \"Everything on db-server-01\",
    \"agent_ids\": [$DB01_ID],
    \"repo_id\": $REPO_DAILY_ID,
    \"cron_expression\": \"15 3 * * *\",
    \"enabled\": false,
    \"files_mode\": \"host\",
    \"vm_snapshot_enabled\": true,
    \"database_backup_enabled\": true,
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6
}" > /dev/null

# A schedule made from the server's Web server template, the way the wizard
# fills one in (docs/scheduling.md#start-from-a-template). Left disabled so
# it never runs: a run fails when one of its folders is missing on the host.
WEB_TEMPLATE_SCHEDULE=$(api GET "/api/schedules/templates" | jq -ce \
    --argjson agent_id "$WEB01_ID" --argjson repo_id "$REPO_DAILY_ID" \
    '.[] | select(.id == "web_server") + {
        name: "Web server from template",
        agent_ids: [$agent_id],
        repo_id: $repo_id,
        enabled: false,
        files_mode: "own"
    }')
api POST "/api/schedules" "$WEB_TEMPLATE_SCHEDULE" > /dev/null

# A Windows host's schedule, reading the files other programs hold open from
# volume shadow copies (docs/windows.md). Disabled, because its host is never
# connected and would show as due.
WIN_FILES_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc "SELECT id FROM agents WHERE hostname='win-files-01'")
# What a Windows agent reports of its host, by which the restore dialog shows
# Windows paths.
WIN_FILES_POLICY='{"policy": {"updates": "signed", "hooks": "any", "restore": "anywhere",
    "database_dumps": true, "vms": true, "ssh_deploy": true, "destinations": null,
    "sources": null, "destructive": "allow"}, "source": "unsupported", "hook_scripts": [],
    "runs_as_root": false, "user": null, "self_update": "ready", "release_key": "RWQ3f9a2"}'
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -c \
    "UPDATE agents SET host_policy = '$WIN_FILES_POLICY' WHERE id = $WIN_FILES_ID" > /dev/null
api POST "/api/schedules" "{
    \"name\": \"Windows file server\",
    \"agent_ids\": [$WIN_FILES_ID],
    \"repo_id\": $REPO_DAILY_ID,
    \"cron_expression\": \"15 2 * * *\",
    \"enabled\": false,
    \"files_mode\": \"own\",
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"fs_snapshot\": \"required\",
    \"backup_sources\": [\"C:\\\\Users\", \"D:\\\\shares\"],
    \"exclude_patterns_raw\": \"?:/Users/*/AppData/Local/Temp\"
}" > /dev/null

# A schedule taking each host's files that was moved onto web-server-01, which
# lists no backup paths yet. Creating it there is refused, but moving it there
# is allowed so the host's paths can be set up afterwards; until then the
# schedule's page warns that no files will be backed up on web-server-01.
WEB_FILES_ID=$(api POST "/api/schedules" "{
    \"name\": \"Web files (paths pending)\",
    \"agent_ids\": [$DB01_ID],
    \"repo_id\": $REPO_DAILY_ID,
    \"cron_expression\": \"45 3 * * *\",
    \"enabled\": false,
    \"files_mode\": \"host\",
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6
}" | jq -r '.id')
api PUT "/api/schedules/$WEB_FILES_ID" "{
    \"cron_expression\": \"45 3 * * *\",
    \"enabled\": false,
    \"agent_ids\": [$DB01_ID, $WEB01_ID]
}" > /dev/null

api POST "/api/schedules" "{
    \"name\": \"Stale nightly report\",
    \"agent_ids\": [$STALE_REPORT_ID],
    \"repo_id\": $STALE_REPORT_REPO_ID,
    \"cron_expression\": \"0 5 * * *\",
    \"enabled\": true,
    \"keep_hourly\": 0,
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"backup_sources\": [\"/opt/app\"]
}" > /dev/null

# Demonstrates the Schedules page's "N host(s) overdue" expand toggle: the
# schedule's own last_run_at/next_run_at look on track (last dispatch a
# couple hours ago, next one tonight), but this target host's own most
# recent backup report is old enough that it's overdue for a daily cron
# (see is_overdue() in crates/server/src/api/stats.rs) - the exact
# "looks fine but the badge says Overdue" scenario the toggle exists to
# explain. No error_message on the report, since this host's problem is
# staleness, not a failure.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL
INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, status, archive_name)
SELECT $STALE_REPORT_ID, $STALE_REPORT_REPO_ID, s.id,
       NOW() - interval '4 days' - interval '5 minutes', NOW() - interval '4 days',
       'success', 'stale-report-01-backup-old'
FROM schedules s WHERE s.name = 'Stale nightly report';

-- The run before it lost its NAS mid-backup, so its archive was set aside as
-- incomplete (docs/scheduling.md#when-a-source-goes-away-during-a-backup).
INSERT INTO backup_reports
    (agent_id, repo_id, schedule_id, started_at, finished_at, status, original_size,
     compressed_size, deduplicated_size, files_processed, duration_secs, warnings,
     error_message, archive_name, incomplete)
SELECT $STALE_REPORT_ID, $STALE_REPORT_REPO_ID, s.id,
       NOW() - interval '5 days' - interval '31 minutes', NOW() - interval '5 days',
       'warning', 4310000000, 910000000, 120000000, 61204, 1840,
       ARRAY['/mnt/nas/photos: scandir: [Errno 112] Host is down'],
       '/mnt/nas/photos: scandir: [Errno 112] Host is down',
       'incomplete:stale-report-01-backup', true
FROM schedules s WHERE s.name = 'Stale nightly report';

UPDATE schedules
SET last_run_at = NOW() - interval '2 hours',
    next_run_at = NOW() + interval '10 hours'
WHERE name = 'Stale nightly report';
SQL

# Fail loudly here rather than leaving the Retry-button e2e test to fail with
# a confusing "Overdue badge never appeared" 20+ minutes later - this makes a
# silently-empty INSERT (e.g. no schedule matched the SELECT) diagnosable
# from the seed step itself instead of guessed at from a downstream test.
STALE_REPORT_COUNT=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT COUNT(*) FROM backup_reports WHERE agent_id = $STALE_REPORT_ID AND archive_name = 'stale-report-01-backup-old'")
if [ "$STALE_REPORT_COUNT" != "1" ]; then
    echo "expected exactly 1 backdated backup_reports row for stale-report-01, found $STALE_REPORT_COUNT" >&2
    exit 1
fi

echo "==> Adding global excludes..."
# /api/excludes stores a single raw_text blob (one pattern per line) - it is not
# a per-pattern collection endpoint.
#
# Borg stores paths without their leading slash and anchors every non-regex
# pattern at the start, so a pattern has to begin with "/" or "*" to reach
# /home/<user>/... - a bare ".cache" would match nothing (docs/excludes.md).
EXCLUDES_RAW_TEXT="*/.cache
*/.local/share/containers
*/.local/share/flatpak
*/.npm
*/Downloads
*/__pycache__
*/node_modules
*.iso
*.pyc
*.swp
*~
/proc
/sys
/tmp
/var/lib/containers
/var/lib/flatpak
/var/lib/snapd"
api PUT "/api/excludes" "$(jq -n --arg raw_text "$EXCLUDES_RAW_TEXT" '{raw_text: $raw_text}')" > /dev/null

echo "==> Creating tags..."
api POST "/api/tags" '{"name":"production","color":"#ef4444","scope":"agent"}' > /dev/null 2>&1 || true
api POST "/api/tags" '{"name":"staging","color":"#f59e0b","scope":"agent"}' > /dev/null 2>&1 || true
api POST "/api/tags" '{"name":"critical","color":"#dc2626","scope":"repo"}' > /dev/null 2>&1 || true
api POST "/api/tags" '{"name":"archival","color":"#6366f1","scope":"repo"}' > /dev/null 2>&1 || true

# Enrollment tokens for the Install command tab of the Add agent dialog: two
# still pending, one restricted to a hostname, and one revoked, so the token
# list shows more than one state.
echo "==> Creating enrollment tokens..."
PRODUCTION_TAG_ID=$(api GET "/api/tags?scope=agent" | jq -r '.[] | select(.name == "production") | .id')
api POST "/api/enrollment-tokens" '{"lifetime_secs":86400}' > /dev/null
api POST "/api/enrollment-tokens" "$(jq -n --argjson tag "${PRODUCTION_TAG_ID:-0}" \
    '{lifetime_secs: 86400, hostname: "build-agent-07", tag_ids: [$tag]}')" > /dev/null
REVOKED_TOKEN_ID=$(api POST "/api/enrollment-tokens" '{"lifetime_secs":3600,"hostname":"old-laptop"}' | jq -r '.token.id')
api DELETE "/api/enrollment-tokens/$REVOKED_TOKEN_ID" > /dev/null

echo "==> Associating repo tags (for config-export coverage)..."
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg <<SQL
INSERT INTO repo_tags (repo_id, tag_id)
SELECT $REPO_DAILY_ID, t.id FROM tags t WHERE t.name = 'critical' AND t.scope = 'repo'
ON CONFLICT DO NOTHING;
INSERT INTO repo_tags (repo_id, tag_id)
SELECT $REPO_WEEKLY_ID, t.id FROM tags t WHERE t.name = 'archival' AND t.scope = 'repo'
ON CONFLICT DO NOTHING;
SQL

echo "==> Creating additional users and roles..."
# Passwords match the usernames (bcrypt cost 10, pre-computed), the same convention
# used for the admin account above, so e2e RBAC tests can log in as these roles.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg <<'SQL'
INSERT INTO users (username, password_hash) VALUES
    ('operator1', '$2b$10$bO6/.9GSDqqTPFqe1CiOGOf2UZt3rxK71x7CfBXlFotSLhT0aUoZ2'),
    ('viewer1', '$2b$10$Ex5wHmqtI7IFdor4vJdXo.6YvqGErhf3PtiKGKCDORiArpZwyg3Ze'),
    ('totpuser', '$2b$10$92LXqE0n28dyZnMu3ZALt.EsjPxgzLcjcOL4Oapg.mGLah7y65bW2')
ON CONFLICT (username) DO UPDATE SET password_hash = EXCLUDED.password_hash;
INSERT INTO user_roles (user_id, role_id)
SELECT u.id, r.id FROM users u, roles r WHERE u.username = 'operator1' AND r.name = 'operator'
ON CONFLICT DO NOTHING;
INSERT INTO user_roles (user_id, role_id)
SELECT u.id, r.id FROM users u, roles r WHERE u.username = 'viewer1' AND r.name = 'viewer'
ON CONFLICT DO NOTHING;
INSERT INTO user_roles (user_id, role_id)
SELECT u.id, r.id FROM users u, roles r WHERE u.username = 'totpuser' AND r.name = 'viewer'
ON CONFLICT DO NOTHING;
-- viewer1 may read server-daily only, so it sees just that repository and the
-- schedules, hosts, reports and statistics behind it (Access Control, "What a
-- User Can See"; e2e/rbac.spec.ts).
INSERT INTO repo_permissions (user_id, repo_id, can_view)
SELECT u.id, r.id, true FROM users u, repos r WHERE u.username = 'viewer1' AND r.name = 'server-daily'
ON CONFLICT (user_id, repo_id) DO UPDATE SET can_view = true;
SQL

echo "==> Creating groups..."
api POST "/api/groups" '{"name":"backend-team","description":"Backend infrastructure engineers"}' > /dev/null 2>&1 || true
api POST "/api/groups" '{"name":"data-team","description":"Database and analytics team"}' > /dev/null 2>&1 || true
# data-team may view and back up database-hourly: its Permissions dialog on
# the Groups page shows a group grant (Access Control docs). It has no members,
# so viewer1 keeps seeing server-daily alone (e2e/rbac.spec.ts).
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg <<'SQL'
INSERT INTO group_repo_permissions (group_id, repo_id, can_view, can_backup)
SELECT g.id, r.id, true, true FROM groups g, repos r WHERE g.name = 'data-team' AND r.name = 'database-hourly'
ON CONFLICT (group_id, repo_id) DO UPDATE SET can_view = true, can_backup = true;
SQL

echo "==> Configuring hostname pattern matching..."
# Demonstrates pattern-based agent matching: archives from any 'web-server-*'
# agent resolve to web-server-01.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg <<SQL
INSERT INTO agent_hostname_patterns (agent_id, pattern)
SELECT id, 'web-server-*' FROM agents WHERE hostname='web-server-01'
ON CONFLICT DO NOTHING;
SQL

echo "==> Setting up repo quotas..."
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg <<SQL
INSERT INTO repo_quotas (repo_id, warn_bytes, critical_bytes, warn_action, critical_action, enabled) VALUES
    ($REPO_DAILY_ID, 10737418240, 16106127360, 'notify_only', 'block_backups', true),
    ($REPO_HOURLY_ID, 5368709120, 8589934592, 'notify_only', 'disable_schedule', true),
    ($REPO_WEEKLY_ID, 1, 1099511627776, 'notify_only', 'notify_only', true)
ON CONFLICT (repo_id) DO NOTHING;
SQL

echo "==> Setting up the localhost repository host's storage quota..."
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg <<SQL
INSERT INTO server_quotas (ssh_host, warn_bytes, critical_bytes, warn_action, critical_action, enabled) VALUES
    ('localhost', 21474836480, 32212254720, 'notify_only', 'block_backups', true)
ON CONFLICT (ssh_host) DO NOTHING;
SQL

echo "==> Adding system events..."
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg <<SQL
-- The failed sync of server-daily holds borg's own words, which an admin reads
-- and viewer1 does not (docs/access-control.md, e2e/rbac.spec.ts).
INSERT INTO system_events (created_at, event_type, hostname, message) VALUES
    (NOW() - interval '5 minutes', 'repo_sync', 'web-server-01', 'Repository sync completed'),
    (NOW() - interval '4 minutes', 'repo_sync', 'db-server-01', 'Repository sync completed'),
    (NOW() - interval '3 minutes', 'repo_sync', 'media-store-01', 'Repository sync completed'),
    (NOW() - interval '2 days', 'repo_sync_slow', 'media-store-01', 'Repository sync took longer than the warning threshold'),
    (NOW() - interval '7 days', 'repo_sync_failed', 'web-server-01', 'periodic sync failed for ''server-daily'' after 62.4s: internal error: borg list failed: Failed to create/acquire the lock /backup/repos/server-daily/lock.exclusive (timeout).'),
    (NOW() - interval '9 days', 'repo_sync_failed', 'db-server-01', 'Repository sync failed: connection refused'),
    (NOW() - interval '1 day', 'auth_failed', 'web-server-01', 'Agent authentication failed: invalid token'),
    (NOW() - interval '6 hours', 'backup_skipped_agent_offline', 'media-store-01', 'Backup for schedule ''Weekly media backup'' could not be started: agent ''media-store-01'' is offline'),
    (NOW() - interval '4 hours', 'backup_skipped_repo_offline', 'db-server-01', 'Backup for schedule ''Hourly database backup'' failed: the host for repository ''database-hourly'' did not answer SSH'),
    (NOW() - interval '5 hours', 'backup_failed_agent_offline', 'offline-due-01', 'Backup for schedule ''Offline agent due soon'' failed: agent ''offline-due-01'' is offline'),
    (NOW() - interval '2 hours', 'schedule_catch_up_abandoned', 'media-weekly', 'Backup for schedule ''Catch-up on an offline repository demo'' missed at 2026-09-13 03:00:00+00 was abandoned: repository ''media-weekly'' did not come back within 3 days'),
    -- What the repository hosts migration writes when it folds two names for
    -- one machine into one host (docs/repository-hosts.md).
    (NOW() - interval '30 days', 'repo_host_migrated', 'localhost', 'Repository ''stale-report-repo'' was reached as 127.0.0.1 and now uses its repository host localhost, which the same SSH host key identifies. If an agent cannot resolve localhost, edit the host''s hostname.');
SQL

echo "==> Acknowledging the older failed sync, so both system-event states exist..."
# One acknowledged and one still-open sync failure: the acknowledged one is
# hidden until the Activity Log's Acknowledged filter asks for it, which is
# exactly what that filter's screenshot needs to show.
DB01_SYNC_EVENT_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT id FROM system_events
     WHERE event_type = 'repo_sync_failed' AND hostname = 'db-server-01'
     ORDER BY created_at DESC LIMIT 1")
if [ -z "$DB01_SYNC_EVENT_ID" ]; then
    echo "expected a db-server-01 repo_sync_failed event to acknowledge, found none" >&2
    exit 1
fi
api POST "/api/stats/system-events/$DB01_SYNC_EVENT_ID/acknowledge" > /dev/null

echo "==> Adding restore history..."
# Restores onto hosts for the Activity Log's Restores tab (docs/restore.md,
# docs/activity.md): one of each finished outcome, and one still waiting for
# its agent. Only offline-due-01, which never connects in the demo, has a
# waiting restore, so the seed never sets a real `borg extract` going.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL > /dev/null
INSERT INTO restore_runs (id, agent_id, repo_id, archive_name, paths, target_path, status, files_restored, error_message, requested_by, created_at, started_at, finished_at) VALUES
    ('3f1c2a9e-5b7d-4e21-9c0a-1d2e3f4a5b01', $WEB01_ID, $REPO_DAILY_ID, 'web-server-01-2026-01-10T02:00:00', ARRAY['var/www/html'], '/tmp/restore', 'success', 1284, NULL, 'admin', NOW() - interval '19 days', NOW() - interval '19 days', NOW() - interval '19 days' + interval '4 minutes'),
    ('3f1c2a9e-5b7d-4e21-9c0a-1d2e3f4a5b02', $DB01_ID, $REPO_HOURLY_ID, 'db-server-01-2026-01-05T13:00:00', ARRAY['var/lib/postgresql/backups'], '/srv/restore', 'failed', NULL, 'borg extract failed: [Errno 28] No space left on device', 'operator1', NOW() - interval '6 days', NOW() - interval '6 days', NOW() - interval '6 days' + interval '11 minutes'),
    ('3f1c2a9e-5b7d-4e21-9c0a-1d2e3f4a5b03', $MEDIA_ID, $REPO_WEEKLY_ID, 'media-store-01-2026-01-04T03:00:00', ARRAY[]::TEXT[], '/', 'cancelled', NULL, NULL, 'admin', NOW() - interval '3 days', NULL, NOW() - interval '3 days' + interval '2 minutes'),
    ('3f1c2a9e-5b7d-4e21-9c0a-1d2e3f4a5b04', $WEB01_ID, $REPO_DAILY_ID, 'web-server-01-2026-01-10T02:00:00', ARRAY['etc/nginx/nginx.conf', 'etc/nginx/sites-enabled'], '/', 'success', 7, NULL, 'admin', NOW() - interval '2 hours', NOW() - interval '2 hours', NOW() - interval '2 hours' + interval '9 seconds'),
    ('3f1c2a9e-5b7d-4e21-9c0a-1d2e3f4a5b05', $OFFLINE_DUE_ID, $REPO_DAILY_ID, 'web-server-01-2026-01-10T02:00:00', ARRAY['etc/hosts'], '/tmp/restore', 'pending', NULL, NULL, 'admin', NOW() - interval '20 minutes', NULL, NULL);

-- Database restores (docs/database-dumps.md#restore-a-database): one into a
-- new database that succeeded, and one replacing a container's database that
-- failed. They name an archive the seed does not create, like the rows above.
INSERT INTO restore_runs (id, agent_id, repo_id, archive_name, paths, target_path, database, status, files_restored, error_message, requested_by, created_at, started_at, finished_at) VALUES
    ('3f1c2a9e-5b7d-4e21-9c0a-1d2e3f4a5b06', $DB01_ID, $REPO_HOURLY_ID, 'db-server-01-2026-01-05T13:00:00',
     ARRAY['var/lib/assimilate/database-dumps/schedule-1/kubernetes/shop/orders-db/orders.pgdump'], NULL,
     '{"source": {"runtime": "kubernetes", "namespace": "shop", "name": "orders-db"}, "database": "orders", "archive_path": "var/lib/assimilate/database-dumps/schedule-1/kubernetes/shop/orders-db/orders.pgdump", "format": "pg_custom", "target": {"mode": "new_database", "name": "orders_restored"}}',
     'success', 1, NULL, 'admin', NOW() - interval '5 hours', NOW() - interval '5 hours', NOW() - interval '5 hours' + interval '3 minutes'),
    ('3f1c2a9e-5b7d-4e21-9c0a-1d2e3f4a5b07', $DB01_ID, $REPO_HOURLY_ID, 'db-server-01-2026-01-05T13:00:00',
     ARRAY['var/lib/assimilate/database-dumps/schedule-1/docker/gitea/db/gitea.pgdump'], NULL,
     '{"source": {"runtime": "docker", "namespace": "gitea", "name": "db"}, "database": "gitea", "archive_path": "var/lib/assimilate/database-dumps/schedule-1/docker/gitea/db/gitea.pgdump", "format": "pg_custom", "target": {"mode": "original"}}',
     'failed', 0, 'pg_restore in container gitea-db-1 failed: exit code 1: pg_restore: error: could not execute query: ERROR:  must be owner of table repository', 'admin', NOW() - interval '4 hours', NOW() - interval '4 hours', NOW() - interval '4 hours' + interval '40 seconds');
SQL

echo "==> Adding audit log entries..."
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg <<SQL
INSERT INTO audit_log (user_id, username, action, target_type, target_id, details, ip_address, created_at) VALUES
    (1, 'admin', 'key_export', 'repo', $REPO_DAILY_ID, '{}', '192.168.1.10', NOW() - interval '30 days'),
    (1, 'admin', 'key_export', 'repo', $REPO_HOURLY_ID, '{}', '192.168.1.10', NOW() - interval '30 days'),
    (1, 'admin', 'key_change_passphrase', 'repo', $REPO_WEEKLY_ID, '{}', '192.168.1.10', NOW() - interval '29 days'),
    (1, 'admin', 'migrate_encryption', 'repo', $REPO_WEEKLY_ID, '{"from":"repokey","to":"repokey-blake2","migrated_path":"/backups/media-weekly.migrated-2026-01-01"}', '192.168.1.10', NOW() - interval '28 days'),
    (1, 'admin', 'download_files', 'repo', $REPO_DAILY_ID, '{"archive":"web-server-01-2026-01-10T02:00:00","paths":["etc/nginx/nginx.conf"],"path_count":1}', '192.168.1.10', NOW() - interval '20 days'),
    (1, 'admin', 'restore_files', 'repo', $REPO_DAILY_ID, '{"archive":"web-server-01-2026-01-10T02:00:00","paths":["var/www/html"],"path_count":1,"target_path":"/tmp/restore","hostname":"web-server-01"}', '192.168.1.10', NOW() - interval '19 days'),
    (1, 'admin', 'restore_database', 'repo', $REPO_HOURLY_ID, '{"archive":"db-server-01-2026-01-05T13:00:00","archive_path":"var/lib/assimilate/database-dumps/schedule-1/kubernetes/shop/orders-db/orders.pgdump","source":{"runtime":"kubernetes","namespace":"shop","name":"orders-db"},"database":"orders","target":{"mode":"new_database","name":"orders_restored"},"hostname":"db-server-01"}', '192.168.1.10', NOW() - interval '5 hours'),
    (1, 'admin', 'delete_archive', 'repo', $REPO_HOURLY_ID, '{"archive":"db-server-01-2026-01-05T13:00:00"}', '192.168.1.10', NOW() - interval '10 days'),
    (1, 'admin', 'delete_archive', 'repo', $REPO_HOURLY_ID, '{"archive":"db-server-01-2026-01-04T13:00:00","forced":true}', '192.168.1.10', NOW() - interval '10 days' + interval '10 minutes'),
    (1, 'admin', 'delete_archive', 'repo', $REPO_DAILY_ID, '{"archive":"old-webserver-2025-12-01T02:00:00","unconfirmed":true}', '192.168.1.10', NOW() - interval '9 days'),
    (1, 'admin', 'reveal_repo_passphrase', 'repo', $REPO_DAILY_ID, '{}', '192.168.1.10', NOW() - interval '26 days'),
    (1, 'admin', 'export_archive', 'repo', $REPO_DAILY_ID, '{"archive":"web-server-01-2026-01-10T02:00:00","path":"etc"}', '192.168.1.10', NOW() - interval '20 days' + interval '5 minutes'),
    (1, 'admin', 'mount_archive', 'repo', $REPO_DAILY_ID, '{"archive":"web-server-01-2026-01-10T02:00:00","mount_point":null,"hostname":"web-server-01"}', '192.168.1.10', NOW() - interval '19 days'),
    (NULL, 'system', 'unmount_archive', 'repo', $REPO_DAILY_ID, '{"archive":"web-server-01-2026-01-10T02:00:00","hostname":"web-server-01","reason":"idle"}', NULL, NOW() - interval '19 days' + interval '47 minutes'),
    (1, 'admin', 'add_archive_tag', 'repo', $REPO_DAILY_ID, '{"archive":"web-server-01-2026-01-10T02:00:00","tag":"pre-upgrade"}', '192.168.1.10', NOW() - interval '18 days'),
    (1, 'admin', 'break_lock', 'repo', $REPO_HOURLY_ID, '{}', '192.168.1.10', NOW() - interval '7 days'),
    (1, 'admin', 'exec_borg', 'repo', $REPO_DAILY_ID, '{"subcommand":"prune","args":["--dry-run","--list","--keep-daily","7"]}', '192.168.1.10', NOW() - interval '6 days'),
    (1, 'admin', 'key_import', 'repo', $REPO_HOURLY_ID, '{}', '192.168.1.10', NOW() - interval '1 hour'),
    (1, 'admin', 'set_repo_quota', 'repo', $REPO_HOURLY_ID, '{"limits":{"warn_bytes":5368709120,"critical_bytes":8589934592,"warn_action":"notify_only","critical_action":"disable_schedule","enabled":true}}', '192.168.1.10', NOW() - interval '27 days'),
    (1, 'admin', 'set_server_quota', NULL, NULL, '{"ssh_host":"localhost","limits":{"warn_bytes":21474836480,"critical_bytes":32212254720,"warn_action":"notify_only","critical_action":"block_backups","enabled":true}}', '192.168.1.10', NOW() - interval '27 days' + interval '5 minutes');
SQL

# Sign-ins and changes to who can do what (docs/audit-log.md). The seed's own API
# calls above (its login, the groups and the notification channels below) record
# more of these live; these rows add a history of the rest.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg <<SQL
INSERT INTO audit_log (user_id, username, action, target_type, target_id, details, ip_address, created_at) VALUES
    (1, 'admin', 'login', 'user', 1, '{"method":"password"}', '192.168.1.10', NOW() - interval '31 days'),
    (1, 'admin', 'create_user', 'user', (SELECT id FROM users WHERE username = 'operator1'), '{"username":"operator1"}', '192.168.1.10', NOW() - interval '31 days' + interval '5 minutes'),
    (1, 'admin', 'set_user_roles', 'user', (SELECT id FROM users WHERE username = 'operator1'), '{"username":"operator1","before":["viewer"],"after":["operator"]}', '192.168.1.10', NOW() - interval '31 days' + interval '6 minutes'),
    (1, 'admin', 'set_repo_permission', 'repo', $REPO_DAILY_ID, '{"username":"operator1","before":["view"],"after":["view","backup","extract"]}', '192.168.1.10', NOW() - interval '31 days' + interval '8 minutes'),
    (1, 'admin', 'create_role', 'role', (SELECT MAX(id) + 1 FROM roles), '{"name":"auditors","permissions":["view_all_repos"]}', '192.168.1.10', NOW() - interval '31 days' + interval '10 minutes'),
    (1, 'admin', 'update_role', 'role', (SELECT MAX(id) + 1 FROM roles), '{"name":"backup-auditors","previous_name":"auditors","before":["view_all_repos"],"after":["view_all_repos","manage_tags"]}', '192.168.1.10', NOW() - interval '31 days' + interval '12 minutes'),
    (1, 'admin', 'delete_role', 'role', (SELECT MAX(id) + 1 FROM roles), '{"name":"backup-auditors"}', '192.168.1.10', NOW() - interval '30 days'),
    (1, 'admin', 'reset_password', 'user', (SELECT id FROM users WHERE username = 'viewer1'), '{"username":"viewer1"}', '192.168.1.10', NOW() - interval '25 days'),
    (1, 'admin', 'regenerate_agent_token', 'agent', $WEB01_ID, '{"hostname":"web-server-01","domain":null}', '192.168.1.10', NOW() - interval '22 days'),
    ((SELECT id FROM users WHERE username = 'operator1'), 'operator1', 'start_agent_deploy', 'agent', $WEB01_ID, '{"hostname":"web-server-01","domain":null,"ssh_host":"10.0.4.11","ssh_user":"root","ssh_port":22,"server_url":"https://backup.example.com","force":false}', '10.0.4.21', NOW() - interval '4 days'),
    ((SELECT id FROM users WHERE username = 'operator1'), 'operator1', 'finish_agent_deploy', 'agent', $WEB01_ID, '{"hostname":"web-server-01","domain":null,"outcome":"failed","error":"failed to connect to 10.0.4.11:22: connection refused"}', '10.0.4.21', NOW() - interval '4 days' + interval '2 seconds'),
    ((SELECT id FROM users WHERE username = 'operator1'), 'operator1', 'start_agent_deploy', 'agent', $WEB01_ID, '{"hostname":"web-server-01","domain":null,"ssh_host":"web-server-01.example.com","ssh_user":"root","ssh_port":22,"server_url":"https://backup.example.com","force":false}', '10.0.4.21', NOW() - interval '4 days' + interval '5 minutes'),
    ((SELECT id FROM users WHERE username = 'operator1'), 'operator1', 'finish_agent_deploy', 'agent', $WEB01_ID, '{"hostname":"web-server-01","domain":null,"outcome":"succeeded","error":null}', '10.0.4.21', NOW() - interval '4 days' + interval '6 minutes'),
    (1, 'admin', 'create_api_token', 'api_token', 1, '{"name":"monitoring"}', '192.168.1.10', NOW() - interval '21 days'),
    (1, 'admin', 'delete_api_token', 'api_token', 1, '{"name":"monitoring","owner":"admin"}', '192.168.1.10', NOW() - interval '15 days'),
    (1, 'admin', 'create_notification_rule', 'notification_rule', 1, '{"channel_id":1,"event_type":"backup_failed","repo_id":null,"agent_id":null}', '192.168.1.10', NOW() - interval '14 days'),
    (1, 'admin', 'delete_notification_channel', 'notification_channel', 1, '{"name":"Old Slack Hook","channel_type":"webhook"}', '192.168.1.10', NOW() - interval '13 days'),
    ((SELECT id FROM users WHERE username = 'operator1'), 'operator1', 'login', 'user', (SELECT id FROM users WHERE username = 'operator1'), '{"method":"password"}', '10.0.4.21', NOW() - interval '3 days'),
    ((SELECT id FROM users WHERE username = 'operator1'), 'operator1', 'logout', 'user', (SELECT id FROM users WHERE username = 'operator1'), '{}', '10.0.4.21', NOW() - interval '3 days' + interval '40 minutes'),
    ((SELECT id FROM users WHERE username = 'totpuser'), 'totpuser', 'login', 'user', (SELECT id FROM users WHERE username = 'totpuser'), '{"method":"totp"}', '10.0.4.35', NOW() - interval '2 days');
SQL

echo "==> Adding notification channels and rules..."
# Ops Webhook is created through the API, not inserted directly: the server encrypts its
# Authorization header value into notification_channel_headers and never returns it, so the
# edit dialog lists the header by name with "Saved - leave blank to keep it". SQL alone cannot
# produce that ciphertext. It also carries its own title/body template (independent of every
# other channel's) to demonstrate the per-channel notification content feature.
api POST "/api/notifications/channels" '{
    "name": "Ops Webhook",
    "channel_type": "webhook",
    "config": {
        "url": "https://hooks.example.com/assimilate",
        "headers": { "Authorization": "Bearer demo-token" },
        "title_template": "ALERT: {{event}} -- {{host}}",
        "body_template": "{{repository}} - {{duration}} - {{dedup_size}} new\n{{error}}"
    },
    "link": { "target": "custom", "url": "https://status.example.com/backups" }
}' > /dev/null

# Admin Email is created through the API, not inserted directly: the server encrypts its SMTP
# password into notification_channels.smtp_password_encrypted and never returns it, so the
# edit dialog shows "Saved - leave blank to keep it". SQL alone cannot produce that ciphertext.
# It is left on the shared default content template (which already includes the deduplicated
# size on a successful backup), and on the automatic link: each message opens the page about
# what it reports. Ops Webhook links to an own status page instead (docs/notifications.md).
# It also sends the weekly summary report, whose preview shows the seeded backups.
ADMIN_EMAIL_ID=$(api POST "/api/notifications/channels" '{
    "name": "Admin Email",
    "channel_type": "email",
    "config": {
        "smtp_host": "smtp.example.com",
        "smtp_port": 587,
        "smtp_user": "backups@example.com",
        "smtp_password": "demo-smtp-password",
        "security": "starttls",
        "from_address": "backups@example.com",
        "to_addresses": ["admin@example.com"]
    }
}' | jq -r '.id')
api PUT "/api/notifications/channels/$ADMIN_EMAIL_ID/report" \
    '{"frequency":"weekly","weekday":"monday","time":"07:00"}' > /dev/null

# Phone Alerts is an ntfy channel, created through the API because the server encrypts its access
# token into notification_channels.secret_encrypted and only reports has_secret. It covers the
# messaging services: its page shows the server, topic, priority and tags, and "Saved" for the
# token.
api POST "/api/notifications/channels" '{
    "name": "Phone Alerts",
    "channel_type": "ntfy",
    "config": {
        "server_url": "https://ntfy.example.com",
        "topic": "assimilate-demo",
        "priority": "high",
        "tags": ["floppy_disk"]
    },
    "secret": "tk_demo_access_token"
}' > /dev/null

PGPASSWORD=borg_demo psql -h postgres -U borg -d borg <<SQL

INSERT INTO notification_rules (channel_id, event_type, enabled)
SELECT c.id, e.event_type, true
FROM notification_channels c,
     (VALUES ('backup_failed'), ('backup_warning'), ('agent_disconnected'), ('schedule_auto_disabled'), ('backup_skipped_agent_offline'), ('backup_skipped_repo_offline'), ('backup_waiting_for_host'), ('backup_file_changed'), ('backup_catch_up_abandoned'), ('canary_failed'), ('backup_incomplete'), ('offsite_copy_failed'), ('offsite_copy_behind'), ('restore_test_failed'), ('archives_vanished'), ('archive_deletion_requested'))
         AS e(event_type)
WHERE c.name = 'Ops Webhook';

INSERT INTO notification_rules (channel_id, event_type, enabled)
SELECT c.id, e.event_type, true
FROM notification_channels c,
     (VALUES ('backup_failed'), ('backup_success'), ('agent_connected'), ('agent_disconnected')) AS e(event_type)
WHERE c.name = 'Admin Email';

INSERT INTO notification_rules (channel_id, event_type, enabled)
SELECT c.id, e.event_type, true
FROM notification_channels c,
     (VALUES ('backup_failed'), ('canary_failed'), ('schedule_auto_disabled')) AS e(event_type)
WHERE c.name = 'Phone Alerts';
SQL

echo "==> Adding notification delivery history..."
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg <<SQL
INSERT INTO notification_deliveries (channel_id, event_type, payload, status, error_message, attempted_at)
SELECT c.id, 'backup_failed',
    '{"event_type":"backup_failed","hostname":"web-server-01","repo_name":"server-daily","status":"failed","error_message":"Repository lock could not be acquired","timestamp":"2026-01-15T03:00:12Z","schedule_name":"Nightly Server Backup","run_id":"8f2e1a3c-6b7a-4e9a-9c2b-8f6a2e0b1c9d","duration_secs":8,"warnings":[],"next_run_at":"2026-01-16T03:00:00Z","activity_url":"http://localhost:8080/activity?category=backup&run_id=8f2e1a3c-6b7a-4e9a-9c2b-8f6a2e0b1c9d"}',
    'failed',
    'webhook delivery failed: could not resolve host: hooks.example.com',
    NOW() - interval '7 days'
FROM notification_channels c WHERE c.name = 'Ops Webhook';

INSERT INTO notification_deliveries (channel_id, event_type, payload, status, error_message, attempted_at)
SELECT c.id, 'backup_warning',
    '{"event_type":"backup_warning","hostname":"web-server-01","repo_name":"server-daily","status":"warning","timestamp":"2026-01-14T01:04:32Z","schedule_name":"Nightly Server Backup","run_id":"3c7d9e21-4b5a-4f8e-9a1c-2d6e8f0b3a5c","duration_secs":272,"original_size":13314562048,"compressed_size":3328599655,"deduplicated_size":883326812,"files_processed":184203,"warnings":["file changed while reading: /var/log/app.log"],"next_run_at":"2026-01-15T01:00:00Z","activity_url":"http://localhost:8080/activity?category=backup&run_id=3c7d9e21-4b5a-4f8e-9a1c-2d6e8f0b3a5c"}',
    'sent',
    NULL,
    NOW() - interval '1 day'
FROM notification_channels c WHERE c.name = 'Ops Webhook';

INSERT INTO notification_deliveries (channel_id, event_type, payload, status, error_message, attempted_at)
SELECT c.id, 'schedule_auto_disabled',
    '{"event_type":"schedule_auto_disabled","hostname":"auto-disabled-01","repo_name":"server-daily","schedule_name":"Auto-disabled demo","status":"auto_disabled","error_message":"agent ''auto-disabled-01'' stayed unreachable","timestamp":"2026-01-13T06:00:00Z"}',
    'sent',
    NULL,
    NOW() - interval '2 days'
FROM notification_channels c WHERE c.name = 'Ops Webhook';

INSERT INTO notification_deliveries (channel_id, event_type, payload, status, error_message, attempted_at)
SELECT c.id, 'backup_skipped_agent_offline',
    '{"event_type":"backup_skipped_agent_offline","hostname":"media-store-01","repo_name":"media-weekly","schedule_name":"Weekly media backup","status":"skipped","error_message":"agent ''media-store-01'' is offline","timestamp":"2026-01-15T06:00:00Z"}',
    'sent',
    NULL,
    NOW() - interval '6 hours'
FROM notification_channels c WHERE c.name = 'Ops Webhook';

INSERT INTO notification_deliveries (channel_id, event_type, payload, status, error_message, attempted_at)
SELECT c.id, 'backup_skipped_repo_offline',
    '{"event_type":"backup_skipped_repo_offline","hostname":"db-server-01","repo_name":"database-hourly","schedule_name":"Hourly database backup","status":"skipped","error_message":"the host for repository ''database-hourly'' did not answer SSH","timestamp":"2026-01-15T08:00:00Z"}',
    'sent',
    NULL,
    NOW() - interval '4 hours'
FROM notification_channels c WHERE c.name = 'Ops Webhook';

INSERT INTO notification_deliveries (channel_id, event_type, payload, status, error_message, attempted_at)
SELECT c.id, 'backup_file_changed',
    '{"event_type":"backup_file_changed","hostname":"web-server-01","repo_name":"server-daily","status":"warning","timestamp":"2026-01-15T01:04:40Z","schedule_name":"Nightly Server Backup","duration_secs":280,"original_size":13320000000,"compressed_size":3330000000,"deduplicated_size":871000000,"files_processed":184251,"warnings":["/var/log/nginx/access.log: file changed while we backed it up"],"error_message":"/var/log/nginx/access.log: file changed while we backed it up","next_run_at":"2026-01-16T01:00:00Z"}',
    'sent',
    NULL,
    NOW() - interval '3 hours'
FROM notification_channels c WHERE c.name = 'Ops Webhook';

INSERT INTO notification_deliveries (channel_id, event_type, payload, status, error_message, attempted_at)
SELECT c.id, 'backup_catch_up_abandoned',
    '{"event_type":"backup_catch_up_abandoned","hostname":"media-store-01","repo_name":"media-weekly","schedule_name":"Weekly media backup","status":"abandoned","error_message":"host ''media-store-01'' did not come back within 3 days","timestamp":"2026-01-15T09:00:00Z"}',
    'sent',
    NULL,
    NOW() - interval '2 hours'
FROM notification_channels c WHERE c.name = 'Ops Webhook';

INSERT INTO notification_deliveries (channel_id, event_type, payload, status, error_message, attempted_at)
SELECT c.id, 'backup_incomplete',
    '{"event_type":"backup_incomplete","hostname":"stale-report-01","repo_name":"stale-report-repo","status":"warning","timestamp":"2026-01-10T01:30:40Z","schedule_name":"Stale nightly report","duration_secs":1840,"original_size":4310000000,"compressed_size":910000000,"deduplicated_size":120000000,"files_processed":61204,"warnings":["/mnt/nas/photos: scandir: [Errno 112] Host is down"],"error_message":"/mnt/nas/photos: scandir: [Errno 112] Host is down"}',
    'sent',
    NULL,
    NOW() - interval '5 days'
FROM notification_channels c WHERE c.name = 'Ops Webhook';
SQL

echo "==> Adding SSH tunnel entry for loopback agent communication..."
api POST "/api/tunnels" "{\"agent_id\":$MEDIA_ID,\"ssh_host\":\"127.0.0.1\",\"ssh_user\":\"borg\",\"ssh_port\":22,\"tunnel_port\":18080,\"enabled\":true}" > /dev/null

echo "==> Warming the archive content index..."
# Browsing an archive builds its content index in the background (one compressed
# blob per directory in archive_dirs). Doing it here means the archive browser
# has contents to show as soon as the demo comes up, instead of showing an
# "indexing" spinner on the first screenshot, and it exercises the packed
# storage layout end to end.
NEWEST_WEB01_ARCHIVE=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT br.archive_name FROM backup_reports br \
     WHERE br.repo_id = $REPO_DAILY_ID AND br.archive_name LIKE 'web-server-01-backup-%' \
     ORDER BY br.started_at DESC LIMIT 1")
api GET "/api/repos/$REPO_DAILY_ID/archives/$NEWEST_WEB01_ARCHIVE/contents" > /dev/null

# Wait on the indexing job's own status rather than on archive_dirs having rows.
# replace_archive_dirs deletes the archive's rows and re-inserts them in batches
# without a wrapping transaction, so a row count can be non-zero while the index
# is still half-written; the job only reaches 'done' once indexing has finished,
# which is the same signal the API uses before serving the stored index.
INDEX_WAIT=0
INDEX_STATUS=""
while [ "$INDEX_WAIT" -lt 60 ]; do
    INDEX_STATUS=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
        "SELECT j.status FROM archive_index_jobs j JOIN archives a ON a.id = j.archive_id \
         WHERE a.repo_id = $REPO_DAILY_ID AND a.name = '$NEWEST_WEB01_ARCHIVE'")
    case "$INDEX_STATUS" in
        done) break ;;
        failed)
            echo "archive content indexing for '$NEWEST_WEB01_ARCHIVE' failed" >&2
            exit 1
            ;;
        *) ;;
    esac
    sleep 1
    INDEX_WAIT=$((INDEX_WAIT + 1))
done
if [ "$INDEX_STATUS" != "done" ]; then
    echo "archive content index for '$NEWEST_WEB01_ARCHIVE' did not finish indexing" \
        "(last status: ${INDEX_STATUS:-none})" >&2
    exit 1
fi

# The job is done, so the blobs are fully written: check the packed layout really
# was populated and the demo browser has something to show.
INDEXED_DIRS=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT COUNT(*) FROM archive_dirs d JOIN archives a ON a.id = d.archive_id \
     WHERE a.repo_id = $REPO_DAILY_ID AND a.name = '$NEWEST_WEB01_ARCHIVE'")
if [ "$INDEXED_DIRS" -eq 0 ]; then
    echo "archive content index for '$NEWEST_WEB01_ARCHIVE' never populated archive_dirs" >&2
    exit 1
fi

echo "==> Working out an archive's growth..."
# One web-server-01 archive holds a release tarball and a debug log no other
# archive has (see start-agent.sh), so its Growth view shows where its
# deduplicated size went. It is the one that added the most, the same pick as
# seededGrowthArchive in frontend/e2e/fixtures.ts. Asking for it starts the breakdown in the background;
# waiting here means the view is ready when the demo comes up.
GROWTH_ARCHIVE=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT br.archive_name FROM backup_reports br \
     WHERE br.repo_id = $REPO_DAILY_ID AND br.archive_name LIKE 'web-server-01-backup-%' \
     ORDER BY br.deduplicated_size DESC LIMIT 1")
api GET "/api/repos/$REPO_DAILY_ID/archives/$GROWTH_ARCHIVE/growth" > /dev/null
GROWTH_WAIT=0
GROWTH_STATUS=""
while [ "$GROWTH_WAIT" -lt 120 ]; do
    GROWTH_STATUS=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
        "SELECT g.status FROM archive_growth g JOIN archives a ON a.id = g.archive_id \
         WHERE a.repo_id = $REPO_DAILY_ID AND a.name = '$GROWTH_ARCHIVE'")
    case "$GROWTH_STATUS" in
        done) break ;;
        failed)
            echo "archive growth for '$GROWTH_ARCHIVE' failed" >&2
            exit 1
            ;;
        *) ;;
    esac
    sleep 1
    GROWTH_WAIT=$((GROWTH_WAIT + 1))
done
if [ "$GROWTH_STATUS" != "done" ]; then
    echo "archive growth for '$GROWTH_ARCHIVE' did not finish" \
        "(last status: ${GROWTH_STATUS:-none})" >&2
    exit 1
fi

echo "==> Adding archive tags..."
# Tag real imported archives (by joining backup_reports -> archives) rather than
# guessing names -- the most recent and 3rd-most-recent web-server-01 archives.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg <<SQL
INSERT INTO archive_tags (archive_id, tag, created_by)
SELECT a.id, 'pre-upgrade', 1
FROM archives a
JOIN backup_reports br ON a.repo_id = br.repo_id AND a.name = br.archive_name
WHERE br.repo_id = $REPO_DAILY_ID AND br.archive_name LIKE 'web-server-01-backup-%'
ORDER BY br.started_at DESC LIMIT 1
ON CONFLICT DO NOTHING;

INSERT INTO archive_tags (archive_id, tag, created_by)
SELECT a.id, 'weekly-baseline', 1
FROM archives a
JOIN backup_reports br ON a.repo_id = br.repo_id AND a.name = br.archive_name
WHERE br.repo_id = $REPO_DAILY_ID AND br.archive_name LIKE 'web-server-01-backup-%'
ORDER BY br.started_at DESC OFFSET 2 LIMIT 1
ON CONFLICT DO NOTHING;
SQL

echo "==> Adding warnings to the most recent web-server-01 backup report..."
# Also the demo's coverage of the recent-backups preview's "View warnings"
# jump (see docs/agents.md, docs/scheduling.md): this run is web-server-01's
# newest, so the button is on the first row of both the host's and the
# schedule's Overview preview. Keep it the newest if this block is edited.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<'SQL' > /dev/null
-- The first warning is deliberately long-winded, since borg emits
-- multi-sentence diagnostics: the activity log shows it in full, while a
-- dashboard Needs Attention finding built from it gets capped and clamped
-- rather than growing a row as tall as the message happens to be.
UPDATE backup_reports
SET warnings = ARRAY[
        'file changed while we backed it up: /var/www/config.php - the size or inode changed between stat() and read(), so the archived copy may not match the file on disk; borg archived the version it read first and continued with the remaining backup sources',
        'slow read on /var/log/nginx/access.log'
    ],
    -- The agent populates error_message for warning-only runs too (the
    -- backup_warning notification path reads it); the UI hides the
    -- redundant Error box for warning-status reports instead of the agent
    -- dropping the message, so this mirrors real agent behavior.
    error_message = 'file changed while we backed it up: /var/www/config.php - the size or inode changed between stat() and read(), so the archived copy may not match the file on disk; borg archived the version it read first and continued with the remaining backup sources; slow read on /var/log/nginx/access.log',
    status = 'warning'
WHERE id = (
    SELECT id FROM backup_reports
    WHERE agent_id = (SELECT id FROM agents WHERE hostname = 'web-server-01')
      AND archive_name LIKE 'web-server-01-backup-%'
    ORDER BY started_at DESC
    LIMIT 1
);
SQL

echo "==> Acknowledging that warning, so the Activity Log demonstrates both states..."
# The remaining seeded failures/warnings (db-server-01's outage below, the
# hourly failure, the failed-report-cleanup targets) stay unacknowledged, so
# the activity screenshot shows what still needs attention, while switching
# the Acknowledged filter to Shown reveals this reviewed one alongside them.
WEB01_WARNING_REPORT_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT id FROM backup_reports
     WHERE agent_id = (SELECT id FROM agents WHERE hostname = 'web-server-01')
       AND archive_name LIKE 'web-server-01-backup-%'
     ORDER BY started_at DESC LIMIT 1")
if [ -z "$WEB01_WARNING_REPORT_ID" ]; then
    echo "expected a web-server-01 backup report to acknowledge, found none" >&2
    exit 1
fi
api POST "/api/stats/activity/$WEB01_WARNING_REPORT_ID/acknowledge" > /dev/null

echo "==> Seeding a warning run borg never explained on media-store-01..."
# borg exits 1 for "finished with warnings" but does not always say what the
# warning was; all the agent used to have was borg's own `--show-rc` footer,
# "terminating with warning status, rc 1", which repeats the exit code and
# explains nothing (see docs/activity.md). The agent now drops that footer and
# records what it does know instead, so the demo carries one run in that shape.
# Acknowledged immediately, like web-server-01's above, so it does not add an
# outstanding finding - switch the Activity Log's Acknowledged filter to Shown
# to see it. archive_name stays NULL for the same reason as the db-server-01
# incident below: media-weekly is synced, and a report naming an archive that
# no real `borg list` returns is reconciled away within minutes.
# The INSERT is wrapped in a CTE so psql prints the returned id and nothing
# else: a bare `INSERT ... RETURNING` also prints its `INSERT 0 1` status tag,
# which would end up inside the captured id and turn the acknowledge call below
# into a request for a nonexistent path.
MEDIA_UNEXPLAINED_REPORT_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc "
WITH inserted AS (
INSERT INTO backup_reports
    (agent_id, repo_id, schedule_id, started_at, finished_at, status,
     original_size, compressed_size, deduplicated_size, files_processed,
     duration_secs, error_message, warnings)
SELECT $MEDIA_ID, $REPO_WEEKLY_ID, s.id,
       NOW() - interval '2 days' - interval '11 minutes',
       NOW() - interval '2 days',
       'warning',
       21474836480, 15032385536, 2147483648, 18435, 660,
       'borg exited with code 1 but reported no warning or error explaining why; last borg output: Creating archive at \"ssh://borg@localhost/./backup/repos/media-weekly::media-store-01-weekly\"',
       ARRAY['borg exited with code 1 but reported no warning or error explaining why; last borg output: Creating archive at \"ssh://borg@localhost/./backup/repos/media-weekly::media-store-01-weekly\"']
FROM (SELECT id FROM schedules WHERE repo_id = $REPO_WEEKLY_ID ORDER BY id LIMIT 1) s
RETURNING id
)
SELECT id FROM inserted")
if [ -z "$MEDIA_UNEXPLAINED_REPORT_ID" ]; then
    echo "expected to seed a media-store-01 warning report, inserted none" >&2
    exit 1
fi
api POST "/api/stats/activity/$MEDIA_UNEXPLAINED_REPORT_ID/acknowledge" > /dev/null

echo "==> Seeding a run whose prune lost the SSH relay on media-store-01..."
# The server (or a reverse proxy in front of it) restarted while borg prune
# logged in, after borg create had written the archive: the agent retried
# prune, the relay stayed gone, and the run ended with a warning naming the
# relay rather than ssh's "Permission denied (publickey)" (see
# docs/ssh-agent-forwarding.md#when-the-connection-drops-during-a-backup).
# Older than the unexplained-warning run above, so the schedule's latest runs
# stay as they were, and acknowledged like it; archive_name stays NULL for
# the same reason.
MEDIA_RELAY_REPORT_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc "
WITH inserted AS (
INSERT INTO backup_reports
    (agent_id, repo_id, schedule_id, started_at, finished_at, status,
     original_size, compressed_size, deduplicated_size, files_processed,
     duration_secs, error_message, warnings)
SELECT $MEDIA_ID, $REPO_WEEKLY_ID, s.id,
       NOW() - interval '9 days' - interval '14 minutes',
       NOW() - interval '9 days',
       'warning',
       21474836480, 15032385536, 1073741824, 18402, 840,
       'borg prune could not log in to the repository host: the agent''s connection to the server dropped, taking the SSH relay that lends it the login key with it (tried 4 time(s)). The archive was written; old archives were not pruned and the repository was not compacted; the next run does it.',
       ARRAY['borg prune could not log in to the repository host: the agent''s connection to the server dropped, taking the SSH relay that lends it the login key with it (tried 4 time(s)). The archive was written; old archives were not pruned and the repository was not compacted; the next run does it.']
FROM (SELECT id FROM schedules WHERE repo_id = $REPO_WEEKLY_ID ORDER BY id LIMIT 1) s
RETURNING id
)
SELECT id FROM inserted")
if [ -z "$MEDIA_RELAY_REPORT_ID" ]; then
    echo "expected to seed a media-store-01 relay-loss warning report, inserted none" >&2
    exit 1
fi
api POST "/api/stats/activity/$MEDIA_RELAY_REPORT_ID/acknowledge" > /dev/null

echo "==> Seeding a run whose canary check failed on media-store-01..."
# The archive was written, but borg could not extract the canary file from it,
# so the run is a warning whose detail shows "Canary check: Failed" (see
# docs/scheduling.md#canary-check). Older than the runs above and acknowledged
# like them; archive_name stays NULL for the same reason.
MEDIA_CANARY_REPORT_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc "
WITH inserted AS (
INSERT INTO backup_reports
    (agent_id, repo_id, schedule_id, started_at, finished_at, status,
     original_size, compressed_size, deduplicated_size, files_processed,
     duration_secs, canary_passed, error_message, warnings)
SELECT $MEDIA_ID, $REPO_WEEKLY_ID, s.id,
       NOW() - interval '16 days' - interval '12 minutes',
       NOW() - interval '16 days',
       'warning',
       21474836480, 15032385536, 1181116006, 18377, 720, false,
       w.message, ARRAY[w.message]
FROM (SELECT id FROM schedules WHERE repo_id = $REPO_WEEKLY_ID ORDER BY id LIMIT 1) s,
     (VALUES ('canary check of archive ''media-store-01-weekly'' failed, it may not restore: borg command failed: borg extract canary exited with code 2: UnpackException: invalid item metadata')) AS w(message)
RETURNING id
)
SELECT id FROM inserted")
if [ -z "$MEDIA_CANARY_REPORT_ID" ]; then
    echo "expected to seed a media-store-01 canary warning report, inserted none" >&2
    exit 1
fi
api POST "/api/stats/activity/$MEDIA_CANARY_REPORT_ID/acknowledge" > /dev/null

echo "==> Seeding a failed pre-backup hook command on media-store-01..."
# Demonstrates the failure detail view's command-output block (see
# docs/scheduling.md#pre--and-post-backup-commands): a hook command's exit
# code alone rarely explains anything, so the agent now folds both its
# stdout and stderr into error_message, one labelled section each, the same
# shape run_hook_command in crates/agent/src/backup.rs produces for a real
# failure. The message also says where the command is defined: media-store-01
# has commands of its own, but this schedule has its own files, so only the
# schedule's run, and "Edit command" (failed_command_source) opens the
# schedule. Left unacknowledged, unlike the warning above, so it shows up in
# the Activity Log's default Needs Attention view without switching filters.
# Being newer than the warning run above, it is also the schedule's latest
# completed run: the Agents list must still report that earlier warning run as
# media-store-01's last backup (see docs/agents.md), not "Never". Being the
# newest run of its (host, repository) copy is also what gives it a Retry
# button once opened in the Activity log (docs/activity.md#retrying-a-failed-run).
MEDIA_HOOK_FAILURE_REPORT_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc "
WITH inserted AS (
INSERT INTO backup_reports
    (agent_id, repo_id, schedule_id, started_at, finished_at, status, failed_command_source,
     error_message)
SELECT $MEDIA_ID, $REPO_WEEKLY_ID, s.id,
       NOW() - interval '1 day' - interval '20 seconds',
       NOW() - interval '1 day',
       'failed',
       'schedule',
       'pre-backup command 1 of 1 failed with exit code 1' || chr(10) ||
       'Defined in: schedule \"' || s.name || '\" (own files). ' ||
       'The commands set on host media-store-01 are not used.' || chr(10) ||
       'stdout:' || chr(10) ||
       'creating LVM snapshot media-snap-1768000000' || chr(10) ||
       'stderr:' || chr(10) ||
       'lvcreate: Snapshot origin volume /dev/vg0/media not found.'
FROM (SELECT id, name FROM schedules WHERE repo_id = $REPO_WEEKLY_ID ORDER BY id LIMIT 1) s
RETURNING id
)
SELECT id FROM inserted")
if [ -z "$MEDIA_HOOK_FAILURE_REPORT_ID" ]; then
    echo "expected to seed a media-store-01 hook failure report, inserted none" >&2
    exit 1
fi

echo "==> Seeding a recovered outage on db-server-01..."
# Feeds the agent detail Overview's run strip, which draws one cell per run
# rather than reducing a window of days to a percentage. Three *consecutive*
# failures followed by successes is the case the strip exists to show: the
# same three failures scattered across the window would be a standing
# problem, while contiguous ones are a single incident that has since
# recovered. Only the contiguous shape earns the "Incident" chip.
#
# These are also the demo's failed rows in a recent-backups preview, where
# they carry the "View error" jump to their output (see docs/agents.md):
# db-server-01 backs up hourly, so runs 4-6 hours old are still inside the
# five rows a preview shows.
#
# archive_name stays NULL, which is both true (a failed backup writes no
# archive) and load-bearing: delete_archive_records_by_names reconciles a
# synced repo by deleting reports whose archive_name is absent from a real
# `borg list`, and `archive_name = ANY(...)` never matches NULL - so unlike
# the stale-report demo these rows survive in a repo that does get synced.
#
# Only the rows inserted here are counted: the schedule is a real hourly one,
# so its own run fails too when seeding crosses a full hour.
INCIDENT_COUNT=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 -tAc "
WITH inserted AS (
INSERT INTO backup_reports
    (agent_id, repo_id, schedule_id, started_at, finished_at, status, error_message)
SELECT $DB01_ID, $REPO_HOURLY_ID, s.id,
       NOW() - (n || ' hours')::interval - interval '3 minutes',
       NOW() - (n || ' hours')::interval,
       'failed',
       'Repository lock could not be acquired' || chr(10) ||
       'borg: Failed to create/acquire the lock /backup/repos/database-hourly/lock.exclusive'
FROM generate_series(4, 6) AS n
CROSS JOIN LATERAL (
    SELECT id FROM schedules WHERE repo_id = $REPO_HOURLY_ID ORDER BY id LIMIT 1
) s
RETURNING id)
SELECT COUNT(*) FROM inserted")

# The strip's Incident chip only appears when the failures are contiguous, so
# a partial insert would silently demote the scenario to "scattered" and the
# demo would stop covering the thing it was added for.
if [ "$INCIDENT_COUNT" != "3" ]; then
    echo "expected exactly 3 seeded failure rows for db-server-01, found $INCIDENT_COUNT" >&2
    exit 1
fi

echo "==> Acknowledging one incident failure, so Backup Stats shows a reviewed run..."
# The dashboard's Backup Stats panel counts only failures still awaiting
# review and reports how many in the window have already been reviewed, so the
# demo needs both states inside its default 30-day range. The *oldest* run of
# the recovered incident is the one marked reviewed: it is not its target's
# latest run, so no Needs Attention finding hangs off it, and the remaining
# seeded failures stay outstanding - which is what puts the panel's "Mark
# reviewed" button on screen for the screenshot.
DB01_REVIEWED_REPORT_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT id FROM backup_reports
     WHERE agent_id = $DB01_ID AND status = 'failed' AND archive_name IS NULL
     ORDER BY started_at ASC LIMIT 1")
if [ -z "$DB01_REVIEWED_REPORT_ID" ]; then
    echo "expected a db-server-01 failure to acknowledge, found none" >&2
    exit 1
fi
api POST "/api/stats/activity/$DB01_REVIEWED_REPORT_ID/acknowledge" > /dev/null

echo "==> Backfilling db-server-01's hourly run history past the first Logs page..."
# The Agent detail Logs tab paginates 50 runs at a time with a "Load more"
# button - db-server-01 is the one host whose real hourly cron would
# eventually produce that many runs, but the demo container is nowhere near
# old enough for the scheduler to have actually ticked that often. Backfill
# the history directly so the Logs tab's pagination has more than one page
# to show. archive_name stays NULL for the same reason as the incident rows
# above: it lets these survive if the repo is ever resynced.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL > /dev/null
INSERT INTO backup_reports
    (agent_id, repo_id, schedule_id, started_at, finished_at, status)
SELECT $DB01_ID, $REPO_HOURLY_ID, s.id,
       NOW() - (n || ' hours')::interval - interval '3 minutes',
       NOW() - (n || ' hours')::interval,
       'success'
FROM generate_series(10, 65) AS n
CROSS JOIN LATERAL (
    SELECT id FROM schedules WHERE repo_id = $REPO_HOURLY_ID ORDER BY id LIMIT 1
) s;
SQL

echo "==> Seeding the dual-target schedule runs, one per repository..."
# One occurrence of a multi-repository schedule writes one copy per target and
# leaves one report behind for each, and they can end differently. This seeds
# exactly that: the required target landed both copies, the best-effort one
# took the older copy and failed on the newer occurrence. It is what the
# schedule Overview's per-repository status, its per-repository run strips and
# the Backups tab's repository scope are all there to show - see
# docs/scheduling.md#per-repository-outcome.
#
# The archive names come from the agent container that wrote them
# (start-agent.sh publishes them to the shared /seeds volume), not from a
# query here. Reading them out of the `archives` table only works once a
# repository sync has imported them, which is not guaranteed at this point -
# and a name guessed wrong is reconciled away by the next sync, taking the
# report with it.
if [ ! -f /seeds/dual-archives.env ]; then
    echo "expected /seeds/dual-archives.env from the web-server-01 agent, found none" >&2
    exit 1
fi
# shellcheck source=/dev/null
. /seeds/dual-archives.env
if [ -z "$DUAL_DAILY_NEW" ] || [ -z "$DUAL_DAILY_OLD" ] || [ -z "$DUAL_WEEKLY_OLD" ]; then
    echo "expected web-server-01 dual-target archive names, found" \
        "daily='$DUAL_DAILY_NEW','$DUAL_DAILY_OLD' weekly='$DUAL_WEEKLY_OLD'" >&2
    exit 1
fi

# Each of the three copies that landed already has a report: the repository
# sync imports every archive it finds as one. So they are adopted rather than
# inserted beside - a second row for the same (repository, archive) would show
# the same copy twice and hand the daily schedule an archive it never wrote.
# The UPDATE-then-INSERT pair covers both: the sync having imported the
# archive, and it not having.
dual_run() {
    PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 > /dev/null <<SQL
WITH adopted AS (
    UPDATE backup_reports
    SET agent_id = $WEB01_ID,
        schedule_id = $DUAL_TARGET_SCHEDULE_ID,
        status = 'success',
        started_at = NOW() - interval '$2' - interval '$3 seconds',
        finished_at = NOW() - interval '$2',
        original_size = $4,
        compressed_size = $5,
        deduplicated_size = $6,
        files_processed = $7,
        duration_secs = $3
    WHERE repo_id = $1 AND archive_name = '$8'
    RETURNING id
)
INSERT INTO backup_reports
    (agent_id, repo_id, schedule_id, started_at, finished_at, status,
     original_size, compressed_size, deduplicated_size, files_processed,
     duration_secs, archive_name)
SELECT $WEB01_ID, $1, $DUAL_TARGET_SCHEDULE_ID,
       NOW() - interval '$2' - interval '$3 seconds',
       NOW() - interval '$2',
       'success', $4, $5, $6, $7, $3, '$8'
WHERE NOT EXISTS (
    SELECT 1 FROM backup_reports WHERE repo_id = $1 AND archive_name = '$8'
);
SQL
}

# The required target took both occurrences; the best-effort one took the
# older and failed on the newer.
dual_run "$REPO_DAILY_ID" '3 days' 240 8321499136 2140667904 412516352 24188 "$DUAL_DAILY_OLD"
dual_run "$REPO_WEEKLY_ID" '3 days' 480 8321499136 2140667904 8118206464 24188 "$DUAL_WEEKLY_OLD"
dual_run "$REPO_DAILY_ID" '1 day' 245 8598323200 2210398208 143654912 24402 "$DUAL_DAILY_NEW"

PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL > /dev/null
-- The best-effort copy of the newest occurrence. archive_name stays NULL,
-- which is both true of a failed run and what lets the row survive a resync
-- of the repository (delete_archive_records_by_names never matches NULL).
INSERT INTO backup_reports
    (agent_id, repo_id, schedule_id, started_at, finished_at, status,
     duration_secs, error_message)
VALUES
    ($WEB01_ID, $REPO_WEEKLY_ID, $DUAL_TARGET_SCHEDULE_ID,
     NOW() - interval '1 day' + interval '1 minute', NOW() - interval '1 day' + interval '2 minutes',
     'failed', 61,
     'Repository lock could not be acquired' || chr(10) ||
     'borg: Failed to create/acquire the lock /backup/repos/media-weekly/lock.exclusive');
SQL

# One row per copy, in both repositories, and no duplicate of an archive the
# sync had already imported - the three things this scenario needs to be true
# before any screen can tell the two targets apart.
DUAL_TARGET_SHAPE=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT COUNT(DISTINCT repo_id) || '/' || COUNT(*) FROM backup_reports \
     WHERE schedule_id = $DUAL_TARGET_SCHEDULE_ID")
if [ "$DUAL_TARGET_SHAPE" != "2/4" ]; then
    echo "expected the dual-target schedule to have 4 runs across 2 repos, found $DUAL_TARGET_SHAPE" >&2
    exit 1
fi

# The schedule reads /var/www from a filesystem snapshot
# (docs/filesystem-snapshots.md), so its newest copy on "demo" carries the
# snapshot's steps on its run timeline: taken before borg ran, removed after.
# Written directly because taking one needs an LVM volume the demo has none of.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 > /dev/null <<SQL
WITH run AS (
    UPDATE backup_reports SET run_id = 'demo-snapshot-run'
    WHERE repo_id = $REPO_DAILY_ID AND archive_name = '$DUAL_DAILY_NEW'
    RETURNING run_id, agent_id, repo_id, started_at, finished_at
)
INSERT INTO backup_run_events (run_id, agent_id, repo_id, target, event_type, message, occurred_at)
SELECT run.run_id, run.agent_id, run.repo_id, 'source', e.event_type, e.message, e.occurred_at
FROM run, LATERAL (VALUES
    ('snapshot_created', 'Snapshotted LVM volume vg0/www (/var/www)', run.started_at),
    ('snapshot_removed',
     'LVM snapshot vg0/assimilate-www-schedule-$DUAL_TARGET_SCHEDULE_ID-1760000000',
     run.finished_at)
) AS e(event_type, message, occurred_at);
SQL
SNAPSHOT_RUN_EVENTS=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT COUNT(*) FROM backup_run_events WHERE run_id = 'demo-snapshot-run'")
if [ "$SNAPSHOT_RUN_EVENTS" != "2" ]; then
    echo "expected 2 snapshot timeline events for the dual-target run, found: $SNAPSHOT_RUN_EVENTS" >&2
    exit 1
fi

echo "==> Seeding a cancelled run on web-server-01..."
# Feeds the Schedules view's run-history strip: a cancelled run must render
# distinctly from a failed one (a muted, non-alarming bar) rather than
# falling into the same "failed" bucket, so the demo needs at least one
# backup_reports row with status = 'cancelled' to actually exercise that.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL > /dev/null
INSERT INTO backup_reports
    (agent_id, repo_id, schedule_id, started_at, finished_at, status)
VALUES (
    $WEB01_ID, $REPO_DAILY_ID, $WEB01_DAILY_SCHEDULE_ID,
    NOW() - interval '9 hours' - interval '2 minutes',
    NOW() - interval '9 hours',
    'cancelled'
);
SQL

echo "==> Seeding an in-progress run on web-server-01..."
# Feeds the agent overview's and dashboard's "Backups in progress" cards
# (see docs/agents.md, docs/dashboard.md): both derive an in-progress backup
# from a persisted backup_reports row with status = 'started', not only from
# a live WS event, so the scenario needs to exist even when nobody is
# actively watching the page when a backup happens to start.
# The Queue page lists it under Running for the same reason: the job queue
# never held it, which is how a backup looks that carried on across a server
# restart (see docs/job-queue.md). Its time there keeps growing, and its
# Cancel button works: that ends the row for good, and takes it off the cards
# above as well, until the demo is started again.
# finished_at mirrors started_at as a placeholder, matching how
# db::insert_backup_started's own INSERT sets both to the same timestamp for
# a row that has not actually finished yet - status is what's authoritative.
# Deliberately attributed to the "Colliding daily window" schedule rather than
# WEB01_DAILY_SCHEDULE_ID (schedule 1): unless someone cancels it, nothing
# resolves this row to a terminal status (it's not a real backup, so no agent
# reconnect or same-repo dispatch will trigger the cleanup paths that do
# that), so it sits at 'started' for the life of the demo container. Several e2e specs navigate to
# schedule 1 expecting a clean report history (see backup-lifecycle.spec.ts's
# openFirstSchedule comment) - schedule 1 must stay free of it.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL > /dev/null
INSERT INTO backup_reports
    (agent_id, repo_id, schedule_id, started_at, finished_at, status)
VALUES (
    $WEB01_ID, $REPO_DAILY_ID, $WEB01_COLLIDING_SCHEDULE_ID,
    NOW() - interval '90 seconds',
    NOW() - interval '90 seconds',
    'started'
);
SQL

echo "==> Updating database storage statistics..."
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -c 'ANALYZE;' > /dev/null

echo "==> Verifying config export/import round-trip (repos, tags, quotas)..."
EXPORT_JSON=$(api GET /api/config/export)
echo "$EXPORT_JSON" | jq -e '.repos | length > 0' > /dev/null || {
    echo "ERROR: config export should include at least one repo" >&2
    exit 1
}
# Schedules are stripped before importing back: import matches hosts and
# repositories to existing ones, but always creates schedules anew, so
# importing them into the same server would duplicate every demo schedule.
IMPORT_RESULT=$(api POST /api/config/import "$(echo "$EXPORT_JSON" | jq '.schedules = []')")
echo "$IMPORT_RESULT" | jq -e '.repos_updated > 0' > /dev/null && echo "  config import updated existing repos (expected)." || true
# The export carries whether each quota is enabled, and importing it back
# leaves every quota as it was (docs/configuration.md#quotas).
QUOTAS_BEFORE=$(echo "$EXPORT_JSON" | jq -c '[.repos[] | {name, quota_enabled}]')
QUOTAS_AFTER=$(api GET /api/config/export | jq -c '[.repos[] | {name, quota_enabled}]')
echo "$QUOTAS_BEFORE" | jq -e 'any(.[]; .quota_enabled == true)' > /dev/null || {
    echo "ERROR: config export should say which repository quotas are enabled" >&2
    exit 1
}
if [ "$QUOTAS_BEFORE" != "$QUOTAS_AFTER" ]; then
    echo "ERROR: config import changed whether quotas are enabled: $QUOTAS_BEFORE -> $QUOTAS_AFTER" >&2
    exit 1
fi

echo "==> Importing offsite-imported from a config export, awaiting its passphrase..."
# A repository a config import creates arrives without a passphrase (they are
# never exported) and stays "importing" until an admin enters it with Set
# passphrase - see docs/configuration.md#repository-passphrase-handling and
# docs/repositories.md#setting-the-passphrase. The borg repository behind it was
# initialized above with the shared demo passphrase, so that dialog accepts
# demo-passphrase-123. Kept after wait_for_imports(): this repository stays
# "importing" until someone sets the passphrase, so waiting on it would never end.
OFFSITE_IMPORT=$(echo "$EXPORT_JSON" | jq '{version, exported_at, hosts: [], schedules: [],
    repos: [.repos[] | select(.name == "stale-report-repo")
        | .name = "offsite-imported" | .repo_path = "/backup/repos/offsite-imported"]}')
api POST /api/config/import "$OFFSITE_IMPORT" | jq -e '.repos_created == 1' > /dev/null || {
    echo "ERROR: config import should create offsite-imported" >&2
    exit 1
}

echo "==> Importing offsite-hetzner, a repository on a Hetzner Storage Box preset host..."
# A provider host (docs/provider-guides.md): the port (23), the ./backups
# directory and the remote borg (borg-1.4) come from the provider, not from
# the form. The export carries the provider, so the import creates the host
# with it. Like offsite-imported it has no passphrase and waits for one, and
# the server never connects to the box, which the demo cannot reach. The
# append-only line shown for it (docs/append-only.md) runs borg-1.4.
HETZNER_IMPORT=$(echo "$EXPORT_JSON" | jq '{version, exported_at, hosts: [], schedules: [],
    repos: [.repos[] | select(.name == "stale-report-repo")
        | .name = "offsite-hetzner" | .repo_path = "./backups/offsite-hetzner"
        | .ssh_user = "u123456" | .ssh_host = "u123456.your-storagebox.de"
        | .ssh_port = 23 | .ssh_host_key = null | .provider = "hetzner"]}')
api POST /api/config/import "$HETZNER_IMPORT" | jq -e '.repos_created == 1' > /dev/null || {
    echo "ERROR: config import should create offsite-hetzner" >&2
    exit 1
}
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 -tAc \
    "SELECT 1 FROM repo_hosts WHERE ssh_host = 'u123456.your-storagebox.de' AND provider = 'hetzner'" \
    | grep -q 1 || {
    echo "ERROR: the offsite-hetzner host should be a Hetzner provider host" >&2
    exit 1
}

echo "==> Storing the BorgBase API token the demo stand-in accepts..."
# The server checks the token with BorgBase before it stores it, so this also
# proves the server reaches the stand-in started by start-demo.sh.
api PUT /api/borgbase/token '{"token":"demo-token"}' | jq -e '.token_set == true' > /dev/null || {
    echo "ERROR: the BorgBase API token should be accepted and stored" >&2
    exit 1
}
api GET /api/borgbase/repos | jq -e 'length >= 2' > /dev/null || {
    echo "ERROR: the BorgBase stand-in should list its repositories" >&2
    exit 1
}

echo "==> Filling in the single sign-on settings..."
# Left off: the server only turns it on once the provider answers at a public
# address, and the demo has none.
sso_role=$(api GET /api/roles | jq '.[] | select(.name == "operator") | .id')
sso_group=$(api GET /api/groups | jq '.[] | select(.name == "backend-team") | .id')
sso_settings=$(jq -n --argjson role "$sso_role" --argjson group "$sso_group" '{
    enabled: false, issuer: "https://id.example.com/application/o/assimilate/",
    client_id: "assimilate", client_secret: "demo-client-secret",
    scopes: "openid profile", button_label: "Sign in with Example ID",
    username_claim: "preferred_username", groups_claim: "groups",
    auto_provision: true, break_glass_user_id: null,
    mappings: [
        {claim_value: "backup-operators", target: {kind: "role", id: $role}},
        {claim_value: "backend", target: {kind: "group", id: $group}}
    ]}')
api PUT /api/system/sso "$sso_settings" | jq -e '.client_secret_set == true' > /dev/null || {
    echo "ERROR: the single sign-on settings should be stored" >&2
    exit 1
}

echo "==> Backfilling schedule_id on imported archives..."
# Kept as the very last data-mutating step (rather than right after
# wait_for_imports()/wait_for_enrichment() return) as extra insurance now
# that wait_for_imports() itself is fixed to poll /api/repos/stats - by here,
# every other seed step that touches backup_reports (archive tagging, the
# warnings UPDATE) has already run against the same data, so the import is
# guaranteed to have landed.
#
# web-server-01's server-daily archives match both its own solo daily
# schedule (line ~265) and the multi-agent sequential schedule (line ~346),
# since both target the same repo and include this agent. A plain UPDATE ...
# FROM would pick an unspecified one of the matching schedules per row when
# more than one qualifies, so the DISTINCT ON below deterministically picks
# the lowest schedule id (the report's earliest/primary owning schedule) -
# required for the dashboard's per-schedule average-duration lookups to find
# a consistent, non-empty history.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL
UPDATE backup_reports br
SET schedule_id = matched.schedule_id
FROM (
    SELECT DISTINCT ON (br2.id) br2.id AS report_id, s.id AS schedule_id
    FROM backup_reports br2
    JOIN schedules s ON s.repo_id = br2.repo_id
    JOIN schedule_targets st ON st.schedule_id = s.id AND st.agent_id = br2.agent_id
    WHERE br2.schedule_id IS NULL
      AND s.enabled = true
      AND s.name NOT IN ('Offline agent due soon', 'Queued run demo', 'Colliding daily window',
                         'Fleet nightly demo')
    ORDER BY br2.id, s.id
) matched
WHERE br.id = matched.report_id;
SQL

# Fail loudly here rather than leaving the dashboard ETA e2e test to fail with
# a confusing "left" timeout 15+ minutes later. The dashboard's per-schedule
# average-duration lookup (frontend/e2e/fixtures.ts's
# mockRunningBackupOperation and dashboard.spec.ts) hardcodes schedule_id=1
# for web-server-01's daily archives, so the backfill above must land on
# exactly that id for all 14 of them.
#
# By archive name rather than by "every archive web-server-01 has in
# server-daily": that host also writes this repository as the required target
# of the dual-target schedule, and those copies belong to *that* schedule -
# which is the point of the scenario, and is asserted in its own right below.
WEB01_SERVER_DAILY_SCHEDULE_IDS=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT COALESCE(br.schedule_id::text, 'NULL') || ':' || COUNT(*) FROM backup_reports br \
     JOIN agents a ON a.id = br.agent_id JOIN repos r ON r.id = br.repo_id \
     WHERE a.hostname = 'web-server-01' AND r.name = 'server-daily' \
       AND br.archive_name LIKE 'web-server-01-backup-%' \
     GROUP BY br.schedule_id ORDER BY br.schedule_id")
if [ "$WEB01_SERVER_DAILY_SCHEDULE_IDS" != "1:14" ]; then
    echo "expected all 14 web-server-01/server-daily imported archives to have schedule_id=1, found: $WEB01_SERVER_DAILY_SCHEDULE_IDS" >&2
    exit 1
fi

# The other half of the same rule: the dual-target copies in that repository
# stay with the schedule that wrote them. The backfill above claims every
# report still holding a NULL schedule_id, so an adoption that silently
# missed one would surface here as schedule 1 owning an archive it never
# wrote - and the schedule screens would then disagree about which schedule
# and which repository that archive belongs to.
WEB01_DUAL_SCHEDULE_IDS=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT COALESCE(br.schedule_id::text, 'NULL') || ':' || COUNT(*) FROM backup_reports br \
     JOIN agents a ON a.id = br.agent_id JOIN repos r ON r.id = br.repo_id \
     WHERE a.hostname = 'web-server-01' AND r.name = 'server-daily' \
       AND br.archive_name LIKE 'web-server-01-dual-%' \
     GROUP BY br.schedule_id ORDER BY br.schedule_id")
if [ "$WEB01_DUAL_SCHEDULE_IDS" != "$DUAL_TARGET_SCHEDULE_ID:2" ]; then
    echo "expected both web-server-01 dual-target copies in server-daily to have" \
        "schedule_id=$DUAL_TARGET_SCHEDULE_ID, found: $WEB01_DUAL_SCHEDULE_IDS" >&2
    exit 1
fi

echo "==> Adding a power-managed run timeline..."
# The latest successful media-weekly backup on media-store-01 gets the events a
# real power-managed run records (see docs/power-management.md#run-timeline):
# both hosts checked, woken, back online, the backup, then both shut down.
# Written directly because producing them needs hosts that actually sleep.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 > /dev/null <<'SQL'
WITH run AS (
    UPDATE backup_reports SET run_id = 'demo-power-run'
    WHERE id = (
        SELECT br.id FROM backup_reports br
        JOIN agents a ON a.id = br.agent_id JOIN repos r ON r.id = br.repo_id
        WHERE a.hostname = 'media-store-01' AND r.name = 'media-weekly' AND br.status = 'success'
        ORDER BY br.started_at DESC LIMIT 1)
    RETURNING run_id, agent_id, repo_id, started_at, finished_at
)
INSERT INTO backup_run_events (run_id, agent_id, repo_id, target, event_type, message, occurred_at)
SELECT run.run_id, run.agent_id, run.repo_id, e.target, e.event_type, e.message,
       run.started_at + e.offset_secs * INTERVAL '1 second'
FROM run, (VALUES
    ('source',     'reachability_check', 'Checked agent -- no response',            -96),
    ('repository', 'reachability_check', 'Checked SSH -- no response',              -96),
    ('source',     'wake_sent',          'Sent Wake-on-LAN packet to 3C:97:0E:2B:9A:44', -94),
    ('repository', 'wake_sent',          'Sent Wake-on-LAN packet to 9C:B6:D0:1A:44:7F', -94),
    ('source',     'host_online',        'Host came online',                        -36),
    ('source',     'agent_connected',    'Agent connected',                         -31),
    ('repository', 'host_online',        'Host online -- SSH reachable',            -8),
    ('source',     'shutdown_sent',      'Shutting down host',                      5),
    ('repository', 'shutdown_sent',      'Shutting down host',                      10),
    ('source',     'host_offline',       'Host went offline',                       62),
    ('repository', 'host_offline',       'Host went offline',                       70)
) AS e(target, event_type, message, offset_secs);
SQL
# The insert above writes nothing, without an error, when the report it
# targets is missing (say, after the media-weekly seed is renamed). Fail here
# instead, so the screenshot script doesn't quietly capture some other run.
POWER_RUN_EVENTS=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT COUNT(*) FROM backup_run_events WHERE run_id = 'demo-power-run'")
if [ "$POWER_RUN_EVENTS" != "11" ]; then
    echo "expected 11 timeline events for the media-store-01 power-managed run," \
        "found: $POWER_RUN_EVENTS" >&2
    exit 1
fi

echo "==> Turning on append-only for the vault-offsite repository..."
# docs/append-only.md. vault-offsite logs in as borg-ao, a login nothing else
# uses, so only it becomes append-only. It is reached at 127.0.0.1 - this
# container's own sshd, under a host entry of its own - so the repositories of
# `localhost` that other scenarios count keep the repositories they have.
# It is registered like any repository,
# then its archives are written with their reports and the server edits the
# login's authorized_keys over SFTP exactly as an admin's click would.
#
# The archives are real, so deleting one in the UI really removes it. They are
# created after the import, whose records would belong to no agent, and
# replaced on a re-run, which may find some deleted. Maintenance is moved well
# into the future so it does not run while the demo is in use.
VAULT_ID=$(api POST "/api/repos" "{
    \"name\": \"vault-offsite\",
    \"repo_path\": \"$VAULT_DIR\",
    \"ssh_user\": \"borg-ao\",
    \"ssh_host\": \"127.0.0.1\",
    \"ssh_port\": 22,
    \"passphrase\": \"demo-passphrase-123\",
    \"compression\": \"zstd,3\"
}" | jq -r '.id')
api PUT "/api/repos/$VAULT_ID" "{
    \"repo_path\": \"$VAULT_DIR\",
    \"ssh_user\": \"borg-ao\",
    \"ssh_host\": \"127.0.0.1\",
    \"ssh_port\": 22,
    \"compression\": \"zstd,3\",
    \"sync_schedule\": null
}" > /dev/null
wait_for_imports

for DAYS_AGO in 1 2 3 4; do
    VAULT_DATE=$(date -u -d "$DAYS_AGO days ago" +%Y-%m-%dT02:00:00)
    VAULT_ARCHIVE="web-server-01-vault-$VAULT_DATE"
    su -c "BORG_PASSPHRASE=demo-passphrase-123 borg create --timestamp '$VAULT_DATE' '$VAULT_DIR::$VAULT_ARCHIVE' /etc/ssh/ssh_config" borg-ao
    PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 > /dev/null <<SQL
INSERT INTO backup_reports
    (agent_id, repo_id, started_at, finished_at, status, original_size, compressed_size,
     deduplicated_size, files_processed, duration_secs, archive_name, matched)
SELECT a.id, $VAULT_ID,
       NOW() - $DAYS_AGO * interval '1 day' - interval '9 minutes',
       NOW() - $DAYS_AGO * interval '1 day',
       'success', 8589934592, 4294967296, 536870912, 41230, 540, '$VAULT_ARCHIVE', true
FROM agents a
WHERE a.hostname = 'web-server-01';
SQL
done

api PUT "/api/repos/$VAULT_ID/append-only" '{"enabled": true}' > /dev/null
VAULT_ENABLED=$(api GET "/api/repos/$VAULT_ID/append-only" | jq -r '.enabled')
if [ "$VAULT_ENABLED" != "true" ]; then
    echo "expected append-only to be on for vault-offsite, the server said: $(api GET "/api/repos/$VAULT_ID/append-only")" >&2
    exit 1
fi

# Maintenance has the storage take a snapshot first
# (docs/append-only.md#a-snapshot-before-each-maintenance-run). The demo has no
# ZFS, so the command forced on the login only makes a directory named like the
# snapshot.
SNAPSHOT_KEYS=/home/vault-snapshot/.ssh/authorized_keys
SNAPSHOT_KEY=$(api GET "/api/repos/$VAULT_ID/append-only" | jq -r '.maintenance_key.authorized_keys_line')
cat > "$SNAPSHOT_KEYS" <<KEYS
command="S=assimilate-\$(date +%Y-%m-%d_00-00-%6N) && mkdir /backup/snapshots/\$S && echo tank/vault@\$S",restrict $SNAPSHOT_KEY
KEYS
chmod 600 "$SNAPSHOT_KEYS"
chown vault-snapshot:vault-snapshot "$SNAPSHOT_KEYS"
SNAPSHOT_LOGIN='{"ssh_host": "127.0.0.1", "ssh_port": 22, "ssh_user": "vault-snapshot"}'
api PUT "/api/repos/$VAULT_ID/append-only/maintenance/snapshot" "{\"login\": $SNAPSHOT_LOGIN}" > /dev/null
SNAPSHOT_TAKEN=$(api POST "/api/repos/$VAULT_ID/append-only/maintenance/snapshot" "$SNAPSHOT_LOGIN" | jq -r '.output')
case "$SNAPSHOT_TAKEN" in
    tank/vault@assimilate-*) ;;
    *)
        echo "expected a snapshot of vault-offsite, the server said: $SNAPSHOT_TAKEN" >&2
        exit 1
        ;;
esac

# Its agents get a certificate for each job; vault-media's keep the restricted
# key, so the demo shows both.
VAULT_CERTIFICATES=$(api PUT "/api/repos/$VAULT_ID/append-only/certificates" '{"enabled": true}')
if [ "$(jq -r '.setup_failure == null and .certificate_authority != null' <<< "$VAULT_CERTIFICATES")" != "true" ]; then
    echo "expected certificates to be on for vault-offsite, the server said: $VAULT_CERTIFICATES" >&2
    exit 1
fi

# Two deletions, and a short history, so the pending deletions and recent runs
# tables have rows. The oldest archive's could not be carried out and waits for
# the next run; the second oldest's is still in its waiting time. They are
# written to the queue directly, since the API cannot make one fail.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 > /dev/null <<SQL
UPDATE repo_maintenance SET next_run_at = NOW() + interval '6 days', last_run_at = NOW() - interval '1 day'
WHERE repo_id = $VAULT_ID;
INSERT INTO repo_pending_deletions
    (repo_id, archive_name, requested_by, requested_at, due_at, started_at, waiting_reason)
SELECT $VAULT_ID, archive_name, 'admin', NOW() - interval '7 days 2 hours',
       NOW() - interval '2 hours', NOW() - interval '2 hours',
       'borg list failed: Connection closed by remote host. Is borg working on the server?'
FROM backup_reports WHERE repo_id = $VAULT_ID ORDER BY started_at LIMIT 1;
INSERT INTO repo_pending_deletions (repo_id, archive_name, requested_by, requested_at, due_at)
SELECT $VAULT_ID, archive_name, 'admin', NOW() - interval '1 day', NOW() + interval '6 days'
FROM backup_reports WHERE repo_id = $VAULT_ID ORDER BY started_at OFFSET 1 LIMIT 1;
INSERT INTO repo_maintenance_runs
    (repo_id, kind, started_at, finished_at, outcome, archives_removed, bytes_freed, detail)
VALUES
    ($VAULT_ID, 'deletion', NOW() - interval '2 hours', NOW() - interval '119 minutes',
     'failed', 0, 0,
     'borg list failed: Connection closed by remote host. Is borg working on the server?'),
    ($VAULT_ID, 'full', NOW() - interval '1 day' - interval '14 minutes',
     NOW() - interval '1 day', 'ok', 21, 38200000000, NULL),
    ($VAULT_ID, 'deletion', NOW() - interval '3 days' - interval '40 seconds',
     NOW() - interval '3 days', 'ok', 1, 536870912, NULL),
    ($VAULT_ID, 'full', NOW() - interval '8 days' - interval '3 minutes',
     NOW() - interval '8 days', 'check_failed', 0, 0,
     'borg check failed, so nothing was pruned: Segment 4 of the repository is corrupt'),
    ($VAULT_ID, 'full', NOW() - interval '15 days' - interval '12 minutes',
     NOW() - interval '15 days', 'ok', 19, 35000000000, NULL);
SQL
PENDING_DELETIONS=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT COUNT(*) FROM repo_pending_deletions WHERE repo_id = $VAULT_ID")
if [ "$PENDING_DELETIONS" != "2" ]; then
    echo "expected two queued deletions for vault-offsite, found: $PENDING_DELETIONS" >&2
    exit 1
fi

echo "==> Seeding restore tests..."
# Two schedules test their archives (docs/restore-tests.md): the dual-target one
# passed in both repositories, so its pages show "Verified restorable", and the
# media store's latest test failed after an earlier one passed, for the red badge
# and the Needs attention finding. The interval and the results go in together,
# so the server never finds a test that is due while the demo is being set up.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL > /dev/null
BEGIN;
INSERT INTO restore_tests
    (id, schedule_id, agent_id, repo_id, archive_name, status, files_verified,
     bytes_verified, error_message, started_at, finished_at)
SELECT gen_random_uuid(), sr.schedule_id, st.agent_id, sr.repo_id,
       'web-server-01-2026-01-10T02:00:00', 'passed', 50, 187432960, NULL,
       NOW() - interval '1 day' - interval '40 seconds', NOW() - interval '1 day'
FROM schedule_repos sr JOIN schedule_targets st ON st.schedule_id = sr.schedule_id
WHERE sr.schedule_id = $DUAL_TARGET_SCHEDULE_ID;

WITH media AS (
    SELECT s.id FROM schedules s JOIN schedule_targets st ON st.schedule_id = s.id
    WHERE s.repo_id = $REPO_WEEKLY_ID AND st.agent_id = $MEDIA_ID AND s.schedule_type = 'backup'
    ORDER BY s.id LIMIT 1
)
INSERT INTO restore_tests
    (id, schedule_id, agent_id, repo_id, archive_name, status, files_verified,
     bytes_verified, error_message, started_at, finished_at)
SELECT gen_random_uuid(), media.id, $MEDIA_ID, $REPO_WEEKLY_ID, t.archive, t.status,
       t.files, t.bytes, t.error, NOW() - t.age - interval '95 seconds', NOW() - t.age
FROM media, (VALUES
    ('media-store-01-2026-01-04T03:00:00', 'passed', 38, 268107776, NULL, interval '32 days'),
    ('media-store-01-2026-01-11T03:00:00', 'failed', 0, 0,
     'borg could not extract: Data integrity error: Segment entry checksum mismatch [segment 17, offset 4194312]',
     interval '2 days')
) AS t(archive, status, files, bytes, error, age);

UPDATE schedules s SET restore_test_interval_days = 30
WHERE EXISTS (SELECT 1 FROM restore_tests rt WHERE rt.schedule_id = s.id);
COMMIT;
SQL
RESTORE_TESTED=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT COUNT(DISTINCT schedule_id) FROM restore_tests")
if [ "$RESTORE_TESTED" != "2" ]; then
    echo "expected restore tests of two schedules, found: $RESTORE_TESTED" >&2
    exit 1
fi

echo "==> Seeding hosts with different protection scores..."
# docs/protection-score.md. edge-proxy (DC1) misses nothing: its backup went to
# vault-offsite, which is append-only, and to offsite-hetzner at a hosting
# provider, and both were checked and restore-tested. stale-report-01 is overdue
# and has a single repository, so its score is low although that one passed a
# check and has a current copy in S3 storage, and unassigned-01 has no schedule
# at all. Two things keep edge-proxy's schedule from running: its agent never
# connects, and its yearly run is due half a year after the seed. Its reports
# name no archive, so the two repositories list no more archives than they hold.
# They are 20 hours old, which leaves the dashboard's five recent activities to
# the hosts that do back up.
EDGE_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT id FROM agents WHERE hostname = 'edge-proxy' AND domain = 'dc1.example.com'")
HETZNER_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT id FROM repos WHERE name = 'offsite-hetzner'")
# Written directly because creating a schedule logs in to its repositories, and
# the storage box cannot be reached.
EDGE_SCHEDULE_ID=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 -qtAc \
    "INSERT INTO schedules (name, repo_id, cron_expression, last_run_at, next_run_at)
     SELECT 'Edge proxy, two offsite copies', $VAULT_ID,
            '0 6 1 ' || EXTRACT(MONTH FROM due_month) || ' *', NOW() - interval '20 hours',
            due_month + interval '6 hours'
     FROM (SELECT date_trunc('month', NOW() + interval '6 months') AS due_month) AS due
     RETURNING id")
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 <<SQL > /dev/null
BEGIN;
INSERT INTO schedule_targets (schedule_id, agent_id) VALUES ($EDGE_SCHEDULE_ID, $EDGE_ID);
INSERT INTO schedule_repos (schedule_id, repo_id, execution_order)
VALUES ($EDGE_SCHEDULE_ID, $VAULT_ID, 0), ($EDGE_SCHEDULE_ID, $HETZNER_ID, 1);
INSERT INTO backup_sources (schedule_id, path) VALUES ($EDGE_SCHEDULE_ID, '/etc/haproxy');

INSERT INTO backup_reports
    (agent_id, repo_id, schedule_id, started_at, finished_at, status, original_size,
     compressed_size, deduplicated_size, files_processed, duration_secs)
SELECT $EDGE_ID, repo_id, $EDGE_SCHEDULE_ID, NOW() - interval '20 hours 1 minute',
       NOW() - interval '20 hours', 'success', 1048576, 262144, 131072, 42, 60
FROM (VALUES ($VAULT_ID), ($HETZNER_ID)) AS r(repo_id);

INSERT INTO restore_tests
    (id, schedule_id, agent_id, repo_id, archive_name, status, files_verified,
     bytes_verified, started_at, finished_at)
SELECT gen_random_uuid(), $EDGE_SCHEDULE_ID, $EDGE_ID, repo_id, 'edge-proxy-haproxy',
       'passed', 42, 1048576, NOW() - interval '19 hours 1 minute', NOW() - interval '19 hours'
FROM (VALUES ($VAULT_ID), ($HETZNER_ID)) AS r(repo_id);

UPDATE schedules SET restore_test_interval_days = 30 WHERE id = $EDGE_SCHEDULE_ID;

-- The media store's weekly repository did not pass, like its restore test.
CREATE TEMPORARY TABLE checked ON COMMIT DROP AS
SELECT id, name FROM repos
WHERE name IN ('server-daily', 'media-weekly', 'vault-offsite', 'offsite-hetzner',
               'stale-report-repo');
DELETE FROM check_results WHERE repo_id IN (SELECT id FROM checked);
INSERT INTO check_results (repo_id, kind, success, finished_at)
SELECT id, 'check', name <> 'media-weekly', NOW() - interval '3 days' FROM checked
UNION ALL
SELECT id, 'check', TRUE, NOW() - interval '34 days' FROM checked WHERE name = 'media-weekly';

-- Set up like the copy of vault-offsite below, whose comment explains it.
INSERT INTO offsite_copies
    (repo_id, enabled, endpoint, region, bucket, prefix, access_key_id,
     secret_access_key_encrypted, cron_expression, after_maintenance, max_lag_hours, next_run_at,
     last_run_at, last_outcome, last_synced_at, synced_files, synced_bytes, uploaded_bytes)
SELECT id, true, 'https://s3.example.com', 'eu-central-1', 'example-backups',
       'assimilate/stale-report-repo', 'DEMOACCESSKEY', passphrase_encrypted, '30 5 * * *', false,
       NULL, NOW() + interval '6 days', NOW() - interval '8 hours', 'ok',
       NOW() - interval '8 hours', 96, 910000000, 0
FROM repos WHERE name = 'stale-report-repo';
COMMIT;
SQL

echo "==> Backing up the server itself..."
# docs/server-backup.md. A repository of its own, which no agent backs up into
# and so no agent can open. The recovery kit goes nowhere: exporting it once
# is what the dashboard asks for.
SERVER_REPO_ID=$(api POST "/api/repos" "{
    \"name\": \"server-self-backup\",
    \"repo_path\": \"/backup/repos/server-self-backup\",
    \"ssh_user\": \"borg\",
    \"ssh_host\": \"localhost\",
    \"ssh_port\": 22,
    \"passphrase\": \"demo-passphrase-123\",
    \"compression\": \"zstd,3\"
}" | jq -r '.id')
# docs/server-backup.md#storage-quotas. With a quota, the server measures the
# repository after its own backup.
api PUT "/api/repos/$SERVER_REPO_ID/quota" '{
    "warn_bytes": 8589934592,
    "critical_bytes": 10737418240,
    "warn_action": "notify_only",
    "critical_action": "block_backups",
    "enabled": true
}' > /dev/null
# The backup waits in the repository's queue until its first sync is over.
api PUT /api/server-backup "{
    \"enabled\": true,
    \"cron_expression\": \"15 3 * * *\",
    \"keep_daily\": 7,
    \"keep_weekly\": 4,
    \"keep_monthly\": 6,
    \"repo_ids\": [$SERVER_REPO_ID]
}" > /dev/null
api POST /api/server-backup/run > /dev/null
for _attempt in $(seq 1 60); do
    SERVER_BACKUP=$(api GET /api/server-backup)
    [ "$(echo "$SERVER_BACKUP" | jq '.running')" = "true" ] || break
    sleep 1
done
if [ "$(echo "$SERVER_BACKUP" | jq -r '.health')" != "current" ]; then
    echo "expected the server to be backed up, the server said: $SERVER_BACKUP" >&2
    exit 1
fi
MEASURED=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT deduplicated_size > 0 FROM repo_stats WHERE repo_id = $SERVER_REPO_ID")
if [ "$MEASURED" != "t" ]; then
    echo "expected the server backup to be measured for its repository's quota" >&2
    exit 1
fi
api POST /api/server-backup/recovery-kit '{"passphrase": "demo-recovery-passphrase"}' > /dev/null

# Only now does edge-proxy miss nothing: its last points are for the server
# backup and the kit, which keep the passphrases of its repositories.
PROTECTION=$(api GET /api/protection)
echo "$PROTECTION" | jq -e '
    (map(select(.hostname == "edge-proxy" and .domain == "dc1.example.com"))[0].score == 100)
    and (map(select(.hostname == "stale-report-01"))[0].score | . > 0 and . < 50)
    and (map(select(.hostname == "stale-report-01"))[0].rules
         | map(select(.rule == "offsite_copy"))[0].outcome == "met")
    and (map(select(.hostname == "unassigned-01"))[0].score == 0)' > /dev/null || {
    echo "the protection scores are not what the seed sets up: $PROTECTION" >&2
    exit 1
}

echo "==> Setting up an offsite copy of the vault-offsite repository..."
# docs/offsite-copies.md. The endpoint is a documentation address nothing
# answers at, so the next copy is moved well into the future and the last one is
# written as finished. The stored secret is the repository's passphrase, only
# there because the column needs an encrypted value.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 > /dev/null <<SQL
INSERT INTO offsite_copies
    (repo_id, enabled, endpoint, region, bucket, prefix, access_key_id,
     secret_access_key_encrypted, cron_expression, after_maintenance, max_lag_hours, next_run_at,
     last_run_at, last_outcome, last_synced_at, synced_files, synced_bytes, uploaded_bytes)
SELECT $VAULT_ID, true, 'https://s3.example.com', 'eu-central-1', 'example-backups',
       'assimilate/vault-offsite', 'DEMOACCESSKEY', passphrase_encrypted, '0 5 * * *', true, 48,
       NOW() + interval '6 days', NOW() - interval '9 hours', 'ok', NOW() - interval '9 hours',
       412, 214748364800, 536870912
FROM repos WHERE id = $VAULT_ID;
SQL

echo "==> Deleting an archive of the append-only vault-media repository behind the server's back..."
# docs/append-only.md#when-archives-vanish. The newest archive is deleted the
# way a compromised backup machine would: through the agents' key, which is
# restricted to borg serve --append-only. The next sync notices, alerts the
# channels and stops maintenance; Undo deletes brings the archive back.

# vault_media_count TABLE COUNT - waits until TABLE holds COUNT rows of the
# repository.
vault_media_count() {
    for _attempt in $(seq 1 60); do
        FOUND=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
            "SELECT COUNT(*) FROM $1 WHERE repo_id = $VAULT_MEDIA_ID")
        [ "$FOUND" = "$2" ] && return 0
        sleep 2
    done
    echo "expected $2 rows of vault-media in $1, found: $FOUND" >&2
    exit 1
}
sync_repo "$VAULT_MEDIA_ID"
vault_media_count backup_reports 3
wait_for_imports

api PUT "/api/repos/$VAULT_MEDIA_ID/append-only" '{"enabled": true}' > /dev/null
VAULT_MEDIA_NEWEST=$(PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -tAc \
    "SELECT archive_name FROM backup_reports WHERE repo_id = $VAULT_MEDIA_ID ORDER BY archive_name DESC LIMIT 1")
# A borg with a memory of its own, as another machine has.
INTRUDER_DIR=$(mktemp -d)
BORG_BASE_DIR="$INTRUDER_DIR" BORG_PASSPHRASE=demo-passphrase-123 \
    BORG_RSH="ssh -i ${SSH_KEY_DIR:-/ssh-keys}/id_ed25519 -o IdentitiesOnly=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null" \
    borg delete --lock-wait 60 "ssh://borg-media@127.0.0.1:22$VAULT_MEDIA_DIR::$VAULT_MEDIA_NEWEST"
rm -rf "$INTRUDER_DIR"
sync_repo "$VAULT_MEDIA_ID"
vault_media_count repo_vanished_archives 1

echo "==> Setting up a copy of database-hourly's archives in vault-offsite..."
# docs/offsite-copies.md#copies-in-another-repository. Written as finished, with
# made-up archive ids. The next copy is days away and none follows a backup, so
# the vault keeps the archives its other pages show. Copy now does copy.
PGPASSWORD=borg_demo psql -h postgres -U borg -d borg -v ON_ERROR_STOP=1 > /dev/null <<SQL
INSERT INTO repo_copies
    (repo_id, target_repo_id, enabled, after_backup, cron_expression, max_lag_hours, next_run_at,
     last_run_at, last_outcome, last_synced_at)
SELECT id, $VAULT_ID, true, false, '0 5 * * *', 48, NOW() + interval '6 days',
       NOW() - interval '7 hours', 'ok', NOW() - interval '7 hours'
FROM repos WHERE name = 'database-hourly';
INSERT INTO repo_copy_archives (repo_id, archive_id, archive_name)
SELECT c.repo_id, md5(n::text) || md5('demo' || n), 'database-hourly-' || n
FROM repo_copies c, generate_series(1, 24) AS n;
SQL

echo "==> Creating a borg 2 repository..."
# docs/borg-2.md. Created by the server with the image's borg2, over SSH like
# any other. It stays empty, and no schedule writes to it.
rm -rf /backup/repos/trial-borg2
api POST /api/repos/init '{
    "name": "trial-borg2",
    "repo_path": "/backup/repos/trial-borg2",
    "ssh_user": "borg",
    "ssh_host": "demo",
    "ssh_port": 22,
    "passphrase": "demo-passphrase-123",
    "encryption": "aes256-ocb",
    "compression": "lz4"
}' > /dev/null
api GET /api/repos | jq -e '.[] | select(.name == "trial-borg2") | .borg_version == "2"' > /dev/null || {
    echo "ERROR: trial-borg2 should be a borg 2 repository" >&2
    exit 1
}

echo "==> Demo data seeded successfully."
