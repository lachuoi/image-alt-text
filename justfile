# image-alt-text — SNS/micro-blog alt text (WASI component: CLI + library export)
#
# Run `just` (or `just help`) to list tasks.

default: help

help:
    @just --list

# Host-side unit tests (no wasm runtime needed)
test:
    cargo test --lib --target x86_64-unknown-linux-gnu

# Build the WASI component (debug) → target/wasm32-wasip2/debug/image_alt_text.wasm
build:
    cargo component build --target wasm32-wasip2

# Build the WASI component (release)
build-release:
    cargo component build --release --target wasm32-wasip2

# Build the native CLI (host)
build-native:
    cargo build --bin image-alt-text --features native --target x86_64-unknown-linux-gnu

# wasmtime flags: outbound HTTPS + DNS + the cwd preopened.
wasmtime_flags := "-S http -S inherit-network=y -S allow-ip-name-lookup=y --dir ."
wasm := "./target/wasm32-wasip2/debug/image_alt_text.wasm"

# Run the CLI component:  just run <image-or-url> [--lang ko]
run image *flags: build
    @wasmtime run {{wasmtime_flags}} \
      --env "SYNTHETIC_API_KEY=${SYNTHETIC_API_KEY:-$(micra api-key 2>/dev/null | sed -n 's/^SYNTHETIC_API_KEY=//p')}" \
      {{wasm}} {{image}} {{flags}}

# Alt text from stdin:  cat pic.jpg | just pipe --lang ko
pipe *flags: build
    @wasmtime run -S http -S inherit-network=y -S allow-ip-name-lookup=y \
      --env "SYNTHETIC_API_KEY=${SYNTHETIC_API_KEY:-$(micra api-key 2>/dev/null | sed -n 's/^SYNTHETIC_API_KEY=//p')}" \
      {{wasm}} - {{flags}}

# Show the component's exported world (CLI + alt interface)
inspect: build
    @wasm-tools component wit {{wasm}} | grep -E 'world|export|import'

# Prove component-to-component: compose examples/caller with this lib and run it.
demo-compose: build
    cd examples/caller && cargo component build --target wasm32-wasip2
    wac plug examples/caller/target/wasm32-wasip2/debug/caller.wasm \
      --plug {{wasm}} -o examples/caller/composed.wasm
    @wasmtime run -S http -S inherit-network=y -S allow-ip-name-lookup=y \
      --env "SYNTHETIC_API_KEY=${SYNTHETIC_API_KEY:-$(micra api-key 2>/dev/null | sed -n 's/^SYNTHETIC_API_KEY=//p')}" \
      examples/caller/composed.wasm "https://www.rust-lang.org/logos/rust-logo-512x512.png"

clean:
    cargo clean
