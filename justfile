# image-alt-text — SNS/micro-blog alt text (WASI p3 component: CLI + library export)
#
# Run `just` (or `just help`) to list tasks.

default: help
help:
    @just --list

# wasmtime flags for WASI preview 3 + outbound HTTPS + cwd preopened.
wt := "-S p3 -S http -S inherit-network=y -S allow-ip-name-lookup=y --dir ."
wasm := "./target/wasm32-wasip3/debug/image_alt_text.wasm"

# Host-side unit tests (no wasm runtime needed)
test:
    cargo test --lib --target x86_64-unknown-linux-gnu

# Build the WASI p3 component (debug)
build:
    cargo build --lib --target wasm32-wasip3

# Build the WASI p3 component (release)
build-release:
    cargo build --lib --release --target wasm32-wasip3

# Build the native CLI (host)
build-native:
    cargo build --bin image-alt-text --features native --target x86_64-unknown-linux-gnu

# Run the CLI component:  just run <image-or-url> [--provider gemini] [--lang ko]
run image *flags: build
    @wasmtime run {{wt}} \
      --env "SYNTHETIC_API_KEY=${SYNTHETIC_API_KEY:-$(micra api-key 2>/dev/null | sed -n 's/^SYNTHETIC_API_KEY=//p')}" \
      --env "GEMINI_API_KEY=${GEMINI_API_KEY:-$(micra api-key 2>/dev/null | sed -n 's/^GEMINI_API_KEY=//p')}" \
      {{wasm}} {{image}} {{flags}}

# Alt text from stdin:  cat pic.jpg | just pipe --provider gemini --lang ko
pipe *flags: build
    @wasmtime run -S p3 -S http -S inherit-network=y -S allow-ip-name-lookup=y \
      --env "SYNTHETIC_API_KEY=${SYNTHETIC_API_KEY:-$(micra api-key 2>/dev/null | sed -n 's/^SYNTHETIC_API_KEY=//p')}" \
      --env "GEMINI_API_KEY=${GEMINI_API_KEY:-$(micra api-key 2>/dev/null | sed -n 's/^GEMINI_API_KEY=//p')}" \
      {{wasm}} - {{flags}}

# Show the component's exported world (CLI + alt interface)
inspect: build
    @wasm-tools component wit {{wasm}} | grep -E 'world|export|import'

# Prove component-to-component: compose examples/caller with this lib and run it.
demo-compose: build
    cd examples/caller && cargo build --lib --target wasm32-wasip3
    wac plug examples/caller/target/wasm32-wasip3/debug/caller.wasm \
      --plug {{wasm}} -o examples/caller/composed.wasm
    @wasmtime run {{wt}} \
      --env "SYNTHETIC_API_KEY=${SYNTHETIC_API_KEY:-$(micra api-key 2>/dev/null | sed -n 's/^SYNTHETIC_API_KEY=//p')}" \
      --env "GEMINI_API_KEY=${GEMINI_API_KEY:-$(micra api-key 2>/dev/null | sed -n 's/^GEMINI_API_KEY=//p')}" \
      examples/caller/composed.wasm "https://www.rust-lang.org/logos/rust-logo-512x512.png"

# Cut a release: build reproducibly, write dist/<tag>/{asset,SHA256SUMS,manifest.json}.
#   just release 0.1.1            # dry run (local)
#   just release 0.1.1 --publish  # tag + push + gh release create
release version *flags:
    ./scripts/release.sh {{version}} {{flags}}

# Verify a downloaded release asset (sha256 + component exports).
release-verify asset:
    ./scripts/verify-release.sh {{asset}}

clean:
    cargo clean
