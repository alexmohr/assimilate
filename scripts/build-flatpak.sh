#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr
#
# Repackages the desktop app's x86_64 .deb as a Flatpak bundle, a single file
# that "flatpak install" takes:
#
#   scripts/build-flatpak.sh APP.deb OUT.flatpak
#
# Needs flatpak and dpkg-deb. Nothing is compiled, so no SDK is needed either:
# the programs are the .deb's, and what they need beyond the GNOME runtime
# comes from packaging/flatpak/tray-libraries.txt.
set -euo pipefail

USAGE="usage: $0 APP.deb OUT.flatpak"
DEB="$(realpath "${1:?$USAGE}")"
OUT="$(realpath -m "${2:?$USAGE}")"

APP_ID=io.mohr.assimilate
RUNTIME=org.gnome.Platform
# Move to the next version before this one's end of life, about a year after
# its release. scripts/test-desktop-sandbox.sh tests with it.
RUNTIME_VERSION=51
PACKAGING="$(dirname "$(realpath "$0")")/../packaging/flatpak"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

dpkg-deb -x "$DEB" "$WORK/deb"

# What "flatpak build-init" writes, which would first want the SDK installed.
mkdir -p "$WORK/app"/{files,var}
cat >"$WORK/app/metadata" <<EOF
[Application]
name=$APP_ID
runtime=$RUNTIME/x86_64/$RUNTIME_VERSION
sdk=org.gnome.Sdk/x86_64/$RUNTIME_VERSION
EOF

FILES="$WORK/app/files"
mkdir -p "$FILES"/{bin,lib}
cp -a "$WORK/deb/usr/bin/." "$FILES/bin/"
cp -a "$WORK/deb/usr/lib/Assimilate" "$FILES/lib/"
install -m 755 "$PACKAGING/assimilate-flatpak" "$FILES/bin/"
install -D -m 644 -t "$FILES/share/applications" "$PACKAGING/$APP_ID.desktop"
# Only files named after the app reach the host. Flatpak takes no icon larger
# than 512x512.
for size in 32x32 128x128 512x512; do
    install -D -m 644 "$WORK/deb/usr/share/icons/hicolor/$size/apps/assimilate-desktop.png" \
        "$FILES/share/icons/hicolor/$size/apps/$APP_ID.png"
done

LICENSES="$FILES/lib/Assimilate/licenses"
while read -r sha256 url; do
    package="$WORK/$sha256.deb"
    curl --fail --silent --show-error --location --retry 5 --output "$package" "$url"
    echo "$sha256  $package" | sha256sum --check --quiet
    dpkg-deb -x "$package" "$WORK/tray"
done < <(grep -v '^#' "$PACKAGING/tray-libraries.txt")
cp -a "$WORK"/tray/usr/lib/x86_64-linux-gnu/*.so.* "$FILES/lib/"
for copyright in "$WORK"/tray/usr/share/doc/*/copyright; do
    install -m 644 "$copyright" "$LICENSES/$(basename "$(dirname "$copyright")").txt"
done
# The license texts those files refer to instead of repeating them.
for license in GPL-3 LGPL-2.1 LGPL-3; do
    install -m 644 "/usr/share/common-licenses/$license" "$LICENSES/$license.txt"
done

# What the app may reach outside the sandbox; docs/desktop.md explains it.
#
# host, ~/.var/app: the files to back up, local repositories, and the place a
#   restore writes to. host alone leaves out other Flatpak apps' data.
# secrets: the keychain that holds the app's secrets.
# StatusNotifierWatcher, tray-icon: the tray icon, and the folder the desktop
#   reads its picture from.
flatpak build-finish "$WORK/app" \
    --command=assimilate-flatpak \
    --share=network \
    --share=ipc \
    --socket=wayland \
    --socket=fallback-x11 \
    --device=dri \
    --filesystem=host \
    --filesystem='~/.var/app' \
    --filesystem=xdg-run/tray-icon:create \
    --talk-name=org.freedesktop.secrets \
    --talk-name=org.kde.StatusNotifierWatcher

flatpak build-export --disable-sandbox "$WORK/repo" "$WORK/app" stable
flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo \
    "$WORK/repo" "$OUT" "$APP_ID" stable
