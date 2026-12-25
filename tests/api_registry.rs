use std::collections::BTreeSet;

use optive::api_registry::{BUILTINS, STD_EXPORTS, STD_MODULES};
use optive::value::Value;
use optive::vm::Vm;

#[test]
fn structured_signatures_match_runtime_argument_contracts() {
    use optive::api_registry::{Signature, std_arity};
    let print = Signature::parse("print(*values, end: text = \"\\n\")");
    assert!(print.parameters[0].variadic);
    assert!(print.parameters[1].keyword_only);
    assert_eq!(print.arity(), Some((0, None)));
    assert!(Signature::parse("dynamic(...)").dynamic);
    assert_eq!(
        Signature::parse("f(x, opts = [1, 2]) -> text")
            .parameters
            .len(),
        2
    );
    for (name, values) in [
        ("sqrt", vec!["4"]),
        ("pow", vec!["2", "3"]),
        ("clamp", vec!["2", "1", "3"]),
    ] {
        let accepted = std_arity("math", name).unwrap();
        assert_eq!(accepted, (values.len(), Some(values.len())));
        let source = format!("std.math.{name}({})", values.join(","));
        optive::run_source(&source).unwrap();
        for count in [values.len() - 1, values.len() + 1] {
            let source = format!("std.math.{name}({})", vec!["1"; count].join(","));
            let error = optive::run_source(&source).unwrap_err();
            assert_eq!(
                error.kind(),
                optive::ExceptionKind::TypeError,
                "{source}: {error}"
            );
        }
    }
}

fn registry_std() -> BTreeSet<(String, String)> {
    STD_EXPORTS
        .iter()
        .map(|(module, export)| ((*module).to_string(), (*export).to_string()))
        .collect()
}

fn runtime_std() -> (BTreeSet<String>, BTreeSet<(String, String)>) {
    let std = optive::std_modules::build_std_module();
    let std = std.borrow();
    let modules = std.children.keys().cloned().collect();
    let mut exports: BTreeSet<(String, String)> = std
        .exports
        .keys()
        .map(|name| (String::new(), name.clone()))
        .collect();
    for (module, child) in &std.children {
        exports.extend(
            child
                .borrow()
                .export_names()
                .into_iter()
                .map(|name| (module.clone(), name)),
        );
    }
    (modules, exports)
}

#[test]
fn runtime_std_exports_and_registry_are_bidirectionally_equal() {
    let (runtime_modules, runtime_exports) = runtime_std();
    let registry_modules: BTreeSet<String> =
        STD_MODULES.iter().map(|name| (*name).to_string()).collect();
    let registry_exports = registry_std();

    let missing_modules: Vec<_> = runtime_modules
        .difference(&registry_modules)
        .cloned()
        .collect();
    let phantom_modules: Vec<_> = registry_modules
        .difference(&runtime_modules)
        .cloned()
        .collect();
    let missing_exports: Vec<_> = runtime_exports
        .difference(&registry_exports)
        .cloned()
        .collect();
    let phantom_exports: Vec<_> = registry_exports
        .difference(&runtime_exports)
        .cloned()
        .collect();
    assert!(
        missing_modules.is_empty()
            && phantom_modules.is_empty()
            && missing_exports.is_empty()
            && phantom_exports.is_empty(),
        "missing modules: {missing_modules:?}\nphantom modules: {phantom_modules:?}\n\
         missing exports: {missing_exports:?}\nphantom exports: {phantom_exports:?}"
    );
}

#[test]
fn public_runtime_globals_and_registry_are_bidirectionally_equal() {
    let vm = Vm::new();
    let runtime: BTreeSet<String> = vm
        .globals
        .keys()
        .into_iter()
        .filter_map(|name| {
            let value = vm.globals.get(&name).expect("global key has value");
            (!name.starts_with("__")
                && (matches!(
                    value,
                    Value::Builtin(_) | Value::Bool(_) | Value::None | Value::Module(_)
                ) || (name == "type" && matches!(value, Value::TypeRef(_)))))
            .then_some(name)
        })
        .collect();
    let registry: BTreeSet<String> = BUILTINS
        .iter()
        .map(|(name, _)| (*name).to_string())
        .collect();

    let missing: Vec<_> = runtime.difference(&registry).cloned().collect();
    let phantom: Vec<_> = registry.difference(&runtime).cloned().collect();
    assert!(
        missing.is_empty() && phantom.is_empty(),
        "runtime globals missing from registry: {missing:?}\n\
         registry globals missing from runtime: {phantom:?}"
    );
}

#[test]
fn registry_entries_are_visible_to_lsp_completion() {
    fn labels(value: serde_json::Value) -> BTreeSet<String> {
        value
            .as_array()
            .expect("completion array")
            .iter()
            .filter_map(|item| item["label"].as_str().map(str::to_string))
            .collect()
    }

    let globals = labels(optive::lsp::completion("", 0, 0));
    for (name, _) in BUILTINS {
        assert!(globals.contains(*name), "LSP misses global `{name}`");
    }
    let modules = labels(optive::lsp::completion("std.", 0, 4));
    for module in STD_MODULES {
        assert!(
            modules.contains(*module),
            "LSP misses std module `{module}`"
        );
    }
    assert!(
        modules.contains("concat"),
        "LSP misses root export `std.concat`"
    );
    for module in STD_MODULES {
        let source = format!("std.{module}.");
        let got = labels(optive::lsp::completion(&source, 0, source.len()));
        for (_, export) in STD_EXPORTS.iter().filter(|(owner, _)| owner == module) {
            assert!(
                got.contains(*export),
                "LSP misses registry export `std.{module}.{export}`"
            );
        }
    }
}

#[test]
fn every_registry_export_has_lsp_signature_metadata() {
    for (module, export) in STD_EXPORTS {
        assert!(
            optive::api_registry::std_export_sig(module, export).is_some(),
            "missing signature metadata for std.{module}.{export}"
        );
    }
}

#[test]
fn canonical_type_api_names_are_registered_and_old_names_are_gone() {
    let registry: BTreeSet<&str> = BUILTINS.iter().map(|(name, _)| *name).collect();
    assert!(registry.contains("isinstance"));
    assert!(!registry.contains("is_a"));
    assert!(!registry.contains("isinstanceof"));
    assert!(
        BUILTINS
            .iter()
            .any(|(name, sig)| *name == "convert" && *sig == "convert(T, x)")
    );

    let vm = Vm::new();
    assert!(vm.globals.contains_key("isinstance"));
    assert!(!vm.globals.contains_key("is_a"));
    assert!(!vm.globals.contains_key("isinstanceof"));

    let exports = registry_std();
    assert!(exports.contains(&("typing".to_string(), "isinstance".to_string())));
    assert!(!exports.contains(&("typing".to_string(), "isinstanceof".to_string())));
    let (_, runtime_exports) = runtime_std();
    assert!(runtime_exports.contains(&("typing".to_string(), "isinstance".to_string())));
    assert!(!runtime_exports.contains(&("typing".to_string(), "isinstanceof".to_string())));
}

#[test]
fn runtime_global_types_are_the_static_diagnostic_source() {
    let mut vm = Vm::new();
    for name in optive::type_registry::global_type_names() {
        // Lazy globals must resolve through the language before checking storage.
        optive::run_source_in_vm(&mut vm, name, "registry-types.tive").unwrap();
        assert!(
            vm.globals.contains_key(name),
            "runtime misses global type `{name}`"
        );
        let source = format!("let value: {name}\n");
        let diags = optive::lsp::diagnostics(&source, "registry-types.tive");
        assert!(
            !diags
                .iter()
                .any(|(_, _, message)| message.contains("undefined name")),
            "static diagnostics miss global type `{name}`: {diags:?}"
        );
    }
}
