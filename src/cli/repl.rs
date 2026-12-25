//! 交互式 REPL：行编辑、多行续行、会话单元格与运行时状态查询。
//!
//! 与 `main.rs` 的命令分发分离，输入着色与补全复用 `repl_highlight` / LSP；
//! 历史文件与状态保存在 `OPTIVE_HOME` 下（可用 `OPTIVE_HISTORY` 覆盖）。

use std::borrow::Cow;
use std::env;
use std::path::PathBuf;
use std::process;

use optive::caps::Capabilities;
use optive::custom::{self, Diag, ReplMsg};
use optive::vm::Vm;
use optive::{repl_needs_continuation, run_source_in_vm};
use rustyline::completion::{Completer as CompleterTrait, Pair};
use rustyline::error::ReadlineError;
use rustyline::highlight::{CmdKind, Highlighter};
use rustyline::history::DefaultHistory;
use rustyline::{Context, Editor, Helper, Hinter, Result as ReadlineResult, Validator};

use crate::cli::color;
use crate::cli::debug_cmd::inject_dep_map;
use crate::cli::repl_highlight::LineHighlightCache;
use crate::cli::resolve::EnsureResult;

/// Windows 上 rustyline 按原始 prompt 算宽度且不忽略 ANSI；
/// 颜色只能放在 Highlighter，不能塞进 `readline` 的 prompt 字符串。
#[derive(Helper, Hinter, Validator)]
struct ReplHelper {
    colored_prompt: String,
    completion_prefix: String,
    line_cache: LineHighlightCache,
}

impl CompleterTrait for ReplHelper {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _ctx: &Context<'_>,
    ) -> ReadlineResult<(usize, Vec<Self::Candidate>)> {
        Ok(repl_completions(&self.completion_prefix, line, pos))
    }
}

fn repl_completions(prefix: &str, line: &str, pos: usize) -> (usize, Vec<Pair>) {
    let pos = floor_char_boundary(line, pos.min(line.len()));
    let before = &line[..pos];
    let start = before
        .char_indices()
        .rev()
        .find(|(_, ch)| !ch.is_alphanumeric() && *ch != '_')
        .map_or(0, |(index, ch)| index + ch.len_utf8());

    let mut source = prefix.to_string();
    if !source.is_empty() && !source.ends_with('\n') {
        source.push('\n');
    }
    let lsp_line = source.bytes().filter(|byte| *byte == b'\n').count();
    source.push_str(line);
    let lsp_column = before.encode_utf16().count();
    let items = optive::lsp::completion(&source, lsp_line, lsp_column);
    let candidates = items
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let label = item.get("label")?.as_str()?.to_string();
            let detail = item.get("detail").and_then(serde_json::Value::as_str);
            Some(Pair {
                display: detail.map_or_else(|| label.clone(), |text| format!("{label}\t{text}")),
                replacement: label,
            })
        })
        .collect();
    (start, candidates)
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

impl Highlighter for ReplHelper {
    fn highlight<'l>(&self, line: &'l str, _pos: usize) -> Cow<'l, str> {
        self.line_cache.get_or_highlight(line)
    }

    fn highlight_prompt<'b, 's: 'b, 'p: 'b>(
        &'s self,
        prompt: &'p str,
        default: bool,
    ) -> Cow<'b, str> {
        if default && !self.colored_prompt.is_empty() {
            Cow::Borrowed(self.colored_prompt.as_str())
        } else {
            Cow::Borrowed(prompt)
        }
    }

    fn highlight_char(&self, line: &str, pos: usize, kind: CmdKind) -> bool {
        self.line_cache.should_refresh(line, pos, kind)
    }
}

fn t_repl(msg: ReplMsg) -> String {
    custom::render(&Diag::Repl(msg))
}

fn history_path() -> PathBuf {
    if let Some(p) = env::var_os("OPTIVE_HISTORY") {
        return PathBuf::from(p);
    }
    crate::cli::home::optive_home().join("repl.history")
}

#[derive(Debug, Clone)]
struct ReplCell {
    id: usize,
    source: String,
}

fn new_repl_vm(caps: &Capabilities, project: Option<&(PathBuf, EnsureResult)>) -> Vm {
    let mut vm = Vm::new();
    vm.install_caps(caps.clone());
    if let Some((root, ensured)) = project {
        inject_dep_map(&mut vm, ensured, root);
    }
    vm
}

fn print_repl_check(source: &str) {
    if source.trim().is_empty() {
        println!("check: no cells");
        return;
    }
    let diagnostics = optive::lsp::diagnostics(source, "<repl:check>");
    if diagnostics.is_empty() {
        println!("check: ok");
        return;
    }
    for (line, column, message) in diagnostics {
        let metadata = optive::semantic::diagnostic_metadata(&message);
        let severity = match metadata.severity {
            optive::semantic::Severity::Error => "error",
            optive::semantic::Severity::Warning => "warning",
        };
        println!(
            "{severity}[{}] <repl:check>:{line}:{column}: {message}",
            metadata.code
        );
        if let Some(help) = metadata.help {
            println!("  help: {help}");
        }
    }
}

fn print_repl_vars(vm: &Vm) {
    let builtins: std::collections::HashSet<&str> = optive::api_registry::BUILTINS
        .iter()
        .map(|(name, _)| *name)
        .collect();
    let core_types: std::collections::HashSet<&str> =
        optive::type_registry::global_type_names().collect();
    let function_names: std::collections::HashSet<String> =
        vm.functions.keys().into_iter().collect();
    let mut values: Vec<_> = vm
        .debug_list_globals()
        .into_iter()
        .filter(|(name, value)| {
            !name.starts_with("__")
                && !builtins.contains(name.as_str())
                && !core_types.contains(name.as_str())
                && !function_names.contains(name)
                && !matches!(
                    value,
                    optive::value::Value::TypeRef(_) | optive::value::Value::TypeSpec(_)
                )
        })
        .collect();
    values.sort_by(|left, right| left.0.cmp(&right.0));
    if values.is_empty() {
        println!("<no user variables>");
    } else {
        for (name, value) in values {
            println!("{name} = {}", value.display_string());
        }
    }
}

fn print_repl_functions(vm: &Vm) {
    let mut names = vm.functions.keys();
    names.sort();
    if names.is_empty() {
        println!("<no user functions>");
    } else {
        for name in names {
            println!("{name}");
        }
    }
}

fn append_repl_cell_source(session_source: &mut String, source: &str) {
    if !session_source.is_empty() && !session_source.ends_with('\n') {
        session_source.push('\n');
    }
    session_source.push_str(source);
    session_source.push('\n');
}

fn print_repl_help() {
    println!("{}", t_repl(ReplMsg::HelpTitle));
    println!("{}", t_repl(ReplMsg::HelpHelp));
    println!("{}", t_repl(ReplMsg::HelpQuit));
    println!("{}", t_repl(ReplMsg::HelpCtrlC));
    println!("{}", t_repl(ReplMsg::HelpCtrlD));
    println!("  :cancel            Cancel unfinished multi-line input");
    println!("  :reset             Clear all user state and cells");
    println!("  :vars              List user variables");
    println!("  :functions         List user functions");
    println!("  :caps              Show active host capabilities");
    println!("  :check [code]      Statically check the session or extra code");
    println!("  :history           List executed cells");
    println!("  :show <cell>       Show one cell");
}

pub(crate) fn repl(caps: Capabilities) {
    repl_with_project(caps, None);
}

pub(crate) fn repl_with_project(caps: Capabilities, project: Option<(PathBuf, EnsureResult)>) {
    let mut rl: Editor<ReplHelper, DefaultHistory> = match Editor::new() {
        Ok(mut e) => {
            e.set_helper(Some(ReplHelper {
                colored_prompt: String::new(),
                completion_prefix: String::new(),
                line_cache: LineHighlightCache::default(),
            }));
            e
        }
        Err(e) => {
            color::eprint_error(format!("REPL init failed: {e}"));
            process::exit(1);
        }
    };
    let hist = history_path();
    if let Err(error) = rl.load_history(&hist)
        && !matches!(error, ReadlineError::Io(ref io) if io.kind() == std::io::ErrorKind::NotFound)
    {
        color::eprint_error(format!("REPL history load failed: {error}"));
    }

    let mut vm = new_repl_vm(&caps, project.as_ref());
    let mut accumulator = String::new();
    let mut session_source = String::new();
    let mut cells: Vec<ReplCell> = Vec::new();
    let pack = custom::active_pack();
    let primary = pack.repl_prompt().to_string();
    let continuation = pack.repl_continuation().to_string();

    loop {
        let prompt = if accumulator.is_empty() {
            primary.as_str()
        } else {
            continuation.as_str()
        };
        // 宽度按纯文本 prompt 计算；着色仅通过 Highlighter 绘制。
        if let Some(h) = rl.helper_mut() {
            h.colored_prompt = if color::enabled() {
                color::purple(prompt)
            } else {
                String::new()
            };
            h.completion_prefix.clone_from(&session_source);
            if !accumulator.is_empty() {
                if !h.completion_prefix.is_empty() && !h.completion_prefix.ends_with('\n') {
                    h.completion_prefix.push('\n');
                }
                h.completion_prefix.push_str(&accumulator);
                h.completion_prefix.push('\n');
            }
        }
        match rl.readline(prompt) {
            Ok(line) => {
                let trimmed = line.trim_end();
                let cmd = trimmed.trim();
                if !accumulator.is_empty() && cmd == ":cancel" {
                    accumulator.clear();
                    continue;
                }
                if accumulator.is_empty() {
                    match cmd {
                        ":help" | "help" => {
                            print_repl_help();
                            continue;
                        }
                        ":quit" | ":exit" | "quit" | "exit" => break,
                        ":reset" => {
                            vm = new_repl_vm(&caps, project.as_ref());
                            session_source.clear();
                            cells.clear();
                            println!("REPL state reset");
                            continue;
                        }
                        ":vars" => {
                            print_repl_vars(&vm);
                            continue;
                        }
                        ":functions" => {
                            print_repl_functions(&vm);
                            continue;
                        }
                        ":caps" => {
                            println!("network: {}", caps.network);
                            println!("environment: {}", caps.env);
                            println!("process: {}", caps.process);
                            println!("ffi: {}", caps.ffi);
                            println!("filesystem: {:?}", caps.fs);
                            continue;
                        }
                        ":history" => {
                            if cells.is_empty() {
                                println!("<no cells>");
                            } else {
                                for cell in &cells {
                                    let preview = cell.source.lines().next().unwrap_or("");
                                    let suffix = if cell.source.lines().count() > 1 {
                                        " …"
                                    } else {
                                        ""
                                    };
                                    println!("{}: {preview}{suffix}", cell.id);
                                }
                            }
                            continue;
                        }
                        _ => {}
                    }
                    if let Some(raw_id) = cmd.strip_prefix(":show ") {
                        match raw_id
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|id| cells.iter().find(|cell| cell.id == id))
                        {
                            Some(cell) => println!("{}", cell.source),
                            None => color::eprint_error("unknown REPL cell"),
                        }
                        continue;
                    }
                    if cmd == ":check" || cmd.starts_with(":check ") {
                        let extra = cmd.strip_prefix(":check").unwrap_or("").trim();
                        let mut source = session_source.clone();
                        if !extra.is_empty() {
                            append_repl_cell_source(&mut source, extra);
                        }
                        print_repl_check(&source);
                        continue;
                    }
                    if cmd.starts_with(':') {
                        color::eprint_error(format!("unknown REPL command: {cmd}"));
                        continue;
                    }
                }
                if cmd.is_empty() {
                    if !accumulator.is_empty() {
                        accumulator.push('\n');
                    }
                    continue;
                }

                if !accumulator.is_empty() {
                    accumulator.push('\n');
                }
                accumulator.push_str(trimmed);

                if repl_needs_continuation(&accumulator) {
                    continue;
                }

                let segment = accumulator.clone();
                accumulator.clear();
                let cell_id = cells.len() + 1;
                let cell_file = format!("<repl:{cell_id}>");
                if let Err(error) = rl.add_history_entry(&segment) {
                    color::eprint_error(format!("REPL history update failed: {error}"));
                }

                match run_source_in_vm(&mut vm, &segment, &cell_file) {
                    Ok(v) => {
                        append_repl_cell_source(&mut session_source, &segment);
                        cells.push(ReplCell {
                            id: cell_id,
                            source: segment,
                        });
                        if !matches!(v, optive::value::Value::None) {
                            println!("{}", v.display_string());
                        }
                    }
                    Err(e) => {
                        color::eprint_error(e.to_string());
                    }
                }
            }
            Err(ReadlineError::Interrupted) => {
                if !accumulator.is_empty() {
                    accumulator.clear();
                }
                continue;
            }
            Err(ReadlineError::Eof) => break,
            Err(e) => {
                color::eprint_error(format!("REPL error: {e}"));
                break;
            }
        }
    }

    if let Some(parent) = hist.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        color::eprint_error(format!("REPL history directory failed: {error}"));
        return;
    }
    if let Err(error) = rl.save_history(&hist) {
        color::eprint_error(format!("REPL history save failed: {error}"));
    }
}

#[cfg(test)]
mod repl_tests {
    use super::*;

    #[test]
    fn completion_uses_prior_repl_cells() {
        let (_, candidates) = repl_completions("func alpha() { return 1 }\n", "alp", "alp".len());
        assert!(
            candidates
                .iter()
                .any(|candidate| candidate.replacement == "alpha")
        );
    }

    #[test]
    fn completion_replaces_only_member_suffix() {
        let (start, candidates) = repl_completions("", "std.ma", "std.ma".len());
        assert_eq!(start, "std.".len());
        assert!(
            candidates
                .iter()
                .any(|candidate| candidate.replacement == "math")
        );
    }

    #[test]
    fn completion_position_never_splits_utf8() {
        assert_eq!(floor_char_boundary("名x", 1), 0);
        assert_eq!(floor_char_boundary("名x", 3), 3);
    }

    #[test]
    fn cell_source_is_separated_for_analysis() {
        let mut source = String::new();
        append_repl_cell_source(&mut source, "let x = 1");
        append_repl_cell_source(&mut source, "x + 1");
        assert_eq!(source, "let x = 1\nx + 1\n");
    }
}
