#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
set -e

PLACEHOLDER_HOST=$(hostname)
REPO_HOST="demo"
SSH_KEY="/ssh-keys/id_ed25519"

export BORG_RSH="ssh -i $SSH_KEY -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null"
export BORG_PASSPHRASE=demo-passphrase-123

echo "==> [$PLACEHOLDER_HOST] Waiting for SSH key..."
while [ ! -f "$SSH_KEY" ]; do
    sleep 1
done

echo "==> [$PLACEHOLDER_HOST] Waiting for repos-ready..."
while [ ! -f /seeds/repos-ready ]; do
    sleep 1
done

# Restarted after the seed finished: the archive below already exists.
if [ -f /seeds/demo-seeded ] && [ -f "/seeds/done-$PLACEHOLDER_HOST" ]; then
    echo "==> [$PLACEHOLDER_HOST] Archive already created."
    exit 0
fi

ARCHIVE_DATE=$(date -u -d "5 days ago" +%Y-%m-%dT04:00:00 2>/dev/null || date -u -v-5d +%Y-%m-%dT04:00:00)

case "$PLACEHOLDER_HOST" in
    old-webserver)
        REPO="server-daily"
        ;;
    legacy-db-prod)
        REPO="database-hourly"
        ;;
    # Registered in seed-demo.sh, unlike the other two, but without an agent.
    win-files-01)
        REPO="server-daily"
        ;;
    *)
        echo "ERROR: Unknown placeholder hostname: $PLACEHOLDER_HOST" >&2
        exit 1
        ;;
esac

echo "==> [$PLACEHOLDER_HOST] Creating an archive in $REPO..."
ARCHIVE_DIR=$(mktemp -d)
ARCHIVE="ssh://borg@$REPO_HOST/backup/repos/$REPO::${PLACEHOLDER_HOST}-backup-$ARCHIVE_DATE"
if [ "$PLACEHOLDER_HOST" = win-files-01 ]; then
    # The paths borg for Windows gives C:\Users and D:\shares, the sources of
    # this host's schedule: the drive letter is the first folder
    # (docs/windows.md#backup-sources).
    mkdir -p "$ARCHIVE_DIR/C/Users/alex/Documents" "$ARCHIVE_DIR/D/shares/accounting"
    echo "Quarterly report" > "$ARCHIVE_DIR/C/Users/alex/Documents/report.txt"
    echo "date,amount" > "$ARCHIVE_DIR/D/shares/accounting/ledger.csv"
    (cd "$ARCHIVE_DIR" && borg create --lock-wait 60 --timestamp "$ARCHIVE_DATE" "$ARCHIVE" C/Users D/shares)
else
    mkdir -p "$ARCHIVE_DIR/tmp"
    echo "old backup data" > "$ARCHIVE_DIR/tmp/data.txt"
    borg create --lock-wait 60 --timestamp "$ARCHIVE_DATE" "$ARCHIVE" "$ARCHIVE_DIR"
fi
rm -rf "$ARCHIVE_DIR"

echo "==> [$PLACEHOLDER_HOST] Done. Signaling..."
touch "/seeds/done-$PLACEHOLDER_HOST"
