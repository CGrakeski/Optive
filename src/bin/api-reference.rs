fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/api-signatures.md");
    let reference = optive::api_registry::reference_markdown();
    if std::env::args().any(|arg| arg == "--check") {
        if std::fs::read_to_string(&path)? != reference {
            return Err("API reference is stale; run cargo run --bin api-reference".into());
        }
    } else {
        std::fs::write(path, reference)?;
    }
    Ok(())
}
