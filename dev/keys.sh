#!/usr/bin/env bash
# Generate a development Ed25519 keypair in dev/keys/ (private key is gitignored).
# Uses OpenSSL from the dev PostGIS container: macOS LibreSSL cannot generate Ed25519.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p keys
if [[ -f keys/dev-ed25519.pem ]]; then echo "keys/dev-ed25519.pem exists; leaving it"; exit 0; fi
docker compose exec -T postgis openssl genpkey -algorithm ed25519 > keys/dev-ed25519.pem
docker compose exec -T postgis sh -c 'openssl pkey -pubout' < keys/dev-ed25519.pem > keys/dev-ed25519.pub.pem
chmod 600 keys/dev-ed25519.pem
echo "wrote dev/keys/dev-ed25519.pem (private) and dev/keys/dev-ed25519.pub.pem"
