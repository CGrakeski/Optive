#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod cli;
mod semver;

use std::env;
use std::path::{Path, PathBuf};
use std::process;

use optive::custom::{self, CliMsg, Diag};

use cli::color;
use cli::main_index;
use cli::package_cmd;
use cli::repl::repl;
use cli::run_cmd;
use optive::caps::Capabilities;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn take_custom_arg(args: &[String]) -> (Option<String>, Vec<String>) {
    let mut custom = None;
    let mut out = Vec::with_capacity(args.len());
    if let Some(first) = args.first() {
        out.push(first.clone());
    }
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        if let Some(rest) = a.strip_prefix("--custom=") {
            custom = Some(rest.to_string());
            i += 1;
            continue;
        }
        if a == "--custom" {
            if i + 1 < args.len() {
                custom = Some(args[i + 1].clone());
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        out.push(args[i].clone());
        i += 1;
    }
    (custom, out)
}

fn init_custom(cli_override: Option<&str>) {
    if let Err(e) = custom::init_from_env_and_cwd(cli_override) {
        color::eprint_error(format!("Error: {e}"));
        process::exit(2);
    }
}

fn t_cli(msg: CliMsg) -> String {
    custom::render(&Diag::Cli(msg))
}

fn main() {
    let raw_args: Vec<String> = env::args().collect();
    match std::env::current_exe()
        .map_err(|error| error.to_string())
        .and_then(|path| optive::compiler::standalone::read(&path))
    {
        Ok(Some(bundle)) => {
            color::init(color::ColorChoice::Auto);
            init_custom(None);
            let script_args = raw_args.iter().skip(1).cloned().collect::<Vec<_>>();
            if let Err(error) =
                run_cmd::cmd_run_bundle_bytes(&bundle, Capabilities::full(), &script_args)
            {
                color::eprint_error(error.to_string());
                process::exit(1);
            }
            return;
        }
        Ok(None) => {}
        Err(error) => {
            color::init(color::ColorChoice::Auto);
            color::eprint_error(format!("Error: {error}"));
            process::exit(1);
        }
    }
    let (color_choice, args) = color::take_color_args(&raw_args);
    color::init(color_choice);
    let (quiet, mut args) = color::take_quiet_arg(&args);
    color::set_quiet(quiet);
    let mut python_executable = false;
    args.retain(|argument| {
        if python_executable {
            env::set_var("OPTIVE_PYTHON", argument);
            python_executable = false;
            false
        } else if argument == "--python" {
            python_executable = true;
            false
        } else if let Some(executable) = argument.strip_prefix("--python=") {
            env::set_var("OPTIVE_PYTHON", executable);
            false
        } else {
            true
        }
    });
    if python_executable {
        eprintln!("--python requires an executable");
        process::exit(2);
    }
    let (custom_override, args) = take_custom_arg(&args);
    init_custom(custom_override.as_deref());

    if args.len() > 1 {
        match args[1].as_str() {
            "-h" | "--help" => {
                print_help();
                return;
            }
            "-V" | "--version" => {
                println!("Optive {VERSION}");
                return;
            }
            "-c" | "--code" => {
                if args.len() < 3 {
                    color::eprint_error("usage: Optive -c <code>");
                    process::exit(2);
                }
                let (caps, _rest) = match cli::caps::parse_caps(&args[3..]) {
                    Ok(v) => v,
                    Err(e) => {
                        color::eprint_error(format!("Error: {e}"));
                        process::exit(2);
                    }
                };
                // 允许多行：整段作为下一个参数（shell 引号内可含换行）。
                if let Err(e) = run_cmd::run_inline_source(&args[2], caps) {
                    color::eprint_error(e.to_string());
                    process::exit(1);
                }
                return;
            }
            "add" => {
                if let Err(e) = package_cmd::cmd_add(&args[2..]) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "search" => {
                if let Err(e) = package_cmd::cmd_search(&args[2..]) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "remove" => {
                if args.len() != 3 {
                    color::eprint_error("usage: Optive remove <name>");
                    process::exit(2);
                }
                if let Err(e) = package_cmd::cmd_remove(&args[2]) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "update" => {
                if let Err(e) = package_cmd::cmd_update(&args[2..]) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "publish" => {
                if args.len() != 3 {
                    color::eprint_error("usage: Optive publish <version>");
                    process::exit(2);
                }
                if let Err(e) = cli::publish::publish(&args[2]) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "up" => {
                let (caps, rest) = parse_caps_or_exit(&args);
                let (path, script_args) = parse_project_path_and_script_args(&rest);
                if let Err(e) = run_cmd::cmd_up(path.as_deref(), caps, &script_args) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "run" => {
                let (caps, rest) = parse_caps_or_exit(&args);
                let (path, script_args) = parse_project_path_and_script_args(&rest);
                if let Err(e) = run_cmd::cmd_run(path.as_deref(), caps, &script_args) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "repl" => {
                let (caps, rest) = parse_caps_or_exit(&args);
                if rest.len() > 1 {
                    color::eprint_error("usage: Optive repl [path] [capability flags]");
                    process::exit(2);
                }
                if let Err(error) = run_cmd::cmd_repl_project(rest.first().map(Path::new), caps) {
                    color::eprint_error(format!("Error: {error}"));
                    process::exit(1);
                }
                return;
            }
            "build" => {
                if let Err(e) = cli::build_cmd::cmd_build(&args[2..]) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "new" => {
                if args.len() != 3 {
                    color::eprint_error("usage: Optive new <ProjectName>");
                    process::exit(2);
                }
                if let Err(e) = cmd_new(&args[2]) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "init" => {
                if args.len() != 2 {
                    color::eprint_error("usage: Optive init");
                    process::exit(2);
                }
                if let Err(e) = cmd_init() {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "cache" => {
                if let Err(e) = package_cmd::cmd_cache(&args[2..]) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "deps" => {
                if let Err(e) = package_cmd::cmd_deps(&args[2..]) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "env" => {
                cli::doctor::print_env();
                return;
            }
            "change" => {
                if let Err(e) = package_cmd::cmd_change(&args[2..]) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "fmt" => {
                if let Err(e) = cli::fmt_cmd::cmd_fmt(&args[2..]) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "debug" => {
                if let Err(e) = cli::debug_cmd::cmd_debug(&args[2..]) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "test" => {
                let (caps, rest) = parse_caps_or_exit(&args);
                let (opts, rest) = match cli::test_cmd::take_test_flags(&rest) {
                    Ok(v) => v,
                    Err(e) => {
                        color::eprint_error(format!("Error: {e}"));
                        process::exit(2);
                    }
                };
                let (path, script_args) = parse_project_path_and_script_args(&rest);
                if let Err(e) = cli::test_cmd::cmd_test(path.as_deref(), caps, &script_args, opts) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "check" => {
                if let Err(e) = cli::check::cmd_check_args(&args[2..]) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "dap" => {
                let launcher: optive::dap::LaunchBootstrap =
                    std::sync::Arc::new(cli::debug_cmd::prepare_dap_vm);
                if let Err(e) = optive::dap::run_stdio_with_launcher(launcher) {
                    color::eprint_error(format!("DAP: {e}"));
                    process::exit(1);
                }
                return;
            }
            "lsp" => {
                if let Err(e) = optive::lsp::run_stdio() {
                    color::eprint_error(format!("LSP: {e}"));
                    process::exit(1);
                }
                return;
            }
            "custom" => {
                if let Err(e) = cli::custom_cmd::run(&args[2..]) {
                    color::eprint_error(format!("Error: {e}"));
                    process::exit(1);
                }
                return;
            }
            "index" => {
                match args.get(2).map(String::as_str) {
                    Some("sync") if args.len() == 3 => {
                        if let Err(e) = main_index::sync_index() {
                            color::eprint_error(format!("Sync failed: {e}"));
                            process::exit(1);
                        }
                    }
                    Some("change") if args.len() == 4 => {
                        if let Err(e) = main_index::change_index(&args[3]) {
                            color::eprint_error(format!("Change failed: {e}"));
                            process::exit(1);
                        }
                    }
                    _ => {
                        color::eprint_error("usage: Optive index sync | Optive index change <url>");
                        process::exit(2);
                    }
                }
                return;
            }
            path => {
                if path.starts_with("--") {
                    let (caps, rest) = parse_caps_from(&args[1..]);
                    if rest.is_empty() {
                        repl(caps);
                        return;
                    }
                    let script = &rest[0];
                    if script.ends_with(".tive") || Path::new(script).is_file() {
                        run_cmd::run_script_file(script, caps);
                        return;
                    }
                    color::eprint_error(format!("unknown command or file: {script}"));
                    color::eprint_error("try: Optive --help");
                    process::exit(2);
                }
                if path.ends_with(".tive") || Path::new(path).is_file() {
                    let (caps, _rest) = parse_caps_from(&args[2..]);
                    run_cmd::run_script_file(path, caps);
                    return;
                }
                color::eprint_error(format!("unknown command or file: {path}"));
                color::eprint_error("try: Optive --help");
                process::exit(2);
            }
        }
    }

    repl(Capabilities::full());
}

fn parse_project_path_and_script_args(rest: &[String]) -> (Option<PathBuf>, Vec<String>) {
    let (path, script_args) = match split_project_and_script_args(rest) {
        Ok(v) => v,
        Err(e) => {
            color::eprint_error(format!("Error: {e}"));
            process::exit(2);
        }
    };
    (path, script_args)
}

fn parse_caps_from(args: &[String]) -> (Capabilities, Vec<String>) {
    match cli::caps::parse_caps(args) {
        Ok(v) => v,
        Err(e) => {
            color::eprint_error(format!("Error: {e}"));
            process::exit(2);
        }
    }
}

fn parse_caps_or_exit(args: &[String]) -> (Capabilities, Vec<String>) {
    parse_caps_from(&args[2..])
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

/// 拆分 `run`/`up` 剩余参数：可选项目路径 + `--` 后的脚本参数。
///
/// - `Optive run -- a b` → `path=None（cwd），script_args`=[a,b]
/// - `Optive run . -- a` → path=Some(.), `script_args`=[a]
/// - `Optive run .` → path=Some(.), `script_args`=[]
/// - `--` 前多于一个操作数 → 用法错误
fn split_project_and_script_args(
    rest: &[String],
) -> Result<(Option<PathBuf>, Vec<String>), String> {
    if let Some(dash) = rest.iter().position(|a| a == "--") {
        if dash > 1 {
            return Err(format!(
                "too many arguments before '--' (expected at most one project path); got: {}",
                rest[..dash].join(" ")
            ));
        }
        let path = if dash == 0 {
            None
        } else {
            Some(PathBuf::from(&rest[0]))
        };
        let script_args = rest[dash + 1..].to_vec();
        Ok((path, script_args))
    } else if rest.is_empty() {
        Ok((None, Vec::new()))
    } else if rest.len() == 1 {
        Ok((Some(PathBuf::from(&rest[0])), Vec::new()))
    } else {
        Err(format!(
            "too many arguments (expected project path or 'run -- <script args>'); got: {}",
            rest.join(" ")
        ))
    }
}

fn print_help() {
    println!("{} {VERSION}", t_cli(CliMsg::HelpTitle));
    println!();
    println!("{}", t_cli(CliMsg::HelpUsageHeader));
    println!("{}", t_cli(CliMsg::HelpRepl));
    println!("  Optive repl [path]              Start a project-aware REPL");
    println!("{}", t_cli(CliMsg::HelpRunScript));
    println!("{}", t_cli(CliMsg::HelpRunCode));
    println!("{}", t_cli(CliMsg::HelpNew));
    println!("{}", t_cli(CliMsg::HelpInit));
    println!("{}", t_cli(CliMsg::HelpRun));
    println!(
        "  Optive build [path] [--explain] [--clean] [--bundle|--exe] [--target TARGET] [--output PATH] [--all-modules] [--jobs N] [--emit bytecode|interface|all]"
    );
    println!("  Optive run <app.tivb>");
    println!("{}", t_cli(CliMsg::HelpUp));
    println!("{}", t_cli(CliMsg::HelpAdd));
    println!("{}", t_cli(CliMsg::HelpSearch));
    println!("{}", t_cli(CliMsg::HelpRemove));
    println!("{}", t_cli(CliMsg::HelpUpdate));
    println!("{}", t_cli(CliMsg::HelpPublish));
    println!("{}", t_cli(CliMsg::HelpCache));
    println!("{}", t_cli(CliMsg::HelpDeps));
    println!("{}", t_cli(CliMsg::HelpDepsDoctor));
    println!("{}", t_cli(CliMsg::HelpEnv));
    println!("{}", t_cli(CliMsg::HelpChange));
    println!("{}", t_cli(CliMsg::HelpFmt));
    println!("{}", t_cli(CliMsg::HelpDebug));
    println!("{}", t_cli(CliMsg::HelpTest));
    println!("{}", t_cli(CliMsg::HelpCheck));
    println!("{}", t_cli(CliMsg::HelpLsp));
    println!("{}", t_cli(CliMsg::HelpDap));
    println!("{}", t_cli(CliMsg::HelpIndex));
    println!("{}", t_cli(CliMsg::HelpIndexChange));
    println!("{}", t_cli(CliMsg::HelpCustom));
    println!();
    println!("{}", t_cli(CliMsg::HelpCapsHeader));
    println!("{}", t_cli(CliMsg::HelpQuiet));
    println!("{}", t_cli(CliMsg::HelpSandbox));
    println!("{}", t_cli(CliMsg::HelpNoNetwork));
    println!("{}", t_cli(CliMsg::HelpNoFfi));
    #[cfg(feature = "python")]
    println!("  --python PATH                  Select CPython for Python interoperability");
    println!("{}", t_cli(CliMsg::HelpAllowFfi));
    println!("{}", t_cli(CliMsg::HelpAllowPath));
    println!("{}", t_cli(CliMsg::HelpTrustDeps));
    println!("{}", t_cli(CliMsg::HelpAllowDepNetwork));
    println!("{}", t_cli(CliMsg::HelpAllowDepEnv));
    println!("{}", t_cli(CliMsg::HelpAllowDepProcess));
    println!("{}", t_cli(CliMsg::HelpAllowDepFfi));
    println!("{}", t_cli(CliMsg::HelpH));
    println!("{}", t_cli(CliMsg::HelpV));
    println!();
    println!("{}", t_cli(CliMsg::HelpEnvHeader));
    println!("{}", t_cli(CliMsg::HelpOptiveHome));
    println!("{}", t_cli(CliMsg::HelpLocalDeps));
    println!("{}", t_cli(CliMsg::HelpOptiveCustomEnv));
    println!("{}", t_cli(CliMsg::HelpOptiveIndexUrl));
    println!("{}", t_cli(CliMsg::HelpOptiveIndexPin));
    println!("{}", t_cli(CliMsg::HelpOptiveIndexPolicy));
    println!();
    println!("{}", t_cli(CliMsg::HelpFiles));
}
