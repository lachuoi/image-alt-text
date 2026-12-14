//! Core logic for `image-alt-text`: read an image, build a Synthetic.new
//! vision request, and parse the generated alt text. Transport-agnostic so
//! the same code powers the native binary and the WASI component.

use std::collections::HashMap;

pub const API_URL: &str = "https://api.synthetic.new/openai/v1/chat/completions";
pub const DEFAULT_MODEL: &str = "syn:small:vision";
pub const MAX_BYTES: usize = 20 * 1024 * 1024; // 20 MiB, typical vision limit.
const MAX_ALT_CHARS: usize = 512;

/// User-facing generation options.
#[derive(Clone, Debug)]
pub struct Options {
    pub lang: String,
    pub tone: String,
    pub max_tokens: u32,
    /// Number of extra attempts on transient failures (5xx / network).
    pub retries: u32,
}

impl Default for Options {
    fn default() -> Self {
        // `syn:small:vision` resolves to a *reasoning* model (Inkling-2-Mini)
        // that burns most of the budget on hidden `reasoning` tokens before
        // emitting `content`. 256 was too tight and truncated the answer to
        // empty on many images; give it room to think *and* answer.
        // Default output language is English; use `--lang auto` to follow
        // text visible in the image, or any code (ko, ja, …) to force one.
        Options { lang: "en".into(), tone: "concise".into(), max_tokens: 2048, retries: 3 }
    }
}

/// End-to-end: image bytes in, alt text out. `post` performs the HTTP call
/// (injected so tests can stub it and each target supplies its transport).
/// Transient failures (see [`is_retryable`]) are retried up to `opts.retries`
/// times with exponential backoff.
pub fn generate<F>(image: &[u8], opts: &Options, mut post: F) -> Result<String, String>
where
    F: FnMut(&str, &str) -> Result<String, String>,
{
    if image.is_empty() {
        return Err("input image is empty".into());
    }
    if image.len() > MAX_BYTES {
        return Err(format!(
            "image is {} bytes, larger than the {} MiB limit",
            image.len(),
            MAX_BYTES / (1024 * 1024)
        ));
    }
    let mime = detect_mime(image)
        .ok_or("unsupported image format (need JPEG, PNG, GIF, WebP or TIFF)")?;
    let data_url = base64_data_url(mime, image);
    generate_with_url(&data_url, opts, &mut post)
}

/// End-to-end for a remote image: the API fetches `image_url` itself (no
/// download, no base64). `image_url` must be an absolute `http(s)://` URL.
pub fn generate_url<F>(image_url: &str, opts: &Options, mut post: F) -> Result<String, String>
where
    F: FnMut(&str, &str) -> Result<String, String>,
{
    let lower = image_url.trim().to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(format!("image URL must start with http:// or https://: {image_url}"));
    }
    generate_with_url(image_url.trim(), opts, &mut post)
}

/// Shared tail: build the request from an already-resolved image URL (either a
/// `data:` URL or a remote http(s) URL) and run the retry loop.
fn generate_with_url<F>(image_url: &str, opts: &Options, post: &mut F) -> Result<String, String>
where
    F: FnMut(&str, &str) -> Result<String, String>,
{
    let prompt = build_prompt(&opts.lang, &opts.tone);
    let body = build_request_body(DEFAULT_MODEL, image_url, &prompt, opts.max_tokens);

    let mut attempt = 0;
    let response = loop {
        match post(DEFAULT_MODEL, &body) {
            Ok(resp) => break resp,
            Err(e) if attempt < opts.retries && is_retryable(&e) => {
                attempt += 1;
                let delay_ms = 500u64 << (attempt - 1).min(4); // 0.5s, 1s, 2s, 4s, 8s
                eprintln!(
                    "image-alt-text: transient error (attempt {attempt}/{}), retrying in {delay_ms}ms: {e}",
                    opts.retries
                );
                sleep_ms(delay_ms);
            }
            Err(e) => return Err(e),
        }
    };
    extract_alt_text(&response)
}

/// A failure is retryable if it is a 5xx, HTTP 429 (rate limited), or a
/// transport/network error (no HTTP status). The transports tag errors so we
/// can tell them apart without structured types.
pub fn is_retryable(err: &str) -> bool {
    // Network/transport failures carry this marker (see `ensure_success` /
    // the transport wrappers).
    if err.contains("[retryable-network]") {
        return true;
    }
    // Look for an HTTP status in either `API returned HTTP <status>` or the
    // wasm transport's `… failed with status <status> …` message.
    status_code(err).is_some_and(|s| s >= 500 || s == 429 || s == 408)
}

/// Extract a 3-digit HTTP status code from an error message, if present.
fn status_code(err: &str) -> Option<u16> {
    // Prefer an explicit "status NNN" (wasm transport) or "HTTP NNN"
    // (ensure_success). Check both and take the first that yields digits.
    let rest = err
        .split("status ")
        .nth(1)
        .filter(|r| r.starts_with(|c: char| c.is_ascii_digit()))
        .or_else(|| err.split("HTTP ").nth(1))?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Sleep for `ms` milliseconds. On wasm we spin (the guest has no `thread`),
/// which is fine for a few seconds of backoff between retries.
fn sleep_ms(ms: u64) {
    let start = std::time::Instant::now();
    let dur = std::time::Duration::from_millis(ms);
    while start.elapsed() < dur {
        std::hint::spin_loop();
    }
}

/// Parse a raw HTTP/1.1 response into `(status, body)`, handling chunked
/// encoding. Shared by native and component transports.
pub fn parse_http_response(raw: &[u8]) -> Result<(u16, String), String> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("malformed HTTP response (no header terminator)")?;
    let head = String::from_utf8_lossy(&raw[..sep]);
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("bad status line: {status_line:?}"))?;

    let mut headers: HashMap<String, String> = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let mut body = raw[sep + 4..].to_vec();
    if headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        body = dechunk(&body)?;
    } else if let Some(len) = headers.get("content-length").and_then(|v| v.parse::<usize>().ok()) {
        if body.len() < len {
            return Err(format!("truncated response: got {} of {len} bytes", body.len()));
        }
        body.truncate(len);
    }
    let text = String::from_utf8(body)
        .map_err(|_| "response body was not valid UTF-8".to_string())?;
    Ok((status, text))
}

/// Error out (with a trimmed body snippet) unless 2xx.
pub fn ensure_success(status: u16, body: &str) -> Result<(), String> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    let snippet = body.trim();
    let snippet = if snippet.len() > 400 {
        format!("{}…", &snippet[..400])
    } else {
        snippet.to_string()
    };
    Err(format!("API returned HTTP {status}: {snippet}"))
}

fn dechunk(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let line_end = data
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or("malformed chunked body")?;
        let size_str = String::from_utf8_lossy(&data[..line_end]);
        let size_hex = size_str.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("bad chunk size: {size_hex:?}"))?;
        data = &data[line_end + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            return Err("truncated chunk".into());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}

fn detect_mime(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("image/webp")
    } else if b.starts_with(b"II*\0") || b.starts_with(b"MM\0*") {
        Some("image/tiff")
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Prompt
// ---------------------------------------------------------------------------

fn build_prompt(lang: &str, tone: &str) -> String {
    let language = match lang {
        "auto" => "the same language as any visible text, otherwise English".to_string(),
        code => language_name(code).to_string(),
    };
    let style = match tone {
        "detailed" => {
            "two to three sentences, mentioning subjects, action, setting and mood"
        }
        "playful" => "one short, lively sentence with a touch of personality",
        _ => "one concise sentence naming the main subjects and context",
    };
    format!(
        "You write alt text for social media and micro-blogging posts. \
Describe this image for screen-reader users: {style}. \
Plain text only — no quotes, hashtags, emojis, or 'Image of'/'Photo of' preamble. \
Keep it under 200 characters. Respond in {language} only."
    )
}

/// Map common language codes / names to a clear English name for the prompt.
fn language_name(code: &str) -> &str {
    match code.trim().to_ascii_lowercase().as_str() {
        "en" | "eng" | "english" => "English",
        "ko" | "kor" | "korean" | "한국어" => "Korean",
        "ja" | "jp" | "jpn" | "japanese" => "Japanese",
        "zh" | "cn" | "chinese" => "Chinese",
        "es" | "spanish" => "Spanish",
        "fr" | "french" => "French",
        "de" | "german" => "German",
        "pt" | "portuguese" => "Portuguese",
        "it" | "italian" => "Italian",
        "ru" | "russian" => "Russian",
        "vi" | "vietnamese" => "Vietnamese",
        "th" | "thai" => "Thai",
        "id" | "indonesian" => "Indonesian",
        _ => code,
    }
}

// ---------------------------------------------------------------------------
// JSON request
// ---------------------------------------------------------------------------

fn build_request_body(model: &str, image_url: &str, prompt: &str, max_tokens: u32) -> String {
    format!(
        "{{\"model\":{model},\"max_tokens\":{max_tokens},\"temperature\":0.4,\
\"messages\":[\
{{\"role\":\"system\",\"content\":{sys}}},\
{{\"role\":\"user\",\"content\":[\
{{\"type\":\"text\",\"text\":{prompt}}},\
{{\"type\":\"image_url\",\"image_url\":{{\"url\":{url}}}}}\
]}}\
]}}",
        model = json_string(model),
        max_tokens = max_tokens,
        sys = json_string("You are a precise accessibility assistant."),
        prompt = json_string(prompt),
        url = json_string(image_url),
    )
}

fn base64_data_url(mime: &str, bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() / 3 * 4 + 32);
    s.push_str("data:");
    s.push_str(mime);
    s.push_str(";base64,");
    base64_encode(bytes, &mut s);
    s
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(input: &[u8], out: &mut String) {
    let mut chunks = input.chunks_exact(3);
    for c in &mut chunks {
        let n = (u32::from(c[0]) << 16) | (u32::from(c[1]) << 8) | u32::from(c[2]);
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(B64[(n >> 6) as usize & 63] as char);
        out.push(B64[n as usize & 63] as char);
    }
    let rem = chunks.remainder();
    match rem.len() {
        1 => {
            let n = u32::from(rem[0]) << 16;
            out.push(B64[(n >> 18) as usize & 63] as char);
            out.push(B64[(n >> 12) as usize & 63] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = (u32::from(rem[0]) << 16) | (u32::from(rem[1]) << 8);
            out.push(B64[(n >> 18) as usize & 63] as char);
            out.push(B64[(n >> 12) as usize & 63] as char);
            out.push(B64[(n >> 6) as usize & 63] as char);
            out.push('=');
        }
        _ => {}
    }
}

/// Minimal JSON string encoder: escapes `"`, `\` and control characters,
/// mirroring what `serde_json` would emit for a string.
pub fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

/// On `wasm32-wasip1` the actual transport is `wasi::http_post`; on other
/// targets (host tests, native builds) we use the blocking `ureq` client so
/// the same code path can be exercised without a wasm runtime.

fn extract_alt_text(json: &str) -> Result<String, String> {
    if std::env::var_os("ALT_DEBUG").is_some() {
        eprintln!("[alt-debug] raw response:\n{json}");
    }
    // Pull `choices[0].message.content`. We only need that string; a full
    // JSON parser is unnecessary and keeps the wasm binary small.
    let content = find_key_string(json, "content")
        .or_else(|| find_key_string(json, "reasoning_content"))
        .ok_or_else(|| {
            let truncated = json.contains("\"finish_reason\":\"length\"");
            if truncated {
                "model ran out of tokens before producing alt text; \
                 raise --max-tokens (reasoning models need headroom)"
                    .to_string()
            } else {
                format!("could not find assistant content in API response: {}", snippet(json))
            }
        })?;
    let cleaned = clean_alt(&content);
    if cleaned.is_empty() {
        return Err("model returned empty alt text".into());
    }
    Ok(cleaned)
}

/// Short, single-line preview of a response for error messages.
fn snippet(json: &str) -> String {
    let s: String = json.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.len() > 240 {
        format!("{}…", &s[..240])
    } else {
        s
    }
}

/// Find the value of the last `"<key>" : "..."` occurrence and decode it.
/// Later occurrences win because the top-level `content` we want is usually
/// the assistant message, which appears after any echoed request fields.
fn find_key_string(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut search_from = 0;
    let mut found = None;
    while let Some(rel) = json[search_from..].find(&needle) {
        let at = search_from + rel + needle.len();
        let rest = &json[at..];
        let colon = rest.find(':')?;
        let after = rest[colon + 1..].trim_start();
        if let Some(decoded) = parse_json_string(after) {
            found = Some(decoded);
        }
        search_from = at;
    }
    found
}

fn parse_json_string(s: &str) -> Option<String> {
    let mut chars = s.chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::new();
    let mut it = chars.peekable();
    while let Some(c) = it.next() {
        match c {
            '"' => return Some(out),
            '\\' => match it.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'b' => out.push('\u{8}'),
                'f' => out.push('\u{c}'),
                'u' => {
                    let mut hex = String::with_capacity(4);
                    for _ in 0..4 {
                        hex.push(it.next()?);
                    }
                    let cp = u32::from_str_radix(&hex, 16).ok()?;
                    // Handle surrogate pairs.
                    if (0xD800..0xDC00).contains(&cp) {
                        if it.next()? != '\\' || it.next()? != 'u' {
                            return None;
                        }
                        let mut low_hex = String::with_capacity(4);
                        for _ in 0..4 {
                            low_hex.push(it.next()?);
                        }
                        let low = u32::from_str_radix(&low_hex, 16).ok()?;
                        let combined = 0x10000 + ((cp - 0xD800) << 10) + (low - 0xDC00);
                        out.push(char::from_u32(combined)?);
                    } else {
                        out.push(char::from_u32(cp)?);
                    }
                }
                _ => return None,
            },
            c => out.push(c),
        }
    }
    None
}

fn clean_alt(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    // Strip wrapping quotes the model may add.
    for q in ['"', '\'', '“', '”'] {
        if s.starts_with(q) && s.ends_with(q) && s.chars().count() >= 2 {
            s = s.trim_matches(q).trim().to_string();
        }
    }
    // Drop a common preamble like "Image of ..." / "사진: ...".
    let lower = s.to_ascii_lowercase();
    for prefix in ["image of ", "photo of ", "picture of ", "an image of "] {
        if lower.starts_with(prefix) {
            s = s[prefix.len()..].trim_start().to_string();
            break;
        }
    }
    // Collapse whitespace.
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&s, MAX_ALT_CHARS)
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max).collect();
    // Prefer cutting at the last sentence/space boundary.
    let trimmed = cut.trim_end();
    match trimmed.rfind([' ', ',', '.', '。']) {
        Some(i) if i > max / 2 => format!("{}…", trimmed[..i].trim_end()),
        _ => format!("{}…", trimmed),
    }
}

// ---------------------------------------------------------------------------
// HTTPS exchange parsing (shared by native + wasm transport)
// ---------------------------------------------------------------------------

/// Parse a raw HTTP/1.1 response (status line, headers, body) into
/// `(status, body)`, decoding chunked transfer-encoding when present.


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        let cases = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (input, want) in cases {
            let mut got = String::new();
            base64_encode(input.as_bytes(), &mut got);
            assert_eq!(got, want, "input {input:?}");
        }
    }

    #[test]
    fn detects_common_magic_bytes() {
        assert_eq!(detect_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(detect_mime(b"\x89PNG\r\n\x1a\nxxxx"), Some("image/png"));
        assert_eq!(detect_mime(b"GIF89a...."), Some("image/gif"));
        assert_eq!(detect_mime(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(detect_mime(b"II*\0rest"), Some("image/tiff"));
        assert_eq!(detect_mime(b"not an image"), None);
    }

    #[test]
    fn parses_content_and_decodes_escapes() {
        let body = r#"{"choices":[{"message":{"role":"assistant","content":"Line1\nLine2 \"q\""}}]}"#;
        let alt = extract_alt_text(body).unwrap();
        assert_eq!(alt, "Line1 Line2 \"q\"");
    }

    #[test]
    fn falls_back_to_reasoning_content() {
        let body = r#"{"choices":[{"message":{"reasoning_content":"thinking text"}}]}"#;
        assert_eq!(extract_alt_text(body).unwrap(), "thinking text");
    }

    #[test]
    fn strips_preamble_and_quotes() {
        assert_eq!(clean_alt("\"Photo of a red bicycle\""), "a red bicycle");
        assert_eq!(clean_alt("  Image of   two cats  "), "two cats");
    }

    #[test]
    fn truncates_long_text_on_boundary() {
        let long = "word ".repeat(300);
        let out = clean_alt(&long);
        assert!(out.chars().count() <= MAX_ALT_CHARS + 1);
        assert!(out.ends_with('…'));
    }

    #[test]
    fn rejects_non_2xx() {
        let raw = b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 7\r\n\r\nbad key";
        let (status, body) = parse_http_response(raw).unwrap();
        assert!(ensure_success(status, &body).is_err());
    }

    #[test]
    fn decodes_chunked_body() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n\
4\r\nabcd\r\n3\r\nefg\r\n0\r\n\r\n";
        assert_eq!(parse_http_response(raw).unwrap().1, "abcdefg");
    }

    #[test]
    fn request_body_embeds_data_url_and_model() {
        let png = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0, 0, 0, 0];
        let data_url = base64_data_url(detect_mime(&png).unwrap(), &png);
        let body = build_request_body(DEFAULT_MODEL, &data_url, "hi", 42);
        assert!(body.contains("\"model\":\"syn:small:vision\""));
        assert!(body.contains("\"max_tokens\":42"));
        assert!(body.contains("data:image/png;base64,"));
        assert!(body.contains("\"type\":\"image_url\""));
    }

    #[test]
    fn request_body_embeds_remote_url() {
        let body = build_request_body(DEFAULT_MODEL, "https://example.com/a.jpg", "hi", 10);
        assert!(body.contains("\"url\":\"https://example.com/a.jpg\""));
    }

    #[test]
    fn generate_url_rejects_non_http() {
        let opts = Options::default();
        let err = generate_url("ftp://x", &opts, |_, _| Ok(String::new())).unwrap_err();
        assert!(err.contains("must start with http"));
    }

    #[test]
    fn generate_url_passes_url_to_post() {
        let opts = Options::default();
        let mut seen = String::new();
        let _ = generate_url("https://example.com/a.jpg", &opts, |_, body| {
            seen = body.to_string();
            Ok(r#"{"choices":[{"message":{"content":"ok"}}]}"#.to_string())
        });
        assert!(seen.contains("https://example.com/a.jpg"));
    }

    #[test]
    fn retry_classification() {
        assert!(is_retryable("API returned HTTP 500: boom"));
        assert!(is_retryable("API returned HTTP 503: boom"));
        assert!(is_retryable("API returned HTTP 429: slow down"));
        assert!(is_retryable("API returned HTTP 408: timeout"));
        assert!(is_retryable("[retryable-network] request failed: conn reset"));
        assert!(is_retryable("HTTP request to x failed with status 502: bad gateway"));
        assert!(!is_retryable("API returned HTTP 401: Invalid API Key."));
        assert!(!is_retryable("API returned HTTP 400: bad request"));
        assert!(!is_retryable("unsupported image format"));
    }

    #[test]
    fn retries_transient_then_succeeds() {
        let mut opts = Options::default();
        opts.retries = 2;
        opts.max_tokens = 16;
        let png = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0, 0, 0, 0];
        let mut calls = 0;
        let alt = generate(&png, &opts, |_m, _b| {
            calls += 1;
            if calls < 3 {
                Err("API returned HTTP 503: try again".to_string())
            } else {
                Ok(r#"{"choices":[{"message":{"content":"ok"}}]}"#.to_string())
            }
        })
        .unwrap();
        assert_eq!(alt, "ok");
        assert_eq!(calls, 3);
    }

    #[test]
    fn does_not_retry_client_errors() {
        let mut opts = Options::default();
        opts.retries = 5;
        let png = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0, 0, 0, 0];
        let mut calls = 0;
        let err = generate(&png, &opts, |_m, _b| {
            calls += 1;
            Err("API returned HTTP 401: nope".to_string())
        })
        .unwrap_err();
        assert!(err.contains("401"));
        assert_eq!(calls, 1);
    }

    #[test]
    fn prompt_respects_language_and_tone() {
        let p = build_prompt("ko", "detailed");
        assert!(p.contains("Korean"));
        assert!(p.contains("two to three sentences"));
    }

    #[test]
    fn default_language_is_english() {
        let opts = Options::default();
        assert_eq!(opts.lang, "en");
        assert!(build_prompt(&opts.lang, "concise").contains("Respond in English only"));
    }

    #[test]
    fn language_names_and_auto() {
        assert_eq!(language_name("en"), "English");
        assert_eq!(language_name("KO"), "Korean");
        assert_eq!(language_name("ja"), "Japanese");
        assert!(build_prompt("auto", "concise").contains("same language"));
    }
}

// ---------------------------------------------------------------------------
// WASM component guest: exports BOTH `wasi:cli/run` (CLI) and
// `lachuoi:alt-text/alt` (reusable library interface). Generated bindings live
// in `src/bindings.rs`, produced by `cargo component`.
// ---------------------------------------------------------------------------
#[cfg(target_arch = "wasm32")]
#[allow(warnings)]
mod bindings;
#[cfg(target_arch = "wasm32")]
mod wasi_http;

#[cfg(target_arch = "wasm32")]
mod wasm_guest {
    use std::io::Read;

    use crate::{ensure_success, generate, generate_url, json_string, Options, API_URL, DEFAULT_MODEL};

    use crate::bindings;
    use crate::wasi_http;
    use wasi as wasi_http_types;

    struct Component;

    impl bindings::exports::wasi::cli::run::Guest for Component {
        fn run() -> Result<(), ()> {
            match cli() {
                Ok(()) => Ok(()),
                Err(e) => {
                    eprintln!("image-alt-text: {e}");
                    Err(())
                }
            }
        }
    }

    impl bindings::exports::lachuoi::alt_text::alt::Guest for Component {
        fn generate(
            image: Vec<u8>,
            _mime: String,
            lang: String,
            tone: String,
        ) -> Result<String, bindings::exports::lachuoi::alt_text::alt::Error> {
            let opts = Options { lang, tone, ..Options::default() };
            let (url, key) = api_config()
                .map_err(bindings::exports::lachuoi::alt_text::alt::Error::RequestFailed)?;
            generate(&image, &opts, |_m, body| post(&url, &key, body)).map_err(classify)
        }

        fn generate_from_url(
            url: String,
            lang: String,
            tone: String,
        ) -> Result<String, bindings::exports::lachuoi::alt_text::alt::Error> {
            let opts = Options { lang, tone, ..Options::default() };
            let (api_url, key) = api_config()
                .map_err(bindings::exports::lachuoi::alt_text::alt::Error::RequestFailed)?;
            generate_url(&url, &opts, |_m, body| post(&api_url, &key, body)).map_err(classify)
        }
    }

    bindings::export!(Component with_types_in bindings);

    fn api_config() -> Result<(String, String), String> {
        let key = std::env::var("SYNTHETIC_API_KEY")
            .ok()
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| "SYNTHETIC_API_KEY is not set".to_string())?;
        let url = std::env::var("SYNTHETIC_API_URL").unwrap_or_else(|_| API_URL.to_string());
        Ok((url, key))
    }

    fn classify(e: String) -> bindings::exports::lachuoi::alt_text::alt::Error {
        use bindings::exports::lachuoi::alt_text::alt::Error;
        if e.contains("empty image") {
            Error::EmptyImage
        } else if e.contains("unsupported image format") {
            Error::UnsupportedFormat
        } else if e.contains("larger than") {
            Error::TooLarge
        } else if e.contains("content") || e.contains("empty alt") {
            Error::NoContent(e)
        } else {
            Error::RequestFailed(e)
        }
    }

    // ---- CLI (`wasi:cli/run`) -------------------------------------------------

    fn cli() -> Result<(), String> {
        let mut input: Option<String> = None;
        let mut opts = Options::default();
        let mut json = false;

        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            let (flag, inline) = match arg.split_once('=') {
                Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
                _ => (arg.as_str(), None),
            };
            let mut take = |flag: &str| -> Result<String, String> {
                match &inline {
                    Some(v) => Ok(v.clone()),
                    None => args.next().ok_or_else(|| format!("{flag} needs a value")),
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
                        return Err("give either a URL or an image path, not both".into());
                    }
                    input = Some(take("--url")?);
                }
                "--lang" => opts.lang = take("--lang")?,
                "--tone" => opts.tone = take("--tone")?,
                "--max-tokens" => {
                    opts.max_tokens =
                        take("--max-tokens")?.parse().map_err(|_| "--max-tokens expects a number")?
                }
                "--retries" => {
                    opts.retries =
                        take("--retries")?.parse().map_err(|_| "--retries expects a number")?
                }
                s if s.starts_with("--") => return Err(format!("unknown option: {s}")),
                s => {
                    if input.is_some() {
                        return Err(format!("unexpected extra argument: {s}"));
                    }
                    input = Some(s.to_string());
                }
            }
        }
        let input = input.ok_or("missing image path (use '-' for stdin)")?;

        let (url, key) = api_config()?;
        let lowered = input.to_ascii_lowercase();
        let alt = if lowered.starts_with("http://") || lowered.starts_with("https://") {
            generate_url(&input, &opts, |_m, body| post(&url, &key, body))
        } else {
            let bytes = read_image(&input)?;
            generate(&bytes, &opts, |_m, body| post(&url, &key, body))
        }?;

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

    fn read_image(path: &str) -> Result<Vec<u8>, String> {
        let mut buf = Vec::new();
        if path == "-" {
            std::io::stdin()
                .read_to_end(&mut buf)
                .map_err(|e| format!("reading stdin: {e}"))?;
        } else {
            let mut f = std::fs::File::open(path).map_err(|e| format!("opening {path}: {e}"))?;
            f.read_to_end(&mut buf).map_err(|e| format!("reading {path}: {e}"))?;
        }
        Ok(buf)
    }

    /// POST via wasi:http (blocking on the async client).
    fn post(url: &str, api_key: &str, body: &str) -> std::result::Result<String, String> {
        let headers = vec![
            ("Authorization".to_string(), format!("Bearer {api_key}").into_bytes()),
            ("Content-Type".to_string(), b"application/json".to_vec()),
            ("Accept".to_string(), b"application/json".to_vec()),
        ];
        let resp = futures::executor::block_on(wasi_http::http_request(
            wasi_http_types::http::types::Method::Post,
            url,
            headers,
            Some(body.as_bytes().to_vec()),
        ))
        .map_err(|e| {
            let msg = format!("{e:#}");
            if msg.contains("failed with status") {
                msg
            } else {
                format!("[retryable-network] {msg}")
            }
        })?;
        let text = String::from_utf8(resp).map_err(|_| "response was not UTF-8".to_string())?;
        ensure_success(200, &text)?;
        Ok(text)
    }

    const HELP: &str = "image-alt-text — SNS/micro-blog alt text from an image

USAGE:
    image-alt-text <image-or-url> [options]
    cat pic.jpg | image-alt-text - [options]

OPTIONS:
    --url <https://…>    Treat the input as a remote image URL
    --lang <code|auto>   Output language (en, ko, ja, …) or `auto`. Default: en
    --tone <concise|detailed|playful>          Default: concise
    --max-tokens <n>     Max completion tokens. Default: 2048
    --retries <n>        Extra attempts on transient errors. Default: 3
    --json               Emit {\"alt\":..,\"model\":..,\"lang\":..}
    -h, --help / -V, --version

ENV: SYNTHETIC_API_KEY (required), SYNTHETIC_API_URL (optional), ALT_DEBUG
Model: syn:small:vision";
}
