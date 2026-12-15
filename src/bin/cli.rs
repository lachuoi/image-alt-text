// Copyright 2026 Seungjin Kim
//
// Generate SNS / micro-blog alt text from an image via the Synthetic.new or
// Google Gemini vision API. Built as a WASI component with
// `cargo component build` and run with wasmtime.

use std::io::Read;

use anyhow::{anyhow, Result};

use image_alt_text::{
    api_key_env_var, ensure_success, generate, generate_url_or_bytes, json_string,
    request_headers, request_url, Options, Provider,
};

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
            "--provider" => {
                opts.provider = take("--provider")?.parse::<Provider>().map_err(|e| anyhow!(e))?
            }
            "--model" => opts.model = take("--model")?,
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

    let key_var = api_key_env_var(opts.provider);
    let api_key = std::env::var(key_var)
        .ok()
        .filter(|k| !k.trim().is_empty())
        .ok_or_else(|| anyhow!("{key_var} is not set"))?;
    // `SYNTHETIC_API_URL` (historical endpoint override for testing) wins
    // over the built-in Synthetic URL.
    let endpoint = match (opts.provider, std::env::var("SYNTHETIC_API_URL")) {
        (Provider::Synthetic, Ok(base)) => base,
        _ => request_url(&opts),
    };
    let mut headers = request_headers(&opts, &api_key);
    if opts.provider == Provider::Synthetic {
        headers.push(("Accept".to_string(), "application/json".to_string()));
    }

    let mut post = |_href: &str, body: &str| request_blocking(&endpoint, &headers, body);
    let lowered = input.to_ascii_lowercase();
    let alt = if lowered.starts_with("http://") || lowered.starts_with("https://") {
        if opts.provider == Provider::Synthetic {
            // Remote image: Synthetic fetches the URL itself.
            image_alt_text::generate_url(&input, &opts, &mut post)
        } else {
            // Gemini takes inline bytes; download the image ourselves.
            let (mime, bytes) = fetch_image(&input)?;
            generate_url_or_bytes(&input, Some((&mime, &bytes)), &opts, &mut post)
        }
    } else {
        let bytes = read_image(&input)?;
        generate(&bytes, &opts, &mut post)
    }
    .map_err(|e| anyhow!("{e}"))?;

    if json {
        println!(
            "{{\"alt\":{},\"provider\":{},\"model\":{},\"lang\":{}}}",
            json_string(&alt),
            json_string(opts.provider.as_str()),
            json_string(opts.model()),
            json_string(&opts.lang)
        );
    } else {
        println!("{}", opts.with_attribution(&alt));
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

/// Download a remote image for providers that need the bytes (Gemini).
fn fetch_image(url: &str) -> Result<(String, Vec<u8>)> {
    let resp = ureq::get(url).call().map_err(|e| anyhow!("downloading {url}: {e}"))?;
    let mime = resp
        .header("content-type")
        .and_then(|h| h.split(';').next().map(str::trim).filter(|m| !m.is_empty()))
        .map(|m| m.to_string())
        .filter(|m| m.starts_with("image/"))
        .unwrap_or_else(|| "image/jpeg".to_string());
    let mut bytes = Vec::new();
    resp.into_reader()
        .take(20 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| anyhow!("reading {url}: {e}"))?;
    Ok((mime, bytes))
}

/// Perform the POST with the blocking `ureq` client.
fn request_blocking(
    url: &str,
    headers: &[(String, String)],
    body: &str,
) -> std::result::Result<String, String> {
    let mut req = ureq::post(url);
    for (name, value) in headers {
        req = req.set(name, value);
    }
    let resp = req.send_string(body);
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
    (with Synthetic the API fetches the URL; with Gemini the CLI downloads it).

OPTIONS:
    --url <https://…>    Treat the input as a remote image URL
    --provider <name>    `synthetic` (default) or `gemini`
    --model <id>         Override the provider model
                         (synthetic: syn:small:vision,
                          gemini: gemini-3.5-flash-lite)
    --lang <code|auto>   Output language (en, ko, ja, …) or `auto` to follow
                         text in the image. Default: en
    --tone <concise|detailed|playful>
                         Alt-text style. Default: concise
    --max-tokens <n>     Max completion tokens. Default: 2048
    --retries <n>        Extra attempts on transient 5xx/network errors.
                         Default: 3
    --json               Emit {\"alt\":..,\"provider\":..,\"model\":..,\"lang\":..}
                         (plain output ends with `(via <provider> · <model>)`)
    -h, --help           Show this help
    -V, --version        Show version

    Flags accept both `--flag value` and `--flag=value`.

ENV:
    SYNTHETIC_API_KEY    Required with --provider synthetic (the default).
    GEMINI_API_KEY       Required with --provider gemini.
    SYNTHETIC_API_URL    Optional Synthetic endpoint override (testing).
    ALT_DEBUG            Print the raw API response (debugging).

Models: syn:small:vision (synthetic), gemini-3.5-flash-lite (gemini)";
