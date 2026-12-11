-- SPDX-License-Identifier: Apache-2.0
-- SPDX-FileCopyrightText: 2026 Alexander Mohr

-- A restricted API token carries its own permissions instead of inheriting
-- every permission of the user who created it. What it may do is what the
-- user may do *and* what it was given: the role permissions and repository
-- permissions it lists, and, when `repo_ids` is set, only on those
-- repositories. Only a restricted token has these columns set; a full or
-- monitoring token keeps them NULL.
ALTER TABLE api_tokens
    DROP CONSTRAINT api_tokens_scope_check,
    ADD CONSTRAINT api_tokens_scope_check
        CHECK (scope IN ('full', 'monitoring', 'restricted')),
    ADD COLUMN role_permissions TEXT[]
        CHECK (role_permissions <@ ARRAY[
            'create_agent', 'delete_agent', 'delete_own_agent', 'create_repo',
            'delete_repo', 'delete_own_repo', 'create_schedule', 'delete_schedule',
            'delete_own_schedule', 'manage_tags', 'view_all_repos', 'manage_tunnels',
            'upgrade_agent', 'view_all_agents'
        ]::TEXT[]),
    ADD COLUMN repo_permissions TEXT[]
        CHECK (repo_permissions <@ ARRAY[
            'view', 'backup', 'modify_schedules', 'extract', 'delete'
        ]::TEXT[]),
    ADD COLUMN repo_ids BIGINT[],
    ADD CONSTRAINT api_tokens_restricted_permissions CHECK (
        (scope = 'restricted') = (role_permissions IS NOT NULL AND repo_permissions IS NOT NULL)
        AND (repo_ids IS NULL OR scope = 'restricted')
    );
