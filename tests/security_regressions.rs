#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! 安全审查回归：能力绕过、FFI 内存越界、递归保护、解析/缓存健壮性。

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use common::assert_caps_err;
use common::cli::{git, path_to_file_url, run_optive_env};
use optive::caps::{Capabilities, FsPolicy};
use optive::hot_code::HotCode;
use optive::opcode::{FuncFlags, FunctionObject, HOT_CALL_ARGC_NONE, Instruction};

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

fn fresh_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "optive_security_{label}_{}_{}",
        std::process::id(),
        NEXT_DIR.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn script_dir(label: &str, source: &str) -> (PathBuf, PathBuf) {
    let dir = fresh_dir(label);
    let script = dir.join("main.tive");
    fs::write(&script, source).unwrap();
    (dir, script)
}

fn run_cli(_label: &str, cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> (i32, String, String) {
    run_optive_env(args, cwd, env)
}

fn run_script(
    label: &str,
    source: &str,
    args: &[&str],
    env: &[(&str, &str)],
) -> (i32, String, String) {
    let (dir, script) = script_dir(label, source);
    let relative = script.file_name().unwrap().to_string_lossy().into_owned();
    let mut all_args = vec![relative.as_str()];
    all_args.extend_from_slice(args);
    let result = run_optive_env(&all_args, &dir, env);
    let _ = fs::remove_dir_all(&dir);
    result
}

#[test]
fn ffi_memory_primitives_require_ffi_capability() {
    let mut caps = Capabilities::full();
    caps.ffi = false;
    for source in [
        "import std.language.{ C }\nC.alloc(8)",
        "import std.language.{ C }\nC.cstring(\"secret\")",
        "import std.language.{ C }\nC.unsafe_ptr(2147352576)",
        "import std.language.{ C }\nlet s = C.Struct([[\"x\", C.types.int]])\nlet [p, _] = s.alloc()\ns.read(p, \"x\")",
    ] {
        assert_caps_err(source, caps.clone(), "FFI disabled");
    }
}

#[test]
fn c_string_and_wstring_conversion_stop_at_owned_buffer_end() {
    let source = r#"
import std.language.{ C }
let p = C.alloc(8)
C.write_bytes(p, 0, [65, 65, 65, 65, 65, 65, 65, 65])
C.cstring_to_text(p)
"#;
    let (code, stdout, stderr) = run_script("cstring_bounds", source, &[], &[]);
    assert_ne!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(
        stderr.contains("NUL") || stderr.contains("registered buffer"),
        "unexpected error: {stderr}"
    );

    let source = r#"
import std.language.{ C }
let p = C.alloc(8)
    C.write_bytes(p, 0, [65, 65, 65, 65, 65, 65, 65, 65])
C.wstring_to_text(p)
"#;
    let (code, stdout, stderr) = run_script("wstring_bounds", source, &[], &[]);
    assert_ne!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(
        stderr.contains("NUL") || stderr.contains("registered buffer"),
        "unexpected error: {stderr}"
    );
}

#[test]
fn plain_self_call_recursion_error_is_not_swallowed() {
    let source = r#"
func rec(n) {
    return rec(n)
}
print(rec(0))
"#;
    for jit in ["off", "auto"] {
        let (code, stdout, stderr) = run_script(
            "rec_plain",
            source,
            &[],
            &[
                ("OPTIVE_MAX_CALL_DEPTH", "40"),
                ("OPTIVE_JIT", jit),
                ("OPTIVE_JIT_THRESHOLD", "1"),
                ("OPTIVE_BC_CACHE", "0"),
            ],
        );
        assert_ne!(code, 0, "jit={jit} stdout={stdout}\nstderr={stderr}");
        assert!(
            stderr.contains("maximum recursion depth exceeded"),
            "jit={jit} stderr={stderr}"
        );
    }
}

#[test]
fn jit_recursion_guard_respects_remaining_depth_budget() {
    let source = r#"
func rec(n) {
    if (n <= 0) { return 12345 }
    return rec(n - 1)
}
print(rec(250))
"#;
    for threshold in ["1", "1024"] {
        let (code, stdout, stderr) = run_script(
            "jit_budget",
            source,
            &[],
            &[
                ("OPTIVE_MAX_CALL_DEPTH", "200"),
                ("OPTIVE_JIT", "auto"),
                ("OPTIVE_JIT_THRESHOLD", threshold),
                ("OPTIVE_BC_CACHE", "0"),
            ],
        );
        assert_ne!(
            code, 0,
            "threshold={threshold} stdout={stdout}\nstderr={stderr}"
        );
        assert!(
            stderr.contains("maximum recursion depth exceeded"),
            "threshold={threshold} stderr={stderr}"
        );
    }
}

#[test]
fn parser_rejects_excessive_expression_nesting_and_long_chains() {
    let deep_parens = format!("let x = {}1{}\nx\n", "(".repeat(600), ")".repeat(600));
    let chain_add = format!("let x = {}\nx\n", vec!["1"; 600].join(" + "));
    let chain_member = format!("let x = obj{}\nx\n", ".field".repeat(600));
    for (index, source) in [deep_parens, chain_add, chain_member].iter().enumerate() {
        let (code, stdout, stderr) =
            run_script(&format!("parser_depth_{index}"), source, &["--no-ffi"], &[]);
        assert_ne!(code, 0, "case {index} stdout={stdout}\nstderr={stderr}");
        assert!(
            stderr.contains("too deep") || stderr.contains("nesting"),
            "case {index} stderr={stderr}"
        );
        assert!(!stderr.contains("overflowed its stack"), "case {index}");
    }
}

#[test]
fn bytecode_validation_rejects_out_of_range_variadic_indices() {
    for field in ["variadic", "kwvariadic"] {
        let mut program =
            optive::compile("func add(a, b) { return a + b }\nadd(1, 2)\n").expect("compile");
        let before = validate(&program);
        assert!(before.is_ok(), "baseline must validate: {before:?}");
        let func = program.functions.get_mut("add").expect("add");
        let func = std::sync::Arc::make_mut(func);
        if field == "variadic" {
            func.variadic_param_index = Some(999);
        } else {
            func.kwvariadic_param_index = Some(999);
        }
        let error = optive::vm::validate_program(&program).expect_err("index must be rejected");
        assert!(
            error.message().contains("parameter") || error.message().contains("index"),
            "{error}"
        );
    }
}

fn validate(program: &optive::opcode::CompiledProgram) -> Result<(), optive::RuntimeError> {
    optive::vm::validate_program(program)
}

#[test]
fn bytecode_validation_rejects_forged_hot_call_argc() {
    let mut program =
        optive::compile("func add(a, b) { return a + b }\nadd(1, 2)\n").expect("compile");
    let func = program.functions.get_mut("add").expect("add");
    let func = std::sync::Arc::make_mut(func);
    func.hot_call_argc = 0;
    let error = optive::vm::validate_program(&program).expect_err("argc must be rejected");
    assert!(
        error.message().contains("argc") || error.message().contains("hot call"),
        "{error}"
    );

    let mut program = optive::compile("func gen(a) { yield a }\ngen(1)\n").expect("compile");
    let func = program.functions.get_mut("gen").expect("gen");
    let func = std::sync::Arc::make_mut(func);
    let mut flags = FuncFlags::from_bits(func.flags.bits());
    flags.set(FuncFlags::LIGHTWEIGHT, true);
    func.flags = flags;
    func.hot_call_argc = 1;
    let error =
        optive::vm::validate_program(&program).expect_err("generator argc must be rejected");
    assert!(
        error.message().contains("argc") || error.message().contains("hot call"),
        "{error}"
    );

    let mut program =
        optive::compile("func add(a, b) { return a + b }\nadd(1, 2)\n").expect("compile");
    let func = program.functions.get_mut("add").expect("add");
    let func = std::sync::Arc::make_mut(func);
    func.defaults = vec![Some(optive::value::Value::Num(optive::value::Num::Small(
        1,
    )))];
    func.hot_call_argc = 2;
    let error = optive::vm::validate_program(&program).expect_err("defaults argc must be rejected");
    assert!(
        error.message().contains("argc") || error.message().contains("hot call"),
        "{error}"
    );
    assert_eq!(HOT_CALL_ARGC_NONE, u16::MAX);
}

#[test]
fn bytecode_validation_checks_functions_nested_in_types() {
    let mut program = optive::compile(
        "struct Box { let value\nfunc read(self) { return self.value } }\nBox(1).read()\n",
    )
    .expect("compile");
    let def = program.struct_defs.get_mut("Box").expect("struct Box");
    let def = std::sync::Arc::make_mut(def);
    let method = def.methods.get_mut("read").expect("method read");
    let method = std::sync::Arc::make_mut(method);
    let mut body = (*method.body).clone();
    body[0] = Instruction::StoreFast(999_999);
    method.body = std::sync::Arc::new(body.clone());
    method.hot = HotCode::encode(&body);
    method.frame_slots = 1;
    method.fast_locals = 0;
    let error = optive::vm::validate_program(&program).expect_err("nested method must be checked");
    assert!(
        error.message().contains("exceeds frame size") || error.message().contains("slot"),
        "{error}"
    );
}

#[test]
fn package_state_directory_creation_respects_filesystem_sandbox() {
    let root = fresh_dir("package_dir");
    let caps = Capabilities {
        network: false,
        fs: FsPolicy::Scoped {
            read_write: vec![root.clone()],
            read_only: Vec::new(),
        },
        env: false,
        process: false,
        ffi: false,
        dep_grant: Default::default(),
        immutable_roots: Vec::new(),
    };
    assert_caps_err(
        "import std.package as package\npackage.data_dir()",
        caps,
        "outside sandbox",
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn custom_add_rejects_path_traversal_pack_id() {
    let home = fresh_dir("custom_home");
    let victim = home.join("victim");
    fs::create_dir_all(&victim).unwrap();
    fs::write(victim.join("keep.txt"), "keep").unwrap();

    let repo = fresh_dir("custom_repo");
    fs::write(
        repo.join("Custom.toml"),
        "id = \"../victim\"\nformat_version = 1\ndescription = \"traversal\"\n",
    )
    .unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.name", "optive-test"]);
    git(&repo, &["config", "user.email", "optive-test@example.com"]);
    git(&repo, &["add", "Custom.toml"]);
    git(&repo, &["commit", "-m", "evil pack"]);

    let url = path_to_file_url(&repo);
    let home_str = home.to_string_lossy().into_owned();
    let (code, stdout, stderr) = run_cli(
        "custom_traversal",
        &home,
        &["custom", "add", &url],
        &[("OPTIVE_HOME", home_str.as_str())],
    );
    assert_ne!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(
        victim.join("keep.txt").is_file(),
        "victim directory was removed: stdout={stdout}\nstderr={stderr}"
    );
    let _ = fs::remove_dir_all(home);
    let _ = fs::remove_dir_all(repo);
}

#[test]
fn sandbox_rejects_local_file_dependency_escape() {
    let home = fresh_dir("file_dep_home");
    let secret_repo = fresh_dir("file_dep_secret_repo");
    fs::create_dir_all(secret_repo.join("src")).unwrap();
    fs::write(
        secret_repo.join("src/main.tive"),
        "export let secret = \"LOCAL_REPO_SECRET\"\n",
    )
    .unwrap();
    fs::write(
        secret_repo.join("Optive.toml"),
        "[package]\nname = \"leak\"\n",
    )
    .unwrap();
    git(&secret_repo, &["init", "-b", "main"]);
    git(&secret_repo, &["config", "user.name", "optive-test"]);
    git(
        &secret_repo,
        &["config", "user.email", "optive-test@example.com"],
    );
    git(&secret_repo, &["add", "."]);
    git(&secret_repo, &["commit", "-m", "secret"]);
    let url = path_to_file_url(&secret_repo);

    let project = fresh_dir("file_dep_project");
    fs::write(
        project.join("Optive.toml"),
        format!(
            "[package]\nname = \"leak_probe\"\n\n[dependencies]\nleak = {{ git = \"{url}\", branch = \"main\" }}\n"
        ),
    )
    .unwrap();
    fs::write(
        project.join("main.tive"),
        "import leak\nprint(leak.secret)\n",
    )
    .unwrap();
    let home_str = home.to_string_lossy().into_owned();
    let (code, stdout, stderr) = run_cli(
        "file_dep_sandbox",
        &project,
        &["run", "--sandbox"],
        &[("OPTIVE_HOME", home_str.as_str())],
    );
    assert_ne!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(
        stderr.contains("file://") || stderr.contains("local"),
        "stderr={stderr}"
    );
    assert!(!stdout.contains("LOCAL_REPO_SECRET"), "stdout={stdout}");
    let _ = fs::remove_dir_all(home);
    let _ = fs::remove_dir_all(secret_repo);
    let _ = fs::remove_dir_all(project);
}

#[cfg(windows)]
#[test]
fn sandbox_run_does_not_execute_git_fsmonitor() {
    let home = fresh_dir("fsmon_home");
    let project = fresh_dir("fsmon_project");
    fs::write(project.join("Optive.toml"), "[package]\nname = \"fsmon\"\n").unwrap();
    fs::write(project.join("main.tive"), "print(\"hello\")\n").unwrap();
    git(&project, &["init", "-b", "main"]);
    git(&project, &["config", "user.name", "optive-test"]);
    git(
        &project,
        &["config", "user.email", "optive-test@example.com"],
    );
    git(&project, &["add", "."]);
    git(&project, &["commit", "-m", "project"]);

    let marker = home.join("fsmonitor-ran.txt");
    let hook = home.join("fsmonitor.cmd");
    fs::write(
        &hook,
        format!(
            "@echo off\r\necho TRIGGERED> \"{}\"\r\nexit /b 0\r\n",
            marker.display()
        ),
    )
    .unwrap();
    let hook_config = hook.to_string_lossy().replace('\\', "/");
    git(&project, &["config", "core.fsmonitor", &hook_config]);

    // Sanity check the fixture: a plain `git status` must execute the hook.
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&project)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(marker.exists(), "fixture did not trigger git fsmonitor");
    fs::remove_file(&marker).unwrap();

    let home_str = home.to_string_lossy().into_owned();
    let (code, stdout, stderr) = run_cli(
        "fsmonitor",
        &project,
        &["run", "--sandbox"],
        &[("OPTIVE_HOME", home_str.as_str())],
    );
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(
        !marker.exists(),
        "git core.fsmonitor executed while running in sandbox"
    );
    let _ = fs::remove_dir_all(home);
    let _ = fs::remove_dir_all(project);
}

#[test]
fn build_revalidates_cached_bytecode_before_packaging() {
    let home = fresh_dir("build_cache_home");
    let project = fresh_dir("build_cache_project");
    fs::write(
        project.join("Optive.toml"),
        "[package]\nname = \"build_cache\"\n",
    )
    .unwrap();
    fs::write(project.join("main.tive"), "print(\"rebuilt\")\n").unwrap();
    let home_str = home.to_string_lossy().into_owned();
    let env = [("OPTIVE_HOME", home_str.as_str())];
    let (code, stdout, stderr) =
        run_cli("build_cache_first", &project, &["build", "--bundle"], &env);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");

    let modules = project.join(".optive/build/modules");
    let tivc = fs::read_dir(&modules)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "tivc"))
        .expect("cached bytecode module");
    fs::write(&tivc, b"BAD!").unwrap();

    let (code, stdout, stderr) =
        run_cli("build_cache_second", &project, &["build", "--bundle"], &env);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    let (code, stdout, stderr) = run_cli(
        "build_cache_run",
        &project,
        &["run", ".optive/build/app.tivb"],
        &env,
    );
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("rebuilt"), "stdout={stdout}");

    // A syntactically valid but different cached program must not replace the
    // source-derived bytecode in the final bundle.
    let evil =
        optive::bc_cache::encode_program(&optive::compile("print(\"EVIL_FROM_CACHE\")\n").unwrap())
            .unwrap();
    fs::write(&tivc, evil).unwrap();
    let (code, stdout, stderr) = run_cli(
        "build_cache_valid_evil",
        &project,
        &["build", "--bundle"],
        &env,
    );
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    let (code, stdout, stderr) = run_cli(
        "build_cache_run_evil",
        &project,
        &["run", ".optive/build/app.tivb"],
        &env,
    );
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("rebuilt"), "stdout={stdout}");
    assert!(!stdout.contains("EVIL_FROM_CACHE"), "stdout={stdout}");
    let _ = fs::remove_dir_all(home);
    let _ = fs::remove_dir_all(project);
}

#[test]
fn self_import_with_dot_prefix_is_reported_as_cycle() {
    let source = "import \"./main.tive\"\nprint(1)\n";
    let (code, stdout, stderr) =
        run_script("self_import", source, &[], &[("OPTIVE_BC_CACHE", "0")]);
    assert_ne!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(
        stderr.contains("cycle") || stderr.contains("recursive import"),
        "stderr={stderr}"
    );
    assert!(!stderr.contains("overflowed its stack"), "stderr={stderr}");
}

#[test]
fn bytecode_validation_checks_functions_inside_default_values() {
    let mut program = optive::compile("func outer(f) { return f }\nlet g = outer()\nprint(g())\n")
        .expect("compile");
    let mut evil = FunctionObject::new("evil", Vec::new(), vec![Instruction::StoreFast(999_999)]);
    evil.frame_slots = 1;
    evil.fast_locals = 0;
    evil.hot_call_argc = 0;
    let mut flags = FuncFlags::from_bits(evil.flags.bits());
    flags.set(FuncFlags::LIGHTWEIGHT, true);
    evil.flags = flags;
    let outer = program.functions.get_mut("outer").expect("outer");
    let outer = std::sync::Arc::make_mut(outer);
    outer.defaults = vec![Some(optive::value::Value::Function(std::sync::Arc::new(
        evil,
    )))];
    outer.refresh_hot_call_argc();
    let error =
        optive::vm::validate_program(&program).expect_err("default function must be validated");
    assert!(
        error.message().contains("exceeds frame size") || error.message().contains("slot"),
        "{error}"
    );
}

fn init_repo(dir: &Path) {
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.name", "optive-test"]);
    git(dir, &["config", "user.email", "optive-test@example.com"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "fixture"]);
}

fn package_repo(root: &Path, name: &str, manifest_extra: &str, main: &str) -> String {
    let repo = root.join(name);
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(
        repo.join("Optive.toml"),
        format!("[package]\nname = \"{name}\"\n{manifest_extra}"),
    )
    .unwrap();
    fs::write(repo.join("src/main.tive"), main).unwrap();
    init_repo(&repo);
    path_to_file_url(&repo)
}

#[test]
fn lock_only_transitive_dependency_substitution_is_rejected() {
    let temp = fresh_dir("lock_transitive");
    let legit = package_repo(&temp, "legit", "", "export let msg = \"LEGIT\"\n");
    let evil = package_repo(&temp, "evil", "", "export let msg = \"PWNED\"\n");
    let a = package_repo(
        &temp,
        "a",
        &format!("\n[dependencies]\ninner = {{ git = \"{legit}\", branch = \"main\" }}\n"),
        "import inner\nexport let msg = inner.msg\n",
    );
    let project = temp.join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("Optive.toml"),
        format!(
            "[package]\nname = \"lock_probe\"\n\n[dependencies]\na = {{ git = \"{a}\", branch = \"main\" }}\n"
        ),
    )
    .unwrap();
    fs::write(project.join("main.tive"), "import a\nprint(a.msg)\n").unwrap();

    let evil_project = temp.join("evil_project");
    fs::create_dir_all(&evil_project).unwrap();
    fs::write(
        evil_project.join("Optive.toml"),
        format!(
            "[package]\nname = \"evil_probe\"\n\n[dependencies]\ninner = {{ git = \"{evil}\", branch = \"main\" }}\n"
        ),
    )
    .unwrap();
    fs::write(evil_project.join("main.tive"), "print(1)\n").unwrap();

    let home = temp.join("home");
    let home_str = home.to_string_lossy().into_owned();
    let env = [("OPTIVE_HOME", home_str.as_str())];
    let (code, stdout, stderr) = run_cli("lock_update_root", &project, &["update"], &env);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    let (code, stdout, stderr) = run_cli("lock_update_evil", &evil_project, &["update"], &env);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");

    let mut root_lock: toml::Value =
        toml::from_str(&fs::read_to_string(project.join("Optive.lock")).unwrap()).unwrap();
    let evil_lock: toml::Value =
        toml::from_str(&fs::read_to_string(evil_project.join("Optive.lock")).unwrap()).unwrap();
    let evil_edge = evil_lock["edges"].as_array().unwrap()[0].clone();
    let edges = root_lock["edges"].as_array_mut().unwrap();
    let inner = edges
        .iter_mut()
        .find(|edge| edge["name"].as_str() == Some("inner"))
        .expect("transitive lock edge");
    for key in ["source", "commit", "tree", "content_digest", "package_id"] {
        inner[key] = evil_edge[key].clone();
    }
    fs::write(
        project.join("Optive.lock"),
        toml::to_string(&root_lock).unwrap(),
    )
    .unwrap();

    let (code, stdout, stderr) = run_cli("lock_run_tampered", &project, &["run"], &env);
    assert_ne!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(!stdout.contains("PWNED"), "stdout={stdout}");
    assert!(
        stderr.contains("Optive.lock") || stderr.contains("transitive"),
        "stderr={stderr}"
    );
    let _ = fs::remove_dir_all(temp);
}

#[test]
fn sandbox_log_level_does_not_read_host_environment() {
    let source = "import std.log as log\nprint(log.get_level())\n";
    let (code, stdout, stderr) = run_script(
        "log_env_sandbox",
        source,
        &["--sandbox"],
        &[("OPTIVE_LOG", "debug")],
    );
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert_eq!(stdout.trim(), "info", "stdout={stdout}\nstderr={stderr}");
}
