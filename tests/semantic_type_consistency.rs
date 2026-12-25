#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]

use optive::semantic;

fn messages(source: &str) -> Vec<String> {
    semantic::analyze_source(source)
        .into_iter()
        .map(|(_, _, message)| message)
        .collect()
}

#[test]
fn literal_type_names_agree_between_parameter_and_return_checks() {
    let literals = [
        ("1", "num"),
        ("\"text\"", "text"),
        ("f\"{1}\"", "text"),
        ("true", "bool"),
        ("none", "nonetype"),
        ("b\"bytes\"", "bytes"),
        ("[1]", "list"),
        ("{\"a\": 1}", "dict"),
        ("{1, 2}", "set"),
        ("(1, 2)", "tuple"),
    ];
    for (literal, actual) in literals {
        let expected = if actual == "num" { "text" } else { "num" };

        let call_source = format!("func takes(x:: {expected}) {{ x }}\ntakes({literal})\n");
        let call_diags = messages(&call_source);
        let call_message = call_diags
            .iter()
            .find(|message| message.contains("hard parameter requires"))
            .unwrap_or_else(|| {
                panic!("missing parameter diagnostic for {literal}: {call_diags:?}")
            });
        assert!(
            call_message.contains(&format!("has type {actual}")),
            "parameter diagnostic for {literal}: {call_message}"
        );

        let return_source = format!("func gives() => {expected} {{ {literal} }}\n");
        let return_diags = messages(&return_source);
        let return_message = return_diags
            .iter()
            .find(|message| message.contains("cannot return"))
            .unwrap_or_else(|| panic!("missing return diagnostic for {literal}: {return_diags:?}"));
        assert!(
            return_message.contains(&format!("cannot return {actual} from hard type {expected}")),
            "return diagnostic for {literal}: {return_message}"
        );
    }
}

#[test]
fn none_and_nonetype_remain_compatible_in_both_passes() {
    for source in [
        "func takes(x:: none) { x }\ntakes(none)\n",
        "func takes(x:: nonetype) { x }\ntakes(none)\n",
        "func gives() => none { none }\n",
        "func gives() => nonetype { none }\n",
        "func gives() => none { return }\n",
        "let value:: none = none\n",
    ] {
        let diagnostics = messages(source);
        assert!(
            !diagnostics.iter().any(|message| message.contains("cannot")
                || message.contains("hard parameter")
                || message.contains("bare return")),
            "unexpected none/nonetype diagnostic for {source:?}: {diagnostics:?}"
        );
    }
}

#[test]
fn text_satisfies_protocol_with_installed_magic_methods() {
    let source = r#"
protocol TextOps {
    func __radd__(self, other) { }
    func __mod__(self, other) { }
}

func keep[T: TextOps](value: T) -> T {
    return value
}

keep("ok")
"#;
    assert_eq!(optive::eval_text(source).unwrap(), "ok");
}
