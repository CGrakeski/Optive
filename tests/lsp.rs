#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
//! `Optive lsp` 库函数：补全 / 悬停 / 诊断 / 签名 / 大纲。

use std::collections::HashMap;

use optive::lsp::{
    completion, completion_in, definition, definition_in, diagnostics, document_symbols, hover,
    hover_in, inlay_hints, references_in, signature_help,
};

fn labels(items: &serde_json::Value) -> Vec<&str> {
    items
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["label"].as_str())
        .collect()
}

#[test]
fn completion_offers_keywords() {
    let items = completion("", 0, 0);
    let labels = labels(&items);
    assert!(labels.contains(&"func"));
    assert!(labels.contains(&"let"));
    assert!(labels.contains(&"std"));
    assert!(labels.contains(&"print"));
    assert!(labels.contains(&"__package__"));
}

#[test]
fn package_global_has_diagnostics_completion_and_hover_support() {
    let source = "print(__package__)\n";
    assert!(diagnostics(source, "t.tive").is_empty());

    let items = completion("__pack", 0, 6);
    let package = items
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["label"] == "__package__")
        .expect("__package__ completion");
    assert_eq!(package["kind"], 6, "predefined value must be a variable");

    let hovered = hover(source, 0, 8);
    assert_eq!(hovered["contents"]["kind"], "plaintext");
    assert!(
        hovered["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("current package name")
    );
}

#[test]
fn completion_std_http_members() {
    let src = "std.http.";
    let items = completion(src, 0, src.chars().count());
    let labels = labels(&items);
    assert!(labels.contains(&"get"));
    assert!(labels.contains(&"serve"));
    assert!(labels.contains(&"request"));
}

#[test]
fn completion_params_inside_func() {
    let src = "func greet(name) {\n  na\n}\n";
    let items = completion(src, 1, 4);
    assert!(labels(&items).contains(&"name"));
}

#[test]
fn completion_works_on_incomplete_source() {
    let src = "func add(a, b) {\n  pr\n";
    let items = completion(src, 1, 4);
    let got = labels(&items);
    assert!(got.contains(&"print"), "{got:?}");

    let items = completion("func add(a, b) {\n  \n", 1, 2);
    let got = labels(&items);
    assert!(got.contains(&"a"), "{got:?}");
    assert!(got.contains(&"b"), "{got:?}");
}

#[test]
fn hover_user_func() {
    let src = "func greet(name) { name }\ngreet(\"x\")\n";
    let hv = hover(src, 1, 0);
    assert_eq!(hv["contents"]["kind"], "plaintext");
    assert_eq!(hv["contents"]["value"], "func greet(name)");
}

#[test]
fn hover_blank_is_null() {
    assert!(hover("   \n", 0, 0).is_null());
}

#[test]
fn diagnostics_parse_error() {
    let d = diagnostics("let x =", "t.tive");
    assert_eq!(d.len(), 1);
}

#[test]
fn diagnostics_undefined_name() {
    let d = diagnostics("print(no_such_name)\n", "t.tive");
    assert!(d.iter().any(|(_, _, m)| m.contains("undefined name")));
}

#[test]
fn diagnostics_pipeline_temporaries_are_defined() {
    // 编译器会把左值存进 __pipe_N；语义分析必须同步声明，
    // 否则 `check` 会对每个管道误报 undefined name at 0:1。
    let d = diagnostics(
        "func double(n) { return n * 2 }\n\
         let a = 5 |> double(_)\n\
         let b = 7 |> double(_) |> double(_)\n\
         print(a, b)\n",
        "t.tive",
    );
    assert!(
        d.is_empty(),
        "pipeline diagnostics should be clean, got {d:?}"
    );
}

#[test]
fn diagnostics_unknown_std_export() {
    let d = diagnostics("std.math.nope_fn\n", "t.tive");
    assert!(d.iter().any(|(_, _, m)| m.contains("unknown export")));
}

#[test]
fn diagnostics_use_registry_arity() {
    let rational = diagnostics("rational(1)\n", "t.tive");
    assert!(
        rational
            .iter()
            .any(|(_, _, message)| message.contains("expects 2 argument")),
        "{rational:?}"
    );
    assert!(
        diagnostics("rational(1, 2)\n", "t.tive").is_empty(),
        "rational accepts exactly two arguments"
    );
    assert!(
        diagnostics("std.math.min(1)\nstd.math.max(1, 2, 3)\n", "t.tive").is_empty(),
        "math min/max accept one or more arguments"
    );
    let empty_min = diagnostics("std.math.min()\n", "t.tive");
    assert!(
        empty_min
            .iter()
            .any(|(_, _, message)| message.contains("expects 1+ argument")),
        "{empty_min:?}"
    );
}

#[test]
fn signature_help_active_arg() {
    let src = "func add(a, b) { a + b }\nadd(1, \n";
    let sh = signature_help(src, 1, 7);
    assert_eq!(sh["signatures"][0]["label"], "func add(a, b)");
    assert_eq!(sh["activeParameter"], 1);
}

#[test]
fn signature_help_highlights_second_param() {
    let src = "func add(a, b) { a + b }\nadd(1, \n";
    let sh = signature_help(src, 1, 7);
    let label = sh["signatures"][0]["label"].as_str().unwrap();
    let start = sh["signatures"][0]["parameters"][1]["label"][0]
        .as_u64()
        .unwrap() as usize;
    let end = sh["signatures"][0]["parameters"][1]["label"][1]
        .as_u64()
        .unwrap() as usize;
    let chars: Vec<char> = label.chars().collect();
    assert_eq!(chars[start..end].iter().collect::<String>(), "b");
}

#[test]
fn outside_descriptor_extends_lsp_symbol_scope() {
    let src = concat!(
        "func outer() {\n",
        "  if (false) { func helper() outside(1) { return 7 } }\n",
        "  helper()\n",
        "}\n",
    );
    let hv = hover(src, 2, 3);
    assert_eq!(hv["contents"]["value"], "func helper()");
    assert!(
        diagnostics(src, "t.tive")
            .iter()
            .all(|(_, _, message)| !message.contains("undefined name `helper`"))
    );
}

#[test]
fn signature_help_shows_types_return_type_and_tracks_nested_commas() {
    let src = concat!(
        "func calculate(values: list, scale :: int = 2) -> int { return scale }\n",
        "calculate([1, 2], \n",
    );
    let sh = signature_help(src, 1, 18);
    assert_eq!(
        sh["signatures"][0]["label"],
        "func calculate(values: list, scale :: int = 2) -> int"
    );
    assert_eq!(sh["activeParameter"], 1);

    let label = sh["signatures"][0]["label"].as_str().unwrap();
    let range = &sh["signatures"][0]["parameters"][1]["label"];
    let start = range[0].as_u64().unwrap() as usize;
    let end = range[1].as_u64().unwrap() as usize;
    assert_eq!(
        label.encode_utf16().collect::<Vec<_>>()[start..end].to_vec(),
        "scale :: int = 2".encode_utf16().collect::<Vec<_>>()
    );
}

#[test]
fn signature_help_std_and_inlay() {
    let sh = signature_help("std.http.get(\n", 0, 13);
    assert_eq!(sh["signatures"][0]["label"], "std.http.get(url, opts?)");
    let hints = inlay_hints(
        "func greet(name) { name }\ngreet(\"hi\")\n",
        "file:///x.tive",
        &HashMap::new(),
    );
    let labels: Vec<&str> = hints
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|h| h["label"].as_str())
        .collect();
    assert!(labels.contains(&"name ="), "{hints}");
}

#[test]
fn document_symbols_has_func() {
    let src = "func add(a, b) { a + b }\nlet x = 1\n";
    let syms = document_symbols(src, "file:///x.tive");
    let names: Vec<&str> = syms
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["name"].as_str())
        .collect();
    assert!(names.contains(&"add"));
    assert!(names.contains(&"x"));
}

#[test]
fn hover_infers_let_num() {
    let src = "let count = 1\ncount + 2\n";
    let hv = hover(src, 1, 0);
    assert_eq!(hv["contents"]["value"], "let count: num");
}

#[test]
fn definition_jumps_to_let() {
    let src = "let count = 1\ncount + 2\n";
    let loc = definition(src, "file:///tmp/x.tive", 1, 0);
    assert_eq!(loc["range"]["start"]["line"], 0);
}

#[test]
fn completion_local_var_prefix() {
    let src = "let count = 1\ncou\n";
    let items = completion(src, 1, 3);
    assert!(labels(&items).contains(&"count"));
}

#[test]
fn completion_struct_fields_from_inferred_type() {
    let src = "struct Point { let x let y }\nlet p = Point(1, 2)\np.\n";
    let items = completion(src, 2, 2);
    let got = labels(&items);
    assert!(got.contains(&"x"), "{got:?}");
    assert!(got.contains(&"y"), "{got:?}");
}

#[test]
fn use_jumps_across_open_docs() {
    let lib_uri = "file:///tmp/ws/lib.tive";
    let main_uri = "file:///tmp/ws/main.tive";
    let mut docs = HashMap::new();
    docs.insert(
        lib_uri.to_string(),
        "export func greet(name) { name }\n".into(),
    );
    let main = "import \"lib.tive\".{ greet }\ngreet(\"hi\")\n";
    docs.insert(main_uri.to_string(), main.into());
    let loc = definition_in(main, main_uri, 1, 0, &docs);
    assert_eq!(loc["uri"], lib_uri);
    assert_eq!(loc["range"]["start"]["line"], 0);
    let hv = hover_in(main, main_uri, 1, 0, &docs);
    assert!(
        hv["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("func greet(name)"),
        "{hv:?}"
    );
}

#[test]
fn import_dot_completes_exports_not_private() {
    let lib_uri = "file:///tmp/ws/lib.tive";
    let main_uri = "file:///tmp/ws/main.tive";
    let mut docs = HashMap::new();
    docs.insert(
        lib_uri.to_string(),
        "export func greet(name) { name }\nfunc hidden() { 1 }\nlet secret = 2\n".into(),
    );
    let main = "import \"lib.tive\" as lib\nlib.\n";
    docs.insert(main_uri.to_string(), main.into());
    let items = completion_in(main, main_uri, 1, 4, &docs);
    let got = labels(&items);
    assert!(got.contains(&"greet"), "{got:?}");
    assert!(!got.contains(&"hidden"), "{got:?}");
    assert!(!got.contains(&"secret"), "{got:?}");
}

#[test]
fn signature_std_names_match_runtime() {
    let sh = signature_help("std.fs.read_text(\n", 0, 17);
    assert_eq!(sh["signatures"][0]["label"], "std.fs.read_text(path)");
    let sh = signature_help("std.os.getenv(\n", 0, 14);
    assert_eq!(sh["signatures"][0]["label"], "std.os.getenv(name)");
    let sh = signature_help("std.http.serve(\n", 0, 15);
    assert_eq!(
        sh["signatures"][0]["label"],
        "std.http.serve(port, handler)"
    );
    let sh = signature_help("std.net.connect(\n", 0, 16);
    assert_eq!(sh["signatures"][0]["label"], "std.net.connect(host, port)");
    let sh = signature_help("std.encoding.gzip_encode(\n", 0, 25);
    assert_eq!(
        sh["signatures"][0]["label"],
        "std.encoding.gzip_encode(data)"
    );
    let sh = signature_help("std.toml.stringify(\n", 0, 19);
    assert_eq!(sh["signatures"][0]["label"], "std.toml.stringify(value)");
}

#[test]
fn canonical_convert_and_isinstance_signatures() {
    let sh = signature_help("convert(\n", 0, 8);
    assert_eq!(sh["signatures"][0]["label"], "convert(T, x)");
    let sh = signature_help("isinstance(\n", 0, 11);
    assert_eq!(sh["signatures"][0]["label"], "isinstance(x, T)");
    let global_items = completion("", 0, 0);
    let globals = labels(&global_items);
    assert!(globals.contains(&"isinstance"));
    assert!(!globals.contains(&"is_a"));
    assert!(!globals.contains(&"isinstanceof"));
    let typing_items = completion("std.typing.", 0, 11);
    let typing = labels(&typing_items);
    assert!(typing.contains(&"isinstance"));
    assert!(!typing.contains(&"isinstanceof"));
}

#[test]
fn inlay_hints_on_incomplete_call() {
    let hints = inlay_hints(
        "func greet(name) { name }\ngreet(\"hi\"\n",
        "file:///x.tive",
        &HashMap::new(),
    );
    let labels: Vec<&str> = hints
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|h| h["label"].as_str())
        .collect();
    assert!(labels.contains(&"name ="), "{hints}");
}

#[test]
fn references_follow_import_and_dotted_use() {
    let lib_uri = "file:///tmp/ws/lib.tive";
    let main_uri = "file:///tmp/ws/main.tive";
    let mut docs = HashMap::new();
    docs.insert(
        lib_uri.to_string(),
        "export func greet(name) { name }\n".into(),
    );
    let main = "import \"lib.tive\" as lib\nlib.greet(\"hi\")\n";
    docs.insert(main_uri.to_string(), main.into());
    let refs = references_in(main, main_uri, 1, 4, &docs);
    let uris: Vec<&str> = refs
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["uri"].as_str())
        .collect();
    assert!(uris.contains(&lib_uri), "{refs}");
    assert!(uris.contains(&main_uri), "{refs}");
}

#[test]
fn completion_sqlite_and_net_handles() {
    let src = "let db = std.sqlite.open(\":memory:\")\ndb.\n";
    let items = completion(src, 1, 3);
    let got = labels(&items);
    assert!(got.contains(&"execute"), "{got:?}");
    assert!(got.contains(&"query"), "{got:?}");

    let src = "let ln = std.net.listen(0)\nln.\n";
    let items = completion(src, 1, 3);
    let got = labels(&items);
    assert!(got.contains(&"accept"), "{got:?}");

    let src = "let c = std.net.connect(\"127.0.0.1\", 80)\nc.\n";
    let items = completion(src, 1, 2);
    let got = labels(&items);
    assert!(got.contains(&"read"), "{got:?}");
    assert!(got.contains(&"write"), "{got:?}");
}

#[test]
fn managed_http_and_callback_handles_have_members_and_signatures() {
    let source = "let server = std.http.listen(0)\nserver.";
    let result = completion(source, 1, 7);
    for name in ["address", "serve", "close"] {
        assert!(labels(&result).contains(&name), "{result}");
    }
    let source = "import std.language.{ C }\nC.";
    assert!(labels(&completion(source, 1, 2)).contains(&"callback_bridge"));
    let source =
        "import std.language.{ C as Native }\nlet bridge = Native.callback_bridge()\nbridge.";
    let result = completion(source, 2, 7);
    for name in ["callback", "run", "running", "close", "errors"] {
        assert!(labels(&result).contains(&name), "{result}");
    }
    let source = "import std.language.{ C }\nC.callback_bridge(";
    let result = optive::lsp::signature_help(source, 1, 18);
    assert_eq!(
        result["signatures"][0]["label"],
        "callback_bridge(options?) -> CallbackBridge"
    );
}
