//! Generate or verify `docs/dev/api-signatures.md`.
//!
//! Usage:
//!   api-reference                 rewrite the checked-in reference
//!   api-reference --check         fail if the checked-in reference is stale
//!   api-reference --stdout        print the reference to stdout
//!   api-reference --output PATH   write to PATH instead of the default location

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let reference = optive::api_registry::reference_markdown();
    if args.iter().any(|arg| arg == "--check") {
        let path = default_path();
        if std::fs::read_to_string(&path)? != reference {
            return Err("API reference is stale; run cargo run --bin api-reference".into());
        }
        return Ok(());
    }
    if args.iter().any(|arg| arg == "--stdout") {
        print!("{reference}");
        return Ok(());
    }
    let path = args
        .windows(2)
        .find(|pair| pair[0] == "--output")
        .map(|pair| std::path::PathBuf::from(&pair[1]))
        .unwrap_or_else(default_path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, reference)?;
    Ok(())
}

fn default_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/dev/api-signatures.md")
}
