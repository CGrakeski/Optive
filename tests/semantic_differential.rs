#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use optive::{
    bc_cache,
    value::Value,
    vm::{OutputSink, OutputStream, Vm},
};

#[derive(Debug, PartialEq)]
struct Observation {
    value: Result<String, (String, String)>,
    output: Vec<(bool, String)>,
}

// Include the representation and recursively include element types. Numeric equality
// alone would conceal accidental rational -> float or sized -> unsized conversion.
fn fingerprint(value: &Value) -> String {
    match value {
        Value::List(items) => format!(
            "list:{:?}",
            items.borrow().iter().map(fingerprint).collect::<Vec<_>>()
        ),
        Value::Tuple(items) => format!(
            "tuple:{:?}",
            items.iter().map(fingerprint).collect::<Vec<_>>()
        ),
        Value::Dict(items) => {
            let mut entries: Vec<_> = items
                .borrow()
                .iter()
                .map(|(key, value)| {
                    (
                        fingerprint(&optive::value::value_key_to_value(key)),
                        fingerprint(value),
                    )
                })
                .collect();
            entries.sort();
            format!("dict:{entries:?}")
        }
        Value::Num(number) => format!("num:{number:?}"),
        Value::Sized(number) => format!("sized:{number:?}"),
        _ => format!("{}:{}", value.type_name(), value.display_string()),
    }
}

fn observe(source: &str, cached: bool) -> Observation {
    let output = Arc::new(Mutex::new(Vec::new()));
    let captured = output.clone();
    let mut vm = Vm::with_workers(1);
    vm.set_output_sink(OutputSink::new(move |stream, text| {
        captured
            .lock()
            .unwrap()
            .push((stream == OutputStream::Stderr, text.to_string()));
    }));
    let result = optive::compile(source).and_then(|program| {
        let program = if cached {
            bc_cache::decode_program(&bc_cache::encode_program(&program)?)?
        } else {
            program
        };
        vm.load_program(program)?;
        vm.run()
    });
    let value = result
        .map(|v| fingerprint(&v))
        .map_err(|e| (format!("{:?}", e.kind()), e.message().to_string()));
    let events = output.lock().unwrap().clone();
    Observation {
        value,
        output: events,
    }
}

#[test]
fn execution_paths_preserve_types_errors_and_ordered_effects() {
    let cases = [
        "print(\"first\")\n[1 / 3 + 1 / 6, 7i32, 123456789012345678901234567890]",
        "var n = 0\nfunc bump() { n = n + 1\nreturn true }\nfalse and bump()\ntrue or bump()\nprint(n)\nn",
        "func pair(a, b) { print(a, b)\nreturn [a, b] }\npair(*[1], **{\"b\": 2})",
        "func factory(n) { return do(x) { n + x } }\nlet f = factory(40)\nf(2)",
        "func twice(x:: num) => num { x * 2 }\ntwice(21)",
        "let { a = x, b = y } = {\"a\": 2, \"b\": 3}\n[x, y]",
        "var n = 0\nfor (i in [1, 2, 3]) { if (i == 3) { break }\nn = n + i }\nn",
        "func f() { defer { print(\"cleanup\") }\nthrow ValueError(\"failure\") }\ntry { f() } catch (e: ValueError) { print(e.message) }\n42",
        "print(\"before error\")\n1 / 0",
        "let t = go do { throw ValueError(\"task failure\") }\ntry { await t } catch (e: ValueError) { print(e.message) }\n42",
    ];
    for source in cases {
        let expected = observe(source, false);
        if !source.ends_with("1 / 0") {
            assert!(
                expected.value.is_ok(),
                "invalid fixture {source}: {expected:?}"
            );
        }
        let formatted = optive::fmt::format_source(source).unwrap();
        assert_eq!(observe(&formatted, false), expected, "formatter: {source}");
        // Runtime-resolved return annotation expressions are deliberately not
        // serializable yet; this case still exercises formatter and both AST paths.
        if !source.starts_with("func twice(") {
            assert_eq!(observe(source, true), expected, "bytecode: {source}");
        }
        let ast = format!("eval(std.ast.parse({source:?}))");
        assert_eq!(observe(&ast, false), expected, "AST: {source}");
        let ast_roundtrip =
            format!("eval(std.ast.parse(std.ast.unparse(std.ast.parse({source:?}))))");
        assert_eq!(
            observe(&ast_roundtrip, false),
            expected,
            "AST roundtrip: {source}"
        );
    }
}

#[test]
fn constant_folding_preserves_exact_values_and_types() {
    // CTFE intentionally excludes output, mutation, tasks and runtime closures.
    for expression in ["1 / 3 + 1 / 6", "7i32", "2 ** 100", "(1, 2, 3)"] {
        assert_eq!(
            observe(&format!("const result = {expression}\nresult"), false),
            observe(expression, false),
            "{expression}"
        );
    }
}

#[test]
fn internal_format_identifiers_remain_one() {
    assert_eq!(optive::versions::INTERFACE_FORMAT_VERSION, 1);
    assert_eq!(optive::versions::BYTECODE_FORMAT_VERSION, 1);
    assert_eq!(optive::versions::BUNDLE_FORMAT_VERSION, 1);
    assert_eq!(optive::versions::COMPILER_CACHE_REVISION, 1);
    assert_eq!(optive::versions::EMBED_API_VERSION, 1);
}

#[test]
fn function_descriptors_survive_bytecode_roundtrip() {
    let source = "func work() cancel_flag{stop} display_as(\"worker\") { return stop.requested() }\nlet t = go work()\nt.cancel()\nawait t";
    let expected = observe(source, false);
    assert_eq!(expected.value, Ok("bool:true".to_string()));
    assert_eq!(observe(source, true), expected);
}

#[test]
fn module_build_and_bundle_preserve_initialization_and_exact_values() {
    use std::{fs, process::Command};
    let root = std::env::temp_dir().join(format!(
        "optive-differential-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"differential\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/config.tive"),
        "print(\"initialize once\")\nexport const VALUE = 1 / 3\nexport const SIZED = 7i32\n",
    )
    .unwrap();
    fs::write(root.join("src/main.tive"), "import config\nimport config as again\nprint(config.VALUE + again.VALUE)\nprint(type(config.SIZED))\n").unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_Optive"))
            .arg("--quiet")
            .args(args)
            .current_dir(&root)
            .env("OPTIVE_HOME", root.join("home"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        (out.stdout, out.stderr)
    };
    let ordinary = run(&["run"]);
    assert_eq!(
        String::from_utf8_lossy(&ordinary.0)
            .matches("initialize once")
            .count(),
        1
    );
    run(&["build", "--bundle"]);
    assert_eq!(run(&["run"]), ordinary, "cached source");
    assert_eq!(run(&["run", ".optive/build/app.tivb"]), ordinary, "bundle");
    fs::remove_dir_all(&root).unwrap();
}
