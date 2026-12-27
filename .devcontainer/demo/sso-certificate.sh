#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# SPDX-FileCopyrightText: 2026 Alexander Mohr

# Makes the certificate of the sign-in provider the end-to-end tests use
# (docker-compose.sso.yml), and the authority that signs it. Only the test
# server trusts that authority, and its key is deleted right away, so nothing
# else can be signed with it.
#
# Usage: sso-certificate.sh [directory]   (default: sso-certs next to this file)
set -eu

DIR="${1:-$(dirname "$0")/sso-certs}"
DAYS=30

mkdir -p "$DIR"
trap 'rm -f "$DIR/ca.key" "$DIR/provider.csr"' EXIT

openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -noenc \
    -days "$DAYS" -subj "/CN=Assimilate end-to-end tests" \
    -addext "basicConstraints=critical,CA:TRUE" \
    -addext "keyUsage=critical,keyCertSign" \
    -keyout "$DIR/ca.key" -out "$DIR/ca.pem"

openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -noenc \
    -subj "/CN=sso-provider" -keyout "$DIR/provider.key" -out "$DIR/provider.csr"

openssl x509 -req -in "$DIR/provider.csr" -CA "$DIR/ca.pem" -CAkey "$DIR/ca.key" \
    -days "$DAYS" -out "$DIR/provider.pem" -extfile /dev/stdin <<EXTENSIONS
basicConstraints = critical, CA:FALSE
extendedKeyUsage = serverAuth
subjectAltName = DNS:sso-provider, DNS:localhost
EXTENSIONS
