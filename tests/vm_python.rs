#![cfg(feature = "python")]
use optive::{runtime::python, value::Value, vm::Vm};

#[test]
fn native_programs_and_python_metadata_do_not_load_the_backend() {
    assert!(!python::backend_loaded());
    let mut vm = Vm::with_workers(1);
    let value =
        optive::run_source_in_vm(&mut vm, "var n=0\nloop (10000) { n=n+1 }\nn", "<test>").unwrap();
    assert_eq!(value.print_string(), "10000");
    assert!(!python::backend_loaded());
    let helper = optive::run_source_in_vm(
        &mut vm,
        "import std.language.{ Python }\nPython.info()[\"loaded\"]",
        "<test>",
    )
    .unwrap();
    assert!(matches!(helper, Value::Bool(false)));
    assert!(!python::backend_loaded());
}

#[test]
fn invalid_library_arguments_do_not_load_the_backend() {
    for call in [
        "Python.from()",
        "Python.from(42)",
        "Python.from(\"math\", 42)",
        "Python.from(\"math\", \"\")",
        "Python.from(\"math\", \"sqrt\", \"extra\")",
    ] {
        let mut vm = Vm::with_workers(1);
        let source = format!("import std.language.{{ Python }}\n{call}");
        let error = optive::run_source_in_vm(&mut vm, &source, "<test>").unwrap_err();
        assert!(error.message().contains("Python.from expects"), "{error}");
    }
    assert!(!python::backend_loaded());
}

#[test]
fn denied_python_import_does_not_probe_or_load_a_backend() {
    let mut vm = Vm::with_workers(1);
    let mut caps = optive::caps::Capabilities::full();
    caps.ffi = false;
    vm.install_caps(caps);
    let error = optive::run_source_in_vm(
        &mut vm,
        "import std.language.{ Python }\nPython.from(\"json\")",
        "<test>",
    )
    .unwrap_err();
    assert!(error.message().contains("FFI disabled"));
    assert!(!python::backend_loaded());
}

#[test]
fn python_library_calls_are_not_compile_time_execution() {
    let source =
        "import std.language.{ Python }\nlet mod = Python.from(\"missing_on_purpose\")\nmod.call()";
    assert!(optive::compile(source).is_ok());
    let program = optive::parse_program(source).unwrap();
    let diagnostics = optive::semantic::analyze_in(&program, "test.tive", &Default::default());
    assert!(!format!("{diagnostics:?}").contains("cannot resolve module"));
    assert!(!python::backend_loaded());
}

#[test]
fn cached_python_import_is_still_resolved_only_at_runtime() {
    let compiled = optive::compile(
        "import std.language.{ Python }\nPython.from(\"missing_on_purpose\", \"call\")",
    )
    .unwrap();
    let encoded = optive::bc_cache::encode_program(&compiled).unwrap();
    assert_eq!(u16::from_le_bytes([encoded[4], encoded[5]]), 1);
    let decoded = optive::bc_cache::decode_program(&encoded).unwrap();
    let mut vm = Vm::with_workers(1);
    let mut caps = optive::caps::Capabilities::full();
    caps.ffi = false;
    vm.install_caps(caps);
    vm.load_program(decoded).unwrap();
    assert!(vm.run().unwrap_err().message().contains("FFI disabled"));
    assert!(!python::backend_loaded());
}
