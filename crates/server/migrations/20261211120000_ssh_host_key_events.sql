-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- shared::types::SystemEventType gained ssh_host_key_refused and
-- ssh_host_key_unpinned: a run's power management was refused a host for its
-- SSH host key, and a machine started or shut down over SSH has no key pinned.
--
-- Agent hosts never had an SSH host key stored before keys were pinned, so
-- there is nothing to copy into ssh_host_keys for them: the only key on file
-- for some of them is a reverse tunnel's, taken on first use without anybody
-- confirming it, and for the tunnel's own address. Pinning that would trust
-- exactly what pinning exists to check, so those hosts are reported instead.
ALTER TABLE system_events DROP CONSTRAINT system_events_event_type_check;

ALTER TABLE system_events
    ADD CONSTRAINT system_events_event_type_check
    CHECK (event_type IN (
        'repo_sync', 'repo_sync_slow', 'repo_sync_failed', 'repo_sync_cancelled',
        'archive_delete_failed', 'archive_compact_failed', 'account_locked',
        'auth_failed', 'security_violation', 'schedule_auto_disabled',
        'schedule_reenabled', 'schedule_catch_up', 'backup_skipped_agent_offline',
        'backup_skipped_repo_offline', 'schedule_catch_up_abandoned',
        'backup_failed_agent_offline', 'repo_host_migrated',
        'backup_skipped_dependency_offline', 'backup_failed_dependency_offline',
        'backup_waiting_for_host', 'machine_migrated', 'power_release_abandoned',
        'ssh_host_key_refused', 'ssh_host_key_unpinned'
    )) NOT VALID;
