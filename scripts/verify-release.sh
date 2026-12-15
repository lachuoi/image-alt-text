#!/usr/bin/env bash
# Verify a downloaded release: check the sha256 against SHA256SUMS, confirm it
# is a component exporting the expected interfaces, and report the pinned host.
#
#   scripts/verify-release.sh image_alt_text-v0.1.1.wasm
set -euo pipefail
WASM="${1:?usage: $0 <path/to/asset.wasm>}"
DIR="$(cd "$(dirname "$WASM")" && pwd)"
NAME="$(basename "$WASM")"

[[ -f "$DIR/SHA256SUMS" ]] || { echo "fatal: $DIR/SHA256SUMS missing" >&2; exit 1; }
( cd "$DIR" && sha256sum -c SHA256SUMS )
( cd "$DIR" && shasum -a 256 -c SHA256SUMS >/dev/null 2>&1 || true )  # BSD parity
wasm-tools validate --features component-model "$WASM"
WIT="$(wasm-tools component wit "$WASM")"
grep -q 'wasi:cli/run' <<<"$WIT"        || { echo "fatal: wasi:cli/run missing" >&2; exit 1; }
grep -q 'lachuoi:alt-text/alt' <<<"$WIT" || { echo "fatal: alt interface missing" >&2; exit 1; }
echo "OK: $NAME verified (sha256 matches, component exports present)"
