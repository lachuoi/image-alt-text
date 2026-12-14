# image-alt-text — SNS/micro-blog alt text from an image (WASI p2 component)
#
# Run `just` (or `just help`) to list tasks.

default: help

# List available tasks
help:
    @just --list

# ---------------------------------------------------------------------------
# Build
# ---------------------------------------------------------------------------

# Host-side unit tests (no wasm runtime needed)
test:
    cargo test --lib --target x86_64-unknown-linux-gnu

# Build the WebAssembly component (debug) → target/wasm32-wasip2/debug/
build:
    cargo component build --target wasm32-wasip2

# Build the WebAssembly component (release) → target/wasm32-wasip2/release/
build-release:
    cargo component build --release --target wasm32-wasip2

# ---------------------------------------------------------------------------
# Run (wasmtime with outbound HTTPS enabled)
# ---------------------------------------------------------------------------

# wasmtime flags: outbound HTTPS + DNS + the cwd preopened.
wasmtime_flags := "-S http -S inherit-network=y -S allow-ip-name-lookup=y --dir ."

# Run the debug component:  just run <image> [--lang ko --tone detailed]
run image *flags: build
    @wasmtime run {{wasmtime_flags}} \
      --env "SYNTHETIC_API_KEY=${SYNTHETIC_API_KEY:-$(micra api-key 2>/dev/null | sed -n 's/^SYNTHETIC_API_KEY=//p')}" \
      ./target/wasm32-wasip2/debug/image-alt-text.wasm {{image}} {{flags}}

# Run the release component:  just run-release <image> [--json]
run-release image *flags: build-release
    @wasmtime run {{wasmtime_flags}} \
      --env "SYNTHETIC_API_KEY=${SYNTHETIC_API_KEY:-$(micra api-key 2>/dev/null | sed -n 's/^SYNTHETIC_API_KEY=//p')}" \
      ./target/wasm32-wasip2/release/image-alt-text.wasm {{image}} {{flags}}

# Alt text from stdin:  cat pic.jpg | just pipe --lang ko
pipe *flags: build
    @wasmtime run -S http -S inherit-network=y -S allow-ip-name-lookup=y \
      --env "SYNTHETIC_API_KEY=${SYNTHETIC_API_KEY:-$(micra api-key 2>/dev/null | sed -n 's/^SYNTHETIC_API_KEY=//p')}" \
      ./target/wasm32-wasip2/debug/image-alt-text.wasm - {{flags}}

# ---------------------------------------------------------------------------
# Misc
# ---------------------------------------------------------------------------

# Show the component's WIT world (imports/exports)
inspect: build
    @wasm-tools component wit ./target/wasm32-wasip2/debug/image-alt-text.wasm

# Remove build artifacts
clean:
    cargo clean
