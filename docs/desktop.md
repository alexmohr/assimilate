<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Desktop App

The desktop app runs Assimilate for a single computer: it starts the server, a local agent and its own PostgreSQL database in the background and shows the web UI in a native window, signed in automatically. Use it to back up one machine to local or remote borg repositories without running a server.

## Install

Download the installer for your computer from the assets of a [GitHub release](https://github.com/alexmohr/assimilate/releases):

| Platform | Download | Requires |
|----------|----------|----------|
| Debian and Ubuntu (x86_64) | `assimilate-desktop-<version>-x86_64-unknown-linux-gnu.deb` | Ubuntu 26.04 or newer, Debian 13 or newer |
| Debian and Ubuntu (ARM64) | `assimilate-desktop-<version>-aarch64-unknown-linux-gnu.deb` | Ubuntu 26.04 or newer, Debian 13 or newer |
| Fedora (x86_64) | `assimilate-desktop-<version>-x86_64-unknown-linux-gnu.rpm` | Fedora 44 or 45 |
| Fedora (ARM64) | `assimilate-desktop-<version>-aarch64-unknown-linux-gnu.rpm` | Fedora 44 or 45 |
| Arch Linux (x86_64) | `assimilate-desktop-<version>-arch.PKGBUILD` | A fully updated system |
| Other Linux distributions (x86_64) | `assimilate-desktop-<version>-x86_64-unknown-linux-gnu.flatpak` | [Flatpak](#flatpak) 1.16 or newer |
| Linux without a package that fits (x86_64, ARM64) | The `.deb` above and `assimilate-desktop-<version>.Dockerfile` | [Docker](#docker) 23 or newer, a Wayland or X11 desktop |
| macOS (Apple silicon) | `assimilate-desktop-<version>-aarch64-apple-darwin.dmg` | macOS 15 or newer |
| macOS (Intel) | `assimilate-desktop-<version>-x86_64-apple-darwin.dmg` | macOS 15 or newer |
| Windows (x86_64) | `assimilate-desktop-<version>-x86_64-pc-windows-msvc.exe` | Windows 10 or newer |

Each release also lists a `SHA256SUMS` file and carries GitHub build provenance for every installer, which `gh attestation verify <file> --repo alexmohr/assimilate` checks.

The latest build of `main` is the [Nightly](https://github.com/alexmohr/assimilate/releases/tag/nightly) prerelease, with the same files. It's replaced on every push to `main`, like the `nightly` container images, so use a version release for anything you depend on. A nightly can lack the macOS files if their build did not finish. They are added later, or come with the next nightly.

### Linux

On Debian and Ubuntu:

```bash
sudo apt install ./assimilate-desktop-<version>-<target>.deb
```

On Fedora:

```bash
sudo dnf install ./assimilate-desktop-<version>-<target>.rpm
```

On Arch Linux, the `PKGBUILD` downloads the release's `.deb`, checks its SHA-256 and repackages it as `assimilate-desktop-bin`. Run it in a directory of its own:

```bash
sudo pacman -Syu --needed base-devel
makepkg -si -p assimilate-desktop-<version>-arch.PKGBUILD
```

The `PKGBUILD` of the Nightly prerelease stops working when the next nightly replaces the `.deb`. Download the new one then, or keep the `.deb` next to the `PKGBUILD`: `makepkg` uses it instead of downloading. There is no AUR package.

However it is installed, the app keeps its secrets in the Secret Service, which GNOME and KDE desktops provide. On another desktop, install a keyring such as `gnome-keyring` first: the app doesn't start without one.

### Flatpak

Use the `.deb`, `.rpm` or `PKGBUILD` where one fits: the Flatpak runs in a sandbox and [can do less](#limits-of-the-flatpak-and-the-container). It isn't on Flathub. The file holds the app; Flatpak downloads the GNOME runtime it needs from Flathub.

```bash
flatpak install --user ./assimilate-desktop-<version>-x86_64-unknown-linux-gnu.flatpak
flatpak run io.mohr.assimilate
```

To update, install the file of the newer version the same way.

The app needs these permissions, which `flatpak info --show-permissions io.mohr.assimilate` lists:

| Permission | Why |
|------------|-----|
| `filesystem=host`, `filesystem=~/.var/app` | Read the files to back up, keep repositories on local drives, and write restored files back |
| `talk-name=org.freedesktop.secrets` | Keep the app's secrets in the keyring. The keyring doesn't separate apps, so the app could read other entries too, like an app installed as a package. |
| `share=network` | Reach remote repositories |
| `talk-name=org.kde.StatusNotifierWatcher`, `filesystem=xdg-run/tray-icon` | Show the tray icon |
| `socket=wayland`, `socket=fallback-x11`, `share=ipc`, `device=dri` | Show the window |

It can't start programs outside the sandbox. If you only back up to remote repositories, you can take away its write access to your files. Restores to their original place then fail until you give it back with `flatpak override --user --reset io.mohr.assimilate`, which resets all your overrides for the app:

```bash
flatpak override --user --filesystem=host:ro --filesystem='~/.var/app:ro' io.mohr.assimilate
```

### Docker

For a Linux desktop that no package fits, the app can run in a container and show its window on your desktop. No image is published: you build it from the release's `.deb`. Put these three files of the same release in a directory of their own:

- `assimilate-desktop-<version>-<target>.deb`
- `assimilate-desktop-<version>.Dockerfile`
- `assimilate-desktop-<version>-run-docker.sh`

Then build the image there and start the app, as the user who is logged in to the desktop, not as root:

```bash
docker build -t assimilate-desktop -f assimilate-desktop-<version>.Dockerfile .
bash assimilate-desktop-<version>-run-docker.sh
```

To update, quit the app and do the same with the files of the newer version. The app runs until you quit it from its tray icon, or with `docker stop assimilate-desktop` on a desktop without one.

The container sees your home directory at its real path, so archives hold the same paths as those of an app installed as a package. **It sees no other folder of the computer.** Mount each one that you want to back up, or that holds a repository, at its own path. Arguments of the script go to `docker run`:

```bash
bash assimilate-desktop-<version>-run-docker.sh -v /srv/photos:/srv/photos -v /mnt/backup:/mnt/backup
```

A drive you plug in while the app runs only appears if its parent folder is mounted with `rslave`, for example `-v /media:/media:rslave`.

The script also gives the container:

- your display, over Wayland or X11;
- your session bus, through which the app keeps its secrets in the desktop's keyring and shows the tray icon. There is no other place for the secrets: without a keyring the app doesn't start;
- your user and group ids, and the names in `/etc/passwd` and `/etc/group`. A user who exists only in a directory service such as LDAP doesn't work.

!!! warning "The container doesn't protect your computer from the app"
    A program with your home directory and your session bus can do whatever you can. The container makes the app run on more systems. It is no security boundary.

CI tests this with Docker running as root. Rootless Docker and Podman map user ids differently and aren't supported.

### Limits of the Flatpak and the container

!!! warning "System folders inside the sandbox aren't the computer's"
    `/etc`, `/usr`, `/var` and `/tmp` belong to the Flatpak or the container. A schedule that names one of them backs up the sandbox's files without an error. In the Flatpak, the computer's own are at `/run/host/etc` and `/run/host/usr`, and `/var` can't be reached. In the container, mount a system folder at another path, such as `-v /etc:/host/etc:ro`.

- [Mounting an archive](mounts.md) doesn't work, because the sandbox has no FUSE. Browse and restore from the app instead.
- Hook commands run inside the sandbox, with the few programs it has.
- Database dumps, virtual machines, filesystem snapshots and Docker volumes need programs or rights of the computer, so back those up with a [package](#linux) or an [agent](agents.md).
- After a crash or a power cut during a backup, a local repository can stay locked. Unlock it with **Break lock** on the repository's page once no other borg uses it.
- The app doesn't start with your session. Neither does an app installed as a package.

### macOS

!!! warning "macOS: the app isn't signed"
    The macOS app isn't signed with an Apple Developer ID or notarized, so macOS refuses to open it after download. Drag it to **Applications**, then remove the download quarantine once, as below.

```bash
xattr -dr com.apple.quarantine /Applications/Assimilate.app
```

The build can sign the app once the project has an Apple certificate; see [Sign the macOS builds](contributing/releasing.md#sign-the-macos-builds). This command shows whether your copy is signed:

```bash
spctl --assess --verbose /Applications/Assimilate.app
```

`source=Notarized Developer ID` means it is. For such a version:

- The `xattr` command isn't needed. macOS asks once whether to open an app from the internet.
- When you replace an unsigned version, macOS can ask once for each of the app's three [keychain entries](#data-and-secrets) whether the app may use it. Choose **Always Allow**. Later signed versions count as the same app, while each unsigned one counts as a new app.
- For the same reason, permissions given in **System Settings > Privacy & Security**, such as **Full Disk Access**, have to be given once more after that change.
- The data, repositories and schedules stay as they are.

### What the installer contains

The installer ships everything the app runs: the server and the agent, PostgreSQL 18 (built by [theseus-rs/postgresql-binaries](https://github.com/theseus-rs/postgresql-binaries)) and borg 1.4 (BorgBackup's own release build; on Windows, which BorgBackup doesn't build for, the [marcpope/borg-windows](https://github.com/marcpope/borg-windows) build), with their license texts in the app's `licenses` folder. The notices of the libraries inside the app itself are linked under **System** > **Version**. On Linux it also ships the libxml2 2.13 library PostgreSQL links (`libxml2.so.2`), built from source, because Ubuntu 26.04 no longer provides that version. The window's WebKitGTK, OpenSSL 3 and, except on Debian and Ubuntu, the `ssh` client come from the distribution, as dependencies of the package. Nothing is downloaded when the app runs.

## How it works

```mermaid
flowchart LR
    W[Window] -- session cookie --> S[server on 127.0.0.1]
    S -- unix socket --> P[(embedded PostgreSQL)]
    A[local agent] -- WebSocket --> S
    A -- borg --> R[(repositories)]
```

On start the app:

1. Reads its secrets from the OS keychain, generating them on first run.
2. Starts its PostgreSQL cluster. The cluster listens on a unix socket in the app's data folder only, never on TCP. Windows has no unix sockets for PostgreSQL, so there the cluster listens on `127.0.0.1` only and requires its superuser password. Saved changes are flushed to disk, so a power cut doesn't corrupt the database.
3. Starts the server on `127.0.0.1`, with `ASSIMILATE_DEPLOYMENT_MODE=desktop`. The server takes a free port and writes it to `server.addr` in the app's data folder. The app contacts no other port, so a program of another user on the same computer can't pose as the server and collect the admin password.
4. Signs in as the built-in `admin` user. The app hands the server a generated password for that user before the first start, so the default password `admin` never works. If an earlier version of the app left the default password in place, the app replaces it here.
5. Registers the local agent, issues it a fresh token and starts it.
6. Opens the web UI in the window, already signed in.

Authentication stays on: the app signs in for you instead of switching it off, so other programs on the computer can't use the server without a session.

Until the server is up, the window shows a bundled startup page under a strict Content Security Policy: it loads only its own script and styles and can't reach the network. Once signed in, the window shows the server's web UI under the server's own Content Security Policy, the same as in a browser.

![The desktop window's startup page, saying it is starting the backup service on this computer](assets/screenshots/desktop-startup.png)

Closing the window keeps backups running in the background. Open the window again or quit the app from its tray icon. Quitting stops the agent, the server and the database, in that order. So does a `SIGTERM` on Linux and macOS.

Only one copy of the app uses a data folder at a time. A second one says that Assimilate is already running and starts nothing.

The tray icon also shows how the backups are doing. It gets a red dot when a scheduled backup's last finished run failed, or when one is overdue, and its tooltip says how many: for example *Assimilate: 1 backup failed, 2 backups overdue*. Otherwise the tooltip says the backups are up to date, that the first backup hasn't run yet, or that nothing is scheduled. Disabled schedules don't count. The app checks once a minute, and the dot goes away once the next run of each failed backup succeeds.

The tray icon's menu shows the same status, which is how to read it on Linux desktops that show no tooltips, and has these entries:

| Entry | What it does |
|-------|--------------|
| **Last backup** | When a backup last succeeded |
| **Next backup** | When the next scheduled backup is due, or until when backups are paused |
| **Back up now** | Runs every enabled backup schedule now. It reads **Backing up...** and can't be picked while one is running or queued, and can't be picked either while there is no such schedule. |
| **Pause backups** | Pauses all schedules for 1 hour or 4 hours, until 08:00 tomorrow, or until 08:00 next Monday |
| **Resume backups** | Ends the pause |

If an entry can't do what it says, for example because the server isn't up yet, the window opens; `logs/desktop.log` holds the reason.

### Pausing backups

A pause ends by itself at its time, also when the app or the computer was restarted in the meantime. A backup that is already running finishes, and **Back up now** works during a pause.

A backup that comes due during the pause isn't lost. It runs once when the pause ends, however many runs the pause covered, unless the next regular run is close; see [Pausing every schedule](scheduling.md#pausing-every-schedule). The window's Dashboard and Schedules pages say that schedules are paused and have a **Resume** button.

During a pause the tray icon gets its red dot only for a failed backup, not for one that is overdue.

## What desktop mode hides

A single computer has one user and one agent, so the window leaves out the pages that manage several: Users, Groups, Roles and SSH Tunnels. See `ASSIMILATE_DEPLOYMENT_MODE` in [Configuration](configuration.md).

![The dashboard in desktop mode, with the sidebar's Settings group open and no Users, Groups, Roles or Tunnels entries](assets/screenshots/desktop-mode.png)

The app's own agent is listed under **Agents** as **This computer**, with the computer's hostname.

The app also starts, updates and restarts that agent itself, so the agent page leaves out the actions that install or restart an agent on a server: **Deploy agent**, **Upgrade agent** and **Redeploy agent**, and the note explaining why **Restart agent** is unavailable. The agent is updated by installing a newer version of the app. The server refuses SSH deploys in desktop mode too.

The app also issues its agent a fresh token every time it starts, so **Regenerate token** is left out as well: a token regenerated by hand would disconnect the agent until the app restarted.

## Data and secrets

| Platform | Data folder |
|----------|-------------|
| macOS | `~/Library/Application Support/assimilate` |
| Linux | `$XDG_DATA_HOME/assimilate`, or `~/.local/share/assimilate` |
| Linux, Flatpak | `~/.var/app/io.mohr.assimilate/data/assimilate` |
| Linux, Docker | `$XDG_DATA_HOME/assimilate-docker`, or `~/.local/share/assimilate-docker` |
| Windows | `%LOCALAPPDATA%\assimilate` |

The data folder holds the database, the server's SSH keys and the logs: `logs/server.log` and `logs/agent.log` for the server and the agent, and `logs/desktop.log` for the app itself. The app appends to its log on every start and creates the `logs` folder if it's missing. Debug builds also print the app's log to the terminal. With `ASSIMILATE_DESKTOP_DATA_DIR` set, the logs are under that directory instead.

Each way to install the app on Linux has its own data folder, so its own repositories and schedules. They share the secrets in the keychain. Removing the Flatpak with `--delete-data` deletes its folder.

The app keeps three secrets in the OS keychain (Keychain Services on macOS, the Secret Service on Linux, the Credential Manager on Windows), under the service name `assimilate-desktop`:

| Account | Holds |
|---------|-------|
| `server-secret-key` | `ASSIMILATE_SECRET_KEY`, which encrypts the stored repository passphrases |
| `admin-password` | The password of the built-in `admin` user |
| `postgres-password` | The embedded database's superuser password |

!!! warning "Keep your repository passphrases"
    Repository passphrases in the app's database are encrypted with `server-secret-key`. If that keychain entry is lost, the app can't decrypt them. Keep each repository's passphrase or key export somewhere outside the app.

## Running from source

The app lives in `desktop/`, its own Cargo workspace. On Linux, install Tauri's build dependencies first:

```bash
sudo apt-get install libwebkit2gtk-4.1-dev libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev
```

Build the server, the agent and the web UI, then run the app with the environment variables below pointing at them and at a PostgreSQL installation:

```bash
cargo build -p server -p agent
(cd frontend && npm ci && npm run build)
ASSIMILATE_DESKTOP_SERVER_BIN=$PWD/target/debug/server \
ASSIMILATE_DESKTOP_AGENT_BIN=$PWD/target/debug/agent \
ASSIMILATE_DESKTOP_STATIC_DIR=$PWD/frontend/dist \
ASSIMILATE_DESKTOP_POSTGRES_DIR=<postgres-install-dir> \
ASSIMILATE_DESKTOP_DATA_DIR=/tmp/assimilate-desktop \
ASSIMILATE_DESKTOP_EPHEMERAL_SECRETS=1 \
cargo run --manifest-path desktop/Cargo.toml
```

`<postgres-install-dir>` is the directory that contains PostgreSQL's `bin/initdb`, for example `/usr/lib/postgresql/16` on Debian and Ubuntu.

| Variable | Default | Required | Description |
|----------|---------|----------|-------------|
| `ASSIMILATE_DESKTOP_DATA_DIR` | Platform data folder | No | Put all app data under this directory instead. |
| `ASSIMILATE_DESKTOP_SERVER_BIN` | `assimilate-server` next to the app | No | The server binary. |
| `ASSIMILATE_DESKTOP_AGENT_BIN` | `assimilate-agent` next to the app | No | The agent binary. |
| `ASSIMILATE_DESKTOP_POSTGRES_DIR` | `postgres` in the app's resources | No | The PostgreSQL installation (contains `bin/initdb`). |
| `ASSIMILATE_DESKTOP_STATIC_DIR` | `web` in the app's resources | No | The built web UI. |
| `ASSIMILATE_DESKTOP_DOCS_DIR` | `docs` in the app's resources, if present | No | The built documentation site. |
| `ASSIMILATE_DESKTOP_BORG_BIN` | `borg/borg.exe` in the app's resources, if present, else `borg` on `PATH` | No | The borg binary for the server and the agent. |
| `ASSIMILATE_DESKTOP_EPHEMERAL_SECRETS` | — | No | Debug builds only. Keep secrets in memory instead of the OS keychain. Data encrypted in such a run can't be read by the next one. |

### Building the installers

`desktop/bundle.toml` pins the PostgreSQL and borg releases the installers ship, and on Linux the libxml2 source, each by SHA-256. `scripts/desktop_bundle.py` downloads them, refuses any file whose digest differs, and stages them with the server, the agent, the web UI and the docs under `desktop/`. Tauri's CLI then builds the installers for the current platform:

```bash
target="$(rustc -vV | sed -n 's/^host: //p')"
cargo build --release --locked -p server -p agent
(cd frontend && npm ci && npm run build)
python3 scripts/rust_notices.py --binary server --binary agent --binary desktop \
  --target "$target" --append-to frontend/dist/third-party-licenses.txt
pip install -r docs/requirements.txt && mkdocs build --strict  # needs frontend/node_modules
```

On Linux, build the libxml2 PostgreSQL links, then stage with it:

```bash
scripts/build-libxml2.sh "$(python3 scripts/desktop_bundle.py libxml2-source --target "$target")" target/libxml2.so.2
python3 scripts/desktop_bundle.py stage --target "$target" \
  --server target/release/server --agent target/release/agent \
  --web frontend/dist --docs docs_html --libxml2 target/libxml2.so.2
```

On macOS and Windows, stage without it:

```bash
python3 scripts/desktop_bundle.py stage --target "$target" \
  --server target/release/server --agent target/release/agent \
  --web frontend/dist --docs docs_html
```

Then build the installers:

```bash
cd desktop && npx @tauri-apps/cli@2.12.3 build --config tauri.bundle.conf.json
```

CI builds the installers for all four targets on every pull request, checks the GitHub build attestation of each download `bundle.toml` marks `attested` (borg; the pinned PostgreSQL release publishes none), and starts the whole stack from the server, agent and PostgreSQL exactly as each installer ships them. It then installs the `.rpm` in Fedora containers and the package built from the `PKGBUILD` in an Arch Linux one, starts the stack there too, and opens the app itself. The Flatpak and the container, both made from the x86_64 `.deb`, are tested the same way. On every push to `main` it replaces the Nightly prerelease's files with the new build. A version tag creates its GitHub release, if there isn't one yet, once the container images, the agent binaries and the installers are all built, and attaches the installers, the Linux packages and the agent binaries.

### Testing on another distribution

`scripts/test-desktop-package.sh` runs that container test. It needs Docker, a directory with the installer under its release name, and the compiled smoke test:

```bash
mkdir -p target/smoke-test
cargo test --locked -p desktop-core --test desktop_runtime --test embedded_postgres \
  --no-run --message-format=json |
  jq -r 'select(.executable != null) | "\(.executable) \(.target.name)"' |
  while read -r executable name; do cp "$executable" "target/smoke-test/$name"; done
scripts/test-desktop-package.sh <installer-dir> target/smoke-test fedora:44
```

For Arch Linux, first write the `PKGBUILD` for the x86_64 `.deb` next to it, then run the test with the image `archlinux:base-devel`:

```bash
python3 scripts/arch_pkgbuild.py --version <version> \
  --deb <installer-dir>/assimilate-desktop-<version>-x86_64-unknown-linux-gnu.deb \
  --out <installer-dir>/assimilate-desktop-<version>-arch.PKGBUILD
```

`packaging/arch/desktop.pkgbuild.in` is the template it fills in.

For the Flatpak and the container, build them from the installer and test them on this computer. This needs Flatpak or Docker, `xvfb`, `dbus-daemon` and `gnome-keyring`, and doesn't work as root:

```bash
scripts/build-flatpak.sh <installer-dir>/*.deb target/assimilate.flatpak
scripts/test-desktop-sandbox.sh flatpak target/assimilate.flatpak target/smoke-test
docker build -t assimilate-desktop -f Dockerfile.desktop <installer-dir>
scripts/test-desktop-sandbox.sh docker assimilate-desktop target/smoke-test
```

`packaging/flatpak/` holds what the Flatpak adds to the `.deb`, and `packaging/docker/run-desktop.sh` is the script that starts the container.

## If the app can't start

If startup fails, the startup page shows the error and the folder that holds the logs. Check `logs/desktop.log` first, then `logs/server.log` and `logs/agent.log`.

![The desktop window's startup page showing that the local server did not become healthy, with the logs folder](assets/screenshots/desktop-startup-error.png)

## Related pages

- [Architecture](architecture.md)
- [Security](security.md)
- [Configuration](configuration.md)
