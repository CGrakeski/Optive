//! Generate valid seeds; mutations can then reach deep decoder/verifier paths.
use optive::{
    bc_cache,
    bundle::{BundleImage, BundleModule},
    module_interface::{ModuleInterface, interface_digest_of},
};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::path::PathBuf::from(
        std::env::args()
            .nth(1)
            .unwrap_or_else(|| "tools/fuzz/corpus".to_string()),
    );
    let bytecode = bc_cache::encode_program(&optive::compile("export const ANSWER = 42\nANSWER")?)?;
    let exports = vec![serde_json::from_value(serde_json::json!({
        "name":"ANSWER", "kind":"value", "visibility":"export", "compile_time":true,
        "value":{"kind":"int", "value":42}
    }))?];
    let interface = ModuleInterface {
        format: 1,
        package_id: "__root__".into(),
        module: "src/main.tive".into(),
        source_digest: "source".into(),
        build_digest: "build".into(),
        interface_digest: interface_digest_of("__root__", "src/main.tive", &exports),
        imports: Vec::new(),
        exports,
    };
    let json = serde_json::to_vec(&interface)?;
    let mut image = BundleImage {
        compiler: env!("CARGO_PKG_VERSION").into(),
        entry_package: "__root__".into(),
        entry_module: "src/main.tive".into(),
        ..Default::default()
    };
    image
        .package_entries
        .insert("__root__".into(), "src/main.tive".into());
    image.modules.insert(
        ("__root__".into(), "src/main.tive".into()),
        BundleModule {
            interface_digest: interface.interface_digest,
            interface: json.clone(),
            bytecode: bytecode.clone(),
            dependencies: Vec::new(),
        },
    );
    image.validate()?;
    for (name, bytes) in [
        ("bytecode", bytecode),
        ("interface", json),
        ("bundle", image.encode()?),
    ] {
        std::fs::create_dir_all(root.join(name))?;
        std::fs::write(root.join(name).join("minimal"), bytes)?;
    }
    let functions = optive::compile("func add(a, b) { a + b }\nadd(20, 22)")?;
    std::fs::write(
        root.join("bytecode/functions"),
        bc_cache::encode_program(&functions)?,
    )?;
    Ok(())
}
