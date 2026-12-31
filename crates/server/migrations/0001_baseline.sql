-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- The schema as of version 20261230110000, squashed from the migrations up to
-- it. A database that ran those takes this file as applied: see
-- crates/server/src/migrations.rs. Later changes are migrations of their own.

CREATE FUNCTION set_updated_at() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    NEW.updated_at = NOW();
    RETURN NEW;
END;
$$;

-- A machine is what is woken, shut down, and expected to be online or not.
-- Agents, repository hosts and dependency hosts are roles of a machine: each
-- points at one, and keeps only what is its own (an agent's process and SSH
-- settings, a repository host's SSH host key, a dependency's checked port).
--
-- Machines are never merged by MAC address: two rows that share one could be
-- a typo as easily as one box, and a wrong merge is hard to undo.
CREATE TABLE machines (
    id BIGSERIAL PRIMARY KEY,
    wake_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    wake_mac_address TEXT,
    wake_broadcast_address TEXT,
    wake_timeout_seconds INTEGER NOT NULL DEFAULT 180,
    shutdown_after_backup BOOLEAN NOT NULL DEFAULT FALSE,
    intermittent BOOLEAN NOT NULL DEFAULT FALSE,
    catch_up_recheck_minutes INTEGER NOT NULL DEFAULT 15,
    catch_up_give_up_minutes INTEGER NOT NULL DEFAULT 0,
    -- The most recent answer to "is it up", from a run, a poller or a manual
    -- check - what a list shows without probing on every load.
    last_checked_at TIMESTAMPTZ,
    last_check_reachable BOOLEAN,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT machines_catch_up_give_up_minutes_check CHECK (catch_up_give_up_minutes >= 0),
    CONSTRAINT machines_catch_up_recheck_minutes_check CHECK (catch_up_recheck_minutes > 0),
    CONSTRAINT machines_shutdown_requires_mac
        CHECK ((NOT shutdown_after_backup) OR wake_mac_address IS NOT NULL),
    CONSTRAINT machines_wake_mac_format
        CHECK (wake_mac_address IS NULL OR (wake_mac_address ~* '^([0-9A-F]{2}:){5}[0-9A-F]{2}$')),
    CONSTRAINT machines_wake_requires_mac CHECK ((NOT wake_enabled) OR wake_mac_address IS NOT NULL),
    CONSTRAINT machines_wake_timeout_seconds_check CHECK (wake_timeout_seconds > 0)
);

CREATE TABLE users (
    id BIGSERIAL PRIMARY KEY,
    username TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    must_change_password BOOLEAN NOT NULL DEFAULT FALSE,
    preferences JSONB NOT NULL DEFAULT '{}',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_login_at TIMESTAMPTZ,
    locked_until TIMESTAMPTZ,
    totp_secret_encrypted BYTEA,
    totp_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    totp_recovery_codes TEXT[],
    -- Time-step (unix_time / 30s) of the last TOTP code successfully consumed
    -- during login, used for replay protection.
    totp_last_verified_step BIGINT,
    -- Tracks how many times an account has been locked out consecutively
    -- (reset to 0 on a successful login). Deriving the escalation tier from
    -- the raw cumulative failure count doesn't work: an active lockout blocks
    -- further login attempts from ever recording a new failure, so in normal
    -- usage the count only grows by 1 per lockout cycle and the tier would
    -- advance once every `max_account_failures` cycles instead of once per
    -- cycle. This counter tracks lockout cycles directly instead.
    lockout_escalation_level INTEGER NOT NULL DEFAULT 0,
    -- An account made at a first sign-in through the provider has a random
    -- password nobody knows. FALSE until somebody sets a real one.
    has_password BOOLEAN NOT NULL DEFAULT TRUE
);

-- Named for the table's first name, as are the two other sequences that do
-- not match their table.
CREATE SEQUENCE clients_id_seq;
CREATE TABLE agents (
    id BIGINT NOT NULL DEFAULT nextval('clients_id_seq'),
    hostname TEXT NOT NULL,
    display_name TEXT,
    agent_token_hash TEXT NOT NULL,
    agent_version TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_seen_at TIMESTAMPTZ,
    owner_id BIGINT,
    visibility TEXT NOT NULL DEFAULT 'shared',
    default_backup_paths TEXT[] NOT NULL DEFAULT ARRAY[]::TEXT[],
    default_exclude_patterns TEXT[] NOT NULL DEFAULT ARRAY[]::TEXT[],
    agent_git_sha TEXT,
    agent_build_time TEXT,
    -- Hides an imported host from all views.
    is_hidden BOOLEAN NOT NULL DEFAULT FALSE,
    agent_commit_count INTEGER,
    default_pre_backup_commands JSONB NOT NULL DEFAULT '[]',
    default_post_backup_commands JSONB NOT NULL DEFAULT '[]',
    -- File change patterns for every schedule on this agent, as a fallback
    -- for warnings no pattern of the schedule matches.
    default_file_change_patterns_raw TEXT NOT NULL DEFAULT '',
    last_ssh_user TEXT,
    -- Multiple hosts can report the same OS hostname while living under
    -- different DNS domains. The agent itself has no reliable way to learn
    -- its own domain, so it is an optional value an admin sets manually to
    -- disambiguate such hosts.
    domain TEXT,
    start_agent_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    stop_agent_after_backup BOOLEAN NOT NULL DEFAULT FALSE,
    ssh_host TEXT,
    ssh_port INTEGER NOT NULL DEFAULT 22,
    agent_service_name TEXT NOT NULL DEFAULT 'assimilate-agent',
    vm_snapshot_dir TEXT NOT NULL DEFAULT '/home/virt/backups',
    vm_snapshot_full_interval INTEGER NOT NULL DEFAULT 7,
    vm_snapshot_timeout_seconds INTEGER NOT NULL DEFAULT 1800,
    -- Bytes one domain may occupy below the staging directory. 0 is
    -- unlimited.
    vm_snapshot_default_limit_bytes BIGINT NOT NULL DEFAULT 0,
    -- Which direction agent_vms.included is read in. 'all' stages every
    -- domain except the ones turned off; 'selected' stages only the ones
    -- turned on. The default keeps a machine created after the last scan
    -- backed up rather than silently missed.
    vm_snapshot_selection TEXT NOT NULL DEFAULT 'all',
    machine_id BIGINT NOT NULL UNIQUE REFERENCES machines(id),
    -- Where the agent creates the dump pipes and the manifest. The archive
    -- stores the dumps under this path.
    database_dump_dir TEXT NOT NULL DEFAULT '/var/lib/assimilate/database-dumps',
    -- Kubeconfig file on the agent host. NULL uses the in-cluster service
    -- account, or $KUBECONFIG and ~/.kube/config. A path, never the file's
    -- content: the credentials stay on the host.
    database_kubeconfig_path TEXT,
    -- Which direction agent_database_sources.included is read in, mirroring
    -- `shared::database::DatabaseSelectionMode`. The default keeps a database
    -- deployed after the last scan backed up rather than silently missed.
    database_selection TEXT NOT NULL DEFAULT 'all',
    database_kubernetes_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    database_docker_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    -- The engine's API socket. NULL uses $DOCKER_HOST, or
    -- /var/run/docker.sock.
    database_docker_socket TEXT,
    database_host_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    -- The OS user host dumps run as. NULL is `postgres`. Peer authentication
    -- lets it in as the role of the same name; no password is stored here.
    database_host_os_user TEXT,
    -- Directory of the server's Unix socket. NULL is the client's default.
    database_host_socket_dir TEXT,
    -- The server's port. NULL is the client's default.
    database_host_port INTEGER,
    -- Directory holding pg_dump and psql. NULL finds them on the agent's
    -- PATH.
    database_host_bin_dir TEXT,
    -- MySQL or MariaDB installed on the host. Its clients run as an OS user
    -- that signs in on its own (socket authentication or its ~/.my.cnf); no
    -- password is stored here.
    database_host_mysql_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    database_host_mysql_engine TEXT NOT NULL DEFAULT 'mysql',
    -- NULL is root.
    database_host_mysql_os_user TEXT,
    -- The server's Unix socket. NULL is the client's default.
    database_host_mysql_socket TEXT,
    -- A TCP port on 127.0.0.1. NULL connects over the socket.
    database_host_mysql_port INTEGER,
    database_host_mysql_bin_dir TEXT,
    -- MongoDB installed on the host. A server with access control on is named
    -- by a config file of the database tools on the host, holding its uri;
    -- its path is stored here, never its content.
    database_host_mongodb_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    -- NULL is root.
    database_host_mongodb_os_user TEXT,
    -- A port on 127.0.0.1. NULL is 27017.
    database_host_mongodb_port INTEGER,
    database_host_mongodb_config_file TEXT,
    database_host_mongodb_bin_dir TEXT,
    -- SQLite database files on the host. There is no server and no account:
    -- sqlite3 reads each file directly, as an OS user allowed to.
    database_host_sqlite_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    -- NULL is root.
    database_host_sqlite_os_user TEXT,
    -- The absolute paths of the database files.
    database_host_sqlite_files TEXT[] NOT NULL DEFAULT '{}',
    database_host_sqlite_bin_dir TEXT,
    -- A host's own include patterns: exceptions to its excludes.
    default_include_patterns TEXT[] NOT NULL DEFAULT ARRAY[]::TEXT[],
    -- The hash of the token a running deploy is installing on the agent's
    -- host. The agent's current token stays valid beside it, so a deploy that
    -- fails or is aborted never locks the running agent out; the first
    -- connection that presents the new token makes it the agent's only token.
    pending_token_hash TEXT,
    -- The host policy the agent last reported (/etc/assimilate/policy.toml on
    -- its host, which the server cannot change), kept so the UI shows what
    -- the host refuses while the agent is offline. NULL for an agent that
    -- never reported one, such as one too old to.
    host_policy JSONB,
    -- A new host starts with every database runtime off, and a host whose
    -- operator turned them all off looks just the same. Only the second one
    -- has no databases on purpose, so this remembers whether the settings
    -- were ever saved.
    database_settings_saved BOOLEAN NOT NULL DEFAULT FALSE,
    CONSTRAINT clients_pkey PRIMARY KEY (id),
    CONSTRAINT clients_owner_id_fkey FOREIGN KEY (owner_id)
        REFERENCES users(id) ON DELETE SET NULL,
    CONSTRAINT agents_database_docker_socket_check CHECK (database_docker_socket LIKE '/%'),
    CONSTRAINT agents_database_dump_dir_absolute CHECK (database_dump_dir LIKE '/%'),
    CONSTRAINT agents_database_host_bin_dir_check CHECK (database_host_bin_dir LIKE '/%'),
    CONSTRAINT agents_database_host_mongodb_bin_dir_check
        CHECK (database_host_mongodb_bin_dir LIKE '/%'),
    CONSTRAINT agents_database_host_mongodb_config_file_check
        CHECK (database_host_mongodb_config_file LIKE '/%'),
    CONSTRAINT agents_database_host_mongodb_port_check
        CHECK (database_host_mongodb_port >= 1 AND database_host_mongodb_port <= 65535),
    CONSTRAINT agents_database_host_mysql_bin_dir_check
        CHECK (database_host_mysql_bin_dir LIKE '/%'),
    CONSTRAINT agents_database_host_mysql_engine_check CHECK (database_host_mysql_engine IN (
        'mysql', 'mariadb'
    )),
    CONSTRAINT agents_database_host_mysql_port_check
        CHECK (database_host_mysql_port >= 1 AND database_host_mysql_port <= 65535),
    CONSTRAINT agents_database_host_mysql_socket_check CHECK (database_host_mysql_socket LIKE '/%'),
    CONSTRAINT agents_database_host_port_check
        CHECK (database_host_port >= 1 AND database_host_port <= 65535),
    CONSTRAINT agents_database_host_socket_dir_check CHECK (database_host_socket_dir LIKE '/%'),
    CONSTRAINT agents_database_host_sqlite_bin_dir_check
        CHECK (database_host_sqlite_bin_dir LIKE '/%'),
    CONSTRAINT agents_database_selection_check CHECK (database_selection IN ('all', 'selected')),
    CONSTRAINT agents_start_agent_requires_ssh_host
        CHECK ((NOT start_agent_enabled) OR ssh_host IS NOT NULL),
    CONSTRAINT agents_stop_agent_requires_start
        CHECK ((NOT stop_agent_after_backup) OR start_agent_enabled),
    CONSTRAINT agents_vm_snapshot_default_limit_bytes_check
        CHECK (vm_snapshot_default_limit_bytes >= 0),
    CONSTRAINT agents_vm_snapshot_dir_absolute CHECK (vm_snapshot_dir LIKE '/%'),
    CONSTRAINT agents_vm_snapshot_full_interval_check CHECK (vm_snapshot_full_interval > 0),
    CONSTRAINT agents_vm_snapshot_selection_check CHECK (vm_snapshot_selection IN (
        'all', 'selected'
    )),
    CONSTRAINT agents_vm_snapshot_timeout_seconds_check CHECK (vm_snapshot_timeout_seconds > 0),
    CONSTRAINT clients_visibility_check CHECK (visibility IN ('private', 'shared'))
);
ALTER SEQUENCE clients_id_seq OWNED BY agents.id;

-- COALESCE makes the hostname alone unique while no domain is set. Once one
-- is, (hostname, domain) pairs are what must be unique.
CREATE UNIQUE INDEX agents_hostname_domain_idx ON agents (hostname, COALESCE(domain, ''::text));
CREATE INDEX idx_agents_is_hidden ON agents (is_hidden) WHERE is_hidden = true;
CREATE INDEX idx_agents_machine_id ON agents (machine_id);

-- The database workloads the agent last reported, plus the operator's choice
-- for each. A row is kept across rescans while it carries a choice, and is
-- deleted with its agent.
CREATE TABLE agent_database_sources (
    id BIGSERIAL PRIMARY KEY,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    namespace TEXT NOT NULL,
    name TEXT NOT NULL,
    -- Operator setting. NULL is a source nobody decided about; the agent's
    -- database_selection then says whether it is dumped.
    included BOOLEAN,
    -- Last scan. NULL until a scan has seen the source. Both mirror closed
    -- enums in `shared::database`.
    kind TEXT,
    engine TEXT,
    pod TEXT,
    container TEXT,
    databases TEXT[] NOT NULL DEFAULT '{}',
    last_error TEXT,
    last_scanned_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    -- A source is told apart by the runtime it lives in as well: a container
    -- and a pod may carry the same name. A namespace is empty where a runtime
    -- has none.
    runtime TEXT NOT NULL DEFAULT 'kubernetes',
    CONSTRAINT agent_database_sources_source_key UNIQUE (agent_id, runtime, namespace, name),
    CONSTRAINT agent_database_sources_engine_check CHECK (engine IN (
        'postgresql', 'mysql', 'mariadb', 'mongodb', 'sqlite', 'redis', 'valkey', 'influxdb',
        'influxdb1'
    )),
    CONSTRAINT agent_database_sources_kind_check CHECK (kind IN (
        'cnpg_cluster', 'annotated', 'container', 'host'
    )),
    CONSTRAINT agent_database_sources_runtime_check CHECK (runtime IN (
        'kubernetes', 'docker', 'host'
    ))
);

CREATE INDEX idx_agent_database_sources_agent ON agent_database_sources (agent_id);

-- A dependency host is a machine a backup needs besides its agent and its
-- repository: the SMB or NFS server whose share a pre-backup command mounts,
-- say. Assimilate checks that it answers on a TCP port before the backup
-- runs, can wake it, and - for one marked as not always online - waits for
-- it.
CREATE TABLE dependency_hosts (
    id BIGSERIAL PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    address TEXT NOT NULL,
    port INTEGER NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    machine_id BIGINT NOT NULL REFERENCES machines(id),
    CONSTRAINT dependency_hosts_address_check CHECK (address <> ''),
    CONSTRAINT dependency_hosts_name_check CHECK (name <> ''),
    CONSTRAINT dependency_hosts_port_check CHECK (port >= 1 AND port <= 65535)
);

CREATE INDEX idx_dependency_hosts_machine_id ON dependency_hosts (machine_id);

-- Dependencies every schedule on an agent needs, for a share the agent's own
-- default pre-backup commands mount. Added to whatever a schedule sets
-- itself.
CREATE TABLE agent_default_dependencies (
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    dependency_host_id BIGINT NOT NULL REFERENCES dependency_hosts(id) ON DELETE CASCADE,
    PRIMARY KEY (agent_id, dependency_host_id)
);

CREATE INDEX idx_agent_default_dependencies_dependency
    ON agent_default_dependencies (dependency_host_id);

CREATE SEQUENCE client_hostname_patterns_id_seq;
CREATE TABLE agent_hostname_patterns (
    id BIGINT NOT NULL DEFAULT nextval('client_hostname_patterns_id_seq'),
    agent_id BIGINT NOT NULL,
    pattern TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT client_hostname_patterns_pkey PRIMARY KEY (id),
    CONSTRAINT client_hostname_patterns_client_id_fkey
        FOREIGN KEY (agent_id)
        REFERENCES agents(id) ON DELETE CASCADE
);
ALTER SEQUENCE client_hostname_patterns_id_seq OWNED BY agent_hostname_patterns.id;

CREATE UNIQUE INDEX idx_agent_hostname_patterns_pattern ON agent_hostname_patterns (pattern);

CREATE TABLE tags (
    id BIGSERIAL PRIMARY KEY,
    name TEXT NOT NULL,
    color TEXT NOT NULL DEFAULT '#6b7280',
    scope TEXT NOT NULL,
    UNIQUE (name, scope),
    CONSTRAINT tags_scope_check CHECK (scope IN ('repo', 'agent'))
);

CREATE TABLE agent_tags (
    agent_id BIGINT NOT NULL,
    tag_id BIGINT NOT NULL,
    CONSTRAINT host_tags_pkey PRIMARY KEY (agent_id, tag_id),
    CONSTRAINT host_tags_client_id_fkey
        FOREIGN KEY (agent_id)
        REFERENCES agents(id) ON DELETE CASCADE,
    CONSTRAINT host_tags_tag_id_fkey FOREIGN KEY (tag_id)
        REFERENCES tags(id) ON DELETE CASCADE
);

CREATE INDEX idx_agent_tags_tag_id ON agent_tags (tag_id);

-- The domains the agent last reported, plus the per-domain settings the
-- operator made. Rows survive a rescan so an override outlives a host reboot,
-- and are deleted with their agent.
CREATE TABLE agent_vms (
    id BIGSERIAL PRIMARY KEY,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    -- Operator settings. NULL is a domain nobody has decided about yet: a
    -- scan creates the row, and agents.vm_snapshot_selection then says
    -- whether it is staged. Storing that as NULL rather than defaulting to
    -- TRUE is what keeps "the operator included this" distinguishable from
    -- "the operator never looked", which is the whole difference between the
    -- two selection modes.
    included BOOLEAN,
    -- NULL inherits the agent's default limit.
    limit_bytes BIGINT,
    -- Last scan. Both mirror closed enums in `shared::vm`, the same way
    -- `vm_snapshot_selection` above does: a value outside the set is a bug
    -- somewhere upstream, and the row is unreadable once written.
    state TEXT NOT NULL DEFAULT 'unknown',
    mode TEXT NOT NULL DEFAULT 'unknown',
    disk_count INTEGER NOT NULL DEFAULT 0,
    disk_bytes BIGINT NOT NULL DEFAULT 0,
    -- Last run.
    staged_bytes BIGINT NOT NULL DEFAULT 0,
    chain_length INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    last_scanned_at TIMESTAMPTZ,
    last_staged_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (agent_id, name),
    CONSTRAINT agent_vms_chain_length_check CHECK (chain_length >= 0),
    CONSTRAINT agent_vms_disk_bytes_check CHECK (disk_bytes >= 0),
    CONSTRAINT agent_vms_disk_count_check CHECK (disk_count >= 0),
    CONSTRAINT agent_vms_limit_bytes_check CHECK (limit_bytes IS NULL OR limit_bytes >= 0),
    CONSTRAINT agent_vms_mode_check CHECK (mode IN (
        'incremental', 'full_copy', 'offline_copy', 'excluded', 'unknown'
    )),
    CONSTRAINT agent_vms_staged_bytes_check CHECK (staged_bytes >= 0),
    CONSTRAINT agent_vms_state_check CHECK (state IN (
        'running', 'paused', 'shut_off', 'suspended', 'unknown'
    ))
);

CREATE INDEX idx_agent_vms_agent ON agent_vms (agent_id);

CREATE TABLE api_tokens (
    id BIGSERIAL PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    token_hash TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_used_at TIMESTAMPTZ,
    -- A full token acts as the user who created it on every API endpoint. A
    -- monitoring token can only read the Prometheus `/metrics` endpoint. A
    -- restricted token has its own permissions, below.
    scope TEXT NOT NULL DEFAULT 'full',
    -- When the token stops working; NULL is never. An expired token is
    -- rejected like an unknown one; the row stays so the token list can show
    -- that it expired.
    expires_at TIMESTAMPTZ,
    -- A restricted API token carries its own permissions instead of
    -- inheriting every permission of the user who created it. What it may do
    -- is what the user may do *and* what it was given: the role permissions
    -- and repository permissions it lists, and, when `repo_ids` is set, only
    -- on those repositories. Only a restricted token has these columns set; a
    -- full or monitoring token keeps them NULL.
    role_permissions TEXT[],
    repo_permissions TEXT[],
    repo_ids BIGINT[],
    CONSTRAINT api_tokens_repo_permissions_check
        CHECK (repo_permissions <@ ARRAY['view', 'backup', 'modify_schedules', 'extract', 'delete']),
    CONSTRAINT api_tokens_restricted_permissions
        CHECK (((scope = 'restricted') = (role_permissions IS NOT NULL AND repo_permissions IS NOT NULL)) AND (repo_ids IS NULL OR scope = 'restricted')),
    CONSTRAINT api_tokens_role_permissions_check
        CHECK (role_permissions <@ ARRAY['create_agent', 'delete_agent', 'delete_own_agent', 'create_repo', 'delete_repo', 'delete_own_repo', 'create_schedule', 'delete_schedule', 'delete_own_schedule', 'manage_tags', 'view_all_repos', 'manage_tunnels', 'upgrade_agent', 'view_all_agents']),
    CONSTRAINT api_tokens_scope_check CHECK (scope IN ('full', 'monitoring', 'restricted'))
);

CREATE UNIQUE INDEX idx_api_tokens_hash ON api_tokens (token_hash);
CREATE INDEX idx_api_tokens_user_id ON api_tokens (user_id);

-- A repository host is the machine borg writes to, with every fact about that
-- machine rather than about one repository on it. A repository keeps what is
-- really its own: the user it logs in as and its path.
--
-- One hostname is one host, with exactly one SSH port and one pinned key: the
-- storage quota in server_quotas is keyed by hostname, and a host that could
-- span several ports would split that quota.
CREATE TABLE repo_hosts (
    id BIGSERIAL PRIMARY KEY,
    ssh_host TEXT NOT NULL UNIQUE,
    ssh_port INTEGER NOT NULL DEFAULT 22,
    ssh_host_key TEXT,
    machine_id BIGINT NOT NULL UNIQUE REFERENCES machines(id),
    -- The hosting service a repository host belongs to. A provider fixes the
    -- defaults a host form would otherwise have the user type by hand: the
    -- SSH port, the directory repositories live in, and the borg binary the
    -- remote side runs (`--remote-path`).
    provider TEXT NOT NULL DEFAULT 'generic',
    CONSTRAINT repo_hosts_provider_check CHECK (provider IN (
        'generic', 'hetzner', 'rsync_net', 'borgbase'
    )),
    CONSTRAINT repo_hosts_ssh_host_check CHECK (ssh_host <> ''),
    CONSTRAINT repo_hosts_ssh_port_check CHECK (ssh_port >= 1 AND ssh_port <= 65535)
);

CREATE INDEX idx_repo_hosts_machine_id ON repo_hosts (machine_id);

-- A row means the login is append-only.
CREATE TABLE append_only_logins (
    repo_host_id BIGINT NOT NULL REFERENCES repo_hosts(id) ON DELETE CASCADE,
    ssh_user TEXT NOT NULL,
    installed_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    -- The last time each key was tried against the host.
    checked_at TIMESTAMPTZ,
    backup_key_ok BOOLEAN,
    maintenance_key_ok BOOLEAN,
    restriction_in_place BOOLEAN,
    check_error TEXT,
    -- Whether the login's host trusts the server's certificate authority
    -- instead of holding the key the agents use.
    certificates BOOLEAN NOT NULL DEFAULT FALSE,
    PRIMARY KEY (repo_host_id, ssh_user),
    CONSTRAINT append_only_logins_ssh_user_check CHECK (ssh_user <> '')
);

CREATE TABLE repos (
    id BIGSERIAL PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    repo_path TEXT NOT NULL,
    ssh_user TEXT NOT NULL DEFAULT 'root',
    passphrase_encrypted BYTEA NOT NULL,
    compression TEXT NOT NULL DEFAULT 'lz4',
    encryption TEXT NOT NULL DEFAULT 'repokey',
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    owner_id BIGINT REFERENCES users(id) ON DELETE SET NULL,
    visibility TEXT NOT NULL DEFAULT 'shared',
    relocation_pending BOOLEAN NOT NULL DEFAULT FALSE,
    -- A cron expression. NULL turns syncing from disk off.
    sync_schedule TEXT DEFAULT '0 0,12 * * *',
    -- NO ACTION rather than RESTRICT: both refuse to remove a host a
    -- repository still uses, but only NO ACTION reports it as a foreign-key
    -- violation (23503) on every PostgreSQL version - RESTRICT is 23001 on
    -- newer ones.
    repo_host_id BIGINT NOT NULL REFERENCES repo_hosts(id),
    CONSTRAINT repos_compression_known
        CHECK (compression ~ '^(none|lz4|zstd|zlib|zstd,-?[0-9]{1,9}|zlib,-?[0-9]{1,9})$'),
    CONSTRAINT repos_encryption_known CHECK (encryption IN (
        'repokey', 'repokey-blake2', 'keyfile', 'keyfile-blake2', 'authenticated',
        'authenticated-blake2', 'none'
    )),
    CONSTRAINT repos_visibility_check CHECK (visibility IN ('private', 'shared'))
);

CREATE INDEX idx_repos_repo_host_id ON repos (repo_host_id);

-- Directory paths referenced by the content index. Only directories are
-- stored here: a file's name is held inside its parent directory's entry
-- blob.
CREATE TABLE archive_paths (
    id BIGSERIAL PRIMARY KEY,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    UNIQUE (repo_id, path)
);

-- An archive's name in its repository. What refers to an archive refers to
-- the row here.
CREATE TABLE archives (
    id BIGSERIAL PRIMARY KEY,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    -- The id borg gives an archive (`borg list --json` prints it), recorded
    -- the first time an append-only repository's archive is seen. An archive
    -- deleted over the agents' restricted key and created again under the
    -- same name has the same name but a new id, so tamper detection compares
    -- ids, not names. NULL until then.
    borg_id TEXT,
    UNIQUE (repo_id, name),
    CONSTRAINT archives_borg_id_check CHECK (borg_id ~ '^[0-9a-f]{1,128}$')
);

-- One row per (archive, directory, chunk). `entries` is an LZ4-compressed,
-- escaped-TSV listing of the directory's children, pre-sorted into listing
-- order so that a limited listing only has to read the leading chunks.
CREATE TABLE archive_dirs (
    archive_id BIGINT NOT NULL REFERENCES archives(id) ON DELETE CASCADE,
    dir_path_id BIGINT NOT NULL REFERENCES archive_paths(id),
    chunk_no INTEGER NOT NULL,
    entries BYTEA NOT NULL,
    PRIMARY KEY (archive_id, dir_path_id, chunk_no)
);

-- Serves the orphaned-path GC that runs after an archive is deleted; the
-- primary key leads with archive_id and so cannot satisfy a
-- dir_path_id-leading lookup.
CREATE INDEX idx_archive_dirs_path_id ON archive_dirs (dir_path_id);

CREATE TABLE archive_growth (
    archive_id BIGINT PRIMARY KEY REFERENCES archives(id) ON DELETE CASCADE,
    status TEXT NOT NULL,
    result TEXT,
    error_message TEXT,
    requested_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    finished_at TIMESTAMPTZ,
    CONSTRAINT archive_growth_status_check CHECK (status IN (
        'pending', 'computing', 'done', 'failed'
    ))
);

CREATE TABLE archive_index_jobs (
    archive_id BIGINT PRIMARY KEY REFERENCES archives(id) ON DELETE CASCADE,
    status TEXT NOT NULL DEFAULT 'pending',
    started_at TIMESTAMPTZ,
    finished_at TIMESTAMPTZ,
    file_count BIGINT,
    error_message TEXT,
    -- When an archive's content index was last read by the archive browser.
    --
    -- The `archive_index_retention_days` setting evicts the content index of
    -- an archive nobody has browsed for that many days. An index built long
    -- ago but browsed yesterday is still in use, so `finished_at` alone is
    -- the wrong basis: eviction keys on the later of `finished_at` and
    -- `last_accessed_at`. NULL means it has not been browsed since it was
    -- built.
    last_accessed_at TIMESTAMPTZ,
    CONSTRAINT archive_index_jobs_status_check CHECK (status IN (
        'pending', 'indexing', 'done', 'failed'
    ))
);

-- The hourly eviction scan selects `done` jobs by exactly this expression, so
-- it reads the stale ones from the index instead of every job in the table.
CREATE INDEX idx_archive_index_jobs_done_last_used
    ON archive_index_jobs (GREATEST(finished_at, last_accessed_at)) WHERE status = 'done';

CREATE TABLE archive_tags (
    id BIGSERIAL PRIMARY KEY,
    tag TEXT NOT NULL,
    created_by BIGINT REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    archive_id BIGINT NOT NULL REFERENCES archives(id) ON DELETE CASCADE,
    UNIQUE (archive_id, tag)
);

CREATE INDEX idx_archive_tags_archive ON archive_tags (archive_id);
CREATE INDEX idx_archive_tags_created_by ON archive_tags (created_by);
CREATE INDEX idx_archive_tags_tag ON archive_tags (tag);

CREATE TABLE audit_log (
    id BIGSERIAL PRIMARY KEY,
    user_id BIGINT,
    username TEXT NOT NULL DEFAULT 'system',
    action TEXT NOT NULL,
    target_type TEXT,
    target_id BIGINT,
    details JSONB,
    ip_address TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_audit_log_created_at ON audit_log (created_at DESC);
CREATE INDEX idx_audit_log_target ON audit_log (target_type, target_id);
CREATE INDEX idx_audit_log_user_id ON audit_log (user_id);

CREATE TABLE schedules (
    id BIGSERIAL PRIMARY KEY,
    repo_id BIGINT REFERENCES repos(id) ON DELETE SET NULL,
    schedule_type TEXT NOT NULL DEFAULT 'backup',
    cron_expression TEXT NOT NULL DEFAULT '0 2 * * *',
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    canary_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    execution_mode TEXT NOT NULL DEFAULT 'sequential',
    on_failure TEXT NOT NULL DEFAULT 'stop',
    last_run_at TIMESTAMPTZ,
    next_run_at TIMESTAMPTZ,
    ignore_global_excludes BOOLEAN NOT NULL DEFAULT FALSE,
    keep_daily INTEGER NOT NULL DEFAULT 7,
    keep_weekly INTEGER NOT NULL DEFAULT 4,
    keep_monthly INTEGER NOT NULL DEFAULT 6,
    keep_yearly INTEGER NOT NULL DEFAULT 0,
    compact_enabled BOOLEAN NOT NULL DEFAULT TRUE,
    rate_limit_kbps INTEGER,
    pre_backup_commands JSONB NOT NULL DEFAULT '[]',
    post_backup_commands JSONB NOT NULL DEFAULT '[]',
    owner_id BIGINT REFERENCES users(id) ON DELETE SET NULL,
    visibility TEXT NOT NULL DEFAULT 'shared',
    name TEXT NOT NULL DEFAULT '',
    exclude_patterns_raw TEXT NOT NULL DEFAULT '',
    keep_hourly INTEGER NOT NULL DEFAULT 24,
    file_change_patterns_raw TEXT NOT NULL DEFAULT '',
    -- Tracks which specific target agent's failures most recently drove a
    -- schedule's consecutive-failure count, so reconnect handling only
    -- re-enables a schedule when *that* agent reconnects - not merely any of
    -- the schedule's targets. Without this, a multi-target schedule with one
    -- permanently-unreachable target and one merely-flaky target would have
    -- its auto-disable bookkeeping reset every time the flaky target's
    -- routine reconnects happened, never actually reaching
    -- missed_backup_threshold for the target that's really broken.
    auto_disabled_by_agent_id BIGINT REFERENCES agents(id) ON DELETE SET NULL,
    -- Tracks how many consecutive times a schedule failed to reach its
    -- agent(s) so the scheduler can back off (advance next_run_at instead of
    -- retrying every tick) and eventually stop trying, rather than hammering
    -- an offline agent forever. auto_disabled_agent_unreachable marks a
    -- schedule the scheduler disabled for this reason specifically, so
    -- reconnect handling only ever re-enables schedules it disabled itself -
    -- never ones a human or quota enforcement disabled for an unrelated
    -- reason.
    consecutive_failures INTEGER NOT NULL DEFAULT 0,
    auto_disabled_agent_unreachable BOOLEAN NOT NULL DEFAULT FALSE,
    -- Tracks whether every failure in the schedule's current
    -- consecutive-failure streak has been a connectivity (agent-unreachable)
    -- failure, so a streak containing even one local/data failure (e.g. a
    -- transient config-assembly error) never gets marked
    -- auto_disabled_agent_unreachable just because the specific failure that
    -- happened to cross the threshold was itself a connectivity failure.
    -- Reset to true together with consecutive_failures everywhere that column
    -- resets.
    failure_streak_pure_connectivity BOOLEAN NOT NULL DEFAULT TRUE,
    hook_timeout_seconds INTEGER NOT NULL DEFAULT 60,
    -- How many consecutive missed backups (agent unreachable, target or
    -- config error at trigger time) a schedule tolerates before it is marked
    -- failed and disabled. Below this count a miss only shows as a warning.
    missed_backup_threshold INTEGER NOT NULL DEFAULT 3,
    -- A schedule stages the host's virtual machines only when it opts in, so
    -- a second schedule on the same host can back up plain files without
    -- paying for a snapshot run.
    vm_snapshot_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    catch_up_min_lead_minutes INTEGER NOT NULL DEFAULT 120,
    -- Lets a schedule decide for itself whether the hosts it needs are woken.
    -- 'host_default' leaves the host's own wake_enabled flag as the answer;
    -- 'enabled' wakes even where the host has waking switched off; 'disabled'
    -- never wakes. Only waking is overridden: starting the agent process over
    -- SSH follows the agent's own start_agent_enabled flag, and a host is
    -- only shut down where this run is what woke it (see
    -- crates/server/src/power.rs).
    wake_override TEXT NOT NULL DEFAULT 'host_default',
    -- Rescue paths from a broader exclude: a global one, the agent's, or the
    -- schedule's own.
    include_patterns_raw TEXT NOT NULL DEFAULT '',
    database_backup_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    -- A schedule's backups can read from filesystem snapshots (ZFS, btrfs,
    -- LVM) of their sources instead of the live files. The mode mirrors
    -- shared::snapshot::FsSnapshotMode: 'off' reads the live files,
    -- 'required' fails a run whose sources cannot all be snapshotted,
    -- 'best_effort' backs such a source up live and ends the run with a
    -- warning.
    fs_snapshot TEXT NOT NULL DEFAULT 'off',
    -- Size of an LVM snapshot, in percent of the volume it snapshots.
    lvm_snapshot_percent SMALLINT NOT NULL DEFAULT 10,
    -- Where a backup schedule's files come from. The mode mirrors
    -- shared::types::ScheduleFilesMode: 'host' backs up each host's own file
    -- set (Sources > Files): its paths, excludes, include patterns, file
    -- change patterns and commands; 'own'  backs up the schedule's own file
    -- set instead, the same fields, replacing each host's set as a whole;
    -- 'off'  reads no files, for a schedule that only dumps databases or
    -- snapshots virtual machines. run_host_commands lets a 'host' schedule
    -- skip the hosts' pre- and post-backup commands.
    files_mode TEXT NOT NULL DEFAULT 'host',
    run_host_commands BOOLEAN NOT NULL DEFAULT TRUE,
    -- How often a schedule's archives are tested by restoring a sample of
    -- their files, in days. 0 means never.
    restore_test_interval_days INTEGER NOT NULL DEFAULT 0,
    CONSTRAINT schedules_catch_up_min_lead_minutes_check CHECK (catch_up_min_lead_minutes > 0),
    CONSTRAINT schedules_execution_mode_check CHECK (execution_mode = 'sequential'),
    CONSTRAINT schedules_files_mode_check CHECK (files_mode IN ('host', 'own', 'off')),
    CONSTRAINT schedules_fs_snapshot_check CHECK (fs_snapshot IN ('off', 'required', 'best_effort')),
    CONSTRAINT schedules_hook_timeout_seconds_check CHECK (hook_timeout_seconds > 0),
    CONSTRAINT schedules_keep_daily_range CHECK (keep_daily >= 0 AND keep_daily <= 1000000),
    CONSTRAINT schedules_keep_hourly_range CHECK (keep_hourly >= 0 AND keep_hourly <= 1000000),
    CONSTRAINT schedules_keep_monthly_range CHECK (keep_monthly >= 0 AND keep_monthly <= 1000000),
    CONSTRAINT schedules_keep_weekly_range CHECK (keep_weekly >= 0 AND keep_weekly <= 1000000),
    CONSTRAINT schedules_keep_yearly_range CHECK (keep_yearly >= 0 AND keep_yearly <= 1000000),
    CONSTRAINT schedules_lvm_snapshot_percent_check
        CHECK (lvm_snapshot_percent >= 1 AND lvm_snapshot_percent <= 100),
    CONSTRAINT schedules_missed_backup_threshold_check CHECK (missed_backup_threshold > 0),
    CONSTRAINT schedules_on_failure_check CHECK (on_failure IN ('stop', 'continue')),
    CONSTRAINT schedules_rate_limit_kbps_range CHECK (rate_limit_kbps >= 0),
    CONSTRAINT schedules_restore_test_interval_days_check
        CHECK (restore_test_interval_days >= 0 AND restore_test_interval_days <= 365),
    CONSTRAINT schedules_schedule_type_check CHECK (schedule_type IN ('backup', 'check', 'verify')),
    CONSTRAINT schedules_visibility_check CHECK (visibility IN ('private', 'shared')),
    CONSTRAINT schedules_wake_override_check CHECK (wake_override IN (
        'host_default', 'enabled', 'disabled'
    ))
);

-- Every agent reconnect looks up the schedules that were disabled because an
-- agent was unreachable (list_auto_disabled_schedule_ids_for_agent).
CREATE INDEX idx_schedules_auto_disabled_by_agent_id
    ON schedules (auto_disabled_by_agent_id) WHERE auto_disabled_agent_unreachable = true;
CREATE INDEX idx_schedules_next_run_at ON schedules (next_run_at);
CREATE INDEX idx_schedules_repo_id ON schedules (repo_id);

CREATE TABLE backup_reports (
    id BIGSERIAL PRIMARY KEY,
    agent_id BIGINT NOT NULL,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    started_at TIMESTAMPTZ NOT NULL,
    finished_at TIMESTAMPTZ NOT NULL,
    status TEXT NOT NULL,
    original_size BIGINT NOT NULL DEFAULT 0,
    compressed_size BIGINT NOT NULL DEFAULT 0,
    deduplicated_size BIGINT NOT NULL DEFAULT 0,
    files_processed BIGINT NOT NULL DEFAULT 0,
    duration_secs BIGINT NOT NULL DEFAULT 0,
    error_message TEXT,
    warnings TEXT[] NOT NULL DEFAULT '{}',
    borg_version TEXT,
    matched BOOLEAN NOT NULL DEFAULT TRUE,
    archive_name TEXT,
    -- The repository's total unique compressed size (cache.stats.unique_csize
    -- from borg) at the time of the backup: its actual usage on disk, as
    -- opposed to deduplicated_size, which is what this archive added.
    repo_unique_csize BIGINT NOT NULL DEFAULT 0,
    borg_command TEXT,
    schedule_id BIGINT REFERENCES schedules(id) ON DELETE SET NULL,
    run_id TEXT,
    cancellation_acknowledged BOOLEAN NOT NULL DEFAULT FALSE,
    acknowledged BOOLEAN NOT NULL DEFAULT FALSE,
    -- Whether the server queued the run on its own - a scheduled run or a
    -- catch-up - rather than a person pressing Run now. Only a person's run
    -- that never reached its agent is handed to the agent when it reconnects:
    -- a scheduled occurrence it missed is the catch-up's to decide on, and
    -- handing every one of them over as well would stack a backup per missed
    -- occurrence.
    automatic BOOLEAN NOT NULL DEFAULT FALSE,
    -- Whether the run lost a backup source while borg was reading it, so its
    -- archive lacks files the source holds.
    incomplete BOOLEAN NOT NULL DEFAULT FALSE,
    -- Whether the server marked this run failed on its own, without a result
    -- from the agent: its connection was replaced, it came back without the
    -- run, it started another backup, or the run went past its time limit.
    -- The agent may have been running it all the same, so such a row is the
    -- one kind of settled report the run's real result may still correct,
    -- once: that clears the flag.
    abandoned BOOLEAN NOT NULL DEFAULT FALSE,
    -- Whether the canary check of a run's archive passed; NULL when none ran.
    canary_passed BOOLEAN,
    -- When a run joined the server's job queue, and when it left it because
    -- its turn had come and its repository was free. Both are the server's
    -- own times, so their difference does not depend on the agent's clock.
    -- dequeued_at is NULL for a run that never started.
    queued_at TIMESTAMPTZ,
    dequeued_at TIMESTAMPTZ,
    -- Where the pre- or post-backup command that failed a run was defined
    -- when it ran; NULL when no command failed it. Mirrors
    -- shared::hooks::HookSource.
    failed_command_source TEXT,
    CONSTRAINT backup_reports_client_id_fkey
        FOREIGN KEY (agent_id)
        REFERENCES agents(id) ON DELETE CASCADE,
    CONSTRAINT backup_reports_abandoned_is_failed CHECK ((NOT abandoned) OR status = 'failed'),
    CONSTRAINT backup_reports_failed_command_source_check CHECK (failed_command_source IN (
        'host', 'schedule'
    )),
    CONSTRAINT backup_reports_status_check CHECK (status IN (
        'pending', 'started', 'cancelled', 'skipped', 'success', 'warning', 'failed'
    ))
);

CREATE INDEX idx_backup_reports_agent_id ON backup_reports (agent_id);
-- Imported/synced archives are deduplicated by name as well, so distinct
-- archives sharing a start second remain distinct rows.
CREATE UNIQUE INDEX idx_backup_reports_archive_dedup
    ON backup_reports (repo_id, agent_id, started_at, archive_name) WHERE archive_name IS NOT NULL;
-- Pending/started/failed reports (no archive name) are deduplicated per run.
CREATE UNIQUE INDEX idx_backup_reports_dedup
    ON backup_reports (repo_id, agent_id, started_at) WHERE archive_name IS NULL;
-- Finds the last run of each schedule target that left the queue.
CREATE INDEX idx_backup_reports_dequeued
    ON backup_reports (schedule_id, agent_id, repo_id, dequeued_at DESC)
    WHERE dequeued_at IS NOT NULL;
-- Serves the status-agnostic "most recent report with a schedule_id" lookup
-- in get_dashboard_summary() (last_backup_schedule_id), which orders by
-- finished_at without a status filter.
CREATE INDEX idx_backup_reports_finished_at ON backup_reports (finished_at DESC);
CREATE INDEX idx_backup_reports_incomplete ON backup_reports (repo_id) WHERE incomplete;
-- Serves list_archives()'s `DISTINCT ON (archive_name)` query, which would
-- otherwise sort every row of the repository on each page load.
CREATE INDEX idx_backup_reports_repo_archive_started_id
    ON backup_reports (repo_id, archive_name, started_at DESC, id DESC)
    WHERE archive_name IS NOT NULL;
CREATE INDEX idx_backup_reports_repo_id ON backup_reports (repo_id);
CREATE INDEX idx_backup_reports_run_id ON backup_reports (run_id) WHERE run_id IS NOT NULL;
-- Serves the per-(schedule, agent) "most recent report" lookup used once per
-- row by dashboard::targets() and get_health_summary() on every
-- dashboard/health load.
CREATE INDEX idx_backup_reports_schedule_agent_started_at
    ON backup_reports (schedule_id, agent_id, started_at DESC);
CREATE INDEX idx_backup_reports_schedule_id ON backup_reports (schedule_id);
CREATE INDEX idx_backup_reports_started_at ON backup_reports (started_at DESC);
-- Serves get_dashboard_summary()'s per-status "latest report" lookups (status
-- = 'success'/'failed'/'warning' ... ORDER BY finished_at DESC LIMIT 1) and
-- any other reporting query that filters by status and wants the most recent
-- match.
CREATE INDEX idx_backup_reports_status_finished_at ON backup_reports (status, finished_at DESC);
-- Serves the repository-scoped outstanding count and bulk acknowledge
-- (repo_id = ANY(..) AND acknowledged = false AND status IN (..)), which the
-- Acknowledge all button's visibility probe runs on every Activity Log load.
CREATE INDEX idx_backup_reports_unacknowledged_repo_status
    ON backup_reports (repo_id, status) WHERE acknowledged = false;
-- Serves get_dashboard_summary()'s last_failure_*/last_warning_* CTEs on
-- every dashboard load. Partial, because those queries never want an
-- acknowledged row, and a long-lived instance collects many of them newer
-- than its oldest unreviewed failure.
CREATE INDEX idx_backup_reports_unacknowledged_status_finished_at
    ON backup_reports (status, finished_at DESC) WHERE acknowledged = false;

CREATE TABLE backup_run_events (
    id BIGSERIAL PRIMARY KEY,
    run_id TEXT NOT NULL,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    target TEXT NOT NULL,
    event_type TEXT NOT NULL,
    message TEXT NOT NULL,
    occurred_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
ALTER TABLE backup_run_events ADD
    CONSTRAINT backup_run_events_event_type_check CHECK (event_type IN (
        'reachability_check', 'wake_sent', 'wake_unavailable', 'host_online',
        'host_unreachable', 'agent_start_sent', 'agent_connected', 'agent_stop_sent',
        'agent_stopped', 'shutdown_sent', 'host_offline', 'snapshot_created',
        'snapshot_removed', 'snapshot_failed'
    )) NOT VALID;
ALTER TABLE backup_run_events ADD
    CONSTRAINT backup_run_events_target_check CHECK (target IN (
        'source', 'repository', 'dependency'
    )) NOT VALID;

-- Serves the daily retention sweep (delete_run_events_before).
CREATE INDEX backup_run_events_occurred_at_idx ON backup_run_events (occurred_at);
CREATE INDEX backup_run_events_run_id_idx ON backup_run_events (run_id);
CREATE INDEX backup_run_events_target_idx ON backup_run_events (agent_id, repo_id);

CREATE TABLE backup_sources (
    id BIGSERIAL PRIMARY KEY,
    repo_id BIGINT REFERENCES repos(id) ON DELETE CASCADE,
    schedule_id BIGINT REFERENCES schedules(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    sort_order INTEGER NOT NULL DEFAULT 0,
    agent_id BIGINT,
    CONSTRAINT backup_sources_client_id_fkey
        FOREIGN KEY (agent_id)
        REFERENCES agents(id) ON DELETE CASCADE
);

CREATE UNIQUE INDEX backup_sources_schedule_agent_path_idx
    ON backup_sources (schedule_id, COALESCE(agent_id, ('-1'::integer)::bigint), path);
CREATE INDEX idx_backup_sources_agent_id ON backup_sources (agent_id);
CREATE INDEX idx_backup_sources_repo_id ON backup_sources (repo_id);
CREATE INDEX idx_backup_sources_schedule_id ON backup_sources (schedule_id);

-- The BorgBase account the server manages repositories on. BorgBase gives
-- every repository its own host name, so the API token belongs to the
-- account, not to one repository host: one row at most. The token is
-- AES-256-GCM `nonce || ciphertext` under the server's encryption key, the
-- same scheme as a repository passphrase.
CREATE TABLE borgbase_account (
    singleton BOOLEAN DEFAULT TRUE PRIMARY KEY,
    api_token_encrypted BYTEA NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT borgbase_account_singleton_check CHECK (singleton)
);

CREATE TABLE canary_results (
    id BIGSERIAL PRIMARY KEY,
    repo_id BIGINT REFERENCES repos(id) ON DELETE CASCADE,
    schedule_id BIGINT REFERENCES schedules(id) ON DELETE CASCADE,
    verified_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    success BOOLEAN NOT NULL,
    canary_filename TEXT,
    error_message TEXT,
    archive_name TEXT
);

CREATE INDEX idx_canary_results_repo_id ON canary_results (repo_id);
CREATE INDEX idx_canary_results_schedule_id ON canary_results (schedule_id);
CREATE INDEX idx_canary_results_verified_at ON canary_results (verified_at DESC);

-- What an agent's scheduled `borg check` or archive verification found.
CREATE TABLE check_results (
    id BIGSERIAL PRIMARY KEY,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    agent_id BIGINT REFERENCES agents(id) ON DELETE SET NULL,
    schedule_id BIGINT REFERENCES schedules(id) ON DELETE SET NULL,
    kind TEXT NOT NULL,
    success BOOLEAN NOT NULL,
    finished_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT check_results_kind_check CHECK (kind IN ('check', 'verify'))
);

CREATE INDEX idx_check_results_agent_id ON check_results (agent_id);
CREATE INDEX idx_check_results_finished_at ON check_results (finished_at);
CREATE INDEX idx_check_results_repo_id ON check_results (repo_id);
CREATE INDEX idx_check_results_schedule_id ON check_results (schedule_id);

-- One target that skipped a run because a dependency marked as not always
-- online did not answer. Per (schedule, agent), matching
-- schedule_targets.catch_up_pending_for: a skipped target skipped every
-- repository it would have written. dependency_host_id is the one that was
-- away and is asked on its re-check interval.
--
-- The row stays until the target actually runs: dispatched_run_id marks the
-- catch-up handed to it, and the agent's report for the schedule clears the
-- row. A catch-up that finds a dependency away again only releases
-- dispatched_run_id, so retries keep the original occurrence and never push
-- the give-up window forward. A later scheduled miss overwrites pending_for,
-- so however many occurrences pass, at most one catch-up follows.
CREATE TABLE dependency_catch_ups (
    schedule_id BIGINT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    dependency_host_id BIGINT NOT NULL REFERENCES dependency_hosts(id) ON DELETE CASCADE,
    pending_for TIMESTAMPTZ NOT NULL,
    last_probe_at TIMESTAMPTZ,
    dispatched_run_id TEXT,
    PRIMARY KEY (schedule_id, agent_id)
);

CREATE INDEX idx_dependency_catch_ups_dependency ON dependency_catch_ups (dependency_host_id);

CREATE TABLE dismissed_dashboard_findings (
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    finding_id TEXT NOT NULL,
    dismissed_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (user_id, finding_id)
);

-- Single-use, short-lived tokens a new host trades for an agent token on its
-- first connection. Only the SHA-256 of the token is kept: it carries 32
-- random bytes, so a fast hash is enough and lets the server look a presented
-- token up. A token is pending until it is used, revoked or past
-- `expires_at`; the status is derived from those columns rather than stored.
CREATE TABLE enrollment_tokens (
    id BIGSERIAL PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    hint TEXT NOT NULL,
    created_by BIGINT REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL,
    hostname TEXT,
    tag_ids BIGINT[] NOT NULL DEFAULT '{}'::BIGINT[],
    used_at TIMESTAMPTZ,
    used_by_agent_id BIGINT REFERENCES agents(id) ON DELETE SET NULL,
    revoked_at TIMESTAMPTZ,
    CONSTRAINT enrollment_tokens_check CHECK (used_at IS NULL OR revoked_at IS NULL)
);

CREATE INDEX idx_enrollment_tokens_created_at ON enrollment_tokens (created_at DESC);
CREATE INDEX idx_enrollment_tokens_created_by ON enrollment_tokens (created_by);
CREATE INDEX idx_enrollment_tokens_used_by_agent_id ON enrollment_tokens (used_by_agent_id);

-- The excludes of every schedule, one row.
CREATE TABLE excludes_global_config (
    id BOOLEAN DEFAULT TRUE PRIMARY KEY,
    raw_text TEXT NOT NULL DEFAULT '',
    CONSTRAINT excludes_global_config_singleton CHECK (id = true)
);

CREATE TABLE groups (
    id BIGSERIAL PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    description TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- Per-repository permissions granted to a group: every member holds them, on
-- top of their own grants in repo_permissions.
CREATE TABLE group_repo_permissions (
    group_id BIGINT NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    can_view BOOLEAN NOT NULL DEFAULT FALSE,
    can_backup BOOLEAN NOT NULL DEFAULT FALSE,
    can_modify_schedules BOOLEAN NOT NULL DEFAULT FALSE,
    can_extract BOOLEAN NOT NULL DEFAULT FALSE,
    can_delete BOOLEAN NOT NULL DEFAULT FALSE,
    PRIMARY KEY (group_id, repo_id)
);

CREATE INDEX idx_group_repo_permissions_repo_id ON group_repo_permissions (repo_id);

-- The one catch-up an incomplete backup gets. The row outlives its run until
-- the schedule's next regular run is due (expires_at), so a source that stays
-- broken does not start another one.
CREATE TABLE incomplete_catch_ups (
    schedule_id BIGINT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    run_started_at TIMESTAMPTZ NOT NULL,
    not_before TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    dispatched_at TIMESTAMPTZ,
    PRIMARY KEY (schedule_id, agent_id, repo_id)
);

CREATE TABLE login_attempts (
    id BIGSERIAL PRIMARY KEY,
    username TEXT NOT NULL,
    ip TEXT NOT NULL,
    attempted_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    success BOOLEAN NOT NULL DEFAULT FALSE
);

-- Serves the retention sweep, which prunes by `attempted_at` alone.
CREATE INDEX idx_login_attempts_attempted_at ON login_attempts (attempted_at);
CREATE INDEX idx_login_attempts_lookup ON login_attempts (username, ip, attempted_at);
CREATE INDEX idx_login_attempts_username_attempted ON login_attempts (username, attempted_at DESC);

-- Where notifications are sent: email, a webhook, web push or a chat service.
CREATE TABLE notification_channels (
    id BIGSERIAL PRIMARY KEY,
    name TEXT NOT NULL,
    channel_type TEXT NOT NULL,
    config JSONB NOT NULL DEFAULT '{}',
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    -- A JSONB object: {"repo_ids": [...], "agent_ids": [...], "schedule_ids":
    -- [...]}. An empty array or none means "all".
    scope JSONB NOT NULL DEFAULT '{}',
    -- AES-256-GCM encrypted (nonce || ciphertext) under the same key as
    -- repos.passphrase_encrypted. NULL means no password is stored.
    smtp_password_encrypted BYTEA,
    -- Where a channel's notifications link to: where the event happened, the
    -- Activity Log, the event's agent, schedule or repository, the dashboard,
    -- an address of the operator's own, or nothing. The address is kept only
    -- for a `custom` link.
    link_target TEXT NOT NULL DEFAULT 'automatic',
    link_url TEXT,
    -- The one secret a chat channel signs in with: an access token, or the
    -- whole webhook URL for Slack and Discord. AES-256-GCM encrypted (nonce
    -- || ciphertext) under the same key as smtp_password_encrypted. NULL when
    -- none is stored, which only an ntfy channel allows.
    secret_encrypted BYTEA,
    -- A channel's scheduled summary report: off, daily or weekly, at a local
    -- time in the server's timezone. The weekday only matters to a weekly
    -- one. report_covered_until is the last scheduled time accounted for: the
    -- next report is due at the first scheduled time after it, which is what
    -- keeps a restart from skipping a report or sending one twice.
    report_frequency TEXT NOT NULL DEFAULT 'off',
    report_weekday TEXT NOT NULL DEFAULT 'monday',
    report_time TEXT NOT NULL DEFAULT '07:00',
    report_covered_until TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT notification_channels_channel_type_check CHECK (channel_type IN (
        'email', 'webhook', 'web_push', 'ntfy', 'gotify', 'telegram', 'pushover', 'slack',
        'discord'
    )),
    CONSTRAINT notification_channels_check CHECK ((link_target = 'custom') = (link_url IS NOT NULL)),
    CONSTRAINT notification_channels_link_target_check CHECK (link_target IN (
        'automatic', 'activity', 'agent', 'schedule', 'repository', 'dashboard', 'custom',
        'none'
    )),
    CONSTRAINT notification_channels_report_frequency_check CHECK (report_frequency IN (
        'off', 'daily', 'weekly'
    )),
    CONSTRAINT notification_channels_report_time_check
        CHECK (report_time ~ '^([01][0-9]|2[0-3]):[0-5][0-9]$'),
    CONSTRAINT notification_channels_report_weekday_check CHECK (report_weekday IN (
        'monday', 'tuesday', 'wednesday', 'thursday', 'friday', 'saturday', 'sunday'
    ))
);

CREATE TRIGGER trg_notification_channels_updated_at
    BEFORE UPDATE ON notification_channels
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

-- A webhook channel's custom HTTP headers: the name in plaintext (it is shown
-- in the edit dialog), the value AES-256-GCM encrypted (nonce || ciphertext)
-- under the same key as repos.passphrase_encrypted. A NULL value is a header
-- sent empty.
CREATE TABLE notification_channel_headers (
    channel_id BIGINT NOT NULL REFERENCES notification_channels(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    value_encrypted BYTEA,
    PRIMARY KEY (channel_id, name)
);

-- HTTP header names are case-insensitive, so `Authorization` and
-- `authorization` are the same header and may only be stored once per
-- channel.
CREATE UNIQUE INDEX notification_channel_headers_name_ci
    ON notification_channel_headers (channel_id, lower(name));

-- Delivery log for debugging and retry
CREATE TABLE notification_deliveries (
    id BIGSERIAL PRIMARY KEY,
    channel_id BIGINT NOT NULL REFERENCES notification_channels(id) ON DELETE CASCADE,
    event_type TEXT NOT NULL,
    payload JSONB NOT NULL DEFAULT '{}',
    status TEXT NOT NULL,
    error_message TEXT,
    attempted_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT notification_deliveries_status_check CHECK (status IN ('pending', 'sent', 'failed'))
);

CREATE INDEX idx_notification_deliveries_attempted_at
    ON notification_deliveries (attempted_at DESC);
CREATE INDEX idx_notification_deliveries_channel_id ON notification_deliveries (channel_id);

-- Rules determining which events trigger which channels
CREATE TABLE notification_rules (
    id BIGSERIAL PRIMARY KEY,
    channel_id BIGINT NOT NULL REFERENCES notification_channels(id) ON DELETE CASCADE,
    event_type TEXT NOT NULL,
    repo_id BIGINT REFERENCES repos(id) ON DELETE CASCADE,
    agent_id BIGINT,
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    schedule_id BIGINT REFERENCES schedules(id) ON DELETE CASCADE,
    CONSTRAINT notification_rules_client_id_fkey
        FOREIGN KEY (agent_id)
        REFERENCES agents(id) ON DELETE CASCADE
);
ALTER TABLE notification_rules ADD
    CONSTRAINT notification_rules_event_type_check CHECK (event_type IN (
        'archives_vanished', 'restore_test_failed', 'offsite_copy_failed',
        'offsite_copy_behind', 'canary_failed', 'backup_incomplete', 'backup_success',
        'backup_warning', 'backup_failed', 'check_success', 'check_failed', 'agent_connected',
        'agent_disconnected', 'schedule_auto_disabled', 'backup_skipped_agent_offline',
        'backup_skipped_repo_offline', 'backup_file_changed', 'backup_catch_up_abandoned',
        'backup_skipped_dependency_offline', 'backup_waiting_for_host'
    )) NOT VALID;

CREATE INDEX idx_notification_rules_agent_id ON notification_rules (agent_id);
CREATE INDEX idx_notification_rules_channel_id ON notification_rules (channel_id);
CREATE INDEX idx_notification_rules_event_type ON notification_rules (event_type);
CREATE INDEX idx_notification_rules_repo_id ON notification_rules (repo_id);
CREATE INDEX idx_notification_rules_schedule_id ON notification_rules (schedule_id);

-- Copies of a repository's directory in S3-compatible storage: where to,
-- when, and how the last one went. What a copy consists of is recorded in the
-- bucket.
CREATE TABLE offsite_copies (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    enabled BOOLEAN NOT NULL,
    endpoint TEXT NOT NULL,
    region TEXT NOT NULL,
    bucket TEXT NOT NULL,
    prefix TEXT NOT NULL,
    access_key_id TEXT NOT NULL,
    -- AES-256-GCM, like repos.passphrase_encrypted.
    secret_access_key_encrypted BYTEA NOT NULL,
    cron_expression TEXT NOT NULL,
    after_maintenance BOOLEAN NOT NULL,
    max_lag_hours INTEGER,
    next_run_at TIMESTAMPTZ,
    last_run_at TIMESTAMPTZ,
    last_outcome TEXT,
    last_error TEXT,
    last_synced_at TIMESTAMPTZ,
    synced_files BIGINT,
    synced_bytes BIGINT,
    uploaded_bytes BIGINT,
    -- Set once the copy was reported as behind, until one succeeds.
    behind_notified_at TIMESTAMPTZ,
    -- What the lag counts from until the first copy succeeds.
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (endpoint, bucket, prefix),
    CONSTRAINT offsite_copies_last_outcome_check CHECK (last_outcome IN (
        'ok', 'needs_confirmation', 'failed'
    )),
    CONSTRAINT offsite_copies_max_lag_hours_check CHECK (max_lag_hours > 0)
);

CREATE TABLE roles (
    id BIGSERIAL PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    can_create_agent BOOLEAN NOT NULL DEFAULT FALSE,
    can_delete_agent BOOLEAN NOT NULL DEFAULT FALSE,
    can_delete_own_agent BOOLEAN NOT NULL DEFAULT FALSE,
    can_create_repo BOOLEAN NOT NULL DEFAULT FALSE,
    can_delete_repo BOOLEAN NOT NULL DEFAULT FALSE,
    can_delete_own_repo BOOLEAN NOT NULL DEFAULT FALSE,
    can_create_schedule BOOLEAN NOT NULL DEFAULT FALSE,
    can_delete_schedule BOOLEAN NOT NULL DEFAULT FALSE,
    can_delete_own_schedule BOOLEAN NOT NULL DEFAULT FALSE,
    can_manage_tags BOOLEAN NOT NULL DEFAULT FALSE,
    can_view_all_repos BOOLEAN NOT NULL DEFAULT FALSE,
    can_manage_tunnels BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    can_upgrade_agent BOOLEAN NOT NULL DEFAULT FALSE,
    -- Lets a role see every agent, including a new one no schedule backs up
    -- yet. Without it a user sees only the agents that back up to a
    -- repository they may read.
    can_view_all_agents BOOLEAN NOT NULL DEFAULT FALSE
);

-- What being in a group at the provider gives a user here: a role or a group.
CREATE TABLE oidc_group_mappings (
    id BIGSERIAL PRIMARY KEY,
    claim_value TEXT NOT NULL,
    role_id BIGINT REFERENCES roles(id) ON DELETE CASCADE,
    group_id BIGINT REFERENCES groups(id) ON DELETE CASCADE,
    UNIQUE NULLS NOT DISTINCT (claim_value, role_id, group_id),
    CONSTRAINT oidc_group_mappings_check CHECK (num_nonnulls(role_id, group_id) = 1)
);

-- Which account a user at the provider signs in to. Only the issuer and the
-- `sub` claim identify them; names and email addresses can change hands.
CREATE TABLE oidc_identities (
    user_id BIGINT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    linked_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_login_at TIMESTAMPTZ,
    UNIQUE (issuer, subject)
);

-- Sign-ins that were sent to the provider and have not come back. A row is
-- deleted by the callback that uses it, so each works once. The state and the
-- secret in the browser's cookie are stored as SHA-256 hashes only.
CREATE TABLE oidc_logins (
    state_hash TEXT PRIMARY KEY,
    browser_hash TEXT NOT NULL,
    nonce TEXT NOT NULL,
    pkce_verifier TEXT NOT NULL,
    issuer TEXT NOT NULL,
    client_id TEXT NOT NULL,
    redirect_to TEXT NOT NULL,
    -- Set when a signed-in user is linking their account.
    link_user_id BIGINT REFERENCES users(id) ON DELETE CASCADE,
    expires_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX idx_oidc_logins_expires_at ON oidc_logins (expires_at);

-- The provider: one row at most. The client secret is AES-256-GCM `nonce ||
-- ciphertext` under the server's encryption key, the same scheme as a
-- repository passphrase. While `break_glass_user_id` is set, only that user
-- can sign in with a password.
CREATE TABLE oidc_provider (
    singleton BOOLEAN DEFAULT TRUE PRIMARY KEY,
    enabled BOOLEAN NOT NULL,
    issuer TEXT NOT NULL,
    client_id TEXT NOT NULL,
    client_secret_encrypted BYTEA,
    scopes TEXT NOT NULL,
    button_label TEXT NOT NULL,
    username_claim TEXT NOT NULL,
    groups_claim TEXT,
    auto_provision BOOLEAN NOT NULL,
    break_glass_user_id BIGINT REFERENCES users(id) ON DELETE SET NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT oidc_provider_check CHECK (enabled OR break_glass_user_id IS NULL),
    CONSTRAINT oidc_provider_singleton_check CHECK (singleton)
);

-- Checks and verifies the server has asked for and not heard back about. A
-- row goes away once its result is in; what the check found is kept in
-- check_results.
CREATE TABLE open_check_runs (
    run_id TEXT NOT NULL,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    schedule_id BIGINT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    -- Started by the server itself. One a person asked for is kept for an
    -- agent that is away, and sent when it reconnects.
    automatic BOOLEAN NOT NULL,
    requested_at TIMESTAMPTZ NOT NULL,
    -- When it went to its agent; NULL while it has not.
    sent_at TIMESTAMPTZ,
    PRIMARY KEY (run_id, agent_id, repo_id)
);

CREATE INDEX idx_open_check_runs_agent_id ON open_check_runs (agent_id, repo_id);
CREATE INDEX idx_open_check_runs_repo_id ON open_check_runs (repo_id);
CREATE INDEX idx_open_check_runs_schedule_id ON open_check_runs (schedule_id);

-- One target's own pre- and post-backup commands, in place of the schedule's.
CREATE TABLE per_agent_commands (
    schedule_id BIGINT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    pre_backup_commands JSONB NOT NULL DEFAULT '[]',
    post_backup_commands JSONB NOT NULL DEFAULT '[]',
    CONSTRAINT per_agent_commands_pk PRIMARY KEY (schedule_id, agent_id)
);

-- The primary key leads with schedule_id and so does not serve the cascade
-- from `agents`.
CREATE INDEX idx_per_agent_commands_agent_id ON per_agent_commands (agent_id);

-- One target's own excludes, in place of the schedule's.
CREATE SEQUENCE per_host_excludes_id_seq;
CREATE TABLE per_agent_excludes (
    id BIGINT NOT NULL DEFAULT nextval('per_host_excludes_id_seq'),
    schedule_id BIGINT NOT NULL,
    agent_id BIGINT NOT NULL,
    raw_text TEXT NOT NULL DEFAULT '',
    CONSTRAINT per_host_excludes_pkey PRIMARY KEY (id),
    CONSTRAINT per_host_excludes_schedule_id_client_id_key UNIQUE (schedule_id, agent_id),
    CONSTRAINT per_host_excludes_client_id_fkey
        FOREIGN KEY (agent_id)
        REFERENCES agents(id) ON DELETE CASCADE,
    CONSTRAINT per_host_excludes_schedule_id_fkey
        FOREIGN KEY (schedule_id)
        REFERENCES schedules(id) ON DELETE CASCADE
);
ALTER SEQUENCE per_host_excludes_id_seq OWNED BY per_agent_excludes.id;

CREATE INDEX idx_per_agent_excludes_agent_id ON per_agent_excludes (agent_id);
CREATE INDEX idx_per_agent_excludes_schedule_id ON per_agent_excludes (schedule_id);

-- One target's own file change patterns, in place of the schedule's.
CREATE TABLE per_agent_file_change_patterns (
    schedule_id BIGINT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    raw_text TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (schedule_id, agent_id)
);

-- One target's own include patterns, in place of the schedule's.
CREATE TABLE per_agent_includes (
    id BIGSERIAL PRIMARY KEY,
    schedule_id BIGINT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    raw_text TEXT NOT NULL DEFAULT '',
    UNIQUE (schedule_id, agent_id)
);

CREATE INDEX idx_per_agent_includes_agent_id ON per_agent_includes (agent_id);
CREATE INDEX idx_per_agent_includes_schedule_id ON per_agent_includes (schedule_id);

CREATE TABLE power_holds (
    id BIGSERIAL PRIMARY KEY,
    run_id TEXT NOT NULL,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    repo_id BIGINT REFERENCES repos(id) ON DELETE CASCADE,
    host_kind TEXT NOT NULL,
    host_id BIGINT NOT NULL,
    woke BOOLEAN NOT NULL DEFAULT FALSE,
    started_agent BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT power_holds_host_kind_check CHECK (host_kind IN ('agent', 'repo_host'))
);

CREATE INDEX idx_power_holds_host ON power_holds (host_kind, host_id);
CREATE INDEX idx_power_holds_run_id ON power_holds (run_id);

-- Web Push subscriptions (per user per browser)
CREATE TABLE push_subscriptions (
    id BIGSERIAL PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    endpoint TEXT NOT NULL UNIQUE,
    p256dh TEXT NOT NULL,
    auth TEXT NOT NULL,
    user_agent TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_push_subscriptions_user_id ON push_subscriptions (user_id);

-- Copies of a repository's archives in another repository: which one, when,
-- and how the last run went. The same shape as offsite_copies, whose copies
-- go to a bucket; a repository may have one of each.
CREATE TABLE repo_copies (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    target_repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    enabled BOOLEAN NOT NULL,
    after_backup BOOLEAN NOT NULL,
    cron_expression TEXT NOT NULL,
    max_lag_hours INTEGER,
    next_run_at TIMESTAMPTZ,
    last_run_at TIMESTAMPTZ,
    last_outcome TEXT,
    last_error TEXT,
    last_synced_at TIMESTAMPTZ,
    -- Set once the copy was reported as behind, until one succeeds.
    behind_notified_at TIMESTAMPTZ,
    -- What the lag counts from until the first copy succeeds.
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT repo_copies_check CHECK (repo_id <> target_repo_id),
    CONSTRAINT repo_copies_last_outcome_check CHECK (last_outcome IN ('ok', 'failed')),
    CONSTRAINT repo_copies_max_lag_hours_check CHECK (max_lag_hours > 0)
);

CREATE INDEX idx_repo_copies_target ON repo_copies (target_repo_id);

-- The archives that made it to the target, by the id borg gave them in the
-- source. One that the target's own retention deleted since is not copied
-- again because of it. The name finds those an undo took out of the target.
CREATE TABLE repo_copy_archives (
    repo_id BIGINT NOT NULL REFERENCES repo_copies(repo_id) ON DELETE CASCADE,
    archive_id TEXT NOT NULL,
    archive_name TEXT NOT NULL,
    PRIMARY KEY (repo_id, archive_id)
);

-- Data an append-only connection deleted although archives still need it.
CREATE TABLE repo_deleted_data (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    -- The first transaction that deleted any, which an undo goes back before.
    first_transaction BIGINT NOT NULL,
    objects BIGINT NOT NULL,
    found_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    notified_at TIMESTAMPTZ,
    CONSTRAINT repo_deleted_data_objects_check CHECK (objects > 0)
);

-- Dependencies every backup written to a repository host needs - a power
-- switch in front of the NAS, say. Added to what the schedule and the agent's
-- defaults require, for the targets that write to that host.
CREATE TABLE repo_host_dependencies (
    repo_host_id BIGINT NOT NULL REFERENCES repo_hosts(id) ON DELETE CASCADE,
    dependency_host_id BIGINT NOT NULL REFERENCES dependency_hosts(id) ON DELETE CASCADE,
    PRIMARY KEY (repo_host_id, dependency_host_id)
);

CREATE INDEX idx_repo_host_dependencies_dependency ON repo_host_dependencies (dependency_host_id);

-- Whether a repository is being synced, and how far it got.
CREATE TABLE repo_import_state (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    importing BOOLEAN NOT NULL DEFAULT FALSE,
    error TEXT,
    progress INTEGER NOT NULL DEFAULT 0,
    total INTEGER NOT NULL DEFAULT 0,
    status_message TEXT,
    -- Whether a repository is held until an admin sets its passphrase.
    --
    -- A config import creates repositories without their passphrases (they
    -- are never exported) and marks them `importing` so the scheduler and
    -- "Sync now" leave them alone. `importing` alone also reads as "a sync
    -- was interrupted", which startup resumes. This flag tells the two apart:
    -- startup does not resume a held repository, and setting the passphrase
    -- releases exactly this hold rather than whatever sync owns `importing`
    -- at the time.
    awaiting_passphrase BOOLEAN NOT NULL DEFAULT FALSE
);

-- Jobs handed to an agent that need a repository and that it has not reported
-- the end of. The SSH relay signs a login only while one is outstanding. Kept
-- in the database because an agent carries on with its job while the server
-- restarts.
CREATE TABLE repo_jobs (
    id BIGSERIAL PRIMARY KEY,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    -- The run id of a backup, the request id of anything else that has one.
    request_id TEXT,
    -- The agent process it was handed to; NULL when not known.
    agent_instance TEXT,
    sent_at TIMESTAMPTZ NOT NULL,
    -- When the agent said it began, for a backup.
    started_at TIMESTAMPTZ,
    CONSTRAINT repo_jobs_kind_check CHECK (kind IN (
        'backup', 'cancelled_backup', 'check', 'verify', 'restore', 'restore_test', 'dry_run',
        'delete_archives', 'mount'
    ))
);

CREATE INDEX idx_repo_jobs_agent ON repo_jobs (agent_id, repo_id);

-- The last operation on a repository.
CREATE TABLE repo_last_op (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    kind TEXT,
    at TIMESTAMPTZ,
    by_text TEXT,
    CONSTRAINT repo_last_op_kind_check CHECK (kind IN (
        'repo_copy', 'undo_deletes', 'server_backup', 'offsite_copy', 'agent_backup',
        'agent_check', 'agent_verify', 'server_sync', 'break_lock', 'delete_archive',
        'compact_repo', 'maintenance'
    ))
);

-- The server prunes and compacts an append-only repository itself, on this
-- schedule, because the agents' key cannot delete.
CREATE TABLE repo_maintenance (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    cron_expression TEXT NOT NULL DEFAULT '30 4 * * 0',
    check_before_prune BOOLEAN NOT NULL DEFAULT TRUE,
    next_run_at TIMESTAMPTZ,
    last_run_at TIMESTAMPTZ,
    -- Set while maintenance waits for an admin to look at archives that
    -- vanished from the repository without Assimilate deleting them.
    stopped_at TIMESTAMPTZ,
    -- How far maintenance has looked through the repository's segments for
    -- deleted data, and the borg ids of the archives listed then. NULL until
    -- the first look, which takes the repository as it is.
    scanned_transaction BIGINT,
    scanned_archives TEXT[] NOT NULL DEFAULT '{}'
);

CREATE TABLE repo_maintenance_runs (
    id BIGSERIAL PRIMARY KEY,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    finished_at TIMESTAMPTZ,
    outcome TEXT NOT NULL,
    archives_removed BIGINT NOT NULL DEFAULT 0,
    bytes_freed BIGINT NOT NULL DEFAULT 0,
    detail TEXT,
    CONSTRAINT repo_maintenance_runs_archives_removed_check CHECK (archives_removed >= 0),
    CONSTRAINT repo_maintenance_runs_outcome_check CHECK (outcome IN (
        'ok', 'stopped', 'check_failed', 'failed'
    ))
);

CREATE INDEX idx_repo_maintenance_runs_repo ON repo_maintenance_runs (repo_id, started_at DESC);

-- An archive a user deleted in the UI. On an append-only repository the
-- deletion waits here for the next maintenance run.
CREATE TABLE repo_pending_deletions (
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    archive_name TEXT NOT NULL,
    requested_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    requested_by TEXT,
    -- Whether an admin asked for the archive to be deleted even though borg
    -- cannot read its item metadata (`borg delete --force`). On an
    -- append-only repository the maintenance run that carries the deletion
    -- out has to know.
    forced BOOLEAN NOT NULL DEFAULT FALSE,
    PRIMARY KEY (repo_id, archive_name)
);

CREATE TABLE repo_permissions (
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    can_view BOOLEAN NOT NULL DEFAULT FALSE,
    can_backup BOOLEAN NOT NULL DEFAULT FALSE,
    can_modify_schedules BOOLEAN NOT NULL DEFAULT FALSE,
    can_extract BOOLEAN NOT NULL DEFAULT FALSE,
    can_delete BOOLEAN NOT NULL DEFAULT FALSE,
    PRIMARY KEY (user_id, repo_id)
);

-- repo_permissions' PK is (user_id, repo_id), which doesn't serve
-- repo_id-leading cascades when a repo is deleted.
CREATE INDEX idx_repo_permissions_repo_id ON repo_permissions (repo_id);

CREATE TABLE repo_quotas (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    warn_bytes BIGINT,
    critical_bytes BIGINT,
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    warn_action TEXT NOT NULL DEFAULT 'notify_only',
    critical_action TEXT NOT NULL DEFAULT 'notify_only',
    CONSTRAINT repo_quotas_critical_action_check CHECK (critical_action IN (
        'notify_only', 'block_backups', 'disable_schedule'
    )),
    CONSTRAINT repo_quotas_warn_action_check CHECK (warn_action IN (
        'notify_only', 'block_backups', 'disable_schedule'
    ))
);

CREATE TRIGGER trg_repo_quotas_updated_at
    BEFORE UPDATE ON repo_quotas
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

CREATE TABLE repo_relocation_pending_hosts (
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    -- By agent, not by hostname, which is only unique within a domain.
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    PRIMARY KEY (repo_id, agent_id)
);

CREATE INDEX idx_repo_relocation_pending_hosts_agent_id ON repo_relocation_pending_hosts (agent_id);

-- The SSH login a repository's maintenance asks for a storage snapshot before
-- it writes anything. No row means it takes none. The login is allowed to run
-- one command, which the storage's admin chooses, and is reached with the
-- maintenance key, so there is no secret to keep here.
CREATE TABLE repo_snapshot_logins (
    repo_id BIGINT PRIMARY KEY REFERENCES repo_maintenance(repo_id) ON DELETE CASCADE,
    ssh_host TEXT NOT NULL,
    ssh_port INTEGER NOT NULL,
    ssh_user TEXT NOT NULL,
    CONSTRAINT repo_snapshot_logins_ssh_host_check CHECK (ssh_host <> ''),
    CONSTRAINT repo_snapshot_logins_ssh_port_check CHECK (ssh_port >= 1 AND ssh_port <= 65535),
    CONSTRAINT repo_snapshot_logins_ssh_user_check CHECK (ssh_user <> '')
);

-- A repository's size, as `borg info` last measured it.
CREATE TABLE repo_stats (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    original_size BIGINT NOT NULL DEFAULT 0,
    compressed_size BIGINT NOT NULL DEFAULT 0,
    deduplicated_size BIGINT NOT NULL DEFAULT 0,
    total_chunks BIGINT NOT NULL DEFAULT 0,
    unique_chunks BIGINT NOT NULL DEFAULT 0,
    archive_count INTEGER NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ,
    last_synced_at TIMESTAMPTZ
);

CREATE TABLE repo_tags (
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    tag_id BIGINT NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    PRIMARY KEY (repo_id, tag_id)
);

CREATE INDEX idx_repo_tags_tag_id ON repo_tags (tag_id);

-- Each time a repository was rolled back to undo deletes.
CREATE TABLE repo_undo_runs (
    id BIGSERIAL PRIMARY KEY,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    finished_at TIMESTAMPTZ,
    requested_by TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'running',
    target_transaction BIGINT NOT NULL,
    last_transaction BIGINT NOT NULL,
    restored_archives TEXT[] NOT NULL,
    lost_archives TEXT[] NOT NULL,
    -- What borg on every client is told to accept: its id of the repository
    -- and the time of the manifest the repository went back to.
    borg_repository_id TEXT NOT NULL,
    manifest_timestamp TEXT NOT NULL,
    detail TEXT,
    -- Until when the newer files stay on the host, set aside; NULL when there
    -- are none.
    files_kept_until TIMESTAMPTZ,
    CONSTRAINT repo_undo_runs_state_check CHECK (state IN ('running', 'done', 'failed', 'put_back'))
);

CREATE INDEX idx_repo_undo_runs_repo ON repo_undo_runs (repo_id, id DESC);

-- An archive that is gone from `borg list` although nobody asked for it to be
-- deleted. On an append-only repository the sync records it here instead of
-- dropping its records, so maintenance can see the deletion before its first
-- full-access write makes it permanent.
CREATE TABLE repo_vanished_archives (
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    archive_name TEXT NOT NULL,
    vanished_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    -- When the alert about a vanished archive was sent; NULL while it is due.
    notified_at TIMESTAMPTZ,
    PRIMARY KEY (repo_id, archive_name)
);

CREATE TABLE restore_runs (
    id UUID PRIMARY KEY,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    archive_name TEXT NOT NULL,
    paths TEXT[] NOT NULL,
    target_path TEXT,
    status TEXT NOT NULL,
    files_restored BIGINT,
    error_message TEXT,
    requested_by TEXT NOT NULL,
    agent_instance TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    started_at TIMESTAMPTZ,
    finished_at TIMESTAMPTZ,
    database JSONB,
    CONSTRAINT restore_runs_files_or_database CHECK ((database IS NULL) <> (target_path IS NULL)),
    CONSTRAINT restore_runs_status_check CHECK (status IN (
        'pending', 'running', 'success', 'failed', 'cancelled'
    ))
);

-- The reconnect catch-up looks up an agent's pending and running restores.
CREATE INDEX restore_runs_agent_status_idx ON restore_runs (agent_id, status);
CREATE INDEX restore_runs_created_at_idx ON restore_runs (created_at DESC);

-- One row per restore test of one host's archive in one repository.
--
-- `not_run` is a test that could not be carried out: it says nothing about
-- the archive, so the target keeps the verdict of its latest passed or failed
-- test. `files_verified` and `bytes_verified` count what came back exactly as
-- the archive describes it.
CREATE TABLE restore_tests (
    id UUID PRIMARY KEY,
    schedule_id BIGINT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    archive_name TEXT NOT NULL,
    status TEXT NOT NULL,
    files_verified INTEGER NOT NULL DEFAULT 0,
    bytes_verified BIGINT NOT NULL DEFAULT 0,
    error_message TEXT,
    started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    finished_at TIMESTAMPTZ,
    CONSTRAINT restore_tests_status_check CHECK (status IN (
        'running', 'passed', 'failed', 'not_run'
    ))
);

-- A target has at most one test under way.
CREATE UNIQUE INDEX restore_tests_running_idx
    ON restore_tests (schedule_id, agent_id, repo_id) WHERE status = 'running';
CREATE INDEX restore_tests_target_idx
    ON restore_tests (schedule_id, agent_id, repo_id, started_at DESC);

-- Which dependencies one agent needs when it runs one schedule. Per agent,
-- because each agent mounts its own shares: the same schedule may need
-- nas-media on one host and nothing on another.
CREATE TABLE schedule_dependencies (
    schedule_id BIGINT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    agent_id BIGINT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    dependency_host_id BIGINT NOT NULL REFERENCES dependency_hosts(id) ON DELETE CASCADE,
    PRIMARY KEY (schedule_id, agent_id, dependency_host_id)
);

CREATE INDEX idx_schedule_dependencies_dependency ON schedule_dependencies (dependency_host_id);

-- What one schedule does about one machine, where it differs from the
-- schedule-wide wake_override:
--
-- * wake: wake it if it does not answer, whatever the machine says.
-- * no_wake: never wake it; it has to be up already.
-- * wait: never wake it, and if it does not answer, skip the target and catch
-- it up once it does - as if the machine were marked as not always online,
-- for this schedule only.
--
-- No row means the schedule-wide setting applies.
CREATE TABLE schedule_machine_wake (
    schedule_id BIGINT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    machine_id BIGINT NOT NULL REFERENCES machines(id) ON DELETE CASCADE,
    mode TEXT NOT NULL,
    PRIMARY KEY (schedule_id, machine_id),
    CONSTRAINT schedule_machine_wake_mode_check CHECK (mode IN ('wake', 'no_wake', 'wait'))
);

CREATE INDEX idx_schedule_machine_wake_machine ON schedule_machine_wake (machine_id);

CREATE TABLE schedule_repos (
    id BIGSERIAL PRIMARY KEY,
    schedule_id BIGINT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    execution_order INTEGER NOT NULL DEFAULT 0,
    -- A required target's failure is the schedule's failure: it counts
    -- towards the failure streak and, with on_failure = 'stop', ends the run
    -- for that host. A best-effort target only warns.
    required BOOLEAN NOT NULL DEFAULT TRUE,
    -- Which occurrence a repository missed, per (schedule, repository),
    -- matching schedule_targets.catch_up_pending_for's per (schedule, agent).
    -- No agent dimension: a repository that was down for an occurrence was
    -- down for every agent writing to it in that window. A single timestamp
    -- rather than a counter, so a later miss overwrites it and however many
    -- occurrences pass, exactly one catch-up run follows.
    --
    -- catch_up_run_id / catch_up_run_for remember the catch-up run a marker
    -- was handed to and the occurrence it stood for. The marker itself is
    -- cleared when the run is dispatched; if that very run fails against the
    -- repository again, the new marker takes the original occurrence back
    -- instead of the retry's own start, so retries never push the give-up
    -- window forward.
    catch_up_pending_for TIMESTAMPTZ,
    catch_up_last_probe_at TIMESTAMPTZ,
    catch_up_run_id TEXT,
    catch_up_run_for TIMESTAMPTZ,
    UNIQUE (schedule_id, repo_id)
);

-- The poller scans this whole (small) partial index every pass; a
-- repository's own Power pane looks itself up in it.
CREATE INDEX idx_schedule_repos_catch_up_pending
    ON schedule_repos (repo_id) WHERE catch_up_pending_for IS NOT NULL;
CREATE INDEX idx_schedule_repos_repo ON schedule_repos (repo_id);
CREATE INDEX idx_schedule_repos_schedule ON schedule_repos (schedule_id, execution_order);

CREATE TABLE schedule_targets (
    schedule_id BIGINT NOT NULL REFERENCES schedules(id) ON DELETE CASCADE,
    agent_id BIGINT NOT NULL,
    execution_order INTEGER NOT NULL DEFAULT 0,
    -- Which occurrence this target missed, per target rather than per
    -- schedule so one host coming back does not re-run the backup for targets
    -- that never missed anything. Deliberately a single timestamp and not a
    -- counter: a later miss overwrites it, which is what makes missed runs
    -- collapse into one catch-up however long the host was away.
    catch_up_pending_for TIMESTAMPTZ,
    PRIMARY KEY (schedule_id, agent_id),
    CONSTRAINT schedule_targets_client_id_fkey
        FOREIGN KEY (agent_id)
        REFERENCES agents(id) ON DELETE CASCADE
);

CREATE INDEX idx_schedule_targets_agent_id ON schedule_targets (agent_id);
-- The reconnect handler's only lookup: pending targets for one agent.
CREATE INDEX idx_schedule_targets_catch_up_pending
    ON schedule_targets (agent_id) WHERE catch_up_pending_for IS NOT NULL;

CREATE TABLE server_backup_repos (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE
);

CREATE TABLE server_backup_runs (
    id BIGSERIAL PRIMARY KEY,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    finished_at TIMESTAMPTZ,
    -- Absent while the run is under way.
    outcome TEXT,
    archive_name TEXT,
    size_bytes BIGINT,
    error TEXT,
    CONSTRAINT server_backup_runs_outcome_check CHECK (outcome IN (
        'ok', 'warning', 'failed', 'cancelled'
    )),
    CONSTRAINT server_backup_runs_size_bytes_check CHECK (size_bytes >= 0)
);

CREATE INDEX idx_server_backup_runs_repo ON server_backup_runs (repo_id, started_at DESC);

-- The server's backup of itself: its database, SSH keys and settings, written
-- into repositories the server manages.
CREATE TABLE server_backup_settings (
    singleton BOOLEAN DEFAULT TRUE PRIMARY KEY,
    enabled BOOLEAN NOT NULL DEFAULT FALSE,
    cron_expression TEXT NOT NULL DEFAULT '15 3 * * *',
    keep_daily INTEGER NOT NULL DEFAULT 7,
    keep_weekly INTEGER NOT NULL DEFAULT 4,
    keep_monthly INTEGER NOT NULL DEFAULT 6,
    next_run_at TIMESTAMPTZ,
    -- When a recovery kit was last exported, and a keyed digest of what it
    -- held. The kit itself is never stored.
    kit_exported_at TIMESTAMPTZ,
    kit_fingerprint BYTEA,
    CONSTRAINT server_backup_settings_keep_daily_check CHECK (keep_daily >= 0),
    CONSTRAINT server_backup_settings_keep_monthly_check CHECK (keep_monthly >= 0),
    CONSTRAINT server_backup_settings_keep_weekly_check CHECK (keep_weekly >= 0),
    CONSTRAINT server_backup_settings_singleton_check CHECK (singleton)
);

-- Storage quota shared across all repositories that reside on the same SSH
-- host, for the case where multiple repos share one disk/server.
CREATE TABLE server_quotas (
    ssh_host TEXT PRIMARY KEY,
    warn_bytes BIGINT,
    critical_bytes BIGINT,
    warn_action TEXT NOT NULL DEFAULT 'notify_only',
    critical_action TEXT NOT NULL DEFAULT 'notify_only',
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT server_quotas_critical_action_check CHECK (critical_action IN (
        'notify_only', 'block_backups', 'disable_schedule'
    )),
    CONSTRAINT server_quotas_warn_action_check CHECK (warn_action IN (
        'notify_only', 'block_backups', 'disable_schedule'
    ))
);

CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL,
    remember_me BOOLEAN NOT NULL DEFAULT FALSE,
    last_seen_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    -- The password was right and the TOTP code is still to come. Such a
    -- session is good for nothing else.
    pending_totp BOOLEAN NOT NULL DEFAULT FALSE,
    -- Refreshing a remember-me session replaces the secret in its cookie
    -- while the row keeps its id, so the session stays the same entry in the
    -- session list. Hashes only, like `id`. A session that was never
    -- refreshed has no credential_hash: its cookie is the bare id, whose hash
    -- is `id`.
    credential_hash TEXT,
    -- The cookie replaced by the last refresh, accepted until
    -- previous_credential_expires_at so requests under way (another tab, say)
    -- are not refused.
    previous_credential_hash TEXT,
    previous_credential_expires_at TIMESTAMPTZ
);

CREATE INDEX idx_sessions_expires_at ON sessions (expires_at);
CREATE INDEX idx_sessions_user_id ON sessions (user_id);

-- The server's own SSH certificate authority. It signs a short-lived
-- certificate for each login a job needs, on the append-only logins that are
-- switched to certificates. One row at most. The private key is AES-256-GCM
-- `nonce || ciphertext` under the server's encryption key, the same scheme as
-- a repository passphrase, over the key in OpenSSH format.
CREATE TABLE ssh_certificate_authority (
    singleton BOOLEAN DEFAULT TRUE PRIMARY KEY,
    private_key_encrypted BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT ssh_certificate_authority_singleton_check CHECK (singleton)
);

-- The SSH host key an admin pinned for each host and port. Every SSH
-- connection the server opens itself, besides reverse tunnels and the
-- repository hosts that have a key of their own, logs in only to a host that
-- presents the key pinned here.
CREATE TABLE ssh_host_keys (
    id BIGSERIAL PRIMARY KEY,
    ssh_host TEXT NOT NULL,
    ssh_port INTEGER NOT NULL,
    host_key TEXT NOT NULL,
    pinned_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT ssh_host_keys_host_key_check CHECK (host_key <> ''),
    CONSTRAINT ssh_host_keys_ssh_host_check CHECK (ssh_host <> ''),
    CONSTRAINT ssh_host_keys_ssh_port_check CHECK (ssh_port >= 1 AND ssh_port <= 65535)
);

-- Host names are not case sensitive.
CREATE UNIQUE INDEX ssh_host_keys_address ON ssh_host_keys (lower(ssh_host), ssh_port);

CREATE TABLE ssh_tunnels (
    id BIGSERIAL PRIMARY KEY,
    agent_id BIGINT NOT NULL,
    ssh_host TEXT NOT NULL,
    ssh_user TEXT NOT NULL DEFAULT 'root',
    ssh_port INTEGER NOT NULL DEFAULT 22,
    tunnel_port INTEGER NOT NULL,
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    ssh_host_key TEXT,
    CONSTRAINT ssh_tunnels_client_id_key UNIQUE (agent_id),
    CONSTRAINT ssh_tunnels_client_id_fkey
        FOREIGN KEY (agent_id)
        REFERENCES agents(id) ON DELETE CASCADE
);

CREATE TABLE system_events (
    id BIGSERIAL PRIMARY KEY,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    event_type TEXT NOT NULL,
    hostname TEXT,
    message TEXT NOT NULL,
    -- Events that report a problem (a failed periodic repo sync, an
    -- auto-disabled schedule, ...) can be acknowledged the same way a warning
    -- or failed backup report can, so a reviewed problem stops counting
    -- against the unreviewed feed. Informational events are never
    -- acknowledged.
    acknowledged BOOLEAN NOT NULL DEFAULT FALSE,
    -- The repository a system event is about, for the events that concern one
    -- (syncs, archive deletion and compaction). A user who is not an admin
    -- sees such an event only while they may read that repository.
    --
    -- No foreign key: an event about a repository that has since been deleted
    -- keeps its id and so stays hidden from restricted users, instead of
    -- turning into an event about nothing that everyone sees.
    repo_id BIGINT
);
ALTER TABLE system_events ADD
    CONSTRAINT system_events_event_type_check CHECK (event_type IN (
        'restore_test_passed', 'restore_test_failed', 'restore_test_not_run', 'repo_sync',
        'repo_sync_slow', 'repo_sync_failed', 'repo_sync_cancelled', 'archive_delete_failed',
        'archive_compact_failed', 'account_locked', 'auth_failed', 'security_violation',
        'schedule_auto_disabled', 'schedule_reenabled', 'schedule_catch_up',
        'backup_skipped_agent_offline', 'backup_skipped_repo_offline',
        'schedule_catch_up_abandoned', 'backup_failed_agent_offline', 'repo_host_migrated',
        'backup_skipped_dependency_offline', 'backup_failed_dependency_offline',
        'backup_waiting_for_host', 'machine_migrated', 'power_release_abandoned',
        'ssh_host_key_refused', 'ssh_host_key_unpinned'
    )) NOT VALID;

CREATE INDEX idx_system_events_acknowledged_created_at
    ON system_events (acknowledged, created_at DESC);
CREATE INDEX idx_system_events_created_at ON system_events (created_at DESC);
CREATE INDEX idx_system_events_event_type ON system_events (event_type);
CREATE INDEX idx_system_events_repo_id ON system_events (repo_id) WHERE repo_id IS NOT NULL;

CREATE TABLE system_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TRIGGER trg_system_settings_updated_at
    BEFORE UPDATE ON system_settings
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

-- Account-level (not just per-IP) brute-force tracking for TOTP code and
-- recovery-code verification, mirroring login_attempts for the password step.
-- Keyed by user_id because a temp_token identifies the user before any
-- attempt.
CREATE TABLE totp_attempts (
    id BIGSERIAL PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    ip TEXT NOT NULL,
    attempted_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    success BOOLEAN NOT NULL DEFAULT FALSE
);

CREATE INDEX idx_totp_attempts_user_id_attempted_at ON totp_attempts (user_id, attempted_at);

CREATE TABLE user_groups (
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    group_id BIGINT NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, group_id)
);

CREATE INDEX idx_user_groups_group_id ON user_groups (group_id);

CREATE TABLE user_roles (
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role_id BIGINT NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, role_id)
);

CREATE INDEX idx_user_roles_role_id ON user_roles (role_id);

-- Gives a role without a machine one of its own.
CREATE FUNCTION assign_new_machine() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF NEW.machine_id IS NULL THEN
        INSERT INTO machines DEFAULT VALUES RETURNING id INTO NEW.machine_id;
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER agents_assign_new_machine
    BEFORE INSERT ON agents
    FOR EACH ROW EXECUTE FUNCTION assign_new_machine();

CREATE TRIGGER dependency_hosts_assign_new_machine
    BEFORE INSERT ON dependency_hosts
    FOR EACH ROW EXECUTE FUNCTION assign_new_machine();

CREATE TRIGGER repo_hosts_assign_new_machine
    BEFORE INSERT ON repo_hosts
    FOR EACH ROW EXECUTE FUNCTION assign_new_machine();

-- Deletes a machine once no role points at it.
CREATE FUNCTION delete_orphaned_machine() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    DELETE FROM machines m
    WHERE m.id = OLD.machine_id
        AND NOT EXISTS (SELECT 1 FROM agents WHERE machine_id = m.id)
        AND NOT EXISTS (SELECT 1 FROM repo_hosts WHERE machine_id = m.id)
        AND NOT EXISTS (SELECT 1 FROM dependency_hosts WHERE machine_id = m.id);
    RETURN NULL;
END;
$$;

CREATE TRIGGER agents_delete_orphaned_machine
    AFTER DELETE OR UPDATE OF machine_id ON agents
    FOR EACH ROW EXECUTE FUNCTION delete_orphaned_machine();

CREATE TRIGGER dependency_hosts_delete_orphaned_machine
    AFTER DELETE OR UPDATE OF machine_id ON dependency_hosts
    FOR EACH ROW EXECUTE FUNCTION delete_orphaned_machine();

CREATE TRIGGER repo_hosts_delete_orphaned_machine
    AFTER DELETE OR UPDATE OF machine_id ON repo_hosts
    FOR EACH ROW EXECUTE FUNCTION delete_orphaned_machine();

COMMENT ON COLUMN audit_log.user_id IS
    'Intentionally not a foreign key: audit rows must survive deletion of the user that produced them. See the denormalized username column, which is the source of truth once the user is gone.';

-- What a new installation starts with.
INSERT INTO roles (
    name, can_create_agent, can_delete_agent, can_delete_own_agent, can_create_repo,
    can_delete_repo, can_delete_own_repo, can_create_schedule, can_delete_schedule,
    can_delete_own_schedule, can_manage_tags, can_view_all_repos, can_manage_tunnels,
    can_upgrade_agent, can_view_all_agents
) VALUES
    ('admin', TRUE, TRUE, TRUE, TRUE, TRUE, TRUE, TRUE, TRUE, TRUE, TRUE, TRUE, TRUE, TRUE, TRUE),
    ('operator', TRUE, FALSE, TRUE, TRUE, FALSE, TRUE, TRUE, FALSE, TRUE, TRUE, TRUE, FALSE, FALSE, TRUE),
    ('viewer', FALSE, FALSE, FALSE, FALSE, FALSE, FALSE, FALSE, FALSE, FALSE, FALSE, FALSE, FALSE, FALSE, FALSE);
INSERT INTO system_settings (key, value) VALUES
    ('retention_days', '7'),
    ('session_idle_timeout_minutes', '480');
INSERT INTO excludes_global_config (raw_text) VALUES ('');
INSERT INTO server_backup_settings DEFAULT VALUES;
