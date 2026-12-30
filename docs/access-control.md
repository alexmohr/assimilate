# Access Control

Assimilate uses a role-based access-control model with **roles**, **groups**, and **per-repository permissions**. This page explains how they interact and when to use each.

## Overview

| Concept | Purpose | Scope |
|---------|---------|-------|
| **Role** | Defines what actions a user can perform | System-wide capabilities |
| **Group** | Organizes users for shared repository access | Per-repository permissions |
| **Per-repo permission** | Grants specific operations on a single repository | Individual repository |

```mermaid
graph TD
    U[User] -->|assigned| R[Role]
    U -->|member of| G[Group]
    R -->|grants| C[System capabilities]
    G -->|grants| P[Per-repo permissions]
    U -->|direct grant| P
    P -->|decide what they see| V[Repositories, schedules, agents, reports]
```

## Roles

Users are assigned one or more roles in the **Roles & groups** section of the user's page (**Users**, then click the user). Each role bundles a set of system-wide capabilities. A user's effective permissions are the union of all capabilities across every role they hold.

Built-in roles cannot be deleted or renamed (see [Keeping an Admin](#keeping-an-admin)):

| Role | Description |
|------|-------------|
| **admin** | Full access to everything. The `can_delete_repo` permission serves as the admin bypass — all permission checks pass for users with this capability. |
| **operator** | Sees every repository and agent, manages archive tags, creates agents and schedules (on repositories where they also hold `can_modify_schedules`), and deletes the agents and schedules they created. Cannot add or change repositories, or manage users or system settings. |
| **viewer** | Read-only access. Cannot create or modify resources. |

![Roles](assets/screenshots/roles.png)

### Custom Roles

Admins can create custom roles with any combination of these capabilities:

| Capability | Effect |
|------------|--------|
| Create Agent | Create new backup agents, whose token is shown to the user once. Give **View All Agents** too, or the user does not see the new agent until a schedule they may see backs it up. The [install command](agents.md#install-with-one-command) stays admin-only |
| Delete Agent | Delete any agent the user can see |
| Delete Own Agent | Delete only agents the user created. One an admin has hidden stays the admin's alone |
| Create Repo | Nothing: only an admin can register a repository, since the server then logs in with its own key to the host that is named. The **Roles** page shows it as admin only |
| Delete Repo | Delete any repository, and everything else: this is what makes someone an admin (see [Admin Bypass](#admin-bypass)) |
| Delete Own Repo | Nothing, for the same reason as **Create Repo** |
| Create Schedule | Create backup schedules, on repositories where the user also holds `can_modify_schedules` |
| Delete Schedule | Delete any schedule the user can see |
| Delete Own Schedule | Delete only schedules the user created and can still see |
| Manage Tags | List, add and remove [archive tags](archives.md#archive-tags), only in repositories the user may also view (`can_view`); in any other repository the archive tag endpoints answer `404 Not Found`, as for one that does not exist. Tags are labels that change nothing about an archive, so no other repository permission is needed |
| View All Repos | See every repository, schedule, agent, report and statistic regardless of per-repo permissions |
| Manage Tunnels | Nothing: only an admin can configure [SSH reverse tunnels](ssh-tunnels.md). The **Roles** page shows it as admin only |
| Upgrade Agent | Deploy, upgrade and redeploy the agent binary on remote hosts via SSH. Includes **View All Agents**, since deploying to a host needs seeing it, but not a hidden agent, which stays the admin's alone. Only to the SSH host, port and user already recorded for the agent, keeping the server URL the host's agent service already uses, since a deploy uploads the agent's new token to that host and the agent hands it to that server; an agent's first deploy needs an admin. See [Who may deploy where](agents.md#who-may-deploy-where). The token itself is never shown. Every deploy is [audited](audit-log.md#agents) |
| View All Agents | See every agent, including a new one no schedule backs up yet, and point schedules at it |

An API token [limited to some repositories](api-reference.md#authentication) deletes an agent or a schedule only when it reaches every repository the agent or schedule backs up to, since deleting it ends those backups.

### Admin Bypass

A user with a role that grants `can_delete_repo` bypasses all permission checks — they can view, modify, and delete any resource in the system. The admin built-in role includes this capability. Custom roles can also grant it.

### Keeping an Admin

The server always keeps at least one admin, since it only creates a new one by itself while it has no users at all. It refuses, with `409 Conflict` and nothing changed, any change that would leave no user with `can_delete_repo` and a password. An admin whose account was created at a [single sign-on](sso.md) and never got a password does not count, since they depend on the provider:

- replacing the last admin's roles with roles that don't grant it, or with none,
- deleting the last admin's account,
- taking **Delete Repo** away from, or deleting, the last role that makes anyone an admin.

Give another user an admin role first, then make the change. Changes like these run one at a time, so two admins can't demote each other at the same moment and both succeed.

The built-in roles keep their names, and the **admin** role keeps **Delete Repo**: renaming a built-in role, or unticking **Delete Repo** on **admin**, fails with `400 Bad Request`.

A user's roles and a group's members are each saved as a whole: if any part of the change fails, for example because it names a role or user that does not exist, nothing is saved. A role or user named twice counts once.

With [single sign-on](sso.md#map-groups-to-roles-and-groups), roles and group memberships can follow the user's groups at the provider.

### When to Use Roles

Use roles when you need to control **what kind of actions** a user can perform across the system:

- A new team member who should only monitor backups → assign the **viewer** role.
- A DevOps engineer who manages infrastructure but should not administer users → assign the **operator** role or a custom role with appropriate capabilities.
- A service account that only triggers backups → create a minimal custom role with no create/delete capabilities and use an API token.
- An external auditor who needs read-only access → **viewer** role.

Roles do **not** control which specific repositories a user can see or interact with — that is the job of groups and per-repo permissions.

## Groups

A group is a collection of users that share the same **per-repository permissions**. When you grant a group access to a repository, every member of the group gains that access, on top of their own permissions.

Groups do **not** grant system capabilities — they only control which repositories their members can access and what operations they can perform on those repositories.

![Groups](assets/screenshots/groups.png)

### When to Use Groups

Use groups when you need to control **which repositories** a set of users can access:

- A "backend-team" group that can view and backup the production database repositories.
- A "developers" group that has full access to development environment repositories but read-only access to production.
- An "auditors" group that can view all repositories but cannot modify or delete anything.

## Per-Repository Permissions

The following permissions can be granted to a group (with its **Permissions** button on the **Groups** page) or directly to a user (in the **Repository permissions** section of the user's page) for each repository:

| Permission | Effect |
|------------|--------|
| `can_view` | See the repository and its archives, and browse and search the names, sizes and dates of the files in them |
| `can_backup` | Start a schedule's backup with **Run now** or **Retry**. A run that writes to several repositories needs this, or `can_modify_schedules`, on each of them. Cancelling a run needs `can_modify_schedules` |
| `can_modify_schedules` | Create, edit, run, cancel and delete backup schedules for this repository, and clear their failed runs |
| `can_extract` | Read, compare and download the files in archives, and [mount archives](mounts.md) through the API |
| `can_delete` | Delete archives from this repository |

!!! warning "Schedules run commands on their agents"
    A schedule's pre- and post-backup hook commands run as a shell on every agent it targets. Treat `can_modify_schedules` as permission to run commands on any agent the user can point a schedule at. A schedule can target only agents the user can see (see below). Creating a schedule for any other agent, or adding one to an existing schedule, fails as if the agent did not exist. A schedule can keep agents an admin already added to it, and the user can still edit it.

### What a User Can See

Everything a user who is not an admin can see follows from their `can_view` grants, their own and their groups'. An admin, and a holder of **View All Repos**, sees everything.

| Resource | Visible when |
|----------|--------------|
| Repository | The user, or a group they belong to, holds `can_view` on it |
| Schedule | The user may see its repository. A schedule with no repository is admin-only |
| Agent | An admin has not hidden it, and one of those schedules backs it up or the user's role has **View All Agents** or **Upgrade Agent**. Give one of those to whoever sets up new agents: a new agent has no schedule yet. Only an admin sees a hidden agent |
| Dependency host | A schedule the user may see needs it for an agent they may see, or the files of an agent they may see require it. One nothing visible needs is admin-only |
| Machine | One of its roles is visible: an agent the user may see, a repository host they may read a repository on, or a dependency host they may see. Only those roles are listed, with only the waits of schedules and repositories the user may see. A schedule's machines leave out those of agents and repositories they may not see |
| Reports, activity, calendar, trends and dashboard figures | They belong to a repository the user may see. A schedule that writes to several repositories shows only the runs and targets of those |
| [Storage quotas](quotas.md) | The user is an admin or holds **View All Repos**. Anyone else sees a repository, on the dashboard too, as if it had no quota |
| System events | They name an agent the user may see or none, and concern a repository the user may read or none. Repository syncs and archive deletion or compaction failures concern their repository |
| Live updates | The same rule, applied to every event the UI receives |

A resource the user cannot see is reported as not found, the same as one that does not exist, and is left out of every list, count and total. This covers single-item reads too: a repository's page, a schedule's settings and hook commands, an agent's page, virtual machines, hostname aliases and dependencies.

When a user sets a schedule's dependencies or its choice for each machine, a repository they hold `can_modify_schedules` on counts as one they can see, so an editor without `can_view` there can still save the schedule's own dependencies and machine choices. Everything they read stays limited to what `can_view` shows them.

### What a User Sees of a Failure

A failed borg command prints repository addresses, host paths and key files. Assimilate names the cause instead of repeating that output: the repository is locked, the stored passphrase does not open it, the archive or path does not exist, the repository host cannot be reached, its key cannot be verified, it refuses the server's key, or no repository is at the configured path.

Assimilate stores a failed import, archive index, growth breakdown and repository sync. When such a failure has none of these causes, a user whose role holds **Delete Repo** reads it in full. Any other user who may view the repository reads that an administrator can see the details. The server log always holds the full text.

### Permission Resolution

When evaluating whether a user can perform an action on a repository:

1. **Admin bypass** — if the user has `can_delete_repo` in any of their roles, the action is always allowed.
2. **View All Repos** — a user with this capability may view any repository, but not change it. That includes a repository's [storage quota](quotas.md): they read it, but only an admin sets it.
3. **Direct user grant** — if the user has been granted the permission on the repository, it is allowed.
4. **Group membership** — if any group the user belongs to has been granted the permission on the repository, it is allowed.
5. **Deny by default** — if none of the above apply, the action is denied.

## Roles vs Groups — Decision Guide

| Question | Answer |
|----------|--------|
| "Should this user be able to create new agents?" | **Role** — this is a system capability |
| "Should this user see repository X?" | **Group** (or direct grant) — `can_view` on X, which also shows its schedules and agents |
| "Should this team share the same repo access?" | **Group** — add all team members to one group |
| "Should this user set up new agents?" | **Role** — **View All Agents**, or **Upgrade Agent** to deploy them too |
| "Should this user be able to delete schedules?" | **Role** for those they can see, or `can_modify_schedules` on the schedule's repository |
| "Should this user trigger backups on repo Y?" | **Group** (or direct grant) — per-repo `can_backup` |

!!! tip "Rule of thumb"
    **Roles** answer "what can they do?" — **Groups** answer "where can they do it?"

## Managing Access in the UI

All access-control settings are under **Settings → Access Control** in the sidebar:

- **Users** — create accounts with **New**, and click a user to open their page. Its collapsible sections are **Role** (the base role), **Roles & groups**, **Repository permissions** (direct per-repo grants: View, Backup, Schedules, Extract, Delete) and **Password** (a reset, which signs the user out of every session and, with **API tokens** turned on, deletes their API tokens). Your own account opens read-only: change your own password on your [profile](profile.md).
- **Groups** — create groups with **New**, and use a group's **Members**, **Permissions** and **Edit** buttons to manage its membership, what its members may do on each repository, and its name and description.
- **Roles** — view and create roles with custom capability sets.

![Users](assets/screenshots/users.png)

Every change to a user, group, role or per-repository permission is recorded in the [Audit Log](audit-log.md), with what the user, role or permission held before and after, so you can trace who granted what.

## API Endpoints

| Endpoint | Method | Description |
|----------|--------|-------------|
| `/api/roles` | GET | List all roles |
| `/api/roles` | POST | Create a new role |
| `/api/roles/:id` | PUT | Update a role's permissions |
| `/api/roles/:id` | DELETE | Delete a custom role |
| `/api/groups` | GET | List all groups |
| `/api/groups` | POST | Create a new group |
| `/api/groups/:id` | PUT | Update a group |
| `/api/groups/:id` | DELETE | Delete a group |
| `/api/groups/:id/members` | GET | List group members |
| `/api/groups/:id/members` | PUT | Set group membership |
| `/api/groups/:id/permissions` | GET | List a group's repository permissions |
| `/api/groups/:id/permissions/:repo_id` | PUT | Set what a group's members may do on a repository |

See the full [API Reference](api-reference.md) for request/response schemas.

<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->
