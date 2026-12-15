wit_bindgen::generate!({ world: "caller", path: "wit", generate_all });

struct Component;

async fn out(s: &str) {
    use wasip3::wit_stream;
    let (mut w, r) = wit_stream::new::<u8>();
    let fut = wasip3::cli::stdout::write_via_stream(r);
    let _ = w.write_all(s.as_bytes().to_vec()).await;
    drop(w);
    let _ = fut.await;
}

// Usage: composed.wasm <image-url> [provider]   (provider: synthetic|gemini)
impl exports::wasi::cli0_3_0::run::Guest for Component {
    async fn run() -> Result<(), ()> {
        let args = wasip3::cli::environment::get_arguments();
        let url = args.get(1).cloned().unwrap_or_default();
        let provider = args.get(2).cloned().unwrap_or_else(|| "synthetic".to_string());
        match lachuoi::alt_text::alt::generate_from_url(
            url.clone(),
            provider.clone(),
            "en".to_string(),
            "concise".to_string(),
        )
        .await
        {
            Ok(text) => {
                out(&format!("CALLER [{provider}]: alt = {text}\n")).await;
                Ok(())
            }
            Err(e) => {
                out(&format!("CALLER [{provider}]: error = {e:?}\n")).await;
                Err(())
            }
        }
    }
}

export!(Component);
