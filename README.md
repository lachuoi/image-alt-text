# image-alt-text

Generate **alt text** for an image — the kind you paste into an SNS or
micro-blog post (Mastodon, Bluesky, X, Instagram, blog captions) — using
the [Synthetic.new](https://dev.synthetic.new/docs/api/overview) or
[Google Gemini](https://ai.google.dev/gemini-api/docs) vision API.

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

Two providers, selected with `--provider` (**Synthetic is the default**):

| `--provider` | Default model | Key | Input sent to the API |
|---|---|---|---|
| `synthetic` | `syn:small:vision` | `SYNTHETIC_API_KEY` | base64 `data:` URL (local) / URL (remote) |
| `gemini` | `gemini-3.5-flash-lite` | `GEMINI_API_KEY` | inline base64 bytes (both cases) |

Override the model with `--model <id>`. Gemini's external-URL fetching is
unreliable on current models, so for `gemini` the CLI/component **downloads**
a remote URL (following redirects) and sends inline bytes. Gemini accepts
JPEG / PNG / WebP (GIF / TIFF are rejected with a clear error).

Alt text ends with a friendly attribution note naming the model that wrote it,
e.g. `A rusty brown gear with a large letter R (via Synthetic.new ·
syn:small:vision)`. It reflects the effective model, so a `--model` override
appears there too. **Plain-text CLI output and the `lachuoi:alt-text/alt`
interface (`generate` / `generate-from-url`) both include the note**, so
composed callers get the same text as the CLI. `--json` keeps the fact
separate: `alt` is the bare text and `provider` / `model` are their own fields.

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
export SYNTHETIC_API_KEY=syn_...     # default provider
# export GEMINI_API_KEY=...          # for --provider gemini

# 3. run
wasmtime run \
  -S p3 -S http -S inherit-network=y -S allow-ip-name-lookup=y -S inherit-env=y \
  --dir . \
  target/wasm32-wasip3/release/image_alt_text.wasm sunset.jpg
```

Or, using the bundled helpers:

```sh
SYNTHETIC_API_KEY=syn_... just run sunset.jpg
GEMINI_API_KEY=... just run sunset.jpg --provider gemini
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
    // provider: "synthetic" | "gemini" ("" = synthetic, the default)
    // Both functions return the alt text with the attribution note appended,
    // e.g. "A red mug. (via Synthetic.new · syn:small:vision)".
    generate: async func(
        image: list<u8>, mime: string, provider: string, lang: string, tone: string
    ) -> result<string, error>;
    generate-from-url: async func(
        url: string, provider: string, lang: string, tone: string
    ) -> result<string, error>;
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
    "https://example.com/photo.jpg", "gemini", "en", "concise",
)?;
```

**3. Compose** the caller with this component using [`wac`]:

```sh
wac plug caller.wasm --plug image_alt_text.wasm -o composed.wasm
wasmtime run -S p3 -S http -S inherit-network=y -S allow-ip-name-lookup=y \
  --env GEMINI_API_KEY=$GEMINI_API_KEY composed.wasm https://example.com/photo.jpg gemini
```

(the composed caller takes `<url> [provider]`; pass `--env SYNTHETIC_API_KEY`
when using the default provider.)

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
  -S inherit-env=y \           # pass SYNTHETIC_API_KEY / GEMINI_API_KEY to the guest
  --dir . \                    # preopen the cwd so files can be read
  target/wasm32-wasip3/release/image_alt_text.wasm <image> [options]
```

- **`-S p3`** enables WASI preview 3; **`-S http`** provides the
  `wasi:http@0.3.0` host implementation. Without **both**, linking fails
  (`wasi:http/types@0.3.0 … resource implementation is missing`).
- **`--dir .`** is needed for a file-path argument. WASI has no ambient
  filesystem access. Use `--dir /path/to/images` and a path relative to it,
  or feed bytes on **stdin** (`-`), which needs no `--dir`.
- **`-S inherit-env=y`** forwards `SYNTHETIC_API_KEY` / `GEMINI_API_KEY`;
  alternatively pass `--env SYNTHETIC_API_KEY=…` / `--env GEMINI_API_KEY=…`.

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
(with Synthetic the API fetches the URL; with Gemini the CLI downloads it).

OPTIONS:
  --url <https://…>       Treat the input as a remote image URL
  --provider <name>       `synthetic` (default) or `gemini`
  --model <id>            Override the provider model
                          (synthetic: syn:small:vision,
                           gemini: gemini-3.5-flash-lite)
  --lang <code|auto>      Output language (en, ko, ja, …) or `auto` to follow
                          text in the image. Default: en
  --tone <concise|detailed|playful>
                          Alt-text style. Default: concise
  --max-tokens <n>        Max completion tokens. Default: 2048
  --retries <n>           Extra attempts on transient 5xx/network errors.
                          Default: 3
  --json                  Emit {"alt":..,"provider":..,"model":..,"lang":..}
  -h, --help              Show help
  -V, --version           Show version

ENV:
  SYNTHETIC_API_KEY       Required with --provider synthetic (the default).
  GEMINI_API_KEY          Required with --provider gemini.
  SYNTHETIC_API_URL       Optional Synthetic endpoint override (testing).
  ALT_DEBUG               Print the raw API response and request (debugging).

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

# Google Gemini instead of Synthetic (remote URLs are downloaded first)
image-alt-text photo.png --provider gemini
# A rusty brown gear with a large letter R (via Google Gemini · gemini-3.5-flash-lite)
image-alt-text https://example.com/photo.jpg --provider gemini --json
# {"alt":"…","provider":"gemini","model":"gemini-3.5-flash-lite","lang":"en"}

# stdin + JSON
cat meme.webp | image-alt-text - --json
# {"alt":"A cat sitting in a tiny chair…","provider":"synthetic","model":"syn:small:vision","lang":"en"}
```

Qualities:

- One concise sentence by default; `--tone detailed|playful` for other styles.
- **Default language is English.** `--lang ko|en|ja|…` to force one, or
  `--lang auto` to follow text visible in the image.
- Auto-detects **JPEG / PNG / GIF / WebP / TIFF** from magic bytes and sends
  a `data:` URL — no separate upload step.
- **Two input modes**: local image (file path / stdin, sent as a base64
  `data:` URL) or a remote **`https://` URL**. A URL is recognized
  automatically as the positional argument, or via `--url`. Synthetic lets
  its API fetch the URL; Gemini downloads it (following redirects) first.
- Strips "Photo of…" preambles and wrapping quotes; caps output at 512 chars.
- **Automatic retry** on transient `5xx` / `429` / `408` / network errors
  (up to `--retries`, default 3, with backoff). `4xx` client errors are not
  retried.
- The API key is read only from the environment — never argv, never baked in.

---

## Releases & integrity

Each release ships three GitHub assets, produced by `just release <version>`:

| Asset | Purpose |
|-------|---------|
| `image_alt_text-vX.Y.Z.wasm` | the component |
| `SHA256SUMS` | coreutils format (`sha256sum -c` / `shasum -a 256 -c`) |
| `manifest.json` | machine-readable: sha256, size, exports, host requirements, build provenance |

Verify a download:

```sh
just release-verify image_alt_text-v0.1.2.wasm
# or, by hand:
sha256sum -c SHA256SUMS && wasm-tools validate --features component-model \
  image_alt_text-v0.1.2.wasm
```

**Reproducible builds.** `rust-toolchain.toml` pins the compiler and
`.cargo/rustflags` remaps crate/std/checkout paths out of the wasm, so the
published `sha256` can be reproduced: `git checkout vX.Y.Z && just release X.Y.Z`
should print the same hash (no `dist/` is committed). The manifest's
`requires.wasmtime` (`>=48`) and `flags` (`-S p3 -S http`) tell consumers how to
instantiate the component.

Cut a release:

```sh
# bump `version` in Cargo.toml, commit, then:
just release 0.1.2            # build + verify + stage dist/v0.1.2/ (dry run)
just release 0.1.2 --publish  # tag, push, and `gh release create` the assets
```

---

## How it works

| File | Role |
|------|------|
| `src/lib.rs` | Core (MIME sniffing, provider request/response for Synthetic + Gemini, prompt, parsing, retry) **plus** the wasm guest (`wit_bindgen::generate!`) exporting `wasi:cli/run` + `lachuoi:alt-text/alt`. **32 unit tests.** |
| `src/wasi_http.rs` | One request via `wasi:http/client@0.3.0` (async; body written by a spawned task). |
| `src/bin/cli.rs` | Native CLI for the host (`--features native`): uses `ureq`. Same core. |
| `wit/alt-text.wit` | The `lachuoi:alt-text/alt` interface + world (`include wasi:cli/command@0.3.0; export alt;`). |
| `wit/deps/` | Vendored WASI p3 WIT (`wasi:http@0.3.0`, `wasi:cli@0.3.0`, …) from the `wasip3` crate. |
| `examples/caller/` | A component that imports `alt` and calls it; composed via `wac`. |

Request shape — Synthetic (default), OpenAI-compatible:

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

Request shape — Gemini (`--provider gemini`):

```jsonc
POST https://generativelanguage.googleapis.com/v1beta/models/gemini-3.5-flash-lite:generateContent
x-goog-api-key: $GEMINI_API_KEY
{
  "system_instruction": {"parts": [{"text": "You are a precise accessibility assistant."}]},
  "contents": [{"role": "user", "parts": [
    {"text": "<alt-text prompt>"},
    // local/remote image (bytes downloaded first): raw base64, no "data:" prefix
    {"inline_data": {"mime_type": "image/jpeg", "data": "..."}}
  ]}],
  "generationConfig": {"maxOutputTokens": 2048, "temperature": 0.4}
}
```

Response text is read from `candidates[*].content.parts[*].text` (ignoring
`"thought": true` reasoning parts); `promptFeedback.blockReason` and
`finishReason: "MAX_TOKENS"` are reported as errors.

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
| `GEMINI_API_KEY is not set` | `--provider gemini` needs `export GEMINI_API_KEY=…` and `-S inherit-env=y` (or `--env GEMINI_API_KEY=…`). |
| `image/gif images are not supported by Gemini` | Gemini takes JPEG / PNG / WebP; convert GIF/TIFF (e.g. `magick in.gif out.png`) or use `--provider synthetic`. |
| Gemini `403 PERMISSION_DENIED` on a URL | We avoid `file_data` for this reason: Gemini's transport downloads URLs and sends inline bytes. If you see it, the bytes were not passed (build/use `generate_url_or_bytes`). |
| `downloading …: HTTP 301` | Should not happen (up to 3 redirects are followed); if it does, pass the final `https://` URL directly. |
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
