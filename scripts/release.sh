#!/usr/bin/env bash
# Cut a release: build the component reproducibly, write SHA256SUMS plus a
# machine-readable manifest.json, and (unless --no-publish) create the GitHub
# release with all three assets.
#
#   scripts/release.sh 0.1.1           # build + verify + print/locally stage
#   scripts/release.sh 0.1.1 --publish # also `gh release create`
#
# Requires: cargo, wasm-tools, jq, sha256sum, git (and `gh` for --publish).
set -euo pipefail
cd "${REPO_ROOT:-$(git rev-parse --show-toplevel)}"

VERSION="${1:-}"
PUBLISH=0
[[ "${2:-}" == "--publish" ]] && PUBLISH=1
if [[ -z "$VERSION" ]]; then
  echo "usage: $0 <version> [--publish]   e.g. $0 0.1.1" >&2
  exit 2
fi
TAG="v$VERSION"
TARGET="wasm32-wasip3"
WASM="target/$TARGET/release/image_alt_text.wasm"
ASSET="image_alt_text-$TAG.wasm"
OUT="dist/$TAG"

# --- precondition checks ----------------------------------------------------
[[ "$(git cat-file -t "$TAG" 2>/dev/null || true)" == "" ]] \
  || { echo "fatal: tag $TAG already exists" >&2; exit 1; }
if [[ "${RELEASE_ALLOW_DIRTY:-0}" != "1" ]] && [[ -n "$(git status --porcelain)" ]]; then
  echo "fatal: working tree is dirty; commit first (or set RELEASE_ALLOW_DIRTY=1)" >&2
  exit 1
fi
grep -qE "^version = \"$VERSION\"$" Cargo.toml \
  || { echo "fatal: Cargo.toml version is not $VERSION" >&2; exit 1; }

# --- reproducible build -----------------------------------------------------
export IMAGE_ALT_TEXT_REPRO_CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export IMAGE_ALT_TEXT_REPRO_RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export IMAGE_ALT_TEXT_REPRO_PWD="$PWD"
mapfile -t REMAP < .cargo/rustflags
export RUSTFLAGS="${REMAP[*]}"
echo ">> building $TAG with rustc $(rustc --version | awk '{print $2}')"
cargo build --lib --release --target "$TARGET" --quiet
rm -rf "$OUT" && mkdir -p "$OUT"
cp "$WASM" "$OUT/$ASSET"

# --- verify -----------------------------------------------------------------
wasm-tools validate --features component-model "$OUT/$ASSET"
SMOKE="$(mktemp)"; trap 'rm -f "$SMOKE"' EXIT
wasm-tools component wit "$OUT/$ASSET" > "$SMOKE"
grep -q 'wasi:cli/run' "$SMOKE" && grep -q 'lachuoi:alt-text/alt' "$SMOKE" \
  || { echo "fatal: expected exports missing from $ASSET" >&2; exit 1; }

SHA="$(sha256sum "$OUT/$ASSET" | cut -d' ' -f1)"
SIZE="$(stat -c '%s' "$OUT/$ASSET")"
( cd "$OUT" && sha256sum "$ASSET" > SHA256SUMS && sha256sum -c SHA256SUMS )

# --- manifest ---------------------------------------------------------------
RUSTC="$(rustc --version --verbose | awk '/^release:/{r=$2} /^commit-hash:/{c=$2} END{print r" ("substr(c,1,9)")"}')"
jq -n \
  --arg version "$VERSION" \
  --arg tag "$TAG" \
  --arg asset "$ASSET" \
  --arg sha "$SHA" \
  --argjson size "$SIZE" \
  --arg target "$TARGET" \
  --arg rustc "$RUSTC" \
  --arg commit "$(git rev-parse HEAD)" \
  --arg created "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
  '{
    schema: 1,
    name: "lachuoi:alt-text",
    version: $version,
    created: $created,
    artifact: {
      asset: $asset, sha256: $sha, size: $size,
      kind: "component", target: $target, wasi: "p3"
    },
    exports: ["wasi:cli/run@0.3.0", "lachuoi:alt-text/alt@0.1.0"],
    requires: { wasmtime: ">=48", flags: ["-S p3", "-S http"] },
    build: {
      profile: "release", rustc: $rustc, lock: "Cargo.lock",
      source: ("git+https://github.com/lachuoi/image-alt-text@" + $tag),
      commit: $commit,
      reproducible: "rust-toolchain.toml + .cargo/rustflags (path-remapped)"
    }
  }' > "$OUT/manifest.json"

echo ">> $OUT/$ASSET"
echo "   sha256 $SHA  ($SIZE bytes)"

if [[ "$PUBLISH" == "1" ]]; then
  git commit --allow-empty -m "release: $TAG" -q
  git tag -a "$TAG" -m "$TAG"
  git push origin "HEAD:main" "$TAG"
  gh release create "$TAG" \
    --title "$TAG" --generate-notes \
    "$OUT/$ASSET" "$OUT/SHA256SUMS" "$OUT/manifest.json"
  echo ">> published $TAG"
else
  echo ">> dry run. Reproduce this checksum elsewhere with:"
  echo "     git checkout $TAG && scripts/release.sh $VERSION"
  echo "   publish with: scripts/release.sh $VERSION --publish"
fi
