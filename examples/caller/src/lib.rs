#[allow(warnings)]
mod bindings;

struct Component;

impl bindings::exports::wasi::cli::run::Guest for Component {
    fn run() -> Result<(), ()> {
        // Call the imported image-alt-text library component!
        let url = std::env::args().nth(1).unwrap_or_default();
        match bindings::lachuoi::alt_text::alt::generate_from_url(&url, "en", "concise") {
            Ok(text) => {
                println!("CALLER: alt = {text}");
                Ok(())
            }
            Err(e) => {
                println!("CALLER: error = {e:?}");
                Err(())
            }
        }
    }
}

bindings::export!(Component with_types_in bindings);
