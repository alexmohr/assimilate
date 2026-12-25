#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Builds the assimilate-agent and assimilate-server packages, each as a .deb
# and a .rpm, from the files of the server image. That image already holds the
# release server, the web UI, the docs and the agents of both architectures,
# signatures included, so nothing is compiled here.
#
#   docker create --name image ghcr.io/alexmohr/assimilate:nightly
#   docker cp image:/app app
#   scripts/build-linux-packages.sh app x86_64 <server version> <agent version> dist
#
# Needs dpkg-deb and rpmbuild (Debian and Ubuntu: apt install rpm). Units,
# settings and the scripts that run on install and removal are in
# packaging/linux, shared by both formats. FAST=1 compresses less, for packages
# that are only built to test an upgrade.
set -euo pipefail

if [ "$#" -ne 5 ]; then
    echo "usage: $0 <image's /app directory> <x86_64|aarch64> <server version> <agent version> <output directory>" >&2
    exit 2
fi
APP="$(realpath "$1")"
ARCH="$2"
SERVER_VERSION="$3"
AGENT_VERSION="$4"
mkdir -p "$5"
OUT="$(realpath "$5")"

REPO="$(realpath "$(dirname "$0")/..")"
SOURCES="$REPO/packaging/linux"
HOMEPAGE=https://github.com/alexmohr/assimilate
# Debian 13's, the oldest supported distribution (scripts/glibc_floor.py).
GLIBC_FLOOR=2.41
XZ_LEVEL=6
ZSTD_LEVEL=19
if [ "${FAST:-0}" = 1 ]; then
    XZ_LEVEL=0
    ZSTD_LEVEL=1
fi

case "$ARCH" in
    x86_64) DEB_ARCH=amd64 ;;
    aarch64) DEB_ARCH=arm64 ;;
    *) echo "unsupported architecture: $ARCH" >&2; exit 2 ;;
esac
for version in "$SERVER_VERSION" "$AGENT_VERSION"; do
    if ! [[ "$version" =~ ^[0-9]+(\.[0-9]+)*(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?$ ]]; then
        echo "not a version: $version" >&2
        exit 2
    fi
done

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
umask 022

# What the package manager calls each script and passes to it differs; the
# scripts in packaging/linux get the action as their only argument.
deb_script() {
    # deb_script PACKAGE SCRIPT
    echo '#!/bin/sh'
    # The single quotes are meant: this runs on the host.
    case "$2" in
        after-install) echo '[ "$1" = configure ] || exit 0; if [ -n "$2" ]; then set -- upgrade; else set -- install; fi' ;;
        before-remove) echo '[ "$1" = remove ] || exit 0' ;;
        after-remove) echo '[ "$1" = remove ] || [ "$1" = purge ] || exit 0' ;;
    esac
    cat "$SOURCES/$1/$2.sh"
}

rpm_script() {
    # rpm_script PACKAGE SCRIPT
    case "$2" in
        after-install) echo 'if [ "$1" -gt 1 ]; then set -- upgrade; else set -- install; fi' ;;
        before-remove) echo '[ "$1" -eq 0 ] || exit 0' ;;
        after-remove) echo '[ "$1" -eq 0 ] || exit 0; set -- remove' ;;
    esac
    # A percent sign would start an rpm macro.
    sed 's/%/%%/g' "$SOURCES/$1/$2.sh"
}

package() {
    # package NAME VERSION SUMMARY DESCRIPTION DEB_FIELDS RPM_FIELDS
    # The files are staged in $WORK/NAME; both formats ship the same tree.
    local name="$1" version="$2" summary="$3" description="$4" deb_fields="$5" rpm_fields="$6"
    # Both formats sort 1.0.0~rc.1 before 1.0.0, and 1.0.0-rc.1 after it.
    local package_version="${version/-/\~}"
    local tree="$WORK/$name" file="$OUT/$1-$2-linux-$ARCH"

    install -D -m 0644 "$REPO/LICENSE" "$tree/usr/share/doc/$name/copyright"
    # The licenses of the code built into the binaries, if the image has them.
    if [ -f "$APP/static/third-party-licenses.txt" ]; then
        install -m 0644 "$APP/static/third-party-licenses.txt" "$tree/usr/share/doc/$name/"
    fi
    install -d -m 0755 "$tree/etc/assimilate"

    cp -a "$tree" "$tree.deb"
    install -d -m 0755 "$tree.deb/DEBIAN"
    cat >"$tree.deb/DEBIAN/control" <<CONTROL
Package: $name
Version: $package_version
Architecture: $DEB_ARCH
Maintainer: Alexander Mohr <alexmohr@users.noreply.github.com>
Section: admin
Priority: optional
Homepage: $HOMEPAGE
Installed-Size: $(du -sk --apparent-size "$tree" | cut -f 1)
$deb_fields
Description: $summary
 $description
CONTROL
    deb_script "$name" after-install >"$tree.deb/DEBIAN/postinst"
    deb_script "$name" before-remove >"$tree.deb/DEBIAN/prerm"
    deb_script "$name" after-remove >"$tree.deb/DEBIAN/postrm"
    chmod 0755 "$tree.deb/DEBIAN/"{postinst,prerm,postrm}
    dpkg-deb --root-owner-group -Zxz "-z$XZ_LEVEL" --build "$tree.deb" "$file.deb"

    # The .rpm ships the settings as configuration files, which rpm keeps when
    # they were edited; the .deb creates them in postinst.
    local config
    : >"$WORK/$name.files"
    for config in "$tree/usr/share/$name/"*.env "$tree/usr/share/$name/"*.toml; do
        [ -e "$config" ] || continue
        local mode=0644
        case "$config" in *.env) mode=0600 ;; esac
        install -m "$mode" "$config" "$tree/etc/assimilate/"
        echo "%config(noreplace) %attr($mode, root, root) /etc/assimilate/$(basename "$config")" >>"$WORK/$name.files"
    done
    echo "%dir %attr(0755, root, root) /etc/assimilate" >>"$WORK/$name.files"
    # Of the directories only the package's own; the others are the system's.
    (
        cd "$tree"
        find usr ! -type d -printf '"/%p"\n'
        find usr -type d -path "*/$name*" -printf '%%dir "/%p"\n'
    ) >>"$WORK/$name.files"

    # The binaries are packaged as they are: stripping them would break the
    # agents' signatures. The agent of the other architecture must not add that
    # architecture's libraries to what the package requires.
    cat >"$WORK/$name.spec" <<SPEC
%global debug_package %{nil}
%global _binary_payload w$ZSTD_LEVEL.zstdio
%global __os_install_post %{nil}
%global __requires_exclude_from ^/usr/lib/assimilate-server/agent-.*$
Name: $name
Version: $package_version
Release: 1
Summary: $summary
License: Apache-2.0
URL: $HOMEPAGE
$rpm_fields
%description
$description
%install
cp -a "$tree/." "%{buildroot}/"
%post
$(rpm_script "$name" after-install)
%preun
$(rpm_script "$name" before-remove)
%postun
$(rpm_script "$name" after-remove)
%files -f $WORK/$name.files
%defattr(-, root, root)
SPEC
    rpmbuild -bb --quiet --target "$ARCH" --define "_topdir $WORK/rpmbuild" "$WORK/$name.spec"
    install -m 0644 "$WORK/rpmbuild/RPMS/$ARCH/$name-$package_version-1.$ARCH.rpm" "$file.rpm"
}

python3 "$REPO/scripts/glibc_floor.py" "$GLIBC_FLOOR" "$APP/server" "$APP/agent-x86_64" "$APP/agent-aarch64"

agent="$WORK/assimilate-agent"
install -D -m 0755 "$APP/agent-$ARCH" "$agent/usr/bin/assimilate-agent"
install -D -m 0644 "$SOURCES/assimilate-agent/assimilate-agent.service" -t "$agent/usr/lib/systemd/system"
install -D -m 0644 "$SOURCES/assimilate-agent/"{agent.env,policy.toml} -t "$agent/usr/share/assimilate-agent"
# The desktop app's package, "assimilate", has a /usr/bin/assimilate-agent too.
package assimilate-agent "$AGENT_VERSION" "Assimilate backup agent" \
    "Backs this machine up with borg, as an Assimilate server schedules it." \
    "Depends: libc6 (>= $GLIBC_FLOOR), libssl3t64, libgcc-s1, borgbackup, openssh-client
Conflicts: assimilate" \
    "Requires: borgbackup, openssh-clients
Conflicts: assimilate"

server="$WORK/assimilate-server"
install -D -m 0755 "$APP/server" "$server/usr/lib/assimilate-server/assimilate-server"
# The agents the server deploys and offers for download.
install -m 0755 "$APP/agent-x86_64" "$APP/agent-aarch64" "$server/usr/lib/assimilate-server/"
for signature in "$APP/"agent-*.minisig; do
    [ -e "$signature" ] || continue
    install -m 0644 "$signature" "$server/usr/lib/assimilate-server/"
done
install -D -m 0644 "$SOURCES/assimilate-server/"*.service -t "$server/usr/lib/systemd/system"
install -D -m 0644 "$SOURCES/assimilate-server/server.env" -t "$server/usr/share/assimilate-server"
cp -r "$APP/static" "$server/usr/share/assimilate-server/static"
cp -r "$APP/docs_html" "$server/usr/share/assimilate-server/docs"
chmod -R u=rwX,go=rX "$server/usr/share/assimilate-server"
package assimilate-server "$SERVER_VERSION" "Assimilate backup server" \
    "Web UI and scheduler for borg backups of many machines. Needs a PostgreSQL database." \
    "Depends: libc6 (>= $GLIBC_FLOOR), libssl3t64, libgcc-s1, borgbackup, openssh-client, passwd
Recommends: postgresql-client
Suggests: postgresql" \
    "Requires: borgbackup, openssh-clients, shadow-utils
Recommends: postgresql
Suggests: postgresql-server"

ls -l "$OUT"
