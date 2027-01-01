#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod cli;
mod semver;

use std::env;
use std::path::{Path, PathBuf};
use std::process;

use optive::custom;

use cli::color;
use cli::error::{is_usage, usage};
use cli::help;
use cli::main_index;
use cli::package_cmd;
use cli::repl::repl;
use cli::run_cmd;
use optive::caps::Capabilities;

/// 全局预处理后的参数：`args` 只含解释器参数（含 argv[0]），`script` 是第一个
/// `--` 之后的全部原始参数。
struct Preprocessed {
    args: Vec<String>,
    script: Vec<String>,
    has_dashdash: bool,
}

/// 按第一个 `--` 切分原始参数，并只对 `--` 之前的解释器参数做全局预处理
/// （`--color` / `--quiet` / `--python` / `--custom`）。
fn preprocess(raw_args: &[String]) -> Result<Preprocessed, Box<dyn std::error::Error>> {
    let dash = raw_args
        .iter()
        .skip(1)
        .position(|arg| arg == "--")
        .map(|offset| offset + 1);
    let (interp, script, has_dashdash) = match dash {
        Some(index) => (&raw_args[..index], raw_args[index + 1..].to_vec(), true),
        None => (raw_args, Vec::new(), false),
    };
    let (color_choice, args) = color::take_color_args(interp);
    color::init(color_choice);
    let (quiet, args) = color::take_quiet_arg(&args);
    color::set_quiet(quiet);
    // 校验与取值全部完成后再落副作用，避免报错前污染 OPTIVE_PYTHON。
    let (python, rest) = cli::caps::take_value_option(&args[1..], "--python").map_err(usage)?;
    let (custom_override, rest) = cli::caps::take_value_option(&rest, "--custom").map_err(usage)?;
    let mut filtered_args: Vec<String> = Vec::with_capacity(rest.len() + 1);
    filtered_args.push(args[0].clone());
    filtered_args.extend(rest);
    let args = filtered_args;
    init_custom(custom_override.as_deref());
    if let Some(executable) = python {
        // SAFETY: CLI startup applies the validated override before running user code.
        unsafe {
            env::set_var("OPTIVE_PYTHON", executable);
        }
    }
    Ok(Preprocessed {
        args,
        script,
        has_dashdash,
    })
}

fn init_custom(cli_override: Option<&str>) {
    if let Err(e) = custom::init_from_env_and_cwd(cli_override) {
        color::eprint_error(format!("Error: {e}"));
        process::exit(2);
    }
}

/// 打印错误并按错误类别退出：用法错误 2，执行失败 1，成功 0。
fn finish(result: Result<(), Box<dyn std::error::Error>>) -> ! {
    match result {
        Ok(()) => process::exit(0),
        Err(error) => {
            color::eprint_error(format!("Error: {error}"));
            process::exit(if is_usage(error.as_ref()) { 2 } else { 1 });
        }
    }
}

fn require_no_script_args(
    command: &str,
    has_dashdash: bool,
    script: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    if has_dashdash && !script.is_empty() {
        return Err(usage(format!(
            "`Optive {command}` does not accept arguments after '--'"
        )));
    }
    Ok(())
}

fn is_known_command(command: &str) -> bool {
    matches!(
        command,
        "run"
            | "up"
            | "new"
            | "init"
            | "build"
            | "add"
            | "search"
            | "remove"
            | "update"
            | "publish"
            | "cache"
            | "deps"
            | "env"
            | "change"
            | "fmt"
            | "debug"
            | "test"
            | "check"
            | "lsp"
            | "dap"
            | "index"
            | "custom"
            | "repl"
            | "help"
    )
}

fn main() {
    // reqwest 使用 rustls-no-provider，gix 的 blocking-http-transport-reqwest
    // 会自行创建 Client；必须在任何网络请求（如 `index sync` 克隆）之前
    // 全局安装 CryptoProvider，否则 reqwest 内部运行时会 panic。
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let raw_args: Vec<String> = env::args().collect();
    match std::env::current_exe()
        .map_err(|error| error.to_string())
        .and_then(|path| optive::compiler::standalone::read(&path))
    {
        Ok(Some(bundle)) => {
            run_standalone(&bundle, &raw_args);
            return;
        }
        Ok(None) => {}
        Err(error) => {
            color::init(color::ColorChoice::Auto);
            color::eprint_error(format!("Error: {error}"));
            process::exit(1);
        }
    }
    let pre = match preprocess(&raw_args) {
        Ok(pre) => pre,
        Err(error) => finish(Err(error)),
    };
    let args = pre.args;
    let script = pre.script;
    let has_dashdash = pre.has_dashdash;

    if args.len() > 1 {
        let command = args[1].as_str();
        // 子命令帮助在分发前拦截：打印用法并 exit 0，绝不触发真实操作/副作用。
        if is_known_command(command) && help::wants_help(&args[2..]) {
            if command == "help" {
                help::print_top();
            } else {
                help::print(command);
            }
            return;
        }
        match command {
            "-h" | "--help" => {
                help::print_top();
                return;
            }
            "-V" | "--version" => {
                println!("Optive {}", help::VERSION);
                return;
            }
            "help" => {
                if let Err(e) = require_no_script_args("help", has_dashdash, &script) {
                    finish(Err(e));
                }
                if args.len() == 2 {
                    help::print_top();
                    return;
                }
                match help::print_topic(&args[2..]) {
                    Ok(()) => return,
                    Err(e) => finish(Err(e)),
                }
            }
            "-c" | "--code" => {
                if args.len() < 3 {
                    finish(Err(usage(
                        "usage: Optive -c <code> [capability flags] [-- <script args>...]",
                    )));
                }
                let (caps, rest) = match cli::caps::parse_caps(&args[3..]) {
                    Ok(v) => v,
                    Err(e) => finish(Err(usage(e.to_string()))),
                };
                let mut script_args = Vec::new();
                for arg in &rest {
                    if arg.starts_with('-') {
                        finish(Err(usage(format!("unknown option for `Optive -c`: {arg}"))));
                    }
                    script_args.push(arg.clone());
                }
                script_args.extend(script.iter().cloned());
                finish(run_cmd::run_inline_source(&args[2], caps, &script_args));
            }
            "add" => {
                if let Err(e) = require_no_script_args("add", has_dashdash, &script) {
                    finish(Err(e));
                }
                finish(package_cmd::cmd_add(&args[2..]));
            }
            "search" => {
                if let Err(e) = require_no_script_args("search", has_dashdash, &script) {
                    finish(Err(e));
                }
                finish(package_cmd::cmd_search(&args[2..]));
            }
            "remove" => {
                if let Err(e) = require_no_script_args("remove", has_dashdash, &script) {
                    finish(Err(e));
                }
                if args.len() != 3 || args[2].starts_with('-') {
                    finish(Err(usage("usage: Optive remove <name>")));
                }
                finish(package_cmd::cmd_remove(&args[2]));
            }
            "update" => {
                if let Err(e) = require_no_script_args("update", has_dashdash, &script) {
                    finish(Err(e));
                }
                finish(package_cmd::cmd_update(&args[2..]));
            }
            "publish" => {
                if let Err(e) = require_no_script_args("publish", has_dashdash, &script) {
                    finish(Err(e));
                }
                if args.len() != 3 {
                    finish(Err(usage("usage: Optive publish <version>")));
                }
                if args[2].starts_with('-') {
                    finish(Err(usage(format!(
                        "unknown option for `Optive publish`: {}",
                        args[2]
                    ))));
                }
                finish(cli::publish::publish(&args[2]));
            }
            "up" | "run" => {
                let is_run = command == "run";
                let (caps, rest) = parse_caps_or_exit(&args[2..]);
                let path = match run_target(is_run, &rest) {
                    Ok(path) => path,
                    Err(e) => finish(Err(e)),
                };
                let result = if is_run {
                    run_cmd::cmd_run(path.as_deref(), caps, &script)
                } else {
                    run_cmd::cmd_up(path.as_deref(), caps, &script)
                };
                finish(result);
            }
            "repl" => {
                if let Err(e) = require_no_script_args("repl", has_dashdash, &script) {
                    finish(Err(e));
                }
                let (caps, rest) = parse_caps_or_exit(&args[2..]);
                if let Some(flag) = rest.iter().find(|arg| arg.starts_with('-')) {
                    finish(Err(usage(format!(
                        "unknown option for `Optive repl`: {flag}"
                    ))));
                }
                if rest.len() > 1 {
                    finish(Err(usage("usage: Optive repl [path] [capability flags]")));
                }
                finish(run_cmd::cmd_repl_project(rest.first().map(Path::new), caps));
            }
            "build" => {
                if let Err(e) = require_no_script_args("build", has_dashdash, &script) {
                    finish(Err(e));
                }
                finish(cli::build_cmd::cmd_build(&args[2..]));
            }
            "new" => {
                if let Err(e) = require_no_script_args("new", has_dashdash, &script) {
                    finish(Err(e));
                }
                if args.len() != 3 {
                    finish(Err(usage("usage: Optive new <ProjectName>")));
                }
                if args[2].starts_with('-') {
                    finish(Err(usage(format!(
                        "unknown option for `Optive new`: {}",
                        args[2]
                    ))));
                }
                finish(cmd_new(&args[2]));
            }
            "init" => {
                if let Err(e) = require_no_script_args("init", has_dashdash, &script) {
                    finish(Err(e));
                }
                if args.len() != 2 {
                    finish(Err(usage("usage: Optive init")));
                }
                finish(cmd_init());
            }
            "cache" => {
                if let Err(e) = require_no_script_args("cache", has_dashdash, &script) {
                    finish(Err(e));
                }
                finish(package_cmd::cmd_cache(&args[2..]));
            }
            "deps" => {
                if let Err(e) = require_no_script_args("deps", has_dashdash, &script) {
                    finish(Err(e));
                }
                finish(package_cmd::cmd_deps(&args[2..]));
            }
            "env" => {
                if let Err(e) = require_no_script_args("env", has_dashdash, &script) {
                    finish(Err(e));
                }
                if args.len() != 2 {
                    finish(Err(usage("usage: Optive env")));
                }
                cli::doctor::print_env();
                return;
            }
            "change" => {
                if let Err(e) = require_no_script_args("change", has_dashdash, &script) {
                    finish(Err(e));
                }
                finish(package_cmd::cmd_change(&args[2..]));
            }
            "fmt" => {
                if let Err(e) = require_no_script_args("fmt", has_dashdash, &script) {
                    finish(Err(e));
                }
                finish(cli::fmt_cmd::cmd_fmt(&args[2..]));
            }
            "debug" => {
                finish(cli::debug_cmd::cmd_debug(&args[2..], &script));
            }
            "test" => {
                let (caps, rest) = parse_caps_or_exit(&args[2..]);
                let (opts, rest) = match cli::test_cmd::take_test_flags(&rest) {
                    Ok(v) => v,
                    Err(e) => finish(Err(usage(e))),
                };
                if let Some(flag) = rest.iter().find(|arg| arg.starts_with('-')) {
                    finish(Err(usage(format!(
                        "unknown option for `Optive test`: {flag}"
                    ))));
                }
                if rest.len() > 1 {
                    finish(Err(usage(format!(
                        "too many arguments before '--' (expected at most one project path); got: {}",
                        rest.join(" ")
                    ))));
                }
                let path = rest.first().map(PathBuf::from);
                finish(cli::test_cmd::cmd_test(
                    path.as_deref(),
                    caps,
                    &script,
                    opts,
                ));
            }
            "check" => {
                if let Err(e) = require_no_script_args("check", has_dashdash, &script) {
                    finish(Err(e));
                }
                finish(cli::check::cmd_check_args(&args[2..]));
            }
            "dap" => {
                if let Err(e) = require_no_script_args("dap", has_dashdash, &script) {
                    finish(Err(e));
                }
                if args.len() != 2 {
                    finish(Err(usage("usage: Optive dap")));
                }
                let launcher: optive::dap::LaunchBootstrap =
                    std::sync::Arc::new(cli::debug_cmd::prepare_dap_vm);
                if let Err(e) = optive::dap::run_stdio_with_launcher(launcher) {
                    color::eprint_error(format!("DAP: {e}"));
                    process::exit(1);
                }
                return;
            }
            "lsp" => {
                if let Err(e) = require_no_script_args("lsp", has_dashdash, &script) {
                    finish(Err(e));
                }
                if args.len() != 2 {
                    finish(Err(usage("usage: Optive lsp")));
                }
                if let Err(e) = optive::lsp::run_stdio() {
                    color::eprint_error(format!("LSP: {e}"));
                    process::exit(1);
                }
                return;
            }
            "custom" => {
                if let Err(e) = require_no_script_args("custom", has_dashdash, &script) {
                    finish(Err(e));
                }
                finish(cli::custom_cmd::run(&args[2..]));
            }
            "index" => {
                if let Err(e) = require_no_script_args("index", has_dashdash, &script) {
                    finish(Err(e));
                }
                match args.get(2).map(String::as_str) {
                    Some("sync") if args.len() == 3 => {
                        if let Err(e) = main_index::sync_index() {
                            color::eprint_error(format!("Sync failed: {e}"));
                            process::exit(1);
                        }
                    }
                    Some("change") if args.len() == 4 && !args[3].starts_with('-') => {
                        if let Err(e) = main_index::change_index(&args[3]) {
                            color::eprint_error(format!("Change failed: {e}"));
                            process::exit(1);
                        }
                    }
                    Some("change") if args.len() == 4 => {
                        finish(Err(usage(format!(
                            "unknown option for `Optive index change`: {}",
                            args[3]
                        ))));
                    }
                    _ => {
                        finish(Err(usage(
                            "usage: Optive index sync | Optive index change <url>",
                        )));
                    }
                }
                return;
            }
            path => {
                if path.starts_with("--") || path.starts_with('-') {
                    let (caps, rest) = parse_caps_or_exit(&args[1..]);
                    if rest.is_empty() {
                        repl(caps);
                        return;
                    }
                    let script_path = &rest[0];
                    if script_path.ends_with(".tive") || Path::new(script_path).is_file() {
                        let mut script_args = Vec::new();
                        for arg in &rest[1..] {
                            if arg.starts_with('-') {
                                finish(Err(usage(format!(
                                    "unknown option for `Optive {script_path}`: {arg}"
                                ))));
                            }
                            script_args.push(arg.clone());
                        }
                        script_args.extend(script.iter().cloned());
                        run_cmd::run_script_file(script_path, caps, &script_args);
                        return;
                    }
                    finish(Err(usage(format!(
                        "unknown command or file: {script_path}\ntry: Optive --help"
                    ))));
                }
                if path.ends_with(".tive") || Path::new(path).is_file() {
                    let (caps, rest) = parse_caps_or_exit(&args[2..]);
                    let mut script_args = Vec::new();
                    for arg in &rest {
                        if arg.starts_with('-') {
                            finish(Err(usage(format!(
                                "unknown option for `Optive {path}`: {arg}"
                            ))));
                        }
                        script_args.push(arg.clone());
                    }
                    script_args.extend(script.iter().cloned());
                    run_cmd::run_script_file(path, caps, &script_args);
                    return;
                }
                finish(Err(usage(format!(
                    "unknown command or file: {path}\ntry: Optive --help"
                ))));
            }
        }
    }

    repl(Capabilities::full());
}

/// 运行内嵌 Bundle 的 standalone 可执行文件：与 `run` 共用 `--` 切分与能力解析。
fn run_standalone(bundle: &[u8], raw_args: &[String]) {
    let pre = match preprocess(raw_args) {
        Ok(pre) => pre,
        Err(error) => finish(Err(error)),
    };
    let args = pre.args;
    if args.len() > 1 {
        match args[1].as_str() {
            "-h" | "--help" => {
                help::print_standalone(&args[0]);
                return;
            }
            "-V" | "--version" => {
                println!("Optive {}", help::VERSION);
                return;
            }
            _ => {}
        }
    }
    let (caps, rest) = match cli::caps::parse_caps(&args[1..]) {
        Ok(v) => v,
        Err(e) => finish(Err(usage(e.to_string()))),
    };
    let mut script_args = Vec::new();
    // 兼容旧用法：`--` 前的非选项位置参数仍作为脚本参数；选项形式一律按
    // 解释器能力标志处理，未知选项报用法错误。
    for arg in rest {
        if arg.starts_with('-') {
            finish(Err(usage(format!(
                "unknown option for standalone executable: {arg} (use `-- {arg}` to pass it to the script)"
            ))));
        }
        script_args.push(arg);
    }
    script_args.extend(pre.script.iter().cloned());
    if let Err(error) = run_cmd::cmd_run_bundle_bytes(bundle, caps, &script_args) {
        color::eprint_error(error.to_string());
        process::exit(1);
    }
}

fn run_target(
    is_run: bool,
    rest: &[String],
) -> Result<Option<PathBuf>, Box<dyn std::error::Error>> {
    let name = if is_run { "run" } else { "up" };
    if let Some(flag) = rest.iter().find(|arg| arg.starts_with('-')) {
        return Err(usage(format!("unknown option for `Optive {name}`: {flag}")));
    }
    match rest {
        [] => Ok(None),
        [path] => Ok(Some(PathBuf::from(path))),
        _ => Err(usage(format!(
            "too many arguments before '--' (expected at most one project path); got: {}",
            rest.join(" ")
        ))),
    }
}

fn parse_caps_or_exit(rest: &[String]) -> (Capabilities, Vec<String>) {
    match cli::caps::parse_caps(rest) {
        Ok(v) => v,
        Err(e) => {
            color::eprint_error(format!("Error: {e}"));
            process::exit(2);
        }
    }
}

fn cmd_new(name: &str) -> Result<(), Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;
    let root = cli::new_project::create_project(&cwd, name)?;
    color::status_line(&format!("Created project {}", root.display()));
    println!("  Optive.toml");
    println!("  src/main.tive");
    println!("  .gitignore");
    println!();
    println!("Next:");
    println!("  cd {}", name.trim());
    println!("  Optive run");
    Ok(())
}

fn cmd_init() -> Result<(), Box<dyn std::error::Error>> {
    let cwd = env::current_dir()?;
    let (root, name) = cli::new_project::init_project(&cwd)?;
    color::status_line(&format!("Initialized project {name} in {}", root.display()));
    println!("  Optive.toml");
    println!("  src/main.tive");
    println!("  .gitignore");
    println!();
    println!("Next:");
    println!("  Optive run");
    Ok(())
}
