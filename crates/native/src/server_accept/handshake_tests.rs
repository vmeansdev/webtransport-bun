use super::ErrorChain;

#[derive(Debug)]
struct Layer(&'static str, Option<Box<Layer>>);

impl std::fmt::Display for Layer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Layer {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.1.as_deref().map(|inner| inner as _)
    }
}

#[test]
fn an_error_chain_lists_every_source_outermost_first() {
    let error = Layer(
        "handshake",
        Some(Box::new(Layer(
            "tls",
            Some(Box::new(Layer("bad cert", None))),
        ))),
    );
    assert_eq!(
        ErrorChain(&error).to_string(),
        "handshake <- tls <- bad cert"
    );
    assert_eq!(ErrorChain(&Layer("alone", None)).to_string(), "alone");
}
