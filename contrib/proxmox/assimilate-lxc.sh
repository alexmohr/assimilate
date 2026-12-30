#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Creates an LXC container on a Proxmox VE host that runs the Assimilate
# server: Debian 13, PostgreSQL and the assimilate-server package of a release.
# See docs/proxmox.md, or run it with --help.
#
# The script copies itself into the container and runs there with --install.
# That part does not need Proxmox.
set -euo pipefail

usage() {
    cat <<'USAGE'
Creates an LXC container running the Assimilate server. Run it as root on a
Proxmox VE host:

  bash assimilate-lxc.sh [options]

Container:
  --id ID                  container ID (default: the next free one)
  --hostname NAME          host name (default: assimilate)
  --storage NAME           storage of the root disk (default: the first active
                           one for containers)
  --template-storage NAME  storage of the Debian template (default: the first
                           active one for templates)
  --disk GB                size of the root disk (default: 8)
  --memory MB              memory (default: 1024)
  --cores N                CPU cores (default: 2)
  --bridge NAME            network bridge (default: vmbr0)
  --ip ADDRESS/BITS        static IPv4 address (default: DHCP)
  --gateway ADDRESS        gateway for the static address

Server:
  --release RELEASE        latest (default), nightly or a version, as v1.2.3
  --deb FILE               install this package instead of downloading one
  --releases-url URL       download from a mirror of the releases page

With --install, the script sets the server up on the Debian 13 system it runs
on. It then takes the options under "Server" only.
USAGE
}

RELEASE=latest
RELEASES_URL=https://github.com/alexmohr/assimilate/releases
DEB=
SERVER_ENV=/etc/assimilate/server.env

die() {
    echo "assimilate-lxc: $*" >&2
    exit 1
}
step() { echo "==> $*"; }

# The functions below run inside the container.

random_hex() {
    # random_hex BYTES
    od -An -v -tx1 -N "$1" /dev/urandom | tr -d ' \n'
}

set_env() {
    # set_env NAME VALUE replaces the setting in server.env. A "sed" with the
    # value as its argument would show it in the process list.
    local line content=
    while IFS= read -r line || [ -n "$line" ]; do
        case "$line" in "$1="*) line="$1=$2" ;; esac
        content+="$line"$'\n'
    done <"$SERVER_ENV"
    printf '%s' "$content" >"$SERVER_ENV"
}

download_package() {
    # download_package DIRECTORY sets DEB to the release's package.
    local directory="$1" base name
    case "$RELEASE" in
        latest) base="$RELEASES_URL/latest/download" ;;
        *) base="$RELEASES_URL/download/$RELEASE" ;;
    esac
    step "Downloading the server package of release $RELEASE"
    curl -fsSL --retry 3 -o "$directory/SHA256SUMS" "$base/SHA256SUMS" \
        || die "cannot download $base/SHA256SUMS. While there is no version release, use --release nightly"
    name="$(awk '{ print $2 }' "$directory/SHA256SUMS" \
        | grep -E "^assimilate-server-[0-9][0-9A-Za-z.-]*-linux-$(uname -m)\.deb$")" \
        || die "release $RELEASE has no server package for $(uname -m)"
    [ "$(wc -l <<<"$name")" -eq 1 ] || die "release $RELEASE has more than one server package"
    curl -fsSL --retry 3 -o "$directory/$name" "$base/$name" || die "cannot download $base/$name"
    (cd "$directory" && sha256sum --quiet --strict --ignore-missing -c SHA256SUMS) \
        || die "$name does not match SHA256SUMS; nothing was installed"
    DEB="$directory/$name"
}

server_url() {
    local address
    address="$(hostname -I | awk '{ print $1 }')"
    case "$address" in *:*) address="[$address]" ;; esac
    echo "http://${address:-<container address>}:8080"
}

install_server() {
    if grep -qs '^ASSIMILATE_SECRET_KEY=.' "$SERVER_ENV"; then
        die "the server is already set up here. To upgrade it, install the newer package with apt"
    fi
    # Without a locale, PostgreSQL would create its databases as SQL_ASCII.
    export LC_ALL=C.UTF-8 DEBIAN_FRONTEND=noninteractive
    # Not local: the trap runs after the function has returned.
    WORK="$(mktemp -d)"
    trap 'rm -rf "$WORK"' EXIT

    step "Installing PostgreSQL"
    apt-get update -qq
    apt-get install -y -qq ca-certificates curl postgresql </dev/null

    [ -n "$DEB" ] || download_package "$WORK"
    step "Installing the Assimilate server"
    # apt takes a name without a slash for a package of its repositories.
    apt-get install -y -qq "$(realpath "$DEB")" </dev/null

    step "Creating the database and the secrets"
    systemctl start postgresql
    local database_password admin_password
    database_password="$(random_hex 32)"
    admin_password="$(random_hex 12)"
    # The passwords go through pipes and files, never through arguments.
    runuser -u postgres -- psql -qX -v ON_ERROR_STOP=1 <<SQL
CREATE ROLE "assimilate-server" LOGIN PASSWORD '$database_password';
CREATE DATABASE assimilate OWNER "assimilate-server";
SQL
    chmod 0600 "$SERVER_ENV"
    set_env DATABASE_URL "postgres://assimilate-server:$database_password@127.0.0.1:5432/assimilate"
    set_env ASSIMILATE_SECRET_KEY "$(random_hex 32)"
    cat >>"$SERVER_ENV" <<ENV

# The browser reaches this server over plain http, where it does not send
# secure cookies. Remove this line once an HTTPS proxy is in front of it.
ASSIMILATE_SECURE_COOKIES=false
ASSIMILATE_INITIAL_ADMIN_PASSWORD=$admin_password
ENV

    step "Starting the server"
    systemctl enable --now assimilate-server
    local healthy=
    for _ in $(seq 60); do
        if curl -fs -o /dev/null http://127.0.0.1:8080/api/health; then
            healthy=1
            break
        fi
        sleep 2
    done
    if [ -z "$healthy" ]; then
        journalctl --no-pager -n 40 -u assimilate-server >&2
        die "the server did not become healthy"
    fi
    # The server read it for its first start and never does again.
    sed -i '/^ASSIMILATE_INITIAL_ADMIN_PASSWORD=/d' "$SERVER_ENV"

    cat <<DONE

The Assimilate server is running.

  URL:       $(server_url)
  User:      admin
  Password:  $admin_password

The password is not stored anywhere and not shown again: change it after the
first login. Keep a copy of ASSIMILATE_SECRET_KEY from $SERVER_ENV
outside this machine. Without it, the stored repository passphrases are lost.
DONE
}

# The functions below run on the Proxmox host.

first_storage() {
    # first_storage CONTENT
    pvesm status --content "$1" | awk '$3 == "active" && !found++ { print $1 }'
}

create_container() {
    local tool
    for tool in pct pveam pvesh pvesm; do
        command -v "$tool" >/dev/null || die "$tool not found: run this as root on a Proxmox VE host"
    done
    local script="${BASH_SOURCE[0]:-}"
    [ -f "$script" ] || die "save the script to a file and run that: it copies itself into the container"
    [ -z "$DEB" ] || [ -f "$DEB" ] || die "no such file: $DEB"
    local net="name=eth0,bridge=$BRIDGE,ip=$IP"
    if [ "$IP" = dhcp ]; then
        [ -z "$GATEWAY" ] || die "--gateway needs --ip"
    else
        [[ "$IP" == */* ]] || die "--ip needs the size of the network, as in 192.0.2.10/24"
        net+="${GATEWAY:+,gw=$GATEWAY}"
    fi
    if [ -z "$ID" ]; then
        ID="$(pvesh get /cluster/nextid | tr -d '"')"
    fi
    if [ -z "$STORAGE" ]; then
        STORAGE="$(first_storage rootdir)"
        [ -n "$STORAGE" ] || die "no active storage takes containers; name one with --storage"
    fi
    if [ -z "$TEMPLATE_STORAGE" ]; then
        TEMPLATE_STORAGE="$(first_storage vztmpl)"
        [ -n "$TEMPLATE_STORAGE" ] || die "no active storage takes templates; name one with --template-storage"
    fi

    step "Getting the Debian 13 template"
    pveam update >/dev/null || echo "Could not refresh the list of templates, using the one at hand" >&2
    local template architecture
    architecture="$(dpkg --print-architecture)"
    # The list has the templates of every architecture.
    template="$(pveam available --section system \
        | awk -v suffix="_${architecture}[.]" '$2 ~ "^debian-13-standard_.*" suffix { print $2 }' | sort -V | tail -n 1)"
    [ -n "$template" ] || die "Proxmox offers no Debian 13 template for $architecture"
    # Does nothing if the template is already there.
    pveam download "$TEMPLATE_STORAGE" "$template"

    step "Creating container $ID ($CT_HOSTNAME) on $STORAGE"
    # systemd of Debian 13 needs nesting in an unprivileged container.
    pct create "$ID" "$TEMPLATE_STORAGE:vztmpl/$template" \
        --hostname "$CT_HOSTNAME" --ostype debian --unprivileged 1 --features nesting=1 \
        --cores "$CORES" --memory "$MEMORY" --swap 512 --rootfs "$STORAGE:$DISK" \
        --net0 "$net" --onboot 1
    trap 'echo "assimilate-lxc: failed. Look into the container with \"pct enter $ID\", or delete it with \"pct destroy $ID --force\"" >&2' ERR
    pct start "$ID"

    step "Waiting for the network"
    local online=
    for _ in $(seq 60); do
        if pct exec "$ID" -- getent hosts deb.debian.org >/dev/null 2>&1; then
            online=1
            break
        fi
        sleep 1
    done
    if [ -z "$online" ]; then
        echo "The container cannot resolve deb.debian.org; check --bridge, --ip and --gateway" >&2
        false
    fi

    pct push "$ID" "$script" /root/assimilate-lxc.sh
    local arguments=(--install --release "$RELEASE" --releases-url "$RELEASES_URL")
    if [ -n "$DEB" ]; then
        pct push "$ID" "$DEB" /root/assimilate-server.deb
        arguments+=(--deb /root/assimilate-server.deb)
    fi
    pct exec "$ID" -- bash /root/assimilate-lxc.sh "${arguments[@]}"
    pct exec "$ID" -- rm -f /root/assimilate-lxc.sh /root/assimilate-server.deb
    echo
    echo "Open a shell in the container with: pct enter $ID"
}

main() {
    local install=
    ID=
    CT_HOSTNAME=assimilate
    STORAGE=
    TEMPLATE_STORAGE=
    DISK=8
    MEMORY=1024
    CORES=2
    BRIDGE=vmbr0
    IP=dhcp
    GATEWAY=
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --install)
                install=1
                shift
                continue
                ;;
            -h | --help)
                usage
                exit 0
                ;;
        esac
        [ -n "${2:-}" ] || die "unknown option or missing value: $1 (see --help)"
        case "$1" in
            --id) ID="$2" ;;
            --hostname) CT_HOSTNAME="$2" ;;
            --storage) STORAGE="$2" ;;
            --template-storage) TEMPLATE_STORAGE="$2" ;;
            --disk) DISK="$2" ;;
            --memory) MEMORY="$2" ;;
            --cores) CORES="$2" ;;
            --bridge) BRIDGE="$2" ;;
            --ip) IP="$2" ;;
            --gateway) GATEWAY="$2" ;;
            --release) RELEASE="$2" ;;
            --deb) DEB="$2" ;;
            --releases-url) RELEASES_URL="${2%/}" ;;
            *) die "unknown option: $1 (see --help)" ;;
        esac
        shift 2
    done
    [[ "$RELEASE" =~ ^(latest|nightly|v[0-9][0-9A-Za-z.-]*)$ ]] || die "not a release: $RELEASE (latest, nightly or v1.2.3)"
    if [ -n "$install" ]; then
        [ "$(id -u)" -eq 0 ] || die "--install needs root"
        [ -z "$DEB" ] || [ -f "$DEB" ] || die "no such file: $DEB"
        install_server
    else
        create_container
    fi
}

# Last, so that a script that was only partly downloaded does nothing.
main "$@"
