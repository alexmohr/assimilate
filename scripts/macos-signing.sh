#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr

# Signs the macOS builds with the project's Developer ID and has Apple notarize
# them, in CI. docs/contributing/releasing.md says where the secrets come from.
#
#     macos-signing.sh check               whether this build is signed
#     macos-signing.sh setup               temporary keychain and API key
#     macos-signing.sh sign DIR...         every program and library in DIR
#     macos-signing.sh notarize-dmg DMG    notarize and staple a disk image
#     macos-signing.sh verify-app APP DMG  what a user's Mac will check
#     macos-signing.sh agent TAR.GZ        sign and notarize an agent archive
#     macos-signing.sh cleanup             delete what `setup` created
#
# Tauri signs and notarizes the app itself. It leaves programs among the app's
# resources (PostgreSQL and borg) as they are, and does not notarize the disk
# image, so that is done here. The keychain is ours too, because Tauri would
# import the certificate only while it bundles, too late for those programs.
#
# No program gets an entitlement: none compiles code at run time, and all
# libraries they load are signed by the same team or part of macOS.
#
# Runs with the bash 3.2 of macOS.
set -euo pipefail

SECRETS=(
  APPLE_CERTIFICATE
  APPLE_CERTIFICATE_PASSWORD
  APPLE_API_ISSUER
  APPLE_API_KEY_ID
  APPLE_API_PRIVATE_KEY
)

: "${RUNNER_TEMP:?}"
WORK="$RUNNER_TEMP/macos-signing"
KEYCHAIN="$WORK/signing.keychain-db"
API_KEY="$WORK/AuthKey.p8"

fail() {
  echo "::error::$*"
  exit 1
}

# Each secret's variable says here only whether it is set ("true"), so that no
# secret is around while the app is built.
check() {
  local name enabled=true missing=()
  for name in "${SECRETS[@]}"; do
    if [ "${!name:-}" != true ]; then missing+=("$name"); fi
  done
  if [ "${#missing[@]}" -eq "${#SECRETS[@]}" ]; then
    enabled=false
    echo "::notice::No Apple secret is available to this run: the macOS builds are not signed with a Developer ID"
  elif [ "${#missing[@]}" -gt 0 ]; then
    fail "Only some of the secrets that sign the macOS builds are set. Missing: ${missing[*]}. Set them all or none; see 'Sign the macOS builds' in docs/contributing/releasing.md"
  fi
  echo "enabled=$enabled" >> "$GITHUB_OUTPUT"
}

setup() {
  local name password identity line keychains=()
  for name in "${SECRETS[@]}"; do
    if [ -z "${!name:-}" ]; then fail "The secret $name is empty"; fi
  done
  umask 077
  mkdir "$WORK"
  printf '%s\n' "$APPLE_API_PRIVATE_KEY" > "$API_KEY"
  grep -q 'BEGIN PRIVATE KEY' "$API_KEY" ||
    fail "The secret APPLE_API_PRIVATE_KEY is not the content of an AuthKey_<key id>.p8 file"

  trap 'rm -f "$WORK/certificate.p12"' EXIT
  printf '%s' "$APPLE_CERTIFICATE" | tr -d '[:space:]' | base64 --decode > "$WORK/certificate.p12" ||
    fail "The secret APPLE_CERTIFICATE is not base64"
  password=$(openssl rand -hex 32)
  security create-keychain -p "$password" "$KEYCHAIN"
  # Locks by itself only after six hours: notarization can take a while.
  security set-keychain-settings -lut 21600 "$KEYCHAIN"
  security unlock-keychain -p "$password" "$KEYCHAIN"
  # Only line breaks go: unlike in the other secrets, a space can belong to it.
  security import "$WORK/certificate.p12" -f pkcs12 -k "$KEYCHAIN" \
    -P "$(printf '%s' "$APPLE_CERTIFICATE_PASSWORD" | tr -d '\r\n')" -T /usr/bin/codesign ||
    fail "The certificate can't be imported: APPLE_CERTIFICATE is not a .p12 file, or APPLE_CERTIFICATE_PASSWORD is not its password"
  # Lets codesign use the key without asking.
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$KEYCHAIN" > /dev/null

  # Tauri's codesign looks for the identity in the keychains of this list.
  while IFS= read -r line; do
    keychains+=("$line")
  done < <(security list-keychains -d user | sed -e 's/^[[:space:]]*"//' -e 's/"[[:space:]]*$//')
  security list-keychains -d user -s "$KEYCHAIN" ${keychains[@]+"${keychains[@]}"}

  identity=$(security find-identity -v -p codesigning "$KEYCHAIN" |
    sed -n 's/^ *[0-9]*) \([0-9A-F]\{40\}\) "Developer ID Application: .*/\1/p' | head -n 1)
  if [ -z "$identity" ]; then
    security find-identity -p codesigning "$KEYCHAIN"
    fail "APPLE_CERTIFICATE holds no valid 'Developer ID Application' certificate with its private key"
  fi
  # The names Tauri reads. APPLE_API_KEY is the ID of the key, not the key.
  {
    echo "APPLE_SIGNING_IDENTITY=$identity"
    echo "APPLE_API_KEY=$(printf '%s' "$APPLE_API_KEY_ID" | tr -d '[:space:]')"
    echo "APPLE_API_ISSUER=$(printf '%s' "$APPLE_API_ISSUER" | tr -d '[:space:]')"
    echo "APPLE_API_KEY_PATH=$API_KEY"
  } >> "$GITHUB_ENV"
}

cleanup() {
  if [ -e "$KEYCHAIN" ]; then security delete-keychain "$KEYCHAIN"; fi
  rm -rf "$WORK"
}

# The programs and libraries that `find` lists with the given arguments.
programs() {
  local file
  find "$@" -type f -print | while IFS= read -r file; do
    case "$(file --brief "$file")" in
      Mach-O*) printf '%s\n' "$file" ;;
    esac
  done
}

codesign_all() {
  codesign --force --options runtime --timestamp \
    --keychain "$KEYCHAIN" --sign "$APPLE_SIGNING_IDENTITY" "$@"
}

sign() {
  local dir file files
  for dir in "$@"; do
    files=()
    # borg's Python is a framework, which is signed as a whole.
    while IFS= read -r file; do files+=("$file"); done < <(
      programs "$dir" -name '*.framework' -prune -o
      find "$dir" -name '*.framework' -prune -print
    )
    if [ "${#files[@]}" -eq 0 ]; then fail "$dir holds nothing to sign"; fi
    codesign_all "${files[@]}"
  done
}

# Every program and library below DIR is signed in a way Apple notarizes.
verify_programs() {
  local file details files=()
  while IFS= read -r file; do files+=("$file"); done < <(programs "$1")
  if [ "${#files[@]}" -eq 0 ]; then fail "$1 holds no program"; fi
  for file in "${files[@]}"; do
    codesign --verify --strict --verbose=2 "$file" || fail "The signature of $file is not valid"
    details=$(codesign --display --verbose=2 "$file" 2>&1)
    grep -q '^Authority=Developer ID Application: ' <<< "$details" ||
      fail "$file is not signed with the Developer ID"
    grep -q '^CodeDirectory .*flags=.*runtime' <<< "$details" ||
      fail "$file is signed without the hardened runtime"
    grep -q '^Timestamp=' <<< "$details" || fail "The signature of $file has no timestamp"
  done
  echo "${#files[@]} programs and libraries in $1 are signed"
}

submit() {
  local result id
  result=$(xcrun notarytool submit "$1" --wait --output-format json \
    --key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY" --issuer "$APPLE_API_ISSUER") ||
    fail "$1 could not be submitted to Apple's notary service"
  echo "$result"
  if [ "$(jq -r .status <<< "$result")" != Accepted ]; then
    id=$(jq -r .id <<< "$result")
    xcrun notarytool log "$id" \
      --key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY" --issuer "$APPLE_API_ISSUER" || true
    fail "Apple did not notarize $1; the log above has the reasons"
  fi
}

# Apple may take a moment to hand out the ticket of a new notarization.
retry() {
  local attempt
  for attempt in 1 2 3 4 5; do
    if "$@"; then return; fi
    echo "Attempt $attempt of 5 failed"
    sleep 20
  done
  return 1
}

notarize_dmg() {
  submit "$1"
  retry xcrun stapler staple "$1"
}

# Gatekeeper's verdict on FILE, asked with the given options.
gatekeeper() {
  local target=$1 verdict
  shift
  verdict=$(spctl --assess --verbose=4 "$@" "$target" 2>&1) || {
    echo "$verdict"
    fail "Gatekeeper rejects $target"
  }
  echo "$verdict"
  if grep -q '^source=Notarized Developer ID$' <<< "$verdict"; then return; fi
  # A Mac with Gatekeeper switched off accepts everything.
  if grep -q '^override=security disabled$' <<< "$verdict"; then
    echo "::warning::Gatekeeper is off on this runner, so its verdict on $target says nothing"
    return
  fi
  fail "Gatekeeper does not see $target as notarized"
}

verify_app() {
  local app=$1 dmg=$2
  codesign --verify --deep --strict --verbose=2 "$app"
  verify_programs "$app"
  codesign --verify --strict --verbose=2 "$dmg"
  xcrun stapler validate "$app"
  xcrun stapler validate "$dmg"
  gatekeeper "$app" --type execute
  gatekeeper "$dmg" --type open --context context:primary-signature
}

# A notarization can't be stapled to an archive or a plain program: Macs ask
# Apple for it instead.
agent() {
  local archive=$1 dir
  dir=$(mktemp -d "$RUNNER_TEMP/agent-signing.XXXXXX")
  tar -xzf "$archive" -C "$dir"
  sign "$dir/assimilate-agent"
  verify_programs "$dir/assimilate-agent"
  ditto -c -k --keepParent "$dir/assimilate-agent" "$dir/agent.zip"
  submit "$dir/agent.zip"
  retry codesign --verify --strict --check-notarization -R=notarized --verbose=2 \
    "$dir/assimilate-agent/assimilate-agent" "$dir/assimilate-agent/borg/borg.exe"
  # Without this, macOS' tar adds a ._ file for each extended attribute.
  COPYFILE_DISABLE=1 tar -czf "$archive" -C "$dir" assimilate-agent
  rm -rf "$dir"
}

command=${1:-}
if [ $# -gt 0 ]; then shift; fi
case "$command $#" in
  "check 0") check ;;
  "setup 0") setup ;;
  "cleanup 0") cleanup ;;
  "sign "[1-9]*) sign "$@" ;;
  "notarize-dmg 1") notarize_dmg "$1" ;;
  "verify-app 2") verify_app "$1" "$2" ;;
  "agent 1") agent "$1" ;;
  *)
    sed -n 's/^#     //p' "$0" >&2
    exit 2
    ;;
esac
