# SSH Agent Forwarding

SSH agent forwarding lets every agent machine authenticate to borg repositories using SSH keys held exclusively on the Assimilate server. No SSH private keys need to be distributed to or stored on agent machines.

## Overview

In a typical multi-host borg setup each backup machine needs its own copy of the SSH private key that authorises access to the borg repository server. This creates a key-management burden and a larger attack surface — a compromised agent machine exposes the repository key.

Assimilate eliminates this by relaying the SSH agent protocol over WebSocket. The server holds the key; agents borrow signing operations from it while they run a job. From borg's perspective it is talking to a local SSH agent — the relay is transparent.

See [Architecture](architecture.md) for the high-level component diagram.

## How It Works

```mermaid
sequenceDiagram
    participant Borg as borg process
    participant Agent as Assimilate Agent
    participant UDS as Temp Unix Socket<br/>(SSH_AUTH_SOCK)
    participant Server as Assimilate Server
    participant LocalAgent as Server SSH Agent<br/>(SSH_AUTH_SOCK)
    participant Repo as Borg Repo Host

    Agent->>UDS: Create temp socket in $TMPDIR/assimilate-XXXX/agent.sock
    Agent->>Agent: Set SSH_AUTH_SOCK → temp socket path
    Agent->>Borg: Spawn borg with SSH_AUTH_SOCK injected

    Borg->>UDS: Connect (SSH agent protocol)
    Agent->>Server: Open WebSocket /ws/ssh-agent/{hostname}
    Agent->>Server: Encrypted channel handshake (pinned server key)
    Agent->>Server: Send token as the first encrypted message
    Server->>Server: Verify token via bcrypt hash lookup
    Server->>Server: Load the host keys pinned for the agent's repository hosts
    Server->>LocalAgent: Connect to server's SSH_AUTH_SOCK

    Borg->>UDS: session-bind (repo host key, session, host signature)
    UDS->>Agent: Read bytes from Unix socket
    Agent->>Server: Forward as WebSocket binary frame
    Server->>Server: Verify the signature, check the key is one the agent may reach
    Server->>Agent: SSH_AGENT_SUCCESS (or SSH_AGENT_FAILURE)
    Agent->>Borg: Reply via the Unix socket

    loop SSH agent protocol relay
        Borg->>UDS: SSH agent request bytes
        UDS->>Agent: Read bytes from Unix socket
        Agent->>Server: Forward as WebSocket binary frame
        Server->>Server: Sign requests: only for the bound session, host and user,<br/>and only while a job of the agent needs that host
        Server->>LocalAgent: Write to server's Unix socket
        LocalAgent->>Server: SSH agent response bytes
        Server->>Agent: Forward as WebSocket binary frame
        Agent->>UDS: Write to Unix socket
        UDS->>Borg: SSH agent response
    end

    Borg->>Repo: SSH connection (signed with server's key)
    Repo->>Borg: Authorised — backup proceeds
```

Before each backup the agent creates a temporary Unix domain socket in a private directory under `$TMPDIR`. For every connection borg makes to that socket the agent opens a new WebSocket to the server's relay endpoint at `/ws/ssh-agent/{hostname}`, completes the encrypted channel handshake against the server key it pins, and sends its token as the first encrypted message. The server authenticates the request by verifying the token against the bcrypt hash stored in the database, then connects to its own `SSH_AUTH_SOCK` and relays SSH agent requests between the encrypted WebSocket and the local agent socket, one request and its reply at a time.

Before that, the server refuses a hostname in the path that is longer than 253 characters or holds a control or invisible format character, a token that is not sent within 5 seconds or is larger than 64 KiB, and a client IP address that failed to authenticate 10 times within the last minute, as [Before an agent authenticates](security.md#before-an-agent-authenticates) describes. These refusals close the relay without a close code, unlike the agent's main connection: the agent opens a new relay connection for every connection borg makes to its socket and never retries a refused one, whatever the code, so borg's `ssh` falls back to the agent machine's own keys and its next connection tries the relay again.

The relay reads each request's message type and forwards only the two a backup needs: listing the keys (`SSH_AGENTC_REQUEST_IDENTITIES`) and signing an SSH login with one of them (`SSH_AGENTC_SIGN_REQUEST`). A signature is forwarded only for a login to one of the agent's own repository hosts during a job there, as described in [Which logins the relay signs](#which-logins-the-relay-signs). Every other request, such as adding, removing or locking keys or a protocol extension other than `session-bind@openssh.com`, would change the SSH agent that every agent machine and the server itself share, so the server answers it with `SSH_AGENT_FAILURE` without passing it on and logs a warning naming the host. A message larger than 256 KiB, the limit OpenSSH's own agent applies, ends the relay. As soon as either side closes, the server closes the other, so no connection to the SSH agent outlives its WebSocket. When the backup finishes the temporary socket directory is removed automatically.

### Which logins the relay signs

Every agent machine borrows the same server key, and every repository host trusts it, so a signature from it would log in to any of them. The relay therefore signs a login only when it can tell which repository host the login is for, that host belongs to the agent asking, and the agent has a job to do there.

OpenSSH 8.9 and later tell their SSH agent which server a connection logs in to with the `session-bind@openssh.com` extension. It carries the server's host key, the SSH session's identifier, and the server's own signature over that identifier, which only a connection that really reached that server can produce. For each relay connection the server:

1. Verifies the host's signature in the `session-bind`. Ed25519, ECDSA (P-256, P-384, P-521) and RSA (`rsa-sha2-256`, `rsa-sha2-512`) host keys are supported.
2. Accepts the bind only if the host key is the one [pinned](#agent-setup) for a repository host that one of the agent's own schedules backs up to, and answers it with `SSH_AGENT_SUCCESS` itself. The server's SSH agent never sees it.
3. Forwards a sign request only if it signs an SSH public key login (`publickey`, or OpenSSH's host-bound variant) whose session identifier is the one bound last on that connection, whose host key, when the login names one, is the bound one, and whose user is the SSH user of one of the agent's repositories on that host.
4. Signs that login only while the server has a job outstanding on that agent for a repository on that host with that SSH user. This is checked for every signature, not when the relay opens.

Anything else is answered with `SSH_AGENT_FAILURE` and a warning naming the agent's host and the reason, with no key material in it. That includes a sign request before any bind, a bind to some other agent's repository host, and a request to sign anything other than an SSH login, such as an `ssh-keygen -Y sign` file signature.

Listing the keys and binding a session need no job, since neither has anything signed. A login an agent machine cannot complete through the relay falls back to the keys on that machine itself, if it has any.

!!! warning
    This check is fail-closed. A login the relay cannot tie to one of the agent's own repository hosts is never signed. That happens when the agent machine's OpenSSH is older than 8.9, which sends no `session-bind`, and when the repository host has no pinned host key. See [Troubleshooting](#relay-refuses-to-sign-a-login).

Repositories on the same repository host share its host key, so the relay cannot tell them apart. On the repository host itself, limit each key to its repositories with `borg serve --restrict-to-path`, as described in [Borg Repository Authorization](#borg-repository-authorization).

### When an agent has a job

An agent never starts borg on its own: everything it does with a repository follows a message from the server. The server records each such job in its database before it sends the message, and removes the record when the agent reports the end. Agents of any version work with this; nothing changes for them.

| Job | Logins are signed from | Until |
|-----|------------------------|-------|
| Backup, scheduled, manual or caught up, with its canary check, prune, compact and retries | the server handing it to the agent, so also while it waits in the agent's queue | the agent reports the result, or refuses the run |
| Cancelled backup | the cancel, which ends the backup's own record | the agent says nothing was running, or 5 minutes have passed. The agent deletes the checkpoint of a backup with [database dumps](database-dumps.md) once borg has stopped, unless the repository is [append-only](append-only.md) |
| Check, verification | the server handing it over | the agent reports the result |
| Restore of files or a database, [restore test](restore-tests.md), dry run, deletion of a host's archives | the server handing it over | the agent reports the result or an error. A request that timed out in the web UI meanwhile does not end it |
| [Mounted archive](mounts.md) | the mount being requested | the archive is unmounted |

A backup that writes several repositories has one job for each, and each covers only its own repository host and SSH user.

A job whose end never arrives does not stay open:

- An agent that connects as a new process has lost what the old one was doing, so those jobs end. One that comes back as the same process keeps them, except for backups it says it no longer holds.
- An agent that has been disconnected from the server for more than 5 minutes gets no logins until it is back. After a server restart every agent gets those 5 minutes.
- Every job ends at the latest 15 minutes after the [**Longest backup**](scheduling.md) setting allows (48 hours by default), counted from the start of a backup and from the hand-over of anything else; a mount 25 minutes after its longest life of 8 hours.

### Certificates for a job

On an append-only login with [certificates](append-only.md#a-certificate-for-each-job) turned on, the host does not accept the repository key alone. When `ssh` lists the keys after its `session-bind`, the relay answers with a certificate the server signs on the spot, for the repositories of the agent's running jobs on that host and user. When `ssh` then asks to sign the login with it, the server checks that this connection was given that certificate for that login and that it has not run out, and has its SSH agent sign with the key the certificate is for. Two jobs on the same login share one certificate for both repositories.

A listing without a job, a login with the key alone and a login with some other certificate are refused and logged like the refusals above. Agents need no update: OpenSSH 8.9 or later, which the relay needs anyway, handles certificates by itself.

### What refusing logins outside a job does not stop

It keeps a stolen agent token, or a compromised machine, from logging in to the repository host while there is nothing to do. It does not make the machine harmless:

- **While a job runs, a compromised machine still gets logins**, as many as it asks for, to that job's repository host as that job's user. It can wait for the next scheduled backup, and it can leave out the report that ends a job, which keeps its logins until the limits above. Whoever holds a stolen token can connect as the agent and be handed its jobs.
- **An SSH connection that is open stays open.** The relay is asked only at login, so a connection made during a job can outlast it.
- **The relay cannot see or restrict what runs on the connection.** It signs a login; the session itself goes straight from the machine to the repository host.

What protects existing archives from deletion is the repository host itself: make the repository [append-only](append-only.md), and restrict the key to `borg serve` as described in [Borg Repository Authorization](#borg-repository-authorization).

### Refused logins in the activity log

Every refusal is written to the server's log. One that an agent doing its work does not cause is also shown as a security event (`security_violation`) in the [activity log](activity.md), with the agent and the reason: a login with no job, one to a repository host or user that no current job needs, one from an agent that has been disconnected for minutes, and one to a host or user that none of the agent's repositories use. To keep an attacker or a retrying client from flooding the log, each agent gets one event right away and then at most one per hour, which says how many refusals were left out.

### Which keys the relay offers

The server has three SSH keys, all in `SSH_KEY_DIR`. Only one of them is ever in the SSH agent the relay reaches:

| Key | File | In the relayed SSH agent | Used for |
|-----|------|--------------------------|----------|
| **Repository key** | `id_ed25519` | Yes | borg on the agents, through the relay; the server's own borg and folder browsing on repository hosts |
| **Admin key** | `id_ed25519_admin` | Never | The server's logins to agent hosts: **Deploy agent**, starting and stopping the agent before and after a backup, shutting the host down, and [SSH tunnels](ssh-tunnels.md) |
| **Maintenance key** | `id_ed25519_maintenance` | Never | Pruning and compacting [append-only repositories](append-only.md) |

Every agent can have the repository key sign logins, so wherever that key is authorised, every agent can log in as that user within the limits of the relay's checks. Authorise it only on repository hosts, and there only for `borg serve` (see [Borg Repository Authorization](#borg-repository-authorization)). Never authorise it on an agent host: that is what the admin key is for. **Deploy SSH key** on an agent's page installs the admin key, and the **System** page shows both public keys.

The server generates the admin key on first start, with mode 0600, and reads it from the file itself. The Docker image's entrypoint loads only `id_ed25519` into its SSH agent; when you run the server with your own SSH agent, load only the repository key into it.

### Upgrading from a version without the admin key

Before the admin key existed, **Deploy SSH key** installed the repository key on agent hosts, so on an existing installation every agent can still log in to every agent host that authorises it. Deploys and power management keep working after the upgrade: when an agent host refuses the admin key, the server logs in with the repository key instead and logs a warning, `logged in to an agent host with the key the agents borrow`, naming the host. To close the gap, for each agent host:

1. Open the agent's page and select **Deploy SSH key** from the overflow menu. It installs the admin key (the line ending in `assimilate-admin`); a host that only has the repository key is not reported as already deployed.
2. On the agent host, remove the repository key's line (the one ending in `assimilate-server`) from the deploying user's `~/.ssh/authorized_keys`, unless the same login is also a repository host, in which case restrict it to `borg serve` as described below.
3. Check that the warning no longer appears for the host after the next deploy, agent start or shutdown.

On a macOS agent the temporary socket is a unix socket as on Linux.

On a Windows agent the temporary socket is a named pipe instead, `\\.\pipe\assimilate-ssh-agent-<random>`, which only the agent's own user, Administrators and LocalSystem can open. It is closed when the backup finishes. Only Microsoft's OpenSSH client can use the pipe, not the `ssh` of Git for Windows; see [OpenSSH](windows.md#openssh) for how the agent finds it.

## Server Setup

On a Windows server, without `SSH_AUTH_SOCK` set, the server uses the Windows OpenSSH agent service at `\\.\pipe\openssh-ssh-agent`. Start the **OpenSSH Authentication Agent** service and load the key with `ssh-add` as the user the server runs as. The server only uses an agent pipe created by LocalSystem, the Administrators group or its own user, so a pipe another user made under that name while the service was stopped is refused.

### Systemd

The [server's Linux package](getting-started.md#linux-packages) needs none of this: its `assimilate-server-ssh-agent.service` starts an SSH agent and loads the repository key.

For a server installed another way, load the borg SSH private key into an ssh-agent on the server host and make `SSH_AUTH_SOCK` available to the Assimilate service process.

```bash
# Start an ssh-agent and load the key
eval $(ssh-agent)
ssh-add /path/to/borg_ed25519_key

# Print the socket path — you will need it below
echo $SSH_AUTH_SOCK
```

Add the socket path to the systemd unit file:

```ini
[Service]
Environment=SSH_AUTH_SOCK=/run/user/1000/gnupg/S.gpg-agent.ssh
```

If you use `gpg-agent` as your SSH agent the socket is typically at `/run/user/<uid>/gnupg/S.gpg-agent.ssh`. For a standalone `ssh-agent` started at login the path is printed by `echo $SSH_AUTH_SOCK` in the same session.

!!! warning
    The socket path must be readable by the user the Assimilate service runs as. If the service runs as a dedicated system user, ensure that user has access to the socket or use a system-level agent (e.g. `ssh-agent` started in the service unit itself).

After updating the unit file reload and restart the service:

```bash
systemctl daemon-reload
systemctl restart assimilate
```

### Docker

The official Docker image manages its own Ed25519 key pair — no host SSH agent or key mounting is required.

```yaml
services:
  server:
    image: assimilate-server
    volumes:
      - ssh_keys:/app/ssh

volumes:
  ssh_keys:
```

On first start the container generates an Ed25519 key pair in the `ssh_keys` volume, loads it into a container-local ssh-agent, and sets `SSH_AUTH_SOCK` automatically. The public key is:

- Printed to container logs at startup (`docker compose logs server | grep "Public key"`)
- Visible in the admin UI under **System → SSH Public Key**

Add the public key to `~/.ssh/authorized_keys` on the borg repository host to authorise backups.

!!! note
    The `ssh_keys` volume persists the key pair across container restarts. Do not delete it — if the key is lost you will need to re-authorise the new key on every borg repository host.

## Agent Setup

!!! note
    No configuration is required on the agent. SSH agent forwarding is automatic.

The agent uses the same `BORG_SERVER_URL`, `BORG_AGENT_TOKEN` and `BORG_SERVER_KEY` environment variables it already needs to connect to the server. Each relay connection opens with the same [encrypted channel](agents.md#encrypted-connection) handshake as the agent's main connection, so the token and the relayed SSH agent traffic never cross the network in the clear, and an agent never relays to a server that cannot prove it holds the pinned key. Before each backup it attempts to establish the SSH relay. If the relay succeeds, `SSH_AUTH_SOCK` is injected into the borg subprocess environment. If it fails for any reason the backup continues without forwarding and borg falls back to whatever SSH keys are available locally on the agent machine.

Assimilate records each repository server's SSH host key and sends that pin to assigned agents. Before running borg, the agent writes the pin to a private temporary `known_hosts` file and uses `StrictHostKeyChecking=yes`. The connection fails if the repository server presents a different key, and the temporary file is removed after the operation.

## Borg Repository Authorization

The borg repository host must trust the server's repository key, the one shown as **Repository key** under **System → SSH public key**. Retrieve the public key and add it to the authorised keys file on the repository host.

```bash
# Retrieve the server's public key (run on the server or via the admin UI)
ssh-add -L
```

On the borg repository host:

```bash
echo "<paste public key here>" >> ~/.ssh/authorized_keys
```

Restrict the key to borg operations using a `command=` prefix and `restrict` in `authorized_keys`, on every host where it is authorised:

```text
command="borg serve --restrict-to-path /backup/repos",restrict ssh-ed25519 AAAA... assimilate-server
```

!!! warning
    The `restrict` keyword disables port forwarding, agent forwarding, and X11 forwarding for this key. Combined with `command=`, it limits the key to running `borg serve` only. Every agent can have this key sign a login, so an unrestricted line gives every agent a shell as that user. Restrict it everywhere it is authorised.

With the key restricted, the repository folder browser and **Test Connection** cannot open a shell or SFTP on that login any more; enter the repository path by hand instead.

Every agent borrows this key, so whatever it may do on the host, a compromised agent may do too. To stop agents from deleting from a repository, make it [append-only](append-only.md): Assimilate restricts this key to `borg serve --append-only` and keeps a second key, which the relay never offers to agents, for the server's own pruning and compacting.

### Regenerating the repository key

**Regenerate** next to **Repository key** on the **System** page replaces the key, for example after it may have leaked. The server writes the new key next to the old one, readable only by its own user from the start, and renames it over the old one only once both halves are complete. If the public half cannot be put in place after the private one, the server puts the old private half back. A regeneration that fails leaves the old key in place, with both halves from the same key.

The server then loads the new key into its SSH agent (the one `SSH_AUTH_SOCK` names, which the Docker image's entrypoint starts) and removes the old key from it, so borg on the agents signs with the new key from its next login, without a restart. The server talks to the agent over its socket, as `ssh-add` would. Other keys in the agent are left alone. What follows the new key on the page says what is left to do:

- **The server's SSH agent still offers the old key**, with the reason: the agent could not be reached or refused the change. Backups keep signing with the old key until the server restarts, when the entrypoint loads the new one. Without the Docker image, load the new key with `ssh-add` and remove the old one with `ssh-add -d`.
- **N append-only repositories**: each host restricts only the old key to `borg serve --append-only`, so the new key is not let in. Open each listed repository and choose **Reapply** under **Settings → Append-only**; the server rewrites the host's `authorized_keys` through the maintenance key, which the regeneration does not change. **Reapply** adds a line for the new key and leaves the old key's line; remove that line from the host by hand.

Every other repository host needs the new public key in its `authorized_keys`, in place of the old one.

## Failure Modes

| Condition | Behaviour |
|-----------|-----------|
| `SSH_AUTH_SOCK` not set on server | Relay endpoint closes immediately; agent logs a warning; backup proceeds without forwarding |
| Server's ssh-agent socket unreachable | Same as above — relay closes, backup falls back to local keys |
| Token authentication fails | Server closes the WebSocket; agent logs a warning; backup proceeds without forwarding |
| The agent's token is regenerated, or the agent deleted, while a relay is open | Server closes the WebSocket and logs `agent token revoked, closing relay`; nothing more is signed on it |
| Agent sends a request other than listing keys, binding the session or signing | Server answers `SSH_AGENT_FAILURE` and keeps relaying; the server's SSH agent never sees the request. A request to change keys logs a warning naming the host; an unknown protocol extension is logged at debug level |
| `session-bind` names a host that is not one of the agent's repository hosts, or its signature does not verify | Server answers `SSH_AGENT_FAILURE`, logs `ssh relay: refused a session-bind` with the reason, and signs nothing on that connection |
| Sign request without an accepted `session-bind` (OpenSSH older than 8.9), or for another session, host or user | Server answers `SSH_AGENT_FAILURE` and logs `ssh relay: refused a sign request` with the reason; `ssh` falls back to the agent machine's own keys |
| Sign request while the agent has no job, or none for that host and user | Same, and a security event in the activity log, at most one per agent and hour |
| Which jobs the agent has cannot be read from the database | Server answers `SSH_AGENT_FAILURE` and logs an error; nothing is signed until the database answers |
| A job could not be recorded in the database | The job is sent all the same and the server logs `failed to record which jobs an agent has`; its logins are refused |
| Repository host has no pinned host key | Logins to it are never signed through the relay |
| The agent's repository hosts cannot be read from the database | Relay closes; backup falls back to local keys |
| The agent's connection to the server drops while borg logs in (the server or its reverse proxy restarts) | The login finds no key. The agent reports the relay, not `Permission denied (publickey)`, waits for its connection to come back and runs that borg step again; see [When the connection drops during a backup](#when-the-connection-drops-during-a-backup) |
| The connection drops after borg has logged in | Nothing happens: ssh needs the relay only to log in |
| Key not authorised on repo host | SSH authentication fails; borg exits with an error; backup is marked failed |
| Temp socket directory creation fails | Agent logs an error; backup proceeds without forwarding |

In all cases except the last two the backup can still succeed if the agent machine has its own SSH key authorised on the repository host.

### When the connection drops during a backup

ssh borrows the server's key through the relay only while it logs in. Once borg is logged in, its connection to the repository host does not need the relay any more. A drop of the agent's connection while borg logs in, though, takes the relay with it: ssh finds no key, and borg exits with `Permission denied (publickey)`. A restart of the server, or of a reverse proxy in front of it, cuts every agent's connection at once, so it can land in the middle of a login.

The agent notices that a relay connection went away while borg was logging in, and handles the failed step instead of failing the run:

1. It names the real cause in the run's report: *borg create could not log in to the repository host: the agent's connection to the server dropped, taking the SSH relay that lends it the login key with it*. ssh's `Permission denied` goes only to the agent's log.
2. It waits for its connection to the server to come back, for up to 10 minutes, then runs the same borg step again, up to three more times.
3. Only the step that failed runs again:
    - **`borg create`** runs under a new archive name, after deleting the `.checkpoint` archive the failed try may have left behind. On an [append-only repository](append-only.md) that archive stays until the next maintenance.
    - **The canary check, `borg prune` and `borg compact`** run after the archive was written. If they still cannot log in after the retries, the run ends with a **Warning** that says the archive was written and what was not done; the next run prunes and compacts. A canary check that could not run is left unchecked rather than reported as a mismatch.

A borg failure with no relay connection lost during it is not retried, and its own error is reported as before.

On the server side, a run whose agent drops its connection is not given up on at once: the same agent process has 5 minutes to reconnect, and its report then closes the run. An agent that reconnects as a new process lost its backup with the old one, and the run is marked failed as described in [Scheduling](scheduling.md#manual-trigger). A server that shuts down closes each agent's connection with close code `1012` (service restart), and agents reconnect at once rather than backing off.

## Troubleshooting

**Socket not found / `SSH_AUTH_SOCK` not set**

The server process does not have `SSH_AUTH_SOCK` in its environment. Check the systemd unit file or Docker configuration. For systemd, verify with:

```bash
systemctl show assimilate --property=Environment
```

For Docker, check container logs:

```bash
docker compose logs server | grep -i ssh
```

### Key not authorised on repository host

Verify the server's public key is in `~/.ssh/authorized_keys` on the repo host:

```bash
ssh-add -L  # on the server — copy this output
cat ~/.ssh/authorized_keys  # on the repo host — confirm it is present
```

Test the connection manually from the server:

```bash
ssh -i /path/to/borg_key borg@repo-host echo ok
```

### Relay refuses to sign a login

If the server logs `ssh relay: refused a sign request` or `ssh relay: refused a session-bind` for an agent's host, check the `reason` field:

- **sign request on a connection without an accepted session-bind**: the agent machine's OpenSSH is older than 8.9 and sends no `session-bind`. Check with `ssh -V` on the agent machine and upgrade OpenSSH. The relay cannot tell which host such a client logs in to, so it never signs for it.
- **session-bind names a host that is not one of this agent's repository hosts**: the host the agent connected to presents a host key no repository host of this agent has pinned. Either the agent has no schedule backing up to that repository host, or the host's key changed (see [Repository host key rotated](#repository-host-key-rotated)), or the agent reached a different machine than intended.
- **sign request logs in as a user no repository of this agent uses on the bound host**: the agent machine logged in as another user than the repository's configured SSH user. Check the repository's **SSH user**.
- **the agent has no job that needs a repository**: something on the agent machine asked for a login while the server had no job for it. If nobody ran borg or `ssh` through the agent's socket by hand, treat it as a sign that the machine or its token is compromised: [regenerate the token](security.md#agent-tokens) and look into the machine. A job that ran past its longest time ends up here too.
- **the agent's jobs use another repository host or SSH user**: the agent has a job, but the login is to another of its repositories. Treat it like the one before. It can also follow a change of a repository's host or SSH user while a job was running.
- **the agent has not been connected to the server for minutes**: a login was asked for while the agent's main connection was gone. Check why the agent does not reconnect.
- **the agent's jobs could not be read**: the database did not answer. The server log has the error.
- **sign request uses the key without a certificate on a login that takes certificates** or **a certificate the server did not give this connection**: something other than borg's own `ssh` asked. Treat it like a login without a job.
- **sign request uses a certificate that has run out**: the login took longer than five minutes. The next try gets a new one.
- **the certificate for the login could not be signed or checked**: the server log has the error, for example a certificate authority encrypted under another secret key.
- **session-bind signature does not verify** or **unsupported or unreadable type**: the host's signature could not be checked. DSA host keys are not supported; use an Ed25519, ECDSA or RSA host key.

A repository host with no pinned host key is never signed for. Saving the repository again pins the key the host presents.

### Repository host key rotated

If the repository host was reprovisioned or its SSH host key was intentionally replaced, backups fail until Assimilate refreshes the repository configuration. Save the repository again after verifying the new host-key fingerprint through a trusted channel; Assimilate records the currently presented key and distributes the new pin to assigned agents.

If the failure persists after the rotation, verify you are reaching the intended repository host and that no jump host or DNS override is pointing agents at the wrong machine.

### WebSocket connection refused or firewall blocking

The agent connects to the server on the same port and URL used for the main WebSocket connection. If the main agent connection works but SSH forwarding does not, check that the `/ws/ssh-agent/` path is not blocked by a reverse proxy or firewall rule.

For nginx, ensure the proxy passes WebSocket upgrade headers:

```nginx
location /ws/ {
    proxy_pass http://assimilate;
    proxy_http_version 1.1;
    proxy_set_header Host $http_host;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
}
```

The same block also serves the web UI's [live updates WebSocket](security.md#live-updates-websocket) at `/ws/ui`, which only accepts pages from the server's own origin. `$http_host` passes the browser's `Host` through with its port, where nginx's `$host` would drop it. On the default port 443 the browser sends no port, so the server also needs `X-Forwarded-Proto` to know the scheme: list nginx's address in `ASSIMILATE_TRUSTED_PROXIES` (see [Configuration](configuration.md)), or the live updates socket refuses every page with `403`.

### Backup succeeds but uses wrong key

If the backup succeeds but you suspect it is using a local key rather than the server's key, check the agent logs for a line like `ssh relay: failed to connect to relay` or `SSH_AUTH_SOCK not set`. If forwarding is working correctly the agent logs will show `ssh relay connection opened` before the backup starts.

<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->
