// Copyright 2026 Seungjin Kim
//
// Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
// http://www.apache.org/licenses/LICENSE-2.0> or the MIT license
// <LICENSE-MIT or http://opensource.org/licenses/MIT>, at your
// option. This file may not be copied, modified, or distributed
// except according to those terms.

//! One HTTP request via `wasi:http@0.3.0` (WASI preview 3).
//!
//! p3 differs from p2: `client.send` is **async**, request/response bodies are
//! `stream<u8>`, and the request body must be written **concurrently** with
//! `send` (the body stream backpressures until the sender drains it), so the
//! writer runs in a spawned task.

use wasip3::http::client;
use wasip3::http::types::{ErrorCode, Headers, Method, Request, Response, Scheme, Trailers};
use wasip3::wit_future;
use wasip3::wit_stream;
use wasip3::wit_bindgen::rt::async_support::block_on;

/// Send one request; return `(status_code, body_bytes)`.
///
/// The caller is responsible for treating non-2xx as an error.
pub async fn http_request(
    method: Method,
    url: &str,
    headers: Vec<(String, Vec<u8>)>,
    body: Option<Vec<u8>>,
) -> Result<(u16, Vec<u8>), String> {
    let parsed = url::Url::parse(url).map_err(|e| format!("invalid URL {url}: {e}"))?;
    let scheme = match parsed.scheme() {
        "http" => Scheme::Http,
        "https" => Scheme::Https,
        other => Scheme::Other(other.to_string()),
    };
    let host = parsed.host_str().ok_or_else(|| format!("missing host in {url}"))?;
    let authority = match parsed.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    };
    let path = match parsed.query() {
        Some(q) => format!("{}?{}", parsed.path(), q),
        None => parsed.path().to_string(),
    };

    let fields = Headers::new();
    for (k, v) in &headers {
        fields
            .set(&k.clone(), &[v.clone()])
            .map_err(|_| format!("failed to set header {k}"))?;
    }
    if let Some(b) = &body {
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-length")) {
            let _ = fields.set(&"content-length".to_string(), &[b.len().to_string().into_bytes()]);
        }
    }

    // Body stream + trailers future.
    let (writer, reader) = wit_stream::new::<u8>();
    let (_trailers_tx, trailers_rx) =
        wit_future::new::<Result<Option<Trailers>, ErrorCode>>(|| Ok(None));

    // The request takes ownership of the body reader; the returned future
    // signals transmission completion (we await it via `send`).
    let (request, _sent) = Request::new(
        fields,
        body.as_ref().map(|_| reader),
        trailers_rx,
        None,
    );
    request.set_method(&method).map_err(|_| "set method")?;
    request.set_scheme(Some(&scheme)).map_err(|_| "set scheme")?;
    request.set_authority(Some(&authority)).map_err(|_| "set authority")?;
    request.set_path_with_query(Some(&path)).map_err(|_| "set path")?;

    // Write the body in a spawned task so `send` can drain it concurrently.
    if let Some(b) = body {
        let mut writer = writer;
        wasip3::spawn_local(async move {
            let _ = writer.write_all(b).await;
            drop(writer);
        });
    } else {
        drop(writer);
    }

    let response = client::send(request)
        .await
        .map_err(|e| format!("HTTP transport error: {e:?}"))?;
    let status = response.get_status_code();
    // Remember a redirect target before the headers are consumed with the body.
    let location = response
        .get_headers()
        .get(&"location".to_string())
        .into_iter()
        .next()
        // `get` yields one `FieldValue` per attribute entry, each a `Vec<u8>`.
        .map(|values| values.into_iter().collect::<Vec<u8>>())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let body_bytes = read_body(response).await?;
    if let Some(location) = location {
        *last_redirect().lock().unwrap_or_else(|e| e.into_inner()) = Some(location);
    }
    Ok((status, body_bytes))
}

/// `Location` header of the most recent response, if any. The raw-response
/// helper does not surface headers, so redirect-aware callers read it here.
pub fn last_redirect() -> &'static std::sync::Mutex<Option<String>> {
    static LAST: std::sync::OnceLock<std::sync::Mutex<Option<String>>> = std::sync::OnceLock::new();
    LAST.get_or_init(|| std::sync::Mutex::new(None))
}

/// Blocking wrapper for synchronous callers (the CLI runs inside an async
/// `run`, but the core `generate` API is sync via a closure).
pub fn http_request_blocking(
    method: Method,
    url: &str,
    headers: Vec<(String, Vec<u8>)>,
    body: Option<Vec<u8>>,
) -> Result<(u16, Vec<u8>), String> {
    block_on(http_request(method, url, headers, body))
}

async fn read_body(response: Response) -> Result<Vec<u8>, String> {
    let (_res_tx, res_rx) = wit_future::new::<Result<(), ErrorCode>>(|| Ok(()));
    let (reader, _trailers) = Response::consume_body(response, res_rx);
    Ok(reader.collect().await)
}
