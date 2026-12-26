//! 共享静态语义检查：名字/`std.*`/arity、硬注解、variant match、带标签控制流、
//! 未使用、不可达与 `go` 共享可变。
//!
//! CLI `check` 与 LSP 诊断走同一入口，避免两套规则漂移。

mod control_flow;
mod extra;
mod immutable;
pub mod names;
mod type_names;
mod unreachable;
mod unused;
mod variant;

use std::collections::{HashMap, HashSet};

use crate::ast::{Block, ModuleRef, Program, Stmt};
use crate::parser::Parser;

use control_flow::{check_control_flow, check_strong_assignments, check_try_block};
use extra::{collect_type_names, walk_block_extra};
use immutable::check_immutable_block;
use unreachable::unreachable_in_block;
use unused::unused_imports;
use variant::check_variant_matches;

pub type Diagnostic = names::Diag;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, Copy)]
pub struct DiagnosticMetadata {
    pub severity: Severity,
    pub code: &'static str,
    pub help: Option<&'static str>,
}

#[must_use]
pub fn diagnostic_metadata(message: &str) -> DiagnosticMetadata {
    let (severity, code, help) = if message.starts_with("unused import") {
        (
            Severity::Warning,
            "W1001",
            Some("remove the import or prefix its local name with '_'"),
        )
    } else if message.starts_with("unused variable") {
        (
            Severity::Warning,
            "W1002",
            Some("remove the binding or prefix its name with '_'"),
        )
    } else if message == "unreachable code" {
        (
            Severity::Warning,
            "W1003",
            Some("remove this code or change the preceding control flow"),
        )
    } else if message.contains("captures and assigns shared") {
        (
            Severity::Warning,
            "W2001",
            Some("use Channel, Mutex, or Atomic for shared mutation"),
        )
    } else if message.starts_with("non-exhaustive match") {
        (
            Severity::Warning,
            "W3001",
            Some("handle every variant case or add an else branch"),
        )
    } else if message.starts_with("duplicate match case") {
        (
            Severity::Warning,
            "W3002",
            Some("remove the duplicate case because an earlier branch already handles it"),
        )
    } else if message.starts_with("unknown variant case") {
        (
            Severity::Error,
            "E5002",
            Some("use a case declared by this variant"),
        )
    } else if message.starts_with("shadowed loop label") {
        (
            Severity::Warning,
            "W6001",
            Some("rename one of the active loop labels to make the target unambiguous"),
        )
    } else if message.starts_with("unknown loop label") {
        (
            Severity::Error,
            "E6002",
            Some("target the label of an enclosing loop"),
        )
    } else if message.starts_with("cannot resolve module") {
        (
            Severity::Error,
            "E2001",
            Some("check the module path and project dependencies"),
        )
    } else if message.starts_with("unknown export") {
        (Severity::Error, "E2002", Some("check the exported name"))
    } else if message.starts_with("undefined name") {
        (
            Severity::Error,
            "E1001",
            Some("declare or import this name before using it"),
        )
    } else if message.contains("expects") && message.contains("argument") {
        (Severity::Error, "E3001", Some("adjust the call arguments"))
    } else if message.contains("duplicate parameter")
        || message.contains("duplicate named argument")
        || message.contains("variadic parameter")
        || message.contains("missing required argument")
        || message.contains("no named argument")
        || message.contains("multiple values for argument")
        || message.contains("positional argument cannot follow")
    {
        (
            Severity::Error,
            "E3002",
            Some("give each parameter or named argument a unique role"),
        )
    } else if message.starts_with("duplicate ") {
        (
            Severity::Error,
            "E3003",
            Some("rename or remove the duplicate declaration"),
        )
    } else if message.contains("hard parameter requires") {
        (
            Severity::Error,
            "E4003",
            Some("pass a value compatible with the parameter's strong type"),
        )
    } else if message.starts_with("not all paths return a value") {
        (
            Severity::Error,
            "E4004",
            Some("return a compatible value on every path or add a tail expression"),
        )
    } else if message.contains("hard type") || message.contains("hard variable") {
        (Severity::Error, "E4001", Some("use a compatible value"))
    } else if message.contains("immutable binding") {
        (
            Severity::Error,
            "E4002",
            Some("declare the binding with var if reassignment is required"),
        )
    } else if message.contains("constant zero") || message.contains("out of bounds") {
        (
            Severity::Error,
            "E7001",
            Some("change the constant expression before running the program"),
        )
    } else if message.contains('?') {
        (
            Severity::Error,
            "E5001",
            Some("use ? only with the matching Result or Option return channel"),
        )
    } else if message.contains("only valid") || message.contains("cannot leave a defer") {
        (
            Severity::Error,
            "E6001",
            Some("move this statement to a valid scope"),
        )
    } else {
        (Severity::Error, "E0001", None)
    };
    DiagnosticMetadata {
        severity,
        code,
        help,
    }
}

/// 解析并分析；语法错误变成一条诊断。
#[must_use]
pub fn analyze_source(source: &str) -> Vec<Diagnostic> {
    match Parser::parse(source) {
        Ok(program) => analyze(&program),
        Err(crate::error::ParseError::Message {
            line,
            column,
            message,
        }) => vec![(line, column, message)],
    }
}

#[must_use]
pub fn analyze(program: &Program) -> Vec<Diagnostic> {
    analyze_in(program, "", &HashMap::new())
}

/// `file` 用于解析相对 `import`/`use`；`docs` 为已打开的 URI→源码。
#[must_use]
pub fn analyze_in(
    program: &Program,
    file: &str,
    docs: &HashMap<String, String>,
) -> Vec<Diagnostic> {
    let lowered = match crate::frontend::function_descriptors::lower_program(program) {
        Ok(program) => program,
        Err(error) => return vec![(1, 1, error.message().to_string())],
    };
    let program = &lowered;
    let mut diags = names::analyze_program(program);
    if let Ok(const_context) = crate::compiler::const_eval::ConstContext::build(program) {
        check_function_descriptors(&program.stmts, &const_context, &mut diags);
    }
    extra_pass(program, &mut diags);
    if !file.is_empty() {
        cross_module_exports(program, file, docs, &mut diags);
    }
    diags
}

fn check_function_descriptors(
    block: &Block,
    const_context: &crate::compiler::const_eval::ConstContext,
    diags: &mut Vec<Diagnostic>,
) {
    for located in block {
        match &located.stmt {
            Stmt::FuncDecl {
                descriptors, body, ..
            } => {
                if let Some(descriptor) = descriptors
                    .iter()
                    .find(|descriptor| descriptor.name == "display_as")
                {
                    let valid = descriptor.args.first().is_some_and(|argument| {
                        const_context
                            .try_eval(argument)
                            .ok()
                            .flatten()
                            .is_some_and(|value| matches!(value, crate::value::Value::Text(_)))
                    });
                    if !valid {
                        diags.push((
                            located.line,
                            located.column,
                            "function descriptor `display_as` requires a compile-time string"
                                .into(),
                        ));
                    }
                }
                check_function_descriptors(body, const_context, diags);
            }
            Stmt::If {
                then_block,
                elifs,
                else_block,
                ..
            } => {
                check_function_descriptors(then_block, const_context, diags);
                for (_, body) in elifs {
                    check_function_descriptors(body, const_context, diags);
                }
                if let Some(body) = else_block {
                    check_function_descriptors(body, const_context, diags);
                }
            }
            Stmt::While { body, .. }
            | Stmt::Loop { body, .. }
            | Stmt::Defer(body)
            | Stmt::With { body, .. }
            | Stmt::Block(body)
            | Stmt::MacroDecl { body, .. } => {
                check_function_descriptors(body, const_context, diags);
            }
            Stmt::For {
                body, else_block, ..
            } => {
                check_function_descriptors(body, const_context, diags);
                if let Some(body) = else_block {
                    check_function_descriptors(body, const_context, diags);
                }
            }
            Stmt::Try {
                body,
                catches,
                else_block,
            } => {
                check_function_descriptors(body, const_context, diags);
                for clause in catches {
                    check_function_descriptors(&clause.body, const_context, diags);
                }
                if let Some(body) = else_block {
                    check_function_descriptors(body, const_context, diags);
                }
            }
            Stmt::Match {
                cases, else_block, ..
            } => {
                for case in cases {
                    check_function_descriptors(&case.body, const_context, diags);
                }
                if let Some(body) = else_block {
                    check_function_descriptors(body, const_context, diags);
                }
            }
            Stmt::FriendFuncDecl {
                body: Some(body), ..
            } => check_function_descriptors(body, const_context, diags),
            Stmt::StructDecl { methods, .. } => {
                for method in methods {
                    check_function_descriptors(&method.body, const_context, diags);
                }
            }
            Stmt::EnumDecl { methods, .. } => {
                for method in methods {
                    check_function_descriptors(&method.body, const_context, diags);
                }
            }
            _ => {}
        }
    }
}

fn extra_pass(program: &Program, diags: &mut Vec<Diagnostic>) {
    let declared_types = collect_type_names(&program.stmts);
    unused_imports(&program.stmts, diags);
    unreachable_in_block(&program.stmts, diags);
    walk_block_extra(&program.stmts, &HashSet::new(), &declared_types, diags);
    check_try_block(&program.stmts, None, false, diags);
    check_control_flow(&program.stmts, 0, &[], false, diags);
    check_strong_assignments(&program.stmts, &mut HashMap::new(), diags);
    check_immutable_block(&program.stmts, &HashMap::new(), diags);
    check_variant_matches(&program.stmts, &HashMap::new(), &HashMap::new(), diags);
}

fn cross_module_exports(
    program: &Program,
    file: &str,
    docs: &HashMap<String, String>,
    diags: &mut Vec<Diagnostic>,
) {
    let uri = if file.starts_with("file:") {
        file.to_string()
    } else {
        crate::lsp::workspace::path_to_uri(std::path::Path::new(file))
    };
    for st in &program.stmts {
        let (spec, items, must_resolve_locally) = match &st.stmt {
            Stmt::Use { module, items } => {
                let (spec, local) = match module {
                    ModuleRef::FilePath { path, .. } => (path.clone(), true),
                    ModuleRef::Qualified(parts) => {
                        if parts.first().map(String::as_str) == Some("std") {
                            continue;
                        }
                        (parts.join("."), false)
                    }
                };
                (spec, Some(items.as_slice()), local)
            }
            Stmt::Import {
                path,
                path_is_string,
                ..
            } => {
                if crate::api_registry::is_std_spec(path) {
                    continue;
                }
                (path.clone(), None, *path_is_string)
            }
            _ => continue,
        };
        if crate::api_registry::is_std_spec(&spec) {
            continue;
        }
        let Some((_, idx)) = crate::lsp::workspace::load_index(&uri, &spec, docs) else {
            if must_resolve_locally {
                diags.push((
                    st.line,
                    st.column,
                    format!("cannot resolve module '{spec}'"),
                ));
            }
            continue;
        };
        let Some(items) = items else {
            continue;
        };
        let exports: HashSet<String> = idx.exports().into_iter().map(|s| s.name.clone()).collect();
        for it in items {
            if !exports.contains(&it.name) {
                diags.push((
                    st.line,
                    st.column,
                    format!("unknown export `{}` from `{spec}`", it.name),
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msgs(src: &str) -> Vec<String> {
        analyze_source(src).into_iter().map(|(_, _, m)| m).collect()
    }

    #[test]
    fn hard_type_mismatch() {
        let d = msgs("let x :: num = \"hi\"\n");
        assert!(d.iter().any(|m| m.contains("cannot assign")), "{d:?}");
    }

    #[test]
    fn labeled_loop_control_resolves_active_enclosing_labels() {
        let valid = msgs(
            "outer for (row in [[1]]) { inner for (cell in row) { if (cell) { continue inner } else { break outer } } }\n",
        );
        assert!(
            !valid.iter().any(|message| message.contains("loop label")),
            "{valid:?}"
        );

        let typo = msgs("outer loop { break missing }\n");
        assert!(
            typo.iter()
                .any(|message| message == "unknown loop label `missing`"),
            "{typo:?}"
        );

        let function_boundary = msgs("outer loop { func stop() { break outer }\nbreak }\n");
        assert!(
            function_boundary
                .iter()
                .any(|message| message == "unknown loop label `outer`"),
            "loop labels must not cross a function boundary: {function_boundary:?}"
        );

        let shadowed = msgs("outer loop { outer while (true) { break outer }\nbreak outer }\n");
        assert!(
            shadowed
                .iter()
                .any(|message| message == "shadowed loop label `outer`"),
            "{shadowed:?}"
        );

        let closure_boundary = msgs("outer loop { let stop = do { break outer }\nbreak }\n");
        assert!(
            closure_boundary
                .iter()
                .any(|message| message == "unknown loop label `outer`"),
            "do functions must not capture loop-control targets: {closure_boundary:?}"
        );

        let closure_return = msgs("let answer = do { return 42 }\nprint(answer())\n");
        assert!(
            !closure_return
                .iter()
                .any(|message| message.contains("return is only valid")),
            "{closure_return:?}"
        );
    }

    #[test]
    fn variant_matches_report_missing_unknown_and_duplicate_cases() {
        let declarations = r#"
variant Outcome {
    typed Ok(value: num)
    typed Err(message: text)
}
"#;
        let missing = msgs(&format!(
            "{declarations}\nlet value = Outcome.Ok(1)\nmatch (value) {{ case Outcome.Ok(x) {{ x }} }}\n"
        ));
        assert!(
            missing.iter().any(|message| message
                .contains("non-exhaustive match for variant `Outcome`; missing: Err")),
            "{missing:?}"
        );

        let unknown = msgs(&format!(
            "{declarations}\nlet value: Outcome = Outcome.Ok(1)\nmatch (value) {{ case Outcome.Missing(x) {{ x }} }} else {{ 0 }}\n"
        ));
        assert!(
            unknown
                .iter()
                .any(|message| message.contains("unknown variant case `Outcome.Missing`")),
            "{unknown:?}"
        );
        assert!(
            !unknown
                .iter()
                .any(|message| message.contains("non-exhaustive match")),
            "an unknown case should not cascade into a second exhaustiveness diagnostic: {unknown:?}"
        );

        let duplicate = msgs(&format!(
            "{declarations}\nfunc inspect(value: Outcome) {{ match (value) {{ case Outcome.Ok(x) {{ x }} case Outcome.Ok(y) {{ y }} }} else {{ 0 }} }}\n"
        ));
        assert!(
            duplicate
                .iter()
                .any(|message| message.contains("duplicate match case `Outcome.Ok`")),
            "{duplicate:?}"
        );
    }

    #[test]
    fn variant_match_exhaustiveness_accepts_complete_else_and_dynamic_matches() {
        let declarations = r#"
variant Outcome {
    typed Ok(value: num)
    typed Err(message: text)
}
"#;
        let complete = msgs(&format!(
            "{declarations}\nlet value = Outcome.Ok(1)\nlet result = match (value) {{ case Outcome.Ok(x) {{ x }} case Outcome.Err(e) {{ 0 }} }}\n"
        ));
        assert!(
            !complete
                .iter()
                .any(|message| message.contains("non-exhaustive match")),
            "{complete:?}"
        );

        let with_else = msgs(&format!(
            "{declarations}\nlet value = Outcome.Ok(1)\nmatch (value) {{ case Outcome.Ok(x) {{ x }} }} else {{ 0 }}\n"
        ));
        assert!(
            !with_else
                .iter()
                .any(|message| message.contains("non-exhaustive match")),
            "{with_else:?}"
        );

        let dynamic = msgs(&format!(
            "{declarations}\nlet value = Outcome.Ok(1)\nmatch (value) {{ case anything {{ anything }} }}\n"
        ));
        assert!(
            !dynamic
                .iter()
                .any(|message| message.contains("non-exhaustive match")),
            "{dynamic:?}"
        );
    }

    #[test]
    fn hard_type_flow_checks_reassignment_and_nested_returns() {
        let reassignment = msgs("func f(x:: num) { x = \"bad\" }\n");
        assert!(
            reassignment.iter().any(|m| m.contains("hard variable x")),
            "{reassignment:?}"
        );

        let nested_return =
            msgs("func f(flag) => num { if (flag) { return \"bad\" } else { return 1 } }\n");
        assert!(
            nested_return
                .iter()
                .any(|m| m.contains("cannot return text from hard type num")),
            "{nested_return:?}"
        );

        let bare_return = msgs("func f() => num { return }\n");
        assert!(
            bare_return
                .iter()
                .any(|m| m.contains("bare return is incompatible")),
            "{bare_return:?}"
        );
    }

    #[test]
    fn hard_returns_require_a_value_on_every_path_and_check_tail_expression() {
        let missing = msgs("func choose(flag) => num { if (flag) { return 1 } }\n");
        assert!(
            missing
                .iter()
                .any(|message| message.contains("not all paths return a value")),
            "{missing:?}"
        );

        let complete =
            msgs("func choose(flag) => num { if (flag) { return 1 } else { return 2 } }\n");
        assert!(
            !complete
                .iter()
                .any(|message| message.contains("not all paths return a value")),
            "{complete:?}"
        );

        let bad_tail = msgs("func label() => num { \"wrong\" }\n");
        assert!(
            bad_tail
                .iter()
                .any(|message| message.contains("cannot return text from hard type num")),
            "{bad_tail:?}"
        );

        let good_tail = msgs("func answer() => num { 42 }\n");
        assert!(
            !good_tail
                .iter()
                .any(|message| message.contains("hard type")),
            "{good_tail:?}"
        );
    }

    #[test]
    fn user_calls_check_literal_arguments_for_hard_parameters() {
        let positional = msgs("func takes(x:: num) { x }\ntakes(\"bad\")\n");
        assert!(
            positional
                .iter()
                .any(|message| message.contains("hard parameter requires num")),
            "{positional:?}"
        );

        let named = msgs("func takes(x:: num) { x }\ntakes(x = false)\n");
        assert!(
            named.iter().any(|message| message.contains("argument `x`")
                && message.contains("hard parameter requires num")),
            "{named:?}"
        );

        let valid = msgs("func takes(x:: num) { x }\ntakes(1)\n");
        assert!(
            !valid
                .iter()
                .any(|message| message.contains("hard parameter requires")),
            "{valid:?}"
        );

        let soft = msgs("func takes(x: num) { x }\ntakes(\"documented, not enforced\")\n");
        assert!(
            !soft
                .iter()
                .any(|message| message.contains("hard parameter requires")),
            "{soft:?}"
        );

        let immutable_flow =
            msgs("func takes(x:: num) { x }\nlet text_value = \"bad\"\ntakes(text_value)\n");
        assert!(
            immutable_flow
                .iter()
                .any(|message| message.contains("has type text")
                    && message.contains("hard parameter requires num")),
            "{immutable_flow:?}"
        );

        let strong_flow =
            msgs("func takes(x:: num) { x }\nfunc relay(value:: text) { takes(value) }\n");
        assert!(
            strong_flow
                .iter()
                .any(|message| message.contains("has type text")
                    && message.contains("hard parameter requires num")),
            "{strong_flow:?}"
        );

        let converted = msgs("func takes(x:: num) { x }\nlet value = num.(\"42\")\ntakes(value)\n");
        assert!(
            !converted
                .iter()
                .any(|message| message.contains("hard parameter requires")),
            "{converted:?}"
        );
    }

    #[test]
    fn hard_defaults_are_checked_at_the_declaration() {
        let parameter = msgs("func f(value:: num = \"bad\") { value }\n");
        assert!(
            parameter.iter().any(
                |message| message.contains("default value for parameter `value`")
                    && message.contains("hard parameter requires num")
            ),
            "{parameter:?}"
        );

        let field = msgs("struct Config { let retries:: num = \"many\" }\n");
        assert!(
            field
                .iter()
                .any(|message| message.contains("cannot assign `text` to hard type `num`")),
            "{field:?}"
        );
    }

    #[test]
    fn immutable_bindings_reject_direct_destructured_and_captured_assignment() {
        let direct = msgs("let x = 1\nx = 2\n");
        assert!(
            direct.iter().any(|m| m.contains("immutable binding `x`")),
            "{direct:?}"
        );

        let mutable = msgs("var x = 1\nx = 2\n");
        assert!(
            !mutable.iter().any(|m| m.contains("immutable binding")),
            "{mutable:?}"
        );

        let destructured = msgs("let (a, b) = (1, 2)\n(a, b) = (3, 4)\n");
        assert_eq!(
            destructured
                .iter()
                .filter(|m| m.contains("immutable binding"))
                .count(),
            2,
            "{destructured:?}"
        );

        let captured = msgs("let x = 1\nfunc change() { x = 2 }\n");
        assert!(
            captured.iter().any(|m| m.contains("immutable binding `x`")),
            "{captured:?}"
        );

        let before_declaration = msgs("x = 1\nlet x = 2\n");
        assert!(
            !before_declaration
                .iter()
                .any(|m| m.contains("immutable binding `x`")),
            "{before_declaration:?}"
        );
    }

    #[test]
    fn constant_runtime_failures_are_reported() {
        let failures = msgs("print(10 / 0)\nprint(10 % -0)\nprint([1, 2][2])\nprint(\"x\"[-2])\n");
        assert!(
            failures
                .iter()
                .any(|m| m.contains("division by constant zero")),
            "{failures:?}"
        );
        assert!(
            failures
                .iter()
                .any(|m| m.contains("modulo by constant zero")),
            "{failures:?}"
        );
        assert_eq!(
            failures
                .iter()
                .filter(|m| m.contains("out of bounds"))
                .count(),
            2,
            "{failures:?}"
        );

        let valid = msgs("print([1, 2][-2])\nprint(\"x\"[0])\n");
        assert!(
            !valid.iter().any(|m| m.contains("out of bounds")),
            "{valid:?}"
        );
    }

    #[test]
    fn diagnostics_cover_nested_expression_entry_points() {
        for source in [
            "let (a, b) = (1 / 0, 2)\n",
            "for (x in [1][3]) { }\n",
            "func produce() { yield 1 / 0 }\n",
            "func cleanup() { defer { print(1 / 0) } }\n",
            "let xs = [1 / 0 for (x in [1])]\n",
            "struct S { let value = 1 / 0 }\n",
        ] {
            let diagnostics = msgs(source);
            assert!(
                diagnostics.iter().any(|message| {
                    message.contains("constant zero") || message.contains("out of bounds")
                }),
                "source: {source:?}; diagnostics: {diagnostics:?}"
            );
        }

        let propagated = msgs("func f() { return missing? }\n");
        assert!(
            propagated
                .iter()
                .any(|message| message.contains("undefined name `missing`")),
            "{propagated:?}"
        );
    }

    #[test]
    fn duplicate_parameters_and_named_arguments_are_reported() {
        let parameters = msgs("func f(x, x) { return x }\n");
        assert!(
            parameters.iter().any(|m| m.contains("duplicate parameter")),
            "{parameters:?}"
        );

        let arguments = msgs("func f(x) { return x }\nf(x = 1, x = 2)\n");
        assert!(
            arguments
                .iter()
                .any(|m| m.contains("duplicate named argument")),
            "{arguments:?}"
        );

        let ordering = msgs("func f(a, b) { return a + b }\nf(a = 1, 2)\n");
        assert!(
            ordering
                .iter()
                .any(|message| message.contains("positional argument cannot follow")),
            "{ordering:?}"
        );
    }

    #[test]
    fn duplicate_type_members_and_generic_names_are_reported() {
        for (source, expected) in [
            ("func f[T, T](x) { return x }\n", "duplicate type parameter"),
            ("struct S { let x\nlet x }\n", "duplicate struct field"),
            ("enum E { A A }\n", "duplicate enum member"),
            (
                "variant V { A = struct { }\nA = struct { } }\n",
                "duplicate variant case",
            ),
            (
                "variant V { A = struct { let x\nlet x } }\n",
                "duplicate variant field",
            ),
            (
                "protocol P { func run(self) { }\nfunc run(self) { } }\n",
                "duplicate protocol member",
            ),
        ] {
            let diagnostics = msgs(source);
            assert!(
                diagnostics.iter().any(|message| message.contains(expected)),
                "source: {source:?}; expected: {expected}; diagnostics: {diagnostics:?}"
            );
        }

        let overloads = msgs(
            "struct S { func run(self, x: num) overload { }\nfunc run(self, x: text) overload { } }\n",
        );
        assert!(
            !overloads
                .iter()
                .any(|message| message.contains("duplicate struct method")),
            "{overloads:?}"
        );

        let metadata = diagnostic_metadata("duplicate struct field `x`");
        assert_eq!(metadata.code, "E3003");
        assert_eq!(metadata.severity, Severity::Error);
    }

    #[test]
    fn duplicate_bindings_in_one_scope_are_reported() {
        let direct = msgs("let value = 1\nlet value = 2\n");
        assert!(
            direct
                .iter()
                .any(|message| message.contains("duplicate binding `value`")),
            "{direct:?}"
        );

        let destructured = msgs("let (left, left) = (1, 2)\n");
        assert!(
            destructured
                .iter()
                .any(|message| message.contains("duplicate binding `left`")),
            "{destructured:?}"
        );

        let shadowed = msgs("let value = 1\n{ let value = 2\nprint(value) }\nprint(value)\n");
        assert!(
            !shadowed
                .iter()
                .any(|message| message.contains("duplicate binding")),
            "{shadowed:?}"
        );
    }

    #[test]
    fn unused_import_reported() {
        let d = msgs("import std.math.{ sin }\nlet x = 1\nprint(x)\n");
        assert!(d.iter().any(|m| m.contains("unused import `sin`")), "{d:?}");
    }

    #[test]
    fn import_referenced_only_by_match_pattern_is_used() {
        let d = msgs(
            "import std.variants.{ Result }\nfunc describe(value) {\n  match (value) {\n    case Result.Ok(v) { v }\n    case Result.Err(e) { e }\n  }\n}\n",
        );
        assert!(
            !d.iter().any(|m| m.contains("unused import `Result`")),
            "{d:?}"
        );
    }

    #[test]
    fn unused_func_local() {
        let d = msgs("func f() {\n  let z = 1\n  2\n}\nf()\n");
        assert!(d.iter().any(|m| m.contains("unused variable `z`")), "{d:?}");
    }

    #[test]
    fn function_descriptors_participate_in_scope_analysis() {
        let valid = msgs(
            "const LABEL = \"worker\"\nlet value = 7\nfunc outer() { if (false) { func helper() outside(1) display_as(LABEL) { return value } }\nreturn helper() }\n",
        );
        assert!(
            !valid
                .iter()
                .any(|message| message.contains("undefined name")),
            "{valid:?}"
        );

        let invalid = msgs(
            "func outer() { if (true) { let inner = 2\nfunc helper() outside(1) { return inner } }\nreturn helper() }\n",
        );
        assert!(
            invalid
                .iter()
                .any(|message| message.contains("undefined name `inner`")),
            "{invalid:?}"
        );

        let dynamic_display = msgs("var label = \"worker\"\nfunc worker() display_as(label) {}\n");
        assert!(
            dynamic_display
                .iter()
                .any(|message| { message.contains("`display_as` requires a compile-time string") }),
            "{dynamic_display:?}"
        );
    }

    #[test]
    fn unused_nested_local_is_reported() {
        let diagnostics = msgs("func f(flag) { if (flag) { let nested = 1 }\nreturn 0 }\n");
        assert!(
            diagnostics
                .iter()
                .any(|m| m.contains("unused variable `nested`")),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn unreachable_after_return() {
        let d = msgs("func f() {\n  return 1\n  2\n}\n");
        assert!(d.iter().any(|m| m.contains("unreachable")), "{d:?}");
    }

    #[test]
    fn unreachable_after_exhaustive_terminating_branches() {
        let conditional = msgs(
            "func f(flag) { if (flag) { return 1 } else { throw ValueError(\"x\") }\nprint(2) }\n",
        );
        assert!(
            conditional.iter().any(|m| m == "unreachable code"),
            "{conditional:?}"
        );

        let non_exhaustive = msgs("func f(flag) { if (flag) { return 1 }\nprint(2) }\n");
        assert!(
            !non_exhaustive.iter().any(|m| m == "unreachable code"),
            "{non_exhaustive:?}"
        );
    }

    #[test]
    fn invalid_control_flow_is_reported_without_codegen() {
        let top_level = msgs("return 1\nbreak\nyield 2\n");
        assert!(top_level.iter().any(|m| m.contains("return is only valid")));
        assert!(top_level.iter().any(|m| m.contains("loop control")));
        assert!(top_level.iter().any(|m| m.contains("yield is only valid")));

        let deferred = msgs("func f() { defer { return 1 } }\n");
        assert!(
            deferred
                .iter()
                .any(|m| m.contains("cannot leave a defer body"))
        );
    }

    #[test]
    fn missing_import_and_use_modules_are_reported() {
        let import_program = Parser::parse("import \"definitely_missing.tive\" as m\nprint(m)\n")
            .expect("parse import");
        let import_diags = analyze_in(&import_program, "file:///tmp/main.tive", &HashMap::new());
        assert!(
            import_diags
                .iter()
                .any(|(_, _, m)| m.contains("cannot resolve module"))
        );

        let use_program =
            Parser::parse("import \"definitely_missing.tive\".{ value }\nprint(value)\n")
                .expect("parse use");
        let use_diags = analyze_in(&use_program, "file:///tmp/main.tive", &HashMap::new());
        assert!(
            use_diags
                .iter()
                .any(|(_, _, m)| m.contains("cannot resolve module"))
        );
    }

    #[test]
    fn diagnostic_metadata_distinguishes_warnings_and_errors() {
        let warning = diagnostic_metadata("unused variable `x`");
        assert_eq!(warning.severity, Severity::Warning);
        assert_eq!(warning.code, "W1002");
        assert!(warning.help.is_some());

        let error = diagnostic_metadata("cannot resolve module 'missing.tive'");
        assert_eq!(error.severity, Severity::Error);
        assert_eq!(error.code, "E2001");
        assert!(error.help.is_some());

        let match_warning =
            diagnostic_metadata("non-exhaustive match for variant `Outcome`; missing: Err");
        assert_eq!(match_warning.severity, Severity::Warning);
        assert_eq!(match_warning.code, "W3001");

        let variant_error = diagnostic_metadata("unknown variant case `Outcome.Missing`");
        assert_eq!(variant_error.severity, Severity::Error);
        assert_eq!(variant_error.code, "E5002");

        let label_warning = diagnostic_metadata("shadowed loop label `outer`");
        assert_eq!(label_warning.severity, Severity::Warning);
        assert_eq!(label_warning.code, "W6001");

        let label_error = diagnostic_metadata("unknown loop label `missing`");
        assert_eq!(label_error.severity, Severity::Error);
        assert_eq!(label_error.code, "E6002");
    }

    #[test]
    fn go_shared_assign() {
        let d = msgs("var x = 1\ngo do { x = x + 1 }\n");
        assert!(
            d.iter()
                .any(|m| m.contains("shared `x`") && m.contains("Mutex")),
            "{d:?}"
        );
    }

    #[test]
    fn unknown_generic_bound() {
        let d = msgs("func f[T: NoSuchProto](x) { x }\n");
        assert!(d.iter().any(|m| m.contains("unknown protocol")), "{d:?}");
    }
}
