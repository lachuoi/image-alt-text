# image-alt-text

Generate **alt text** for an image — the kind you paste into an SNS or
micro-blog post (Mastodon, Bluesky, X, Instagram, blog captions) — using
the [Synthetic.new](https://dev.synthetic.new/docs/api/overview) vision API.

It compiles to a **WASI Preview 3 component** (`wasm32-wasip3`) with
[`wit-bindgen`] on the [`wasip3`] bindings crate, and talks HTTPS through
`wasi:http/client@0.3.0` (async). Verified with [`wasmtime`] 48
(`-S p3 -S http`).

That single component exports **two things**:

- **`wasi:cli/run`** — a normal CLI (`wasmtime run image_alt_text.wasm pic.jpg`).
- **`lachuoi:alt-text/alt`** — a reusable interface other components can
  `import` and call directly (`generate`, `generate-from-url`, both `async`),
  no subprocess, no stdin/stdout.

So it's both a command you run *and* a library your other wasm components
compose with (see [Use from another component](#use-from-another-component)).

The model is pinned to **`syn:small:vision`** — fast and cheap, ideal for
short, frequent alt text.

[`wit-bindgen`]: https://github.com/bytecodealliance/wit-bindgen
[`wasip3`]: https://crates.io/crates/wasip3
[`wasmtime`]: https://wasmtime.dev

---

## Quick start

```sh
# 1. build the component (release)
cargo build --lib --release --target wasm32-wasip3
#    → target/wasm32-wasip3/release/image_alt_text.wasm

# 2. set your key (never passed on the command line)
export SYNTHETIC_API_KEY=syn_...

# 3. run
wasmtime run \
  -S p3 -S http -S inherit-network=y -S allow-ip-name-lookup=y -S inherit-env=y \
  --dir . \
  target/wasm32-wasip3/release/image_alt_text.wasm sunset.jpg
```

Or, using the bundled helpers:

```sh
SYNTHETIC_API_KEY=syn_... just run sunset.jpg
SYNTHETIC_API_KEY=syn_... cat meme.webp | just pipe --lang ko
```

---

## Requirements

| Tool | Why | Install |
|------|-----|---------|
| Rust + `wasm32-wasip3` target | compile the component | `rustup target add wasm32-wasip3` |
| [`wasmtime`] 48+ | run the component (`-S p3`) | https://wasmtime.dev |
| `wac` (optional) | compose with other components | `cargo install wac-cli` |
| `just` (optional) | task runner | `cargo install just` |

---

## Build

```sh
cargo build --lib --target wasm32-wasip3           # debug
cargo build --lib --release --target wasm32-wasip3 # release (lto, opt-level=z)
```

The artifact is a **component** (not a core module):

```
target/wasm32-wasip3/release/image_alt_text.wasm   ~400 KB
```

Verify it's a component:

```sh
file target/wasm32-wasip3/release/image_alt_text.wasm
# → WebAssembly (wasm) binary version 0x1000d (component)

# Shows both exports: wasi:cli/run@0.3.0 + lachuoi:alt-text/alt@0.1.0
wasm-tools component wit target/wasm32-wasip3/release/image_alt_text.wasm | grep export
```

---

## Use from another component

Because the component exports `lachuoi:alt-text/alt`, another wasm component
can import and call it directly — true component-to-component linking, no
subprocess.

**1. The interface** (`wit/alt-text.wit`):

```wit
package lachuoi:alt-text@0.1.0;

interface alt {
    variant error {
        empty-image,
        unsupported-format,
        too-large,
        request-failed(string),
        no-content(string),
    }
    generate: async func(image: list<u8>, mime: string, lang: string, tone: string)
        -> result<string, error>;
    generate-from-url: async func(url: string, lang: string, tone: string)
        -> result<string, error>;
}
```

**2. In a caller component's world**, import it:

```wit
world caller {
    import lachuoi:alt-text/alt@0.1.0;   // ← provided by this component
    export wasi:cli/run@0.3.0;
}
```

```rust
let alt = bindings::lachuoi::alt_text::alt::generate_from_url(
    "https://example.com/photo.jpg", "en", "concise",
)?;
```

**3. Compose** the caller with this component using [`wac`]:

```sh
wac plug caller.wasm --plug image_alt_text.wasm -o composed.wasm
wasmtime run -S p3 -S http -S inherit-network=y -S allow-ip-name-lookup=y \
  --env SYNTHETIC_API_KEY=$SYNTHETIC_API_KEY composed.wasm https://example.com/photo.jpg
```

A complete, working caller lives in [`examples/caller/`](examples/caller/);
run the whole flow with:

```sh
just demo-compose
# → CALLER: alt = A rusty brown gear with a large dark gray letter R …
```

[`wac`]: https://github.com/bytecodealliance/wac

---

## Run

The runner needs these wasmtime flags:

```sh
wasmtime run \
  -S p3 \                      # enable WASI preview 3 (wasi:http@0.3.0)
  -S http \                    # enable outbound HTTPS (wasi:http)
  -S inherit-network=y \       # let the guest dial the network
  -S allow-ip-name-lookup=y \  # DNS resolution
  -S inherit-env=y \           # pass SYNTHETIC_API_KEY to the guest
  --dir . \                    # preopen the cwd so files can be read
  target/wasm32-wasip3/release/image_alt_text.wasm <image> [options]
```

- **`-S p3`** enables WASI preview 3; **`-S http`** provides the
  `wasi:http@0.3.0` host implementation. Without **both**, linking fails
  (`wasi:http/types@0.3.0 … resource implementation is missing`).
- **`--dir .`** is needed for a file-path argument. WASI has no ambient
  filesystem access. Use `--dir /path/to/images` and a path relative to it,
  or feed bytes on **stdin** (`-`), which needs no `--dir`.
- **`-S inherit-env=y`** forwards `SYNTHETIC_API_KEY`; alternatively pass
  `--env SYNTHETIC_API_KEY=…` to wasmtime.

### Via `just`

```sh
just run pic.jpg                         # debug build + run
just run pic.jpg --lang ko --tone detailed
just run-release pic.jpg --json
cat pic.jpg | just pipe --lang en
```

### Via `cargo run`

`cargo run` builds the host binary; use `just run` (or the explicit
`wasmtime run -S p3 …` command) to run the wasm component.

---

## Usage

```text
image-alt-text <image-or-url> [options]
cat pic.jpg | image-alt-text - [options]

<image-or-url> is a local path, `-` for stdin, or an `http(s)://` URL
(the URL form has the API fetch the image directly — no download).

OPTIONS:
  --url <https://…>       Treat the input as a remote image URL
  --lang <code|auto>      Output language (en, ko, ja, …) or `auto` to follow
                          text in the image. Default: en
  --tone <concise|detailed|playful>
                          Alt-text style. Default: concise
  --max-tokens <n>        Max completion tokens. Default: 2048
  --retries <n>           Extra attempts on transient 5xx/network errors.
                          Default: 3
  --json                  Emit {"alt":..,"model":..,"lang":..}
  -h, --help              Show help
  -V, --version           Show version

ENV:
  SYNTHETIC_API_KEY       Required. Your Synthetic.new API key.
  SYNTHETIC_API_URL       Optional endpoint override (testing).
  ALT_DEBUG               Print the raw API response (debugging).

Flags accept both `--flag value` and `--flag=value`.
```

### Examples

```sh
# Local file (default output is English)
image-alt-text sunset.jpg
# A golden sunset over calm water, silhouetted hills in the distance.

# Remote image — the API fetches the URL itself
image-alt-text https://example.com/photo.jpg
image-alt-text --url https://example.com/photo.jpg

# Other language / style
image-alt-text photo.png --lang ko --tone detailed
# 붉은 노을이 지는 해변에서 사람들이 산책하는 모습...

# stdin + JSON
cat meme.webp | image-alt-text - --json
# {"alt":"A cat sitting in a tiny chair…","model":"syn:small:vision","lang":"en"}
```

Qualities:

- One concise sentence by default; `--tone detailed|playful` for other styles.
- **Default language is English.** `--lang ko|en|ja|…` to force one, or
  `--lang auto` to follow text visible in the image.
- Auto-detects **JPEG / PNG / GIF / WebP / TIFF** from magic bytes and sends
  a `data:` URL — no separate upload step.
- **Two input modes**: local image (file path / stdin, sent as a base64
  `data:` URL) or a remote **`https://` URL** (the API fetches it). A URL is
  recognized automatically as the positional argument, or via `--url`.
- Strips "Photo of…" preambles and wrapping quotes; caps output at 512 chars.
- **Automatic retry** on transient `5xx` / `429` / `408` / network errors
  (up to `--retries`, default 3, with backoff). `4xx` client errors are not
  retried.
- The API key is read only from the environment — never argv, never baked in.

---

## How it works

| File | Role |
|------|------|
| `src/lib.rs` | Core (MIME sniffing, `data:`/URL building, prompt, parsing, retry) **plus** the wasm guest (`wit_bindgen::generate!`) exporting `wasi:cli/run` + `lachuoi:alt-text/alt`. **18 unit tests.** |
| `src/wasi_http.rs` | One request via `wasi:http/client@0.3.0` (async; body written by a spawned task). |
| `src/bin/cli.rs` | Native CLI for the host (`--features native`): uses `ureq`. Same core. |
| `wit/alt-text.wit` | The `lachuoi:alt-text/alt` interface + world (`include wasi:cli/command@0.3.0; export alt;`). |
| `wit/deps/` | Vendored WASI p3 WIT (`wasi:http@0.3.0`, `wasi:cli@0.3.0`, …) from the `wasip3` crate. |
| `examples/caller/` | A component that imports `alt` and calls it; composed via `wac`. |

Request shape (OpenAI-compatible):

```jsonc
POST https://api.synthetic.new/openai/v1/chat/completions
Authorization: Bearer $SYNTHETIC_API_KEY
{
  "model": "syn:small:vision",
  "max_tokens": 2048,
  "messages": [
    {"role": "system", "content": "You are a precise accessibility assistant."},
    {"role": "user", "content": [
      {"type": "text", "text": "<alt-text prompt>"},
      // local image:   "url": "data:image/jpeg;base64,..."
      // remote image:  "url": "https://example.com/photo.jpg"
      {"type": "image_url", "image_url": {"url": "<data: or https:>"}}
    ]}
  ]
}
```

> `syn:small:vision` resolves to a **reasoning** model. It spends part of
> the token budget on hidden `reasoning` before writing `content`, so
> `max_tokens` needs headroom (default 2048). Too-small values truncate the
> answer to empty — the tool will tell you to raise `--max-tokens` if it sees
> `finish_reason: "length"`.

### Native testing path

The core is transport-agnostic. `src/bin/cli.rs` builds a native binary that
uses blocking `ureq`, so `cargo test --lib` (the core tests) and local runs
work without a wasm runtime:

```sh
cargo build --bin image-alt-text --features native --target x86_64-unknown-linux-gnu
```

---

## Tests

```sh
just test            # == cargo test --lib
```

Covers: RFC 4648 base64 vectors, MIME magic-byte detection, JSON/content
parsing with escape + surrogate decoding, preamble/quote stripping,
length-bounded truncation, chunked HTTP decoding, non-2xx rejection, and
request-body construction.

---

## Troubleshooting

| Symptom | Fix |
|---------|-----|
| `wasi:http/types@0.3.0 … resource implementation is missing` | You forgot `-S p3` ([`-S http`] alone isn't enough for p3), or the `wasip3` crate version doesn't match wasmtime. Use `wasip3 = "0.9"` (→ `wasi:http@0.3.0`) with wasmtime 48. |
| `request hangs` (POST) | The p3 request body backpressures until `client.send` drains it — write the body in a **spawned task** (already done in `src/wasi_http.rs`; needs the `async-spawn` feature). |
| `opening …: No such file or directory` | Add `--dir .` (or `--dir <image dir>`), or pipe the bytes on stdin. |
| `connection refused` / DNS | Add `-S p3 -S http -S inherit-network=y -S allow-ip-name-lookup=y`. |
| `SYNTHETIC_API_KEY is not set` | `export SYNTHETIC_API_KEY=…` **and** `-S inherit-env=y` (or `--env SYNTHETIC_API_KEY=…`). |
| `HTTP … failed with status 401` | Bad/missing key. |
| `HTTP … failed with status 400: Failed to download file: 404/400 …` | The API couldn't fetch your **URL** (wrong link, or a host that blocks bots like some Wikimedia thumb sizes). Use a direct image URL or download it locally. |
| `500 … media fetch … r2.cloudflarestorage.com … timed out` | Upstream flake: Synthetic re-uploads your image to R2 and occasionally can't fetch it back in time. **Retried automatically** (5xx); if it still fails, retry later or downscale the image. |
| `model ran out of tokens before producing alt text` | Reasoning model truncated. Raise `--max-tokens` (e.g. `4096`). |
| `--lang=ko: unknown option` (old builds) | Rebuild; current versions accept both `--lang ko` and `--lang=ko`. |
| `could not find assistant content` (old builds) | Was the truncated-reasoning bug; current versions raise `--max-tokens` and report truncation clearly. Set `ALT_DEBUG=1` to see the raw response. |
| `unsupported image format` | Only JPEG, PNG, GIF, WebP, TIFF are supported. |
| Retrying a URL: `4xx` is **not** retried | Only `5xx`/`429`/`408` and network errors retry. A `400` means the request/URL is bad. |
| Composed caller: `cannot block a synchronous task before returning` | A sync `alt` export can't `block_on` inside another component's async call. The `alt` functions are `async func` — call them with `.await`. |

[`-S http`]: https://docs.wasmtime.dev

---

## License

MIT OR Apache-2.0
