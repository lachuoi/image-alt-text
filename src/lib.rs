//! Core logic for `image-alt-text`: read an image, build a vision request for
//! the selected provider (Synthetic.new or Google Gemini), and parse the
//! generated alt text. Transport-agnostic so the same code powers the native
//! binary and the WASI component.

use std::collections::HashMap;

pub const API_URL: &str = "https://api.synthetic.new/openai/v1/chat/completions";
pub const DEFAULT_MODEL: &str = "syn:small:vision";
/// Gemini `generateContent` root; the model is appended per request.
pub const GEMINI_API_BASE: &str = "https://generativelanguage.googleapis.com/v1beta/models";
/// Cheapest current Gemini model with image input, suited to short alt text.
pub const GEMINI_DEFAULT_MODEL: &str = "gemini-3.5-flash-lite";
pub const MAX_BYTES: usize = 20 * 1024 * 1024; // 20 MiB, typical vision limit.
const MAX_ALT_CHARS: usize = 512;

/// Which vision API generates the alt text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Provider {
    /// Synthetic.new (OpenAI-compatible chat completions). Default.
    #[default]
    Synthetic,
    /// Google Gemini `generateContent`.
    Gemini,
}

impl Provider {
    /// `"synthetic"` or `"gemini"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Synthetic => "synthetic",
            Provider::Gemini => "gemini",
        }
    }

    /// Model used when `Options::model` is not overridden.
    pub fn default_model(self) -> &'static str {
        match self {
            Provider::Synthetic => DEFAULT_MODEL,
            Provider::Gemini => GEMINI_DEFAULT_MODEL,
        }
    }

    /// Human-friendly provider name for the attribution note.
    pub fn display_name(self) -> &'static str {
        match self {
            Provider::Synthetic => "Synthetic.new",
            Provider::Gemini => "Google Gemini",
        }
    }
}

impl std::str::FromStr for Provider {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "synthetic" | "syn" => Ok(Provider::Synthetic),
            "gemini" | "google" | "google-gemini" => Ok(Provider::Gemini),
            other => Err(format!(
                "unknown provider {other:?} (expected `synthetic` or `gemini`)"
            )),
        }
    }
}

/// User-facing generation options.
#[derive(Clone, Debug)]
pub struct Options {
    pub provider: Provider,
    /// Empty means "use [`Provider::default_model`]".
    pub model: String,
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
        Options {
            provider: Provider::Synthetic,
            model: String::new(),
            lang: "en".into(),
            tone: "concise".into(),
            max_tokens: 2048,
            retries: 3,
        }
    }
}

impl Options {
    /// The model actually used, after applying the provider default.
    pub fn model(&self) -> &str {
        if self.model.trim().is_empty() { self.provider.default_model() } else { &self.model }
    }

    /// Alt text plus a friendly attribution line naming the model that wrote it,
    /// e.g. `… (via Synthetic.new · syn:small:vision)`.
    pub fn with_attribution(&self, alt: &str) -> String {
        format!(
            "{alt} (via {} · {})",
            self.provider.display_name(),
            self.model()
        )
    }
}

/// End-to-end: image bytes in, alt text out. `post` performs the HTTP call
/// (injected so tests can stub it and each target supplies its transport).
/// `post` receives the full request URL and JSON body, so the same closure
/// works for both providers. Transient failures (see [`is_retryable`]) are
/// retried up to `opts.retries` times with exponential backoff.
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
    let mime = detect_mime(image).ok_or_else(|| unsupported_format_message(opts.provider))?;
    let mime_ok = provider_accepts_mime(opts.provider, mime);
    if !mime_ok {
        return Err(format!(
            "{} images are not supported by Gemini (use JPEG, PNG or WebP)",
            mime
        ));
    }
    let data_url = base64_data_url(mime, image);
    generate_image(&data_url, Some((mime, image)), opts, &mut post)
}

/// End-to-end for a remote image. Synthetic has the API fetch `image_url`
/// itself (no download, no base64). Gemini cannot reliably fetch external
/// URLs on current models, so its transport is expected to download the image
/// itself; pass the bytes via [`generate_url_or_bytes`] when it does.
/// `image_url` must be an absolute `http(s)://` URL.
pub fn generate_url<F>(image_url: &str, opts: &Options, mut post: F) -> Result<String, String>
where
    F: FnMut(&str, &str) -> Result<String, String>,
{
    let image_url = absolute_image_url(image_url)?;
    generate_image(image_url, None, opts, &mut post)
}

/// Remote image, with the bytes already fetched by the caller. Gemini needs
/// this (inline base64); Synthetic uses it too, which avoids its server-side
/// fetch. `image`'s MIME hint may be empty (it is then sniffed from magic bytes).
pub fn generate_url_or_bytes<F>(
    image_url: &str,
    image: Option<(&str, &[u8])>,
    opts: &Options,
    mut post: F,
) -> Result<String, String>
where
    F: FnMut(&str, &str) -> Result<String, String>,
{
    let image_url = absolute_image_url(image_url)?;
    match image {
        Some((mime, bytes)) => generate_remote_bytes(bytes, mime, opts, post),
        None if opts.provider == Provider::Gemini => Err(
            "gemini needs the image bytes: download the URL first, then call \
             generate_url_or_bytes with the fetched bytes"
                .into(),
        ),
        None => generate_image(image_url, None, opts, &mut post),
    }
}

/// Cap on the MIME type hint accepted from callers / `Content-Type` headers.
const MAX_MIME_HINT: usize = 64;

/// Gemini-backed generation from downloaded bytes. The MIME type comes from
/// the caller's `Content-Type` when it is a plain `type/subtype`, else from
/// the magic bytes.
fn generate_remote_bytes<F>(
    bytes: &[u8],
    mime_hint: &str,
    opts: &Options,
    mut post: F,
) -> Result<String, String>
where
    F: FnMut(&str, &str) -> Result<String, String>,
{
    if bytes.is_empty() {
        return Err("input image is empty".into());
    }
    if bytes.len() > MAX_BYTES {
        return Err(format!(
            "image is {} bytes, larger than the {} MiB limit",
            bytes.len(),
            MAX_BYTES / (1024 * 1024)
        ));
    }
    // Trust magic bytes first; fall back to the hint for formats we cannot sniff.
    let mime = match (detect_mime(bytes), sanitize_mime(mime_hint)) {
        (Some(detected), _) => detected,
        (None, Some(hint)) => hint,
        (None, None) => return Err(unsupported_format_message(opts.provider)),
    };
    if !provider_accepts_mime(opts.provider, mime) {
        return Err(format!(
            "{mime} images are not supported by Gemini (use JPEG, PNG or WebP)"
        ));
    }
    let data_url = base64_data_url(mime, bytes);
    generate_image(&data_url, Some((mime, bytes)), opts, &mut post)
}

fn absolute_image_url(image_url: &str) -> Result<&str, String> {
    let lower = image_url.trim().to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(format!("image URL must start with http:// or https://: {image_url}"));
    }
    Ok(image_url.trim())
}

/// Shared tail: build the provider request and run the retry loop.
/// `image`: `(mime, bytes)` when the bytes are known locally.
fn generate_image<F>(
    image_url: &str,
    image: Option<(&str, &[u8])>,
    opts: &Options,
    post: &mut F,
) -> Result<String, String>
where
    F: FnMut(&str, &str) -> Result<String, String>,
{
    let prompt = build_prompt(&opts.lang, &opts.tone);
    let body = build_provider_request(opts, image, image_url, &prompt);
    let url = request_url(opts);

    let mut attempt = 0;
    let response = loop {
        match post(&url, &body) {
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
    extract_response(&response, opts.provider)
}

/// Full request URL for `opts`, including the Gemini model path.
pub fn request_url(opts: &Options) -> String {
    match opts.provider {
        Provider::Synthetic => API_URL.to_string(),
        Provider::Gemini => format!("{GEMINI_API_BASE}/{}:generateContent", opts.model()),
    }
}

/// Request headers as `(name, value)` pairs.
pub fn request_headers(opts: &Options, key: &str) -> Vec<(String, String)> {
    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    match opts.provider {
        Provider::Synthetic => headers.push(("Authorization".to_string(), format!("Bearer {key}"))),
        Provider::Gemini => headers.push(("x-goog-api-key".to_string(), key.to_string())),
    }
    headers
}

/// Environment variable name for the provider's API key.
pub fn api_key_env_var(provider: Provider) -> &'static str {
    match provider {
        Provider::Synthetic => "SYNTHETIC_API_KEY",
        Provider::Gemini => "GEMINI_API_KEY",
    }
}

/// Build the JSON body for the provider. Gemini gets a `systemInstruction`
/// (same prompt for every image) and inline base64 bytes, since its external
/// URL fetching is unreliable on current models.
pub fn build_provider_request(
    opts: &Options,
    image: Option<(&str, &[u8])>,
    image_url: &str,
    prompt: &str,
) -> String {
    if opts.provider == Provider::Synthetic {
        // Inline bytes win: the caller already encoded them as a `data:` URL.
        let url = match image {
            Some((mime, bytes)) if provider_accepts_mime(opts.provider, mime) => {
                base64_data_url(mime, bytes)
            }
            _ => image_url.to_string(),
        };
        return build_request_body(opts.model(), &url, prompt, opts.max_tokens);
    }
    let image_part = match image {
        Some((mime, bytes)) if provider_accepts_mime(opts.provider, mime) => {
            let b64 = base64_data_url(mime, bytes);
            // Strip the `data:<mime>;base64,` prefix: Gemini wants raw base64.
            let b64 = b64.rsplit_once(',').map_or(b64.as_str(), |(_, d)| d);
            format!(
                "{{\"inline_data\":{{\"mime_type\":{mime},\"data\":{data}}}}}",
                mime = json_string(mime),
                data = json_string(b64)
            )
        }
        // No local bytes (or a format Gemini rejects): let it fetch the URL.
        _ => format!(
            "{{\"file_data\":{{\"mime_type\":\"image/jpeg\",\"file_uri\":{}}}}}",
            json_string(image_url),
        ),
    };
    format!(
        "{{\"system_instruction\":{{\"parts\":[{{\"text\":{sys}}}]}},\
\"contents\":[{{\"role\":\"user\",\"parts\":[\
{{\"text\":{prompt}}},{image_part}\
]}}],\
\"generationConfig\":{{\"maxOutputTokens\":{max_tokens},\"temperature\":0.4}}}}",
        sys = json_string("You are a precise accessibility assistant."),
        prompt = json_string(prompt),
        max_tokens = opts.max_tokens,
    )
}

/// Whether the provider accepts inline uploads of this MIME type ([`More`]).
fn provider_accepts_mime(provider: Provider, mime: &str) -> bool {
    match provider {
        Provider::Synthetic => true,
        Provider::Gemini => matches!(
            mime,
            "image/png" | "image/jpeg" | "image/webp" | "image/heic" | "image/heif"
        ),
    }
}

fn unsupported_format_message(provider: Provider) -> String {
    let format = "JPEG, PNG, GIF, WebP or TIFF";
    match provider {
        Provider::Synthetic => format!("unsupported image format (need {format})"),
        Provider::Gemini => {
            format!("unsupported image format (Gemini needs JPEG, PNG or WebP; input looked like neither {format})")
        }
    }
}

/// Normalize a caller-supplied MIME hint: lowercase `type/subtype` only.
pub fn sanitize_mime(hint: &str) -> Option<&str> {
    let mime = hint.split(';').next().unwrap_or("").trim();
    (mime.len() <= MAX_MIME_HINT
        && mime.split_once('/').is_some_and(|(t, s)| {
            !t.is_empty()
                && !s.is_empty()
                && !s.contains('/')
                && mime.bytes().all(|b| b.is_ascii_graphic())
        }))
    .then_some(mime)
}

/// Parse a provider response into cleaned alt text.
pub fn extract_response(json: &str, provider: Provider) -> Result<String, String> {
    match provider {
        Provider::Synthetic => extract_alt_text(json),
        Provider::Gemini => extract_gemini_alt_text(json),
    }
}

/// Parse Gemini's `candidates[*].content.parts[*].text`, ignoring `thought`
/// parts, and surface safety blocks / truncation with a clear message.
pub fn extract_gemini_alt_text(json: &str) -> Result<String, String> {
    if std::env::var_os("ALT_DEBUG").is_some() {
        eprintln!("[alt-debug] raw Gemini response:\n{json}");
    }
    let text = find_gemini_text(json);
    let cleaned = text.as_deref().map(clean_alt).unwrap_or_default();
    if !cleaned.is_empty() {
        return Ok(cleaned);
    }
    let blocked = find_key_string(json, "blockReason")
        .or_else(|| find_key_string(json, "finishReason").filter(|r| r != "STOP"));
    let truncated = !json.contains("\"text\"")
        && json.to_ascii_uppercase().contains("\"MAX_TOKENS\"");
    Err(if truncated && blocked.as_deref() != Some("SAFETY") {
        "model ran out of tokens before producing alt text; \
         raise --max-tokens (reasoning models need headroom)"
            .into()
    } else if let Some(reason) = blocked.filter(|r| r != "STOP") {
        format!("Gemini returned no alt text (reason: {reason})")
    } else {
        format!("could not find Gemini content in API response: {}", snippet(json))
    })
}

/// Scan the JSON for every `"text":"…"` part and return the first that does
/// not belong to a `"thought":true` part (reasoning models emit those first).
fn find_gemini_text(json: &str) -> Option<String> {
    let needle = "\"text\"";
    let mut search_from = 0;
    while let Some(rel) = json[search_from..].find(needle) {
        let at = search_from + rel + needle.len();
        search_from = at;
        let rest = json[at..].trim_start();
        let Some(rest) = rest.strip_prefix(':') else { continue };
        let Some(decoded) = parse_json_string(rest.trim_start()) else { continue };
        // Look at this part object: a `"thought":true` on either side of the
        // text marks it as hidden reasoning. Parts end at `},` or `}`.
        let obj_start = json[..at].rfind("},{").or_else(|| json[..at].rfind('{')).unwrap_or(0);
        let obj_end = json[at..].find('}').map_or(json.len(), |i| at + i);
        let part = &json[obj_start..obj_end];
        if part.contains("\"thought\":true") || part.contains("\"thought\": true") {
            continue;
        }
        if !decoded.trim().is_empty() {
            return Some(decoded);
        }
    }
    None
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

pub(crate) fn detect_mime(b: &[u8]) -> Option<&'static str> {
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

pub(crate) fn build_prompt(lang: &str, tone: &str) -> String {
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

pub(crate) fn build_request_body(model: &str, image_url: &str, prompt: &str, max_tokens: u32) -> String {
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

pub(crate) fn base64_data_url(mime: &str, bytes: &[u8]) -> String {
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

pub(crate) fn extract_alt_text(json: &str) -> Result<String, String> {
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

    // ---- Gemini provider ---------------------------------------------------

    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0, 0, 0, 0];

    fn gemini_opts() -> Options {
        Options { provider: Provider::Gemini, ..Options::default() }
    }

    #[test]
    fn provider_parsing_and_default_model() {
        assert_eq!("gemini".parse::<Provider>().unwrap(), Provider::Gemini);
        assert_eq!("GOOGLE".parse::<Provider>().unwrap(), Provider::Gemini);
        assert_eq!("synthetic".parse::<Provider>().unwrap(), Provider::Synthetic);
        assert!("openai".parse::<Provider>().is_err());
        assert_eq!(Provider::Synthetic.default_model(), "syn:small:vision");
        assert_eq!(Provider::Gemini.default_model(), "gemini-3.5-flash-lite");
        let opts = gemini_opts();
        assert!(request_url(&opts).ends_with("/models/gemini-3.5-flash-lite:generateContent"));
        assert!(request_url(&Options::default()).contains("synthetic.new"));
    }

    #[test]
    fn attribution_names_provider_and_model() {
        assert_eq!(
            Options::default().with_attribution("A red mug."),
            "A red mug. (via Synthetic.new · syn:small:vision)"
        );
        assert_eq!(
            gemini_opts().with_attribution("빨간 머그컵."),
            "빨간 머그컵. (via Google Gemini · gemini-3.5-flash-lite)"
        );
        let opts = Options { model: "custom:model".into(), ..Options::default() };
        assert_eq!(
            opts.with_attribution("x"),
            "x (via Synthetic.new · custom:model)"
        );
    }

    #[test]
    fn model_override_wins_over_provider_default() {
        let opts = Options {
            provider: Provider::Gemini,
            model: "gemini-3.8-flash".into(),
            ..Options::default()
        };
        assert!(request_url(&opts).contains("/models/gemini-3.8-flash:generateContent"));
        assert!(request_headers(&opts, "k").iter().any(|(n, _)| n == "x-goog-api-key"));
    }

    #[test]
    fn request_headers_match_provider() {
        let syn = request_headers(&Options::default(), "sk");
        assert!(syn.iter().any(|(n, v)| n == "Authorization" && v == "Bearer sk"));
        let gem = request_headers(&gemini_opts(), "gk");
        assert!(gem.iter().any(|(n, v)| n == "x-goog-api-key" && v == "gk"));
        assert!(!gem.iter().any(|(n, _)| n == "Authorization"));
        assert_eq!(api_key_env_var(Provider::Synthetic), "SYNTHETIC_API_KEY");
        assert_eq!(api_key_env_var(Provider::Gemini), "GEMINI_API_KEY");
    }

    #[test]
    fn gemini_body_has_inline_base64_without_data_url() {
        let body = build_provider_request(
            &gemini_opts(),
            Some(("image/png", PNG)),
            "ignored",
            "describe",
        );
        assert!(body.contains("\"inline_data\":{\"mime_type\":\"image/png\",\"data\":\""));
        assert!(!body.contains("data:image/png;base64,"));
        assert!(body.contains("\"system_instruction\""));
        assert!(body.contains("\"maxOutputTokens\":2048"));
        assert!(body.contains("\"text\":\"describe\""));
        assert!(!body.contains("image_url"));
    }

    #[test]
    fn gemini_body_falls_back_to_file_data_for_url() {
        let body =
            build_provider_request(&gemini_opts(), None, "https://x.test/a.jpg", "p");
        assert!(body.contains("\"file_data\":{\"mime_type\":\"image/jpeg\",\"file_uri\":\"https://x.test/a.jpg\"}"));
    }

    #[test]
    fn parses_gemini_candidate_text() {
        let body = r#"{"candidates":[{"content":{"parts":[{"text":"A red mug on a desk."}],"role":"model"},"finishReason":"STOP"}]}"#;
        assert_eq!(extract_gemini_alt_text(body).unwrap(), "A red mug on a desk.");
        assert_eq!(extract_response(body, Provider::Gemini).unwrap(), "A red mug on a desk.");
    }

    #[test]
    fn skips_gemini_thought_parts() {
        let body = r#"{"candidates":[{"content":{"parts":[
            {"text":"Let me look closely.","thought":true},
            {"text":"Two cats sleeping on a sofa."}
        ]}}]}"#;
        assert_eq!(extract_gemini_alt_text(body).unwrap(), "Two cats sleeping on a sofa.");
    }

    #[test]
    fn gemini_reports_block_and_truncation() {
        let blocked = r#"{"promptFeedback":{"blockReason":"SAFETY"}}"#;
        assert!(extract_gemini_alt_text(blocked).unwrap_err().contains("SAFETY"));
        let cut = r#"{"candidates":[{"content":{"parts":[]},"finishReason":"MAX_TOKENS"}]}"#;
        assert!(extract_gemini_alt_text(cut).unwrap_err().contains("--max-tokens"));
    }

    #[test]
    fn gemini_generate_posts_inline_bytes_and_parses() {
        let mut opts = gemini_opts();
        opts.lang = "ko".into();
        let mut seen = (String::new(), String::new());
        let alt = generate(PNG, &opts, |url, body| {
            seen = (url.to_string(), body.to_string());
            Ok(r#"{"candidates":[{"content":{"parts":[{"text":"빨간 컵"}]}}]}"#.to_string())
        })
        .unwrap();
        assert_eq!(alt, "빨간 컵");
        assert!(seen.0.ends_with(":generateContent"));
        assert!(seen.1.contains("\"inline_data\""));
        assert!(seen.1.contains("Korean"));
    }

    #[test]
    fn gemini_rejects_gif_bytes() {
        let gif = [b"GIF89a", &[0u8; 8][..]].concat();
        let err = generate(&gif, &gemini_opts(), |_, _| Ok(String::new())).unwrap_err();
        assert!(err.contains("image/gif"), "unexpected error: {err}");
        assert!(err.contains("Gemini"));
    }

    #[test]
    fn gemini_url_requires_downloaded_bytes() {
        let err = generate_url_or_bytes("https://x.test/a.jpg", None, &gemini_opts(), |_, _| {
            Ok(String::new())
        })
        .unwrap_err();
        assert!(err.contains("needs the image bytes"));

        let mut seen = String::new();
        let alt = generate_url_or_bytes(
            "https://x.test/a.jpg",
            Some(("image/png", PNG)),
            &gemini_opts(),
            |_, body| {
                seen = body.to_string();
                Ok(r#"{"candidates":[{"content":{"parts":[{"text":"ok"}]}}]}"#.to_string())
            },
        )
        .unwrap();
        assert_eq!(alt, "ok");
        assert!(seen.contains("\"inline_data\":{\"mime_type\":\"image/png\""));
    }

    #[test]
    fn sanitize_mime_accepts_only_type_subtype() {
        assert_eq!(sanitize_mime("image/png"), Some("image/png"));
        assert_eq!(sanitize_mime(" image/webp; charset=binary"), Some("image/webp"));
        assert_eq!(sanitize_mime("text/html"), Some("text/html"));
        assert_eq!(sanitize_mime(""), None);
        assert_eq!(sanitize_mime("image"), None);
        assert_eq!(sanitize_mime("image/png/x"), None);
        assert_eq!(sanitize_mime("image/pn g"), None);
    }

    #[test]
    fn gemini_retries_transient_errors() {
        let mut opts = gemini_opts();
        opts.retries = 1;
        let mut calls = 0;
        let alt = generate(PNG, &opts, |_, _| {
            calls += 1;
            if calls == 1 {
                Err("API returned HTTP 503: busy".to_string())
            } else {
                Ok(r#"{"candidates":[{"content":{"parts":[{"text":"ok"}]}}]}"#.to_string())
            }
        })
        .unwrap();
        assert_eq!(alt, "ok");
        assert_eq!(calls, 2);
    }

    #[test]
    fn synthetic_inline_bytes_become_data_url() {
        // Regression: inline bytes must reach Synthetic as a `data:` URL, not
        // as the placeholder URL the caller passes alongside them.
        let body = build_provider_request(
            &Options::default(),
            Some(("image/png", PNG)),
            "https://inline.invalid/",
            "p",
        );
        assert!(body.contains("\"url\":\"data:image/png;base64,"));
        assert!(!body.contains("inline.invalid"));
    }
}

// ---------------------------------------------------------------------------
// WASM component guest (WASI preview 3). Exports BOTH `wasi:cli/run` (CLI)
// and `lachuoi:alt-text/alt` (reusable interface). Bindings are generated here
// with wit-bindgen from `wit/`.
// ---------------------------------------------------------------------------
#[cfg(target_arch = "wasm32")]
#[allow(warnings)]
mod wasi_http;

#[cfg(target_arch = "wasm32")]
mod wasm_guest {
    use wasip3::wit_bindgen::rt::async_support::{StreamReader, StreamWriter};
    use wasip3::cli;

    use crate::{api_key_env_var, ensure_success, extract_response, json_string, Options, Provider};

    wit_bindgen::generate!({ world: "alt-text", path: "wit", generate_all });

    struct Component;

    // ---- reusable library exports (async) -----------------------------------

    impl exports::lachuoi::alt_text::alt::Guest for Component {
        async fn generate(
            image: Vec<u8>,
            mime: String,
            provider: String,
            lang: String,
            tone: String,
        ) -> Result<String, exports::lachuoi::alt_text::alt::Error> {
            let opts = Options {
                provider: provider.parse().map_err(classify)?,
                lang,
                tone,
                ..Options::default()
            };
            generate_bytes(Source::Bytes((image, mime)), &opts)
                .await
                .map(|alt| opts.with_attribution(&alt))
                .map_err(classify)
        }

        async fn generate_from_url(
            url: String,
            provider: String,
            lang: String,
            tone: String,
        ) -> Result<String, exports::lachuoi::alt_text::alt::Error> {
            let opts = Options {
                provider: provider.parse().map_err(classify)?,
                lang,
                tone,
                ..Options::default()
            };
            generate_bytes(Source::Url(url), &opts)
                .await
                .map(|alt| opts.with_attribution(&alt))
                .map_err(classify)
        }
    }

    // ---- CLI export (`wasi:cli/run`, async) ---------------------------------

    impl exports::wasi::cli::run::Guest for Component {
        async fn run() -> Result<(), ()> {
            match run_cli().await {
                Ok(()) => Ok(()),
                Err(e) => {
                    stderr(&format!("image-alt-text: {e}\n")).await;
                    Err(())
                }
            }
        }
    }

    export!(Component);

    /// Image already in memory (plus an optional MIME hint).
    #[derive(Clone)]
    enum Source {
        Bytes((Vec<u8>, String)),
        Url(String),
    }

    /// Generate alt text from bytes or a URL. Gemini always needs bytes, so a
    /// URL is downloaded first; Synthetic lets its API fetch the URL.
    async fn generate_bytes(src: Source, opts: &Options) -> Result<String, String> {
        if opts.provider == Provider::Synthetic {
            if let Source::Url(url) = &src {
                require_http_url(url)?;
                return post_and_retry(url, None, opts).await;
            }
        }
        let (mime, bytes) = match src {
            // Sniff from magic bytes; fall back to the caller's MIME hint.
            Source::Bytes((bytes, hint)) => {
                let mime = crate::detect_mime(&bytes)
                    .map(str::to_string)
                    .or_else(|| crate::sanitize_mime(&hint).map(str::to_string))
                    .unwrap_or_default();
                (mime, bytes)
            }
            Source::Url(url) => {
                let url = require_http_url(&url)?.to_string();
                fetch_image(&url).await?
            }
        };
        post_and_retry("https://inline.invalid/", Some((&mime, &bytes)), opts).await
    }

    fn require_http_url(url: &str) -> Result<&str, String> {
        if url.starts_with("http://") || url.starts_with("https://") {
            Ok(url)
        } else {
            Err(format!("image URL must start with http(s)://: {url}"))
        }
    }

    /// Build the provider request and POST it, retrying transient failures.
    async fn post_and_retry(
        image_url: &str,
        image: Option<(&str, &[u8])>,
        opts: &Options,
    ) -> Result<String, String> {
        let key = api_key(opts.provider)?;
        let api_url = match (opts.provider, env("SYNTHETIC_API_URL")) {
            (Provider::Synthetic, Some(base)) => base,
            _ => crate::request_url(opts),
        };
        let prompt = crate::build_prompt(&opts.lang, &opts.tone);
        let body = crate::build_provider_request(opts, image, image_url, &prompt);
        if std::env::var_os("ALT_DEBUG").is_some() {
            let shown = if body.len() > 600 {
                format!("{}… ({} bytes)", &body[..600], body.len())
            } else {
                body.clone()
            };
            stderr(&format!("[alt-debug] POST {api_url}\n{shown}\n")).await;
        }
        let headers: Vec<(String, Vec<u8>)> = crate::request_headers(opts, &key)
            .into_iter()
            .map(|(k, v)| (k, v.into_bytes()))
            .collect();

        let mut attempt = 0u32;
        loop {
            match super::wasi_http::http_request(
                wasip3::http::types::Method::Post,
                &api_url,
                headers.clone(),
                Some(body.clone().into_bytes()),
            )
            .await
            {
                Ok((status, bytes)) => {
                    let text = String::from_utf8(bytes)
                        .map_err(|_| "response was not UTF-8".to_string())?;
                    if let Err(e) = ensure_success(status, &text) {
                        if attempt < opts.retries && crate::is_retryable(&e) {
                            attempt += 1;
                            continue;
                        }
                        return Err(e);
                    }
                    return extract_response(&text, opts.provider);
                }
                Err(e) if attempt < opts.retries && crate::is_retryable(&e) => {
                    attempt += 1;
                    stderr(&format!("image-alt-text: transient error, retrying ({attempt}): {e}\n"))
                        .await;
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn env(name: &str) -> Option<String> {
        cli::environment::get_environment()
            .into_iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v)
    }

    fn api_key(provider: Provider) -> Result<String, String> {
        let name = api_key_env_var(provider);
        env(name)
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| format!("{name} is not set"))
    }

    /// Download a remote image (needed for Gemini) and return `(mime, bytes)`.
    async fn fetch_image(url: &str) -> Result<(String, Vec<u8>), String> {
        // Clear any redirect left over from an earlier request in this run.
        *super::wasi_http::last_redirect().lock().unwrap_or_else(|e| e.into_inner()) = None;
        let mut url = url.to_string();
        let mut result = super::wasi_http::http_request(
            wasip3::http::types::Method::Get,
            &url,
            vec![],
            None,
        )
        .await;
        // Follow a few redirects (image CDNs routinely 301 plain names).
        for _ in 0..3 {
            let redirect = match &result {
                Ok((status, _)) if (300..400).contains(status) => {
                    super::wasi_http::last_redirect()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone()
                }
                _ => break,
            };
            let Some(next) = redirect else { break };
            url = resolve_redirect(&url, &next);
            result = super::wasi_http::http_request(
                wasip3::http::types::Method::Get,
                &url,
                vec![],
                None,
            )
            .await;
        }
        // A download flake should not burn the request retry budget.
        let (status, bytes) = match result {
            Ok(ok) => ok,
            Err(e) => return Err(format!("downloading {url}: {e}")),
        };
        if !(200..300).contains(&status) {
            return Err(format!("downloading {url}: HTTP {status}"));
        }
        let mime = crate::detect_mime(&bytes).map(str::to_string).unwrap_or_else(|| "image/jpeg".into());
        Ok((mime, bytes))
    }

    /// Resolve a `Location` header against the URL that produced it.
    fn resolve_redirect(base: &str, location: &str) -> String {
        if location.starts_with("http://") || location.starts_with("https://") {
            return location.to_string();
        }
        let origin = base.split_once("://").map(|(s, rest)| {
            let host = rest.split('/').next().unwrap_or("");
            format!("{s}://{host}")
        });
        if let Some(origin) = origin {
            if location.starts_with('/') {
                return format!("{origin}{location}");
            }
        }
        location.to_string()
    }

    fn classify(e: String) -> exports::lachuoi::alt_text::alt::Error {
        use exports::lachuoi::alt_text::alt::Error;
        if e.contains("empty image") {
            Error::EmptyImage
        } else if e.contains("unsupported image format") || e.contains("not supported by Gemini") {
            Error::UnsupportedFormat
        } else if e.contains("larger than") {
            Error::TooLarge
        } else if e.contains("content") || e.contains("empty alt") {
            Error::NoContent(e)
        } else {
            Error::RequestFailed(e)
        }
    }

    // ---- CLI parsing + p3 stdio --------------------------------------------

    async fn run_cli() -> Result<(), String> {
        let args: Vec<String> = cli::environment::get_arguments().into_iter().skip(1).collect();
        let mut input: Option<String> = None;
        let mut opts = Options::default();
        let mut json = false;

        let mut i = 0;
        while i < args.len() {
            let arg = args[i].clone();
            let (flag, inline) = match arg.split_once('=') {
                Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
                _ => (arg.clone(), None),
            };
            let mut need = |i: &mut usize| -> Result<String, String> {
                match &inline {
                    Some(v) => Ok(v.clone()),
                    None => {
                        *i += 1;
                        args.get(*i).cloned().ok_or_else(|| format!("{flag} needs a value"))
                    }
                }
            };
            match flag.as_str() {
                "-h" | "--help" => {
                    stdout(HELP).await;
                    return Ok(());
                }
                "-V" | "--version" => {
                    stdout(&format!("image-alt-text {}\n", env!("CARGO_PKG_VERSION"))).await;
                    return Ok(());
                }
                "--json" => json = true,
                "--url" => {
                    if input.is_some() {
                        return Err("give either a URL or an image path, not both".into());
                    }
                    input = Some(need(&mut i)?);
                }
                "--provider" => opts.provider = need(&mut i)?.parse::<Provider>()?,
                "--model" => opts.model = need(&mut i)?,
                "--lang" => opts.lang = need(&mut i)?,
                "--tone" => opts.tone = need(&mut i)?,
                "--max-tokens" => {
                    opts.max_tokens = need(&mut i)?.parse().map_err(|_| "--max-tokens expects a number")?
                }
                "--retries" => {
                    opts.retries = need(&mut i)?.parse().map_err(|_| "--retries expects a number")?
                }
                s if s.starts_with("--") => return Err(format!("unknown option: {s}")),
                s => {
                    if input.is_some() {
                        return Err(format!("unexpected extra argument: {s}"));
                    }
                    input = Some(s.to_string());
                }
            }
            i += 1;
        }

        let input = input.ok_or("missing image path (use '-' for stdin)")?;
        let lowered = input.to_ascii_lowercase();
        let alt = if lowered.starts_with("http://") || lowered.starts_with("https://") {
            generate_bytes(Source::Url(input), &opts).await
        } else {
            let bytes = read_input(&input).await?;
            generate_bytes(Source::Bytes((bytes, String::new())), &opts).await
        }?;

        if json {
            stdout(&format!(
                "{{\"alt\":{},\"provider\":{},\"model\":{},\"lang\":{}}}\n",
                json_string(&alt),
                json_string(opts.provider.as_str()),
                json_string(opts.model()),
                json_string(&opts.lang)
            ))
            .await;
        } else {
            stdout(&format!("{}\n", opts.with_attribution(&alt))).await;
        }
        Ok(())
    }

    async fn read_input(path: &str) -> Result<Vec<u8>, String> {
        if path == "-" {
            let (reader, _err) = cli::stdin::read_via_stream();
            Ok(reader.collect().await)
        } else {
            read_file_via_preopen(path).await
        }
    }

    async fn read_file_via_preopen(path: &str) -> Result<Vec<u8>, String> {
        use wasip3::filesystem::types::{DescriptorFlags, OpenFlags, PathFlags};
        let mut last = "no preopened directory matches the path; run with `--dir .`".to_string();
        for (dir, guest) in wasip3::filesystem::preopens::get_directories() {
            let guest = guest.trim_end_matches('/');
            // A preopen's guest path may be "", "/" or "." for the cwd.
            let at_root = guest.is_empty() || guest == "/" || guest == ".";
            let rel = if at_root {
                path.trim_start_matches('/').trim_start_matches("./").to_string()
            } else if let Some(r) = path.strip_prefix(&format!("{guest}/")) {
                r.to_string()
            } else {
                continue;
            };
            match dir
                .open_at(PathFlags::empty(), rel.clone(), OpenFlags::empty(), DescriptorFlags::READ)
                .await
            {
                Ok(file) => {
                    let (reader, _err) = file.read_via_stream(0);
                    return Ok(reader.collect().await);
                }
                Err(e) => last = format!("open {rel}: {e:?}"),
            }
        }
        Err(last)
    }

    async fn stdout(s: &str) {
        let (mut w, r) = wasip3::wit_stream::new::<u8>();
        let fut = cli::stdout::write_via_stream(r);
        let _ = w.write_all(s.as_bytes().to_vec()).await;
        drop(w);
        let _ = fut.await;
    }

    async fn stderr(s: &str) {
        let (mut w, r) = wasip3::wit_stream::new::<u8>();
        let fut = cli::stderr::write_via_stream(r);
        let _ = w.write_all(s.as_bytes().to_vec()).await;
        drop(w);
        let _ = fut.await;
    }

    #[allow(dead_code)]
    fn _assert_stream_types(_: StreamWriter<u8>, _: StreamReader<u8>) {}

    const HELP: &str = "image-alt-text — SNS/micro-blog alt text from an image

USAGE:
    image-alt-text <image-or-url> [options]
    cat pic.jpg | image-alt-text - [options]

OPTIONS:
    --url <https://…>    Treat the input as a remote image URL
    --provider <name>    `synthetic` (default) or `gemini`
    --model <id>         Override the provider model
                         (synthetic: syn:small:vision, gemini: gemini-3.5-flash-lite)
    --lang <code|auto>   Output language (en, ko, ja, …) or `auto`. Default: en
    --tone <concise|detailed|playful>          Default: concise
    --max-tokens <n>     Max completion tokens. Default: 2048
    --retries <n>        Extra attempts on transient errors. Default: 3
    --json               Emit {\"alt\":..,\"provider\":..,\"model\":..,\"lang\":..}
                         (plain output ends with `(via <provider> · <model>)`)
    -h, --help / -V, --version

ENV: SYNTHETIC_API_KEY (default provider), GEMINI_API_KEY (--provider gemini),
     SYNTHETIC_API_URL (optional), ALT_DEBUG

Models: syn:small:vision (synthetic), gemini-3.5-flash-lite (gemini)
";
}
