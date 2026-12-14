// Copyright 2026 Seungjin Kim
//
// Generate SNS / micro-blog alt text from an image via the Synthetic.new
// vision API (`syn:small:vision`). Built as a WASI component with
// `cargo component build` and run with wasmtime.

#[cfg(target_arch = "wasm32")]
mod wasi_http;

use std::io::Read;

use anyhow::{anyhow, Result};
#[cfg(target_arch = "wasm32")]
use wasi as bindings;

use image_alt_text::{ensure_success, generate, json_string, Options, API_URL, DEFAULT_MODEL};

fn main() -> Result<()> {
    if let Err(e) = run() {
        eprintln!("image-alt-text: {e:#}");
        std::process::exit(1);
    }
    Ok(())
}

fn run() -> Result<()> {
    let mut input: Option<String> = None;
    let mut opts = Options::default();
    let mut json = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        // Accept both `--flag value` and `--flag=value`.
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (arg.as_str(), None),
        };
        // Fetch a value from `inline` if present, else the next argument.
        let mut take = |flag: &str| -> Result<String, anyhow::Error> {
            match &inline {
                Some(v) => Ok(v.clone()),
                None => args.next().ok_or_else(|| anyhow!("{flag} needs a value")),
            }
        };
        match flag {
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("image-alt-text {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--json" => json = true,
            "--url" => {
                if input.is_some() {
                    return Err(anyhow!("give either a URL or an image path, not both"));
                }
                input = Some(take("--url")?);
            }
            "--lang" => opts.lang = take("--lang")?,
            "--tone" => opts.tone = take("--tone")?,
            "--max-tokens" => {
                opts.max_tokens = take("--max-tokens")?
                    .parse()
                    .map_err(|_| anyhow!("--max-tokens expects a number"))?;
            }
            "--retries" => {
                opts.retries = take("--retries")?
                    .parse()
                    .map_err(|_| anyhow!("--retries expects a number"))?;
            }
            s if s.starts_with("--") => return Err(anyhow!("unknown option: {s}")),
            s => {
                if input.is_some() {
                    return Err(anyhow!("unexpected extra argument: {s}"));
                }
                input = Some(s.to_string());
            }
        }
    }
    let input = input.ok_or_else(|| anyhow!("missing image path (use '-' for stdin)"))?;

    let api_key = std::env::var("SYNTHETIC_API_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty())
        .ok_or_else(|| anyhow!("SYNTHETIC_API_KEY is not set"))?;
    let url = std::env::var("SYNTHETIC_API_URL").unwrap_or_else(|_| API_URL.to_string());

    let lowered = input.to_ascii_lowercase();
    let alt = if lowered.starts_with("http://") || lowered.starts_with("https://") {
        // Remote image: the API fetches the URL itself.
        image_alt_text::generate_url(&input, &opts, |_model, body| {
            request_blocking(&url, &api_key, body)
        })
    } else {
        let bytes = read_image(&input)?;
        generate(&bytes, &opts, |_model, body| {
            request_blocking(&url, &api_key, body)
        })
    }
    .map_err(|e| anyhow!("{e}"))?;

    if json {
        println!(
            "{{\"alt\":{},\"model\":{},\"lang\":{}}}",
            json_string(&alt),
            json_string(DEFAULT_MODEL),
            json_string(&opts.lang)
        );
    } else {
        println!("{alt}");
    }
    Ok(())
}

fn read_image(path: &str) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    if path == "-" {
        std::io::stdin()
            .read_to_end(&mut buf)
            .map_err(|e| anyhow!("reading stdin: {e}"))?;
    } else {
        let mut f = std::fs::File::open(path).map_err(|e| anyhow!("opening {path}: {e}"))?;
        f.read_to_end(&mut buf)
            .map_err(|e| anyhow!("reading {path}: {e}"))?;
    }
    Ok(buf)
}

/// Perform the POST synchronously. On wasm this drives the async wasi:http
/// client; on the host it uses the blocking `ureq` client so the same code
/// path is testable without a wasm runtime.
#[cfg(target_arch = "wasm32")]
fn request_blocking(url: &str, api_key: &str, body: &str) -> std::result::Result<String, String> {
    let headers = vec![
        ("Authorization".to_string(), format!("Bearer {api_key}").into_bytes()),
        ("Content-Type".to_string(), b"application/json".to_vec()),
        ("Accept".to_string(), b"application/json".to_vec()),
    ];
    let resp = futures::executor::block_on(wasi_http::http_request(
        bindings::http::types::Method::Post,
        url,
        headers,
        Some(body.as_bytes().to_vec()),
    ))
    // wasi_http rejects non-2xx with a "... failed with status NNN ..." message
    // (a real HTTP error, already classified by `is_retryable`); anything else
    // is a transport/network failure and is retryable.
    .map_err(|e| {
        let msg = format!("{e:#}");
        if msg.contains("failed with status") {
            msg
        } else {
            format!("[retryable-network] {msg}")
        }
    })?;
    let text = String::from_utf8(resp).map_err(|_| "response was not UTF-8".to_string())?;
    Ok(text)
}

#[cfg(not(target_arch = "wasm32"))]
fn request_blocking(url: &str, api_key: &str, body: &str) -> std::result::Result<String, String> {
    let resp = ureq::post(url)
        .set("Authorization", &format!("Bearer {api_key}"))
        .set("Content-Type", "application/json")
        .set("Accept", "application/json")
        .send_string(body);
    let (status, text) = match resp {
        Ok(r) => {
            let status = r.status();
            let text = r.into_string().map_err(|e| format!("reading body: {e}"))?;
            (status, text)
        }
        Err(ureq::Error::Status(code, r)) => (code, r.into_string().unwrap_or_default()),
        Err(e) => return Err(format!("[retryable-network] request failed: {e}")),
    };
    ensure_success(status, &text)?;
    Ok(text)
}

const HELP: &str = "image-alt-text — SNS/micro-blog alt text from an image

USAGE:
    image-alt-text <image-or-url> [options]
    cat pic.jpg | image-alt-text - [options]

    <image-or-url> is a local path, `-` for stdin, or an `http(s)://` URL
    (the URL form has the API fetch the image directly).

OPTIONS:
    --url <https://…>    Treat the input as a remote image URL
    --lang <code|auto>   Output language (en, ko, ja, …) or `auto` to follow
                         text in the image. Default: en
    --tone <concise|detailed|playful>
                         Alt-text style. Default: concise
    --max-tokens <n>     Max completion tokens. Default: 2048
    --retries <n>        Extra attempts on transient 5xx/network errors.
                         Default: 3
    --json               Emit {\"alt\":..,\"model\":..,\"lang\":..}
    -h, --help           Show this help
    -V, --version        Show version

    Flags accept both `--flag value` and `--flag=value`.

ENV:
    SYNTHETIC_API_KEY    Required. Your Synthetic.new API key.
    SYNTHETIC_API_URL    Optional endpoint override (testing).
    ALT_DEBUG            Print the raw API response (debugging).

Model: syn:small:vision";
