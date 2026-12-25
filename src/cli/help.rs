//! 子命令帮助文本：`Optive <command> --help` 与 `Optive help <command>`。
//!
//! 帮助在 `main` 分发到 handler 之前拦截，保证 `--help` 永远不会触发真实副作用。

use super::error::usage;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// 所有运行类子命令共用的能力开关段。
const RUNTIME_FLAGS: &str = "\
Runtime flags (before `--`):
  --quiet                Suppress status lines on stderr
  --python PATH          Select CPython for Python interoperability
  --sandbox[=DIR]        No network/env/process/FFI; filesystem limited to DIR (default: cwd)
  --no-network           Disable std.http / std.net
  --no-ffi               Disable native FFI (C.frompath / extern)
  --allow-ffi            Allow native FFI (still restricted by filesystem sandbox)
  --allow-path DIR       Allow filesystem access under DIR (repeatable)
  --trust-deps           Let dependencies inherit the host's capabilities
  --allow-dep-network    Grant network to dependencies
  --allow-dep-env        Grant environment access to dependencies
  --allow-dep-process    Grant process spawning to dependencies
  --allow-dep-ffi        Grant FFI to dependencies";

/// 顶层帮助：版本、全部命令、全局开关与环境。
pub fn print_top() {
    println!("Optive {VERSION}");
    println!();
    println!("Usage:");
    println!("  Optive [global options] <command> [options]");
    println!("  Optive <script.tive> [runtime flags] [-- <script args>...]");
    println!();
    println!("Commands:");
    println!("  Optive                         Start interactive REPL");
    println!("  Optive <script.tive>           Run a script");
    println!("  Optive -c <code>               Run code from argument (multi-line OK)");
    println!("  Optive repl [path]             Start a project-aware REPL");
    println!("  Optive new <ProjectName>       Create a new project");
    println!("  Optive init                    Initialize the empty current directory");
    println!("  Optive run [path] [-- args...] Ensure deps (strict lock) + run entry");
    println!("  Optive run <app.tivb>          Run a compiled bundle");
    println!("  Optive up [path] [-- args...]  Update deps + run entry");
    println!("  Optive build [path] [options]  Build project and emit module artifacts");
    println!("  Optive add <url|pack[@ver]>    Add git or index pack dependency");
    println!("  Optive search [query]          Search pack names in the index");
    println!("  Optive remove <name>           Remove dependency");
    println!("  Optive update [name] [--dry-run] [-v]");
    println!("  Optive publish <version>       Tag HEAD (vX.Y.Z) and optional push");
    println!("  Optive cache gc [--dry-run]    Remove orphan packs");
    println!("  Optive deps [-v]               List project dependencies");
    println!("  Optive deps doctor [-v]        Diagnose deps / lock / orphans");
    println!("  Optive env                     Print OPTIVE_HOME and paths");
    println!("  Optive change track_latest=... Toggle tip-following");
    println!("  Optive fmt [path] [--check] [-o|--out] Format a file or project");
    println!("  Optive debug [file|path]       Debug a script or project entry");
    println!("  Optive test [path] [options]   Run tests/**/*.tive");
    println!("  Optive check [path] [options]  Project static analysis (no VM)");
    println!("  Optive lsp                     Language server (stdio JSON-RPC)");
    println!("  Optive dap                     Debug adapter (stdio DAP)");
    println!("  Optive index sync              Fetch the package index");
    println!("  Optive index change <url>      Set index git remote + sync");
    println!("  Optive custom <subcommand>     Manage customization packs");
    println!("  Optive help [command]          Show help for a command");
    println!();
    println!("Global options:");
    println!("  --color[=WHEN]         Color output: auto | always | never");
    println!("  --no-color             Disable colored output");
    println!("  --custom PACKS         Override active customization packs (comma-separated)");
    println!("  -h, --help             Show this help");
    println!("  -V, --version          Show version");
    println!();
    println!("{RUNTIME_FLAGS}");
    println!();
    println!("Environment:");
    println!("  OPTIVE_HOME            Global pack/ + index.db + index.url root");
    println!(
        "  OPTIVE_USE_LOCAL_DEPS=1 Debug: install into project deps/ (unmarked dirs need OPTIVE_ALLOW_UNVERIFIED_FIXTURE=1)"
    );
    println!("  OPTIVE_CUSTOM=a,b      Override active customization packs");
    println!("  OPTIVE_PYTHON          Default CPython executable for Python interoperability");
    println!("  OPTIVE_INDEX_URL       Override package index git remote");
    println!("  OPTIVE_INDEX_PIN       Require index HEAD to equal this full commit id");
    println!("  OPTIVE_INDEX_POLICY    Index trust: off (default), signed, or strict");
    println!();
    println!("Files: Optive.toml, Optive.lock, Optive.cache, .optive/bc (bytecode), Custom.toml");
}

/// 该子命令的参数里是否出现 `-h/--help`。
pub fn wants_help(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "-h" || arg == "--help")
}

/// 打印某个顶层子命令的帮助；未知主题返回用法错误。
pub fn print_topic(tokens: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let words: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let topic = match words.as_slice() {
        ["run"] => "run",
        ["up"] => "up",
        ["new"] => "new",
        ["init"] => "init",
        ["build"] => "build",
        ["add"] => "add",
        ["search"] => "search",
        ["remove"] => "remove",
        ["update"] => "update",
        ["publish"] => "publish",
        ["cache"] | ["cache", "gc"] => "cache",
        ["deps"] | ["deps", "list"] | ["deps", "doctor"] => "deps",
        ["env"] => "env",
        ["change"] => "change",
        ["fmt"] => "fmt",
        ["debug"] => "debug",
        ["test"] => "test",
        ["check"] => "check",
        ["lsp"] => "lsp",
        ["dap"] => "dap",
        ["index"] | ["index", "sync"] | ["index", "change"] => "index",
        ["custom"] => "custom",
        ["repl"] => "repl",
        other => {
            return Err(usage(format!(
                "unknown help topic: {} (try `Optive help`)",
                other.join(" ")
            )));
        }
    };
    print(topic);
    Ok(())
}

fn topic_text(topic: &str) -> Option<String> {
    let text = match topic {
        "run" => format!("{RUN}\n\n{RUNTIME_FLAGS}\n\n{RUN_EXAMPLES}"),
        "up" => format!("{UP}\n\n{RUNTIME_FLAGS}"),
        "new" => NEW.to_string(),
        "init" => INIT.to_string(),
        "build" => BUILD.to_string(),
        "add" => ADD.to_string(),
        "search" => SEARCH.to_string(),
        "remove" => REMOVE.to_string(),
        "update" => UPDATE.to_string(),
        "publish" => PUBLISH.to_string(),
        "cache" => CACHE.to_string(),
        "deps" => DEPS.to_string(),
        "env" => ENV.to_string(),
        "change" => CHANGE.to_string(),
        "fmt" => FMT.to_string(),
        "debug" => debug_help_text(),
        "test" => format!("{TEST}\n\n{RUNTIME_FLAGS}"),
        "check" => CHECK.to_string(),
        "lsp" => LSP.to_string(),
        "dap" => DAP.to_string(),
        "index" => INDEX.to_string(),
        "custom" => CUSTOM.to_string(),
        "repl" => format!("{REPL}\n\n{RUNTIME_FLAGS}"),
        _ => return None,
    };
    Some(text)
}

/// 打印指定主题的帮助文本。
pub fn print(topic: &str) {
    match topic_text(topic) {
        Some(text) => println!("{text}"),
        None => eprintln!("unknown help topic: {topic}"),
    }
}

/// 打印 standalone 可执行文件的帮助（能力标志 + `--` 参数契约）。
pub fn print_standalone(exe: &str) {
    println!("usage: {exe} [options] [-- <script args>]");
    println!();
    println!("Run the embedded Optive application bundle.");
    println!();
    println!("Options:");
    println!("  --color[=WHEN]         Color output: auto | always | never");
    println!("  --no-color             Disable colored output");
    println!("  -h, --help             Show this help");
    println!("  -V, --version          Show version");
    println!();
    println!("{RUNTIME_FLAGS}");
    println!();
    println!("Arguments after `--` are passed to the script unchanged; without `--`,");
    println!("non-option arguments are also passed to the script for compatibility.");
}

const RUN: &str = "\
usage: Optive run [path] [capability flags] [-- <script args>...]

Run the project entry point (or a .tivb bundle) after ensuring dependencies
match Optive.lock. Arguments after `--` are passed to the script unchanged.

Options:
  -h, --help             Show this help";

const RUN_EXAMPLES: &str = "\
Examples:
  Optive run -- --quiet --no-network
  Optive run . --no-network -- --flag-like-arg";

const UP: &str = "\
usage: Optive up [path] [capability flags] [-- <script args>...]

Update dependencies and Optive.lock, then run the project entry point.
Arguments after `--` are passed to the script unchanged.

Options:
  -h, --help             Show this help";

const NEW: &str = "\
usage: Optive new <ProjectName>

Create a new project directory with Optive.toml, src/main.tive and .gitignore.

Options:
  -h, --help             Show this help";

const INIT: &str = "\
usage: Optive init

Initialize an Optive project in the current empty directory.

Options:
  -h, --help             Show this help";

const BUILD: &str = "\
usage: Optive build [path] [options]

Build the project and emit cached module artifacts.

Options:
  --explain              Explain incremental build decisions
  --clean                Remove previous build artifacts before building
  --bundle               Also emit the Bundle .optive/build/app.tivb
  --exe                  Also emit a standalone executable (.optive/build/app[.exe]);
                         a lone --exe does not keep app.tivb (use --bundle --exe for both)
  --target TARGET        Cross-compile the standalone runner (requires --exe)
  --output PATH          Copy the standalone executable to PATH (requires --exe)
  --all-modules          Build every module, not only entry-reachable modules
  --jobs N               Parallel build jobs (default: number of CPUs; --jobs=N also accepted)
  --emit MODE            bytecode | interface | all (default: all)
  -h, --help             Show this help";

const ADD: &str = "\
usage: Optive add <git-url|pack[@version]> [--name N] [--branch B|--tag T]

Add a Git or index-pack dependency to Optive.toml.

Options:
  --name N               Local dependency name (default: derived from target)
  --branch B             Track a Git branch
  --tag T                Pin a Git tag
  -h, --help             Show this help";

const SEARCH: &str = "\
usage: Optive search [query]

Search the configured package index.

Options:
  -h, --help             Show this help";

const REMOVE: &str = "\
usage: Optive remove <name>

Remove a dependency from Optive.toml.

Options:
  -h, --help             Show this help";

const UPDATE: &str = "\
usage: Optive update [name] [--dry-run] [-v|--verbose]

Re-resolve dependencies and update Optive.lock.

Options:
  --dry-run              Print what would change without writing files
  -v, --verbose          Show detailed resolution output
  -h, --help             Show this help";

const PUBLISH: &str = "\
usage: Optive publish <version>

Create an annotated vX.Y.Z tag at HEAD, optionally push it to origin and
register the pack in the local index.

Options:
  -h, --help             Show this help";

const CACHE: &str = "\
usage: Optive cache gc [--dry-run]

Manage the global pack cache.

Subcommands:
  gc                     Remove orphaned packs from $OPTIVE_HOME/pack

Options for `cache gc`:
  --dry-run              Report what would be removed
  -h, --help             Show this help";

const DEPS: &str = "\
usage: Optive deps [-v|--verbose]
       Optive deps list [-v|--verbose]
       Optive deps doctor [-v|--verbose]

List dependencies, or diagnose dependencies, the lock file and orphan packs.

Options:
  -v, --verbose          Show detailed output
  -h, --help             Show this help";

const ENV: &str = "\
usage: Optive env

Show effective OPTIVE_HOME, cache, index and toolchain environment settings.

Options:
  -h, --help             Show this help";

const CHANGE: &str = "\
usage: Optive change track_latest=true|false

Toggle whether dependency resolution follows branch tips.

Options:
  -h, --help             Show this help";

const FMT: &str = "\
usage: Optive fmt [path] [--check] [-o|--out]

Format a single file or the current project's src/ and tests/.

Options:
  --check                Exit non-zero if any file would change
  -o, --out              Print formatted source to stdout (single file)
  -h, --help             Show this help";

const DEBUG_HEADER: &str = "\
usage: Optive debug [path] [capability flags] [-- <script args>...]

Start the interactive debugger for a project entry or a .tive file.
Arguments after `--` are passed to the script unchanged.

Options:
  -h, --help             Show this help";

struct DebugCommand {
    names: &'static str,
    description: &'static str,
}

const DEBUG_COMMANDS: &[DebugCommand] = &[
    DebugCommand {
        names: "help / h / ?",
        description: "Show this help",
    },
    DebugCommand {
        names: "continue / c / cont",
        description: "Continue until the next breakpoint or exit (after uncaught: end session)",
    },
    DebugCommand {
        names: "step / s",
        description: "Step into (source line)",
    },
    DebugCommand {
        names: "next / n",
        description: "Step over",
    },
    DebugCommand {
        names: "finish / out",
        description: "Run until the current frame returns",
    },
    DebugCommand {
        names: "stepi / si",
        description: "Step one bytecode instruction (+ disasm)",
    },
    DebugCommand {
        names: "break / b [file:]N",
        description: "Set or list line breakpoints",
    },
    DebugCommand {
        names: "break N if <expr>",
        description: "Conditional breakpoint (stop when expr truthy)",
    },
    DebugCommand {
        names: "break N log <expr>",
        description: "Log breakpoint (print expr, continue)",
    },
    DebugCommand {
        names: "break name",
        description: "Function breakpoint (exact / suffix; *sub for contains)",
    },
    DebugCommand {
        names: "delete / d / clear [file:]N",
        description: "Delete a breakpoint (no arg: clear all)",
    },
    DebugCommand {
        names: "backtrace / bt / where",
        description: "Show the call stack",
    },
    DebugCommand {
        names: "frame [N]",
        description: "Select / show frame (display)",
    },
    DebugCommand {
        names: "print / p / eval <expr>",
        description: "Evaluate an expression",
    },
    DebugCommand {
        names: "locals / globals",
        description: "List local / global variables",
    },
    DebugCommand {
        names: "set name = expr",
        description: "Set local/global or deep path (a.b / a[i])",
    },
    DebugCommand {
        names: "fibers",
        description: "List tasks (* = step focus)",
    },
    DebugCommand {
        names: "fiber all|main|N",
        description: "Break/step focus (default: all)",
    },
    DebugCommand {
        names: "list / l [N]",
        description: "Show source ±N lines (default 3)",
    },
    DebugCommand {
        names: "disasm",
        description: "Disassemble around the bytecode PC",
    },
    DebugCommand {
        names: "quit / q / exit",
        description: "Exit debugger",
    },
];

/// 调试器帮助：由同一张命令规格表生成，`--help` 与交互式 `help` 共用。
pub fn debug_help_text() -> String {
    let mut text = String::from(DEBUG_HEADER);
    text.push_str("\n\n");
    text.push_str(RUNTIME_FLAGS);
    text.push_str("\n\nDebugger commands:\n");
    for command in DEBUG_COMMANDS {
        text.push_str(&format!(
            "  {:<30} {}\n",
            command.names, command.description
        ));
    }
    text
}

const TEST: &str = "\
usage: Optive test [path] [options] [capability flags] [-- <script args>...]

Discover and run tests/**/*.tive. Arguments after `--` are passed to tests.

Options:
  --cover                Collect coverage
  --filter PATTERN       Only run test files whose path contains PATTERN
  --jobs N               Run test files in parallel (default: 1; --jobs=N also accepted)
  --junit PATH           Write a JUnit XML report
  --lcov PATH            Write an LCOV coverage report
  --cobertura PATH       Write a Cobertura coverage report
  --cover-min PERCENT    Fail when coverage is below PERCENT
  -h, --help             Show this help";

const CHECK: &str = "\
usage: Optive check [path] [--json] [--deny-warnings]

Run lexer/parser and shared static semantic analysis without starting a VM.

Options:
  --json                 Emit a stable JSON diagnostic array
  --deny-warnings        Make warnings fail the check
  -h, --help             Show this help";

const LSP: &str = "\
usage: Optive lsp

Start the Optive language server on stdio (JSON-RPC).

Options:
  -h, --help             Show this help";

const DAP: &str = "\
usage: Optive dap

Start the Optive debug adapter on stdio (DAP).

Options:
  -h, --help             Show this help";

const INDEX: &str = "\
usage: Optive index sync
       Optive index change <url>

Manage the package index Git checkout.

Subcommands:
  sync                   Fetch/sync the configured index remote
  change <url>           Set the index remote URL and sync it

Options:
  -h, --help             Show this help";

const CUSTOM: &str = "\
usage: Optive custom <subcommand>

Manage customization packs (messages and layout).

Subcommands:
  show                   Show the active pack chain
  all                    List installed packs
  use <a,b> [--global]   Set project or global active packs
  add <git-url>          Install a pack into $OPTIVE_HOME/custom/

Options:
  -h, --help             Show this help";

const REPL: &str = "\
usage: Optive repl [path] [capability flags]

Start a project-aware REPL.

Options:
  -h, --help             Show this help";
