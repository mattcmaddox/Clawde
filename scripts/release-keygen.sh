#!/usr/bin/env bash
# Generate an Ed25519 release signing key pair.
#
# Usage: scripts/release-keygen.sh [output-key-path]
# Default output: .local/release-signing-key.pem (gitignored, mode 0600)
#
# The private key signs SHA256SUMS via scripts/build.sh package/release.
# Put the printed public key hex into RELEASE_SIGNING_PUBLIC_KEYS in
# src-rust/crates/cli/src/upgrade.rs before building the release that uses it.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
OUT="${1:-$REPO_ROOT/.local/release-signing-key.pem}"

command -v openssl >/dev/null 2>&1 || {
    echo "error: openssl is required to generate a release signing key" >&2
    exit 1
}
if [[ -e "$OUT" ]]; then
    echo "error: refusing to overwrite existing key at $OUT" >&2
    exit 1
fi

mkdir -p "$(dirname "$OUT")"
(
    umask 077
    openssl genpkey -algorithm ED25519 -out "$OUT"
)
chmod 600 "$OUT"

PUB_HEX="$(
    openssl pkey -in "$OUT" -pubout -outform DER 2>/dev/null \
        | tail -c 32 \
        | od -An -tx1 \
        | tr -d ' \n'
)"

echo "Private key written to $OUT (mode 0600, keep secret)"
echo "Public key hex: $PUB_HEX"
echo "Add this hex to RELEASE_SIGNING_PUBLIC_KEYS in src-rust/crates/cli/src/upgrade.rs."
echo "For the manual GitHub release workflow, store the full PEM contents as the repository secret CLAWDE_RELEASE_SIGNING_KEY."
