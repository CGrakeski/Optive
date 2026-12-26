#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
mod common;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use common::cli::{run_optive, run_optive_env, run_optive_with_stdin, scratch};

const LOCAL_DEPS_ENV: &[(&str, &str)] = &[
    ("OPTIVE_USE_LOCAL_DEPS", "1"),
    ("OPTIVE_ALLOW_UNVERIFIED_FIXTURE", "1"),
];

#[test]
fn project_repl_runs_cells_lists_state_and_tracks_cell_sources() {
    let root = tempfile_project("project_repl");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"project_repl\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::write(root.join("src/main.tive"), "0\n").unwrap();

    let input = concat!(
        "let answer = 41\n",
        "answer + 1\n",
        ":vars\n",
        ":history\n",
        ":check print(1 / 0)\n",
        "func boom() { missing }\n",
        "boom()\n",
        ":quit\n",
    );
    let (code, stdout, stderr) =
        run_optive_with_stdin(&["--color=never", "repl", "."], &root, input);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("42"), "{stdout}");
    assert!(stdout.contains("answer = 41"), "{stdout}");
    assert!(stdout.contains("1: let answer = 41"), "{stdout}");
    assert!(stdout.contains("error[E7001]"), "{stdout}");
    assert!(stderr.contains("Project project_repl"), "{stderr}");
    assert!(stderr.contains("<repl:3>"), "{stderr}");
    assert!(stderr.contains("<repl:4>"), "{stderr}");
}

#[test]
fn run_project_with_manifest_no_deps() {
    let root = tempfile_project("demo_no_deps");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "demo_no_deps"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "print(41 + 1)\n").unwrap();

    let (code, stdout, stderr) = run_optive(&["run"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("42"), "expected print 42, got: {stdout}");
    assert!(
        !stdout.contains("Project"),
        "status lines must not pollute stdout: {stdout:?}"
    );
    assert!(
        stderr.contains("Project") || stderr.contains("Running"),
        "status lines belong on stderr, got: {stderr:?}"
    );
    assert!(root.join("Optive.lock").is_file(), "should write lock");
}

#[test]
fn build_emits_incremental_module_interfaces_and_bundle() {
    let root = tempfile_project("build_artifacts");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"build_artifacts\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/main.tive"),
        "export const ANSWER = 6 * 7\nexport const func twice(x) { return x * 2 }\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["build", "--bundle"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    let build = root.join(".optive/build");
    assert!(build.join("graph.json").is_file());
    assert!(build.join("app.tivb").is_file());
    assert_eq!(fs::read_dir(build.join("modules")).unwrap().count(), 1);
    assert_eq!(fs::read_dir(build.join("interfaces")).unwrap().count(), 1);
    let interface_path = fs::read_dir(build.join("interfaces"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let interface: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(interface_path).unwrap()).unwrap();
    let answer = interface["exports"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "ANSWER")
        .unwrap();
    assert_eq!(answer["value"]["value"], 42);

    let (code, stdout, stderr) = run_optive(&["build", "--explain"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("HIT "), "{stdout}");
    assert!(stdout.contains("reused 1"), "{stdout}");
}

#[test]
fn build_uses_topological_const_interfaces_and_precise_invalidation() {
    let root = tempfile_project("build_graph_ctfe");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"build_graph_ctfe\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/constants.tive"),
        "export const BASE = 21\nlet private_detail = 1\n",
    )
    .unwrap();
    fs::write(
        root.join("src/main.tive"),
        "import constants.{ BASE }\nexport const ANSWER = BASE * 2\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["build", "--explain"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(
        stdout.contains("BUILD __root__:src/constants.tive"),
        "{stdout}"
    );
    assert!(stdout.contains("BUILD __root__:src/main.tive"), "{stdout}");

    let interfaces = root.join(".optive/build/interfaces");
    let main_interface = fs::read_dir(&interfaces)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| fs::read_to_string(entry.path()).unwrap())
        .find(|text| text.contains("src/main.tive"))
        .unwrap();
    let main: serde_json::Value = serde_json::from_str(&main_interface).unwrap();
    let answer = main["exports"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "ANSWER")
        .unwrap();
    assert_eq!(answer["value"]["value"], 42);

    fs::write(
        root.join("src/constants.tive"),
        "export const BASE = 21\nlet private_detail = 999\n",
    )
    .unwrap();
    let (code, stdout, stderr) = run_optive(&["build", "--explain"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(
        stdout.contains("BUILD __root__:src/constants.tive"),
        "{stdout}"
    );
    assert!(stdout.contains("HIT  __root__:src/main.tive"), "{stdout}");

    fs::write(
        root.join("src/constants.tive"),
        "export const BASE = 22\nlet private_detail = 999\n",
    )
    .unwrap();
    let (code, stdout, stderr) = run_optive(&["build", "--explain"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(
        stdout.contains("BUILD __root__:src/constants.tive"),
        "{stdout}"
    );
    assert!(stdout.contains("BUILD __root__:src/main.tive"), "{stdout}");
}

#[test]
fn build_reports_module_cycles_with_the_cycle_path() {
    let root = tempfile_project("build_cycle");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"build_cycle\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::write(root.join("src/main.tive"), "import a\n").unwrap();
    fs::write(root.join("src/a.tive"), "import b\n").unwrap();
    fs::write(root.join("src/b.tive"), "import a\n").unwrap();

    let (code, stdout, stderr) = run_optive(&["build"], &root);
    assert_ne!(code, 0, "stdout={stdout}");
    assert!(stderr.contains("module dependency cycle"), "{stderr}");
    assert!(
        stderr.contains("src/a.tive") && stderr.contains("src/b.tive"),
        "{stderr}"
    );
}

#[test]
fn build_injects_imported_module_namespace_into_ctfe() {
    let root = tempfile_project("build_import_member");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"build_import_member\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::write(root.join("src/config.tive"), "export const VALUE = 21\n").unwrap();
    fs::write(
        root.join("src/main.tive"),
        "import config\nexport const ANSWER = config.VALUE * 2\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["build", "--explain"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    let interfaces = root.join(".optive/build/interfaces");
    let main = fs::read_dir(&interfaces)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| fs::read_to_string(entry.path()).unwrap())
        .find(|text| text.contains("src/main.tive"))
        .unwrap();
    let main: serde_json::Value = serde_json::from_str(&main).unwrap();
    let answer = main["exports"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "ANSWER")
        .unwrap();
    assert_eq!(answer["value"]["value"], 42);
    assert_eq!(main["format"], 1);
}

#[test]
fn build_emit_and_reachability_and_stale_gc() {
    let root = tempfile_project("build_emit_reach");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"build_emit_reach\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::write(root.join("src/main.tive"), "export const ANSWER = 1\n").unwrap();
    fs::write(root.join("src/unused.tive"), "export const DEAD = 9\n").unwrap();

    let (code, stdout, stderr) = run_optive(&["build", "--emit", "interface"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert_eq!(
        fs::read_dir(root.join(".optive/build/interfaces"))
            .unwrap()
            .count(),
        1
    );
    assert_eq!(
        fs::read_dir(root.join(".optive/build/modules"))
            .unwrap()
            .count(),
        0
    );

    let (code, stdout, stderr) = run_optive(&["build", "--all-modules", "--emit", "all"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert_eq!(
        fs::read_dir(root.join(".optive/build/interfaces"))
            .unwrap()
            .count(),
        2
    );
    assert_eq!(
        fs::read_dir(root.join(".optive/build/modules"))
            .unwrap()
            .count(),
        2
    );

    fs::remove_file(root.join("src/unused.tive")).unwrap();
    let (code, stdout, stderr) = run_optive(&["build"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert_eq!(
        fs::read_dir(root.join(".optive/build/interfaces"))
            .unwrap()
            .count(),
        1
    );
    assert_eq!(
        fs::read_dir(root.join(".optive/build/modules"))
            .unwrap()
            .count(),
        1
    );
}

fn snapshot_build_dir(root: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    use std::collections::BTreeMap;
    let build = root.join(".optive/build");
    let mut files = BTreeMap::new();
    for dir_name in ["modules", "interfaces"] {
        let dir = build.join(dir_name);
        if !dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            files.insert(
                format!("{dir_name}/{}", entry.file_name().to_string_lossy()),
                fs::read(entry.path()).unwrap(),
            );
        }
    }
    files.insert(
        "graph.json".into(),
        fs::read(build.join("graph.json")).unwrap(),
    );
    files
}

#[test]
fn build_parallel_and_serial_artifacts_match() {
    let root = tempfile_project("build_jobs_determinism");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"build_jobs_determinism\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::write(root.join("src/a.tive"), "export const A = 1\n").unwrap();
    fs::write(root.join("src/b.tive"), "export const B = 2\n").unwrap();
    fs::write(
        root.join("src/main.tive"),
        "import a\nimport b\nexport const ANSWER = a.A + b.B\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["build", "--jobs", "1", "--clean"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    let serial = snapshot_build_dir(&root);

    let (code, stdout, stderr) = run_optive(&["build", "--jobs", "8", "--clean"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    let parallel = snapshot_build_dir(&root);
    assert_eq!(serial, parallel);
}

#[test]
fn build_bundle_is_binary_and_runnable() {
    let root = tempfile_project("build_bundle_run");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"build_bundle_run\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::write(root.join("src/config.tive"), "export const VALUE = 21\n").unwrap();
    fs::write(
        root.join("src/main.tive"),
        "import config\nexport const ANSWER = config.VALUE * 2\nprint(ANSWER)\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["build", "--bundle"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    let bundle = root.join(".optive/build/app.tivb");
    let bytes = fs::read(&bundle).unwrap();
    assert_eq!(&bytes[..4], b"TIVB");

    let (code, stdout, stderr) = run_optive(&["run", bundle.to_str().unwrap()], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("42"), "stdout={stdout}");

    let mut corrupt = bytes.clone();
    let last = corrupt.len() - 1;
    corrupt[last] ^= 1;
    let bad = root.join("bad.tivb");
    fs::write(&bad, corrupt).unwrap();
    let (code, stdout, stderr) = run_optive(&["run", bad.to_str().unwrap()], &root);
    assert_ne!(code, 0, "stdout={stdout}");
    assert!(stderr.contains("checksum"), "{stderr}");

    let mut version = bytes;
    version[4..8].copy_from_slice(&99u32.to_le_bytes());
    let old = root.join("old.tivb");
    fs::write(&old, version).unwrap();
    let (code, stdout, stderr) = run_optive(&["run", old.to_str().unwrap()], &root);
    assert_ne!(code, 0, "stdout={stdout}");
    assert!(stderr.contains("unsupported tivb version 99"), "{stderr}");
}

#[test]
fn build_exe_is_self_contained_and_runnable() {
    let root = tempfile_project("build_standalone_exe");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"build_standalone_exe\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/main.tive"),
        "print(40 + 2)\nif (len(std.os.args()) > 2) { print(std.os.args()[2]) }\n",
    )
    .unwrap();

    let copied = root.join("dist/copied-app.exe");
    let (code, stdout, stderr) = run_optive(
        &["build", "--exe", "--output", copied.to_str().unwrap()],
        &root,
    );
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    let name = if cfg!(windows) { "app.exe" } else { "app" };
    let executable = root.join(".optive/build").join(name);
    assert!(executable.is_file(), "missing {}", executable.display());
    assert!(
        copied.is_file(),
        "missing copied output {}",
        copied.display()
    );
    let output = Command::new(&executable)
        .current_dir(&root)
        .output()
        .expect("run standalone executable");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("42"));

    // Flag-looking arguments after `--` belong to the packaged application, not Optive.
    let output = Command::new(&executable)
        .arg("--")
        .arg("--quiet")
        .current_dir(&root)
        .output()
        .expect("run standalone executable with flag-like argument");
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("--quiet"));
}

fn write_arg_echo_project(root: &std::path::Path, name: &str, script: &str) {
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        format!("[package]\nname = \"{name}\"\nentry = \"src/main.tive\"\n"),
    )
    .unwrap();
    fs::write(root.join("src/main.tive"), script).unwrap();
}

#[test]
fn run_dashdash_preserves_flag_like_script_args() {
    let root = tempfile_project("run_dashdash_flags");
    write_arg_echo_project(
        &root,
        "run_dashdash_flags",
        "let a = std.os.args()\nprint(a[len(a) - 3])\nprint(a[len(a) - 2])\nprint(a[len(a) - 1])\n",
    );

    let (code, stdout, stderr) = run_optive(
        &["run", "--", "--quiet", "--no-network", "--custom=y"],
        &root,
    );
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    let lines: Vec<&str> = stdout.lines().map(str::trim).collect();
    assert!(lines.contains(&"--quiet"), "stdout={stdout}");
    assert!(lines.contains(&"--no-network"), "stdout={stdout}");
    assert!(lines.contains(&"--custom=y"), "stdout={stdout}");
    assert!(
        lines.iter().position(|l| *l == "--quiet").unwrap()
            < lines.iter().position(|l| *l == "--custom=y").unwrap(),
        "script args must keep their order: {stdout}"
    );
}

#[test]
fn quiet_after_dashdash_is_script_arg() {
    let root = tempfile_project("quiet_after_dashdash");
    write_arg_echo_project(
        &root,
        "quiet_after_dashdash",
        "let a = std.os.args()\nprint(a[len(a) - 1])\n",
    );

    // `run -- --quiet`: --quiet is a script argument and must not silence status lines.
    let (code, stdout, stderr) = run_optive(&["run", "--", "--quiet"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("--quiet"), "stdout={stdout}");
    assert!(
        stderr.contains("Running"),
        "post-'--' --quiet must not quiet the interpreter: {stderr}"
    );

    // `--quiet run -- --quiet`: the global flag quiets status lines, while the script
    // still receives the flag-like argument after `--`.
    let (code, stdout, stderr) = run_optive(&["--quiet", "run", "--", "--quiet"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("--quiet"), "stdout={stdout}");
    assert!(
        !stderr.contains("Running"),
        "pre-'--' --quiet should quiet status lines: {stderr}"
    );
}

#[test]
fn capability_flags_before_dashdash_apply_but_after_dashdash_are_script_args() {
    let root = tempfile_project("run_caps_boundary");
    let outside = root.parent().unwrap().join(format!(
        "optive_run_caps_outside_{}.txt",
        std::process::id()
    ));
    fs::write(&outside, "secret").unwrap();
    let outside_text = outside.to_string_lossy().replace('\\', "/");
    write_arg_echo_project(
        &root,
        "run_caps_boundary",
        &format!(
            "let a = std.os.args()\nlet t = std.fs.read_text(\"{outside_text}\")\nprint(\"outside=\" + t)\nprint(a[len(a) - 1])\n"
        ),
    );

    // `--sandbox` before `--` applies to the interpreter.
    let (code, stdout, stderr) = run_optive(&["run", "--sandbox", "--", "x"], &root);
    assert_ne!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(stderr.contains("sandbox"), "stderr={stderr}");
    assert!(!stdout.contains("outside=secret"), "stdout={stdout}");

    // `--sandbox` after `--` is a script argument and does not enable the sandbox.
    let (code, stdout, stderr) = run_optive(&["run", "--", "--sandbox"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("outside=secret"), "stdout={stdout}");
    assert!(stdout.contains("--sandbox"), "stdout={stdout}");

    let _ = fs::remove_file(&outside);
}

#[test]
fn test_dashdash_passes_flag_like_args() {
    let root = tempfile_project("test_dashdash_flags");
    write_arg_echo_project(&root, "test_dashdash_flags", "print(1)\n");
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(
        root.join("tests/args.tive"),
        r#"
import std.test.{ assert_eq }
let a = std.os.args()
assert_eq(a[len(a) - 2], "--quiet")
assert_eq(a[len(a) - 1], "--no-network")
"#,
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["test", "--", "--quiet", "--no-network"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("test result: ok"), "stdout={stdout}");
}

#[test]
fn subcommand_help_exits_zero_without_side_effects() {
    let root = tempfile_project("subcommand_help");
    let cases: &[&[&str]] = &[
        &["run", "--help"],
        &["up", "--help"],
        &["new", "--help"],
        &["init", "--help"],
        &["build", "--help"],
        &["add", "--help"],
        &["search", "--help"],
        &["remove", "--help"],
        &["update", "--help"],
        &["publish", "--help"],
        &["cache", "--help"],
        &["cache", "gc", "--help"],
        &["deps", "--help"],
        &["deps", "list", "--help"],
        &["deps", "doctor", "--help"],
        &["env", "--help"],
        &["change", "--help"],
        &["fmt", "--help"],
        &["debug", "--help"],
        &["test", "--help"],
        &["check", "--help"],
        &["index", "--help"],
        &["index", "sync", "--help"],
        &["index", "change", "--help"],
        &["custom", "--help"],
        &["repl", "--help"],
        &["help"],
        &["help", "build"],
        &["help", "cache", "gc"],
    ];
    for args in cases {
        let (code, stdout, stderr) = run_optive(args, &root);
        assert_eq!(code, 0, "args={args:?}\nstdout={stdout}\nstderr={stderr}");
        assert!(
            stdout.contains("usage:") || stdout.contains("Optive"),
            "args={args:?} stdout={stdout}"
        );
    }
    for args in [&["lsp", "--help"][..], &["dap", "--help"][..]] {
        let (code, stdout, stderr) =
            run_optive_with_timeout(args, &root, std::time::Duration::from_secs(20))
                .unwrap_or_else(|| panic!("{args:?} did not exit; --help must not start stdio"));
        assert_eq!(code, 0, "args={args:?}\nstdout={stdout}\nstderr={stderr}");
        assert!(stdout.contains("usage:"), "args={args:?} stdout={stdout}");
    }
    assert!(
        !root.join("--help").exists(),
        "`Optive new --help` must not create ./--help"
    );
    assert!(
        !root.join("Optive.toml").exists(),
        "help must not create project files"
    );
    let (_, via_help, _) = run_optive(&["help", "build"], &root);
    let (_, via_flag, _) = run_optive(&["build", "--help"], &root);
    assert_eq!(via_help, via_flag);
}

#[test]
fn usage_errors_exit_2_and_update_missing_dependency_exits_1() {
    let root = tempfile_project("usage_exit_codes");
    write_arg_echo_project(&root, "usage_exit_codes", "print(1)\n");

    let cases: &[&[&str]] = &[
        &["add"],
        &["deps", "--bogus"],
        &["cache", "bogus"],
        &["cache", "gc", "--bogus"],
        &["update", "--bogus"],
        &["deps", "doctor", "--bogus"],
        &["run", "--frozen"],
        &["build", "--bogus"],
        &["new", "-x"],
        &["test", "--bogus"],
        &["change", "track_latest=maybe"],
    ];
    for args in cases {
        let (code, stdout, stderr) = run_optive(args, &root);
        assert_eq!(code, 2, "args={args:?}\nstdout={stdout}\nstderr={stderr}");
    }

    let (code, stdout, stderr) = run_optive(&["update", "nosuch"], &root);
    assert_eq!(code, 1, "stdout={stdout}\nstderr={stderr}");
    assert!(stderr.contains("nosuch"), "stderr={stderr}");
    assert!(
        stderr.contains("not found") || stderr.contains("not declared"),
        "stderr={stderr}"
    );
    assert!(
        !root.join("Optive.lock").exists(),
        "failed `update nosuch` must not write Optive.lock"
    );

    let (code, stdout, stderr) = run_optive(&["deps"], &root);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
}

#[test]
fn standalone_exe_honors_sandbox() {
    let root = tempfile_project("standalone_sandbox");
    let outside = root.parent().unwrap().join(format!(
        "optive_standalone_sandbox_outside_{}.txt",
        std::process::id()
    ));
    fs::write(&outside, "secret").unwrap();
    let outside_text = outside.to_string_lossy().replace('\\', "/");
    write_arg_echo_project(
        &root,
        "standalone_sandbox",
        &format!(
            "let a = std.os.args()\nlet t = std.fs.read_text(\"{outside_text}\")\nprint(\"outside=\" + t)\nprint(a[len(a) - 1])\n"
        ),
    );

    let (code, stdout, stderr) = run_optive(&["build", "--exe"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    let name = if cfg!(windows) { "app.exe" } else { "app" };
    let executable = root.join(".optive/build").join(name);
    assert!(executable.is_file(), "missing {}", executable.display());

    // `--sandbox` is an interpreter flag and applies to the embedded bundle.
    let output = Command::new(&executable)
        .arg("--sandbox")
        .current_dir(&root)
        .output()
        .expect("run standalone executable with sandbox");
    assert!(
        !output.status.success(),
        "standalone --sandbox must reject outside files; stdout={}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("sandbox"),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    // `-- --sandbox` disables the sandbox flag and passes it to the script.
    let output = Command::new(&executable)
        .args(["--", "--sandbox"])
        .current_dir(&root)
        .output()
        .expect("run standalone executable with dashdash");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("outside=secret"), "stdout={stdout}");
    assert!(stdout.contains("--sandbox"), "stdout={stdout}");

    // `--allow-path DIR` is honored by the standalone executable too.
    let parent = root.parent().unwrap().to_string_lossy().to_string();
    let output = Command::new(&executable)
        .args(["--sandbox", "--allow-path", &parent])
        .current_dir(&root)
        .output()
        .expect("run standalone executable with allow-path");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("outside=secret"),
        "stdout={}",
        String::from_utf8_lossy(&output.stdout)
    );

    let _ = fs::remove_file(&outside);
}

#[test]
fn standalone_exe_passes_args_after_dashdash_and_honors_quiet() {
    let root = tempfile_project("standalone_args");
    write_arg_echo_project(
        &root,
        "standalone_args",
        "let a = std.os.args()\nprint(len(a))\nprint(a[len(a) - 1])\n",
    );

    let (code, stdout, stderr) = run_optive(&["build", "--exe"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    let name = if cfg!(windows) { "app.exe" } else { "app" };
    let executable = root.join(".optive/build").join(name);

    // `--quiet` before `--` silences the status line and is not passed to the script.
    let output = Command::new(&executable)
        .arg("--quiet")
        .current_dir(&root)
        .output()
        .expect("run standalone executable with --quiet");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.lines().any(|line| line.trim() == "2"),
        "stdout={stdout}"
    );
    assert!(!stdout.contains("--quiet"), "stdout={stdout}");
    assert!(!stderr.contains("Running"), "stderr={stderr}");

    // Flag-like arguments after `--` reach the script unchanged.
    let output = Command::new(&executable)
        .args(["--", "--quiet", "--custom=y", "--no-network"])
        .current_dir(&root)
        .output()
        .expect("run standalone executable with script args");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.lines().any(|line| line.trim() == "5"),
        "stdout={stdout}"
    );
    assert!(stdout.contains("--no-network"), "stdout={stdout}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Running"),
        "post-'--' --quiet must not silence status lines: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn build_failed_rebuild_keeps_previous_artifacts() {
    let root = tempfile_project("build_atomic");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"build_atomic\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::write(root.join("src/config.tive"), "export const VALUE = 1\n").unwrap();
    fs::write(
        root.join("src/main.tive"),
        "import config\nexport const ANSWER = config.VALUE\n",
    )
    .unwrap();
    let (code, stdout, stderr) = run_optive(&["build"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    let before = snapshot_build_dir(&root);

    fs::write(root.join("src/config.tive"), "export const VALUE = 2\n").unwrap();
    fs::write(
        root.join("src/main.tive"),
        "import config\nexport const ANSWER = (\n",
    )
    .unwrap();
    let (code, stdout, stderr) = run_optive(&["build"], &root);
    assert_ne!(code, 0, "stdout={stdout}");
    assert!(stderr.contains("Error") || !stderr.is_empty(), "{stderr}");
    let after = snapshot_build_dir(&root);
    assert_eq!(before, after);
}

#[test]
fn run_injects_imported_module_namespace_into_ctfe() {
    let root = tempfile_project("run_import_member");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"run_import_member\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::write(root.join("src/config.tive"), "export const VALUE = 21\n").unwrap();
    fs::write(
        root.join("src/main.tive"),
        "import config\nexport const ANSWER = config.VALUE * 2\nprint(ANSWER)\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["run"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("42"), "stdout={stdout}");
}

#[test]
fn run_resolves_src_package_module_like_build() {
    let root = tempfile_project("run_src_module");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"run_src_module\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::write(root.join("src/helper.tive"), "export let n = 21\n").unwrap();
    fs::write(
        root.join("src/main.tive"),
        "import helper\nprint(helper.n * 2)\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["run"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("42"), "stdout={stdout}");
}

#[test]
fn run_local_deps_reuses_existing_dir() {
    let root = tempfile_project("demo_cached_dep");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "demo_cached_dep"
entry = "main.tive"

[dependencies]
fake_lib = { git = "https://github.com/example/fake_lib.git", rev = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }
"#,
    )
    .unwrap();
    fs::write(root.join("main.tive"), "print(\"ok\")\n").unwrap();
    fs::create_dir_all(root.join("deps/fake_lib")).unwrap();
    fs::write(root.join("deps/fake_lib/main.tive"), "export let x = 1\n").unwrap();

    let (code, stdout, stderr) = run_optive_env(&["run"], &root, LOCAL_DEPS_ENV);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("ok"), "stdout={stdout}");
}

#[test]
fn local_deps_unmarked_dir_requires_fixture_flag() {
    let root = tempfile_project("demo_unmarked_dep");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "demo_unmarked_dep"
entry = "main.tive"

[dependencies]
fake_lib = { git = "https://github.com/example/fake_lib.git", rev = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }
"#,
    )
    .unwrap();
    fs::write(root.join("main.tive"), "print(\"ok\")\n").unwrap();
    fs::create_dir_all(root.join("deps/fake_lib")).unwrap();
    fs::write(root.join("deps/fake_lib/main.tive"), "export let x = 1\n").unwrap();

    let (code, stdout, stderr) = run_optive_env(&["run"], &root, &[("OPTIVE_USE_LOCAL_DEPS", "1")]);
    assert_ne!(code, 0, "stdout={stdout}");
    assert!(
        stderr.contains(".optive-id")
            || stderr.contains("UNVERIFIED")
            || stderr.contains("fixture"),
        "stderr={stderr}"
    );
}

#[test]
fn run_fails_when_lock_stale() {
    let root = tempfile_project("demo_stale_lock");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "demo_stale_lock"
entry = "main.tive"

[dependencies]
helper = { git = "https://github.com/example/helper.git", rev = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb" }
"#,
    )
    .unwrap();
    fs::write(root.join("main.tive"), "print(1)\n").unwrap();
    fs::write(
        root.join("Optive.lock"),
        r#"
version = 1

[[edges]]
parent = "__root__"
name = "old"
git = "https://github.com/example/old.git"
rev = "cccccccccccccccccccccccccccccccccccccccc"
id = "dead"
"#,
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive_env(&["run"], &root, LOCAL_DEPS_ENV);
    assert_ne!(code, 0, "stdout={stdout}");
    assert!(
        stderr.contains("expected 1")
            || stderr.contains("delete")
            || stderr.contains("regenerate")
            || stderr.contains("out of date")
            || stderr.contains("update")
            || stderr.contains("invalid"),
        "stderr={stderr}"
    );
}

#[test]
fn env_prints_home() {
    let root = tempfile_project("demo_env");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "demo_env"
entry = "main.tive"
"#,
    )
    .unwrap();
    fs::write(root.join("main.tive"), "none\n").unwrap();
    let (code, stdout, stderr) = run_optive(&["env"], &root);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("OPTIVE_HOME"), "stdout={stdout}");
    assert!(stdout.contains("index.db"), "stdout={stdout}");
}

#[test]
fn manifest_unit_parse_via_cli_module() {
    let src = r#"
[package]
name = "x"
[dependencies]
a = "https://github.com/a/b"
b = { git = "https://github.com/c/d", tag = "v1" }
"#;
    let v: toml::Table = src.parse().unwrap();
    assert_eq!(v["package"]["name"].as_str(), Some("x"));
}

#[test]
fn run_with_forced_color_emits_ansi() {
    let root = tempfile_project("demo_color");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "demo_color"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "print(1)\n").unwrap();

    let (code, stdout, stderr) = run_optive(&["--color", "run"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(
        stderr.contains("\u{1b}[32m  Project demo_color"),
        "expected green indented Project line on stderr, got: {stderr:?}"
    );
    assert!(stderr.contains("Running src"), "stderr={stderr}");
    assert!(
        !stdout.contains("Project") && !stdout.contains("Running src"),
        "status lines must not be on stdout: {stdout:?}"
    );
}

#[test]
fn run_with_no_color_has_no_ansi() {
    let root = tempfile_project("demo_nocolor");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "demo_nocolor"
entry = "main.tive"
"#,
    )
    .unwrap();
    fs::write(root.join("main.tive"), "none\n").unwrap();

    let (code, stdout, stderr) = run_optive(&["--no-color", "run"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(
        !stderr.contains('\u{1b}'),
        "expected no ANSI on stderr, got: {stderr:?}"
    );
    assert!(
        !stdout.contains('\u{1b}'),
        "expected no ANSI on stdout, got: {stdout:?}"
    );
    assert!(stderr.contains("  Project demo_nocolor"), "stderr={stderr}");
    assert!(
        !stdout.contains("Project"),
        "status lines must not be on stdout: {stdout:?}"
    );
}

#[test]
fn quiet_hides_status_lines() {
    let root = tempfile_project("demo_quiet");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "demo_quiet"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "print(9)\n").unwrap();

    let (code, stdout, stderr) = run_optive(&["--quiet", "--no-color", "run"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains('9'), "expected print 9, got: {stdout}");
    assert!(
        !stderr.contains("Project") && !stderr.contains("Running"),
        "expected no status lines with --quiet, stderr={stderr:?}"
    );
}

#[test]
fn run_does_not_print_last_expression() {
    let root = tempfile_project("demo_no_last");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "demo_no_last"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "41 + 1\n").unwrap();

    let (code, stdout, stderr) = run_optive(&["--no-color", "run"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(
        !stdout.contains("42"),
        "Optive run must not print last expression, stdout={stdout:?}"
    );
}

#[test]
fn inline_code_prints_last_expression() {
    let root = tempfile_project("inline_last");
    let (code, stdout, stderr) = run_optive(&["-c", "41 + 1"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(
        stdout.contains("42"),
        "Optive -c should print last value, got: {stdout}"
    );
}

#[test]
fn new_then_run_project() {
    let parent = tempfile_project("new_parent");
    let name = "HelloApp";
    let (code, stdout, stderr) = run_optive(&["new", name], &parent);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    let root = parent.join(name);
    assert!(root.join("Optive.toml").is_file());
    assert!(root.join("src/main.tive").is_file());
    assert!(root.join(".gitignore").is_file());

    let (code, stdout, stderr) = run_optive(&["run"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("Hello from HelloApp"), "stdout={stdout}");
}

#[test]
fn new_rejects_existing_dir() {
    let parent = tempfile_project("new_exists");
    let name = "Dup";
    let (code, _, _) = run_optive(&["new", name], &parent);
    assert_eq!(code, 0);
    let (code, _, stderr) = run_optive(&["new", name], &parent);
    assert_ne!(code, 0);
    assert!(
        stderr.contains("already exists") || stderr.contains("Error"),
        "stderr={stderr}"
    );
}

#[test]
fn init_creates_project_in_empty_current_directory() {
    let parent = tempfile_project("init_parent");
    let root = parent.join("InitDemo");
    fs::create_dir(&root).unwrap();
    let home = parent.join(".optive_home").to_string_lossy().into_owned();

    let (code, stdout, stderr) =
        run_optive_env(&["init"], &root, &[("OPTIVE_HOME", home.as_str())]);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(root.join("Optive.toml").is_file());
    assert!(root.join("src/main.tive").is_file());
    assert!(root.join(".gitignore").is_file());
    let manifest = fs::read_to_string(root.join("Optive.toml")).unwrap();
    assert!(manifest.contains("name = \"InitDemo\""), "{manifest}");

    let (code, _stdout, stderr) =
        run_optive_env(&["init"], &root, &[("OPTIVE_HOME", home.as_str())]);
    assert_ne!(code, 0);
    assert!(stderr.contains("already initialized"), "{stderr}");
}

#[test]
fn init_refuses_nonempty_directory_without_overwriting_it() {
    let root = tempfile_project("init_nonempty");
    fs::write(root.join("notes.txt"), "keep me").unwrap();

    let (code, _stdout, stderr) = run_optive(&["init"], &root);
    assert_ne!(code, 0);
    assert!(stderr.contains("not empty"), "{stderr}");
    assert_eq!(
        fs::read_to_string(root.join("notes.txt")).unwrap(),
        "keep me"
    );
    assert!(!root.join("Optive.toml").exists());
}

#[test]
fn import_declared_local_dep() {
    let root = tempfile_project("demo_import_dep");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "demo_import_dep"
entry = "main.tive"

[dependencies]
greeter = { git = "https://github.com/example/greeter.git", rev = "cccccccccccccccccccccccccccccccccccccccc" }
"#,
    )
    .unwrap();
    fs::write(
        root.join("main.tive"),
        "import greeter\nprint(greeter.hi)\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("deps/greeter")).unwrap();
    fs::write(
        root.join("deps/greeter/main.tive"),
        "export let hi = \"hello\"\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive_env(&["run"], &root, LOCAL_DEPS_ENV);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("hello"), "stdout={stdout}");
}

#[test]
fn sandbox_reads_src_main_dependency_but_keeps_it_read_only() {
    let root = tempfile_project("sandbox_dep_ro");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "sandbox_dep_ro"
entry = "src/main.tive"

[dependencies]
greeter = { git = "https://github.com/example/greeter.git", rev = "abababababababababababababababababababab" }
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.tive"),
        "import greeter\nprint(greeter.hi)\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("deps/greeter/src")).unwrap();
    fs::write(
        root.join("deps/greeter/src/main.tive"),
        "export let hi = \"hello from src\"\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive_env(&["run", "--sandbox"], &root, LOCAL_DEPS_ENV);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("hello from src"), "stdout={stdout}");

    fs::write(
        root.join("src/main.tive"),
        "std.fs.write_text(\"deps/greeter/hack.txt\", \"no\")\n",
    )
    .unwrap();
    let (code, stdout, stderr) = run_optive_env(&["run", "--sandbox"], &root, LOCAL_DEPS_ENV);
    assert_ne!(code, 0, "stdout={stdout}");
    assert!(
        stderr.contains("installed package source is immutable"),
        "{stderr}"
    );
    assert!(!root.join("deps/greeter/hack.txt").exists());
}

#[test]
fn undeclared_transitive_import_fails() {
    let root = tempfile_project("demo_phantom");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "demo_phantom"
entry = "main.tive"

[dependencies]
greeter = { git = "https://github.com/example/greeter.git", rev = "dddddddddddddddddddddddddddddddddddddddd" }
"#,
    )
    .unwrap();
    // 根试图 import logging，但未声明
    fs::write(root.join("main.tive"), "import logging\nprint(1)\n").unwrap();
    fs::create_dir_all(root.join("deps/greeter")).unwrap();
    fs::write(
        root.join("deps/greeter/Optive.toml"),
        r#"
[package]
name = "greeter"
[dependencies]
logging = { git = "https://github.com/example/logging.git", rev = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee" }
"#,
    )
    .unwrap();
    fs::write(root.join("deps/greeter/main.tive"), "export let x = 1\n").unwrap();
    fs::create_dir_all(root.join("deps/logging")).unwrap();
    fs::write(root.join("deps/logging/main.tive"), "export let y = 2\n").unwrap();

    let (code, stdout, stderr) = run_optive_env(&["run"], &root, LOCAL_DEPS_ENV);
    // LOCAL_DEPS 同名冲突：greeter 会装 logging 到 deps/logging，根也会…
    // 根 import logging 未声明 → 应失败
    assert_ne!(code, 0, "stdout={stdout}");
    assert!(
        stderr.contains("undeclared") || stderr.contains("logging") || stderr.contains("Error"),
        "stderr={stderr}"
    );
}

#[test]
fn run_inline_code_flag() {
    let root = tempfile_project("inline_c");
    let (code, stdout, stderr) = run_optive(&["-c", "print(40 + 2)"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("42"), "expected 42, got: {stdout}");
}

#[test]
fn run_inline_code_multiline() {
    let root = tempfile_project("inline_c_ml");
    let src = "let x = 1\nprint(x + 1)\n";
    let (code, stdout, stderr) = run_optive(&["-c", src], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains('2'), "expected 2, got: {stdout}");
}

#[test]
fn run_inline_code_hex_escape() {
    let root = tempfile_project("inline_c_hex");
    let (code, stdout, stderr) = run_optive(&["-c", r#"print("\x41\x42")"#], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("AB"), "expected AB, got: {stdout}");
}

#[test]
fn run_inline_code_missing_arg() {
    let root = tempfile_project("inline_c_miss");
    let (code, _stdout, stderr) = run_optive(&["-c"], &root);
    assert_eq!(code, 2, "stderr={stderr}");
    assert!(
        stderr.contains("usage") || stderr.contains("-c"),
        "stderr={stderr}"
    );
}

#[test]
fn run_dashdash_uses_cwd_and_passes_script_args() {
    let root = tempfile_project("run_dashdash");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "run_dashdash"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.tive"),
        r"
let a = std.os.args()
print(a[len(a) - 2])
print(a[len(a) - 1])
",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["run", "--", "tests/data", "out.json"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(
        stdout.contains("tests/data") && stdout.contains("out.json"),
        "expected script args in stdout, got: {stdout}"
    );
}

#[test]
fn run_path_then_dashdash_script_args() {
    let root = tempfile_project("run_path_dash");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "run_path_dash"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.tive"),
        "print(std.os.args()[len(std.os.args()) - 1])\n",
    )
    .unwrap();

    // 在独立 cwd 下用绝对项目路径调用，避免依赖隐式 cwd 发现。
    let cwd = tempfile_project("run_path_dash_cwd");
    let root_abs = fs::canonicalize(&root).unwrap_or(root);
    let (code, stdout, stderr) = run_optive(
        &[
            "run",
            root_abs.to_str().expect("utf8 path"),
            "--",
            "only_arg",
        ],
        &cwd,
    );
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("only_arg"), "got: {stdout}");
}

#[test]
fn run_sandbox_before_dashdash() {
    let root = tempfile_project("run_sandbox_dash");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "run_sandbox_dash"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.tive"),
        "print(std.os.args()[len(std.os.args()) - 1])\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["run", "--sandbox", "--", "sand_arg"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("sand_arg"), "got: {stdout}");
}

#[test]
fn run_rejects_multiple_args_before_dashdash() {
    let root = tempfile_project("run_multi_pre_dash");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "run_multi_pre_dash"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "print(1)\n").unwrap();

    let (code, _stdout, stderr) = run_optive(&["run", "a", "b", "--", "x"], &root);
    assert_eq!(code, 2, "stderr={stderr}");
    assert!(
        stderr.contains("too many arguments before '--'") || stderr.contains("Error:"),
        "stderr={stderr}"
    );
}

#[test]
fn help_lists_test_and_index_sync() {
    let root = tempfile_project("help_cmds");
    let (code, stdout, stderr) = run_optive(&["--help"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(
        stdout.contains("index sync"),
        "help should mention index sync:\n{stdout}"
    );
    assert!(
        stdout.contains("Optive test"),
        "help should mention test:\n{stdout}"
    );
    assert!(
        stdout.contains("Optive init"),
        "help should mention init:\n{stdout}"
    );
    assert!(
        stdout.contains("Optive dap"),
        "help should mention dap:\n{stdout}"
    );
    assert!(
        stdout.contains("--trust-deps"),
        "help should mention --trust-deps:\n{stdout}"
    );
    assert!(
        stdout.contains("--quiet"),
        "help should mention --quiet:\n{stdout}"
    );
}

#[test]
fn test_command_runs_tive_files() {
    let root = tempfile_project("tive_tests");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "tive_tests"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "print(1)\n").unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(
        root.join("tests/ok.tive"),
        "import std.test.{ assert_eq }\nassert_eq(1 + 1, 2)\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["test"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("ok.tive"), "stdout={stdout}");
    assert!(stdout.contains("test result: ok"), "stdout={stdout}");
}

#[test]
fn test_command_setup_and_each() {
    let root = tempfile_project("tive_tests_setup");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "tive_tests_setup"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "print(1)\n").unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(root.join("tests/_setup.tive"), "let setup_flag = 7\n").unwrap();
    fs::write(
        root.join("tests/uses_setup.tive"),
        r#"
import std.test.{ assert_eq, each }
assert_eq(setup_flag, 7)
each("add", [[1, 2, 3], [2, 2, 4]], do(row) {
    assert_eq(row[0] + row[1], row[2])
})
"#,
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["test"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(
        stdout.contains("add[0] ok") || stdout.contains("test result: ok"),
        "stdout={stdout}"
    );
}

#[test]
fn test_command_uses_nearest_nested_fixtures() {
    let root = tempfile_project("tive_tests_nested_fixture");
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"nested_fixture\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "").unwrap();
    fs::create_dir_all(root.join("tests/nested")).unwrap();
    fs::write(root.join("tests/_setup.tive"), "let fixture_value = 1\n").unwrap();
    fs::write(
        root.join("tests/nested/_setup.tive"),
        "let fixture_value = 2\n",
    )
    .unwrap();
    fs::write(
        root.join("tests/nested/_teardown.tive"),
        "std.fs.write_text(\"nested-teardown.txt\", \"done\")\n",
    )
    .unwrap();
    fs::write(
        root.join("tests/nested/case.tive"),
        "import std.test.{ assert_eq }\nassert_eq(fixture_value, 2)\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["test"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(root.join("nested-teardown.txt").is_file());
}

#[test]
fn test_command_runs_teardown_after_body_failure() {
    let root = tempfile_project("tive_tests_failed_body_teardown");
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"failed_body_teardown\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "").unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(
        root.join("tests/_teardown.tive"),
        "std.fs.write_text(\"body-teardown.txt\", \"done\")\n",
    )
    .unwrap();
    fs::write(
        root.join("tests/fails.tive"),
        "import std.test.{ assert_eq }\nassert_eq(1, 2)\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["test"], &root);
    assert_ne!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(root.join("body-teardown.txt").is_file());
}

#[test]
fn test_command_runs_teardown_after_setup_failure() {
    let root = tempfile_project("tive_tests_failed_setup_teardown");
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"failed_setup_teardown\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "").unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(
        root.join("tests/_setup.tive"),
        "throw AssertionError(\"setup failed\")\n",
    )
    .unwrap();
    fs::write(
        root.join("tests/_teardown.tive"),
        "std.fs.write_text(\"setup-teardown.txt\", \"done\")\n",
    )
    .unwrap();
    fs::write(root.join("tests/case.tive"), "none\n").unwrap();

    let (code, stdout, stderr) = run_optive(&["test"], &root);
    assert_ne!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(root.join("setup-teardown.txt").is_file());
}

#[test]
fn test_each_logs_every_assertion_failure_detail() {
    let root = tempfile_project("tive_tests_each_failures");
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"each_failures\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "").unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(
        root.join("tests/each.tive"),
        r#"
import std.test.{ assert_eq, each }
each("rows", [1, 2, 3], do(row) {
    assert_eq(row, 0)
})
"#,
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["test"], &root);
    assert_ne!(code, 0, "stderr={stderr}\nstdout={stdout}");
    for index in 0..3 {
        assert!(
            stdout.contains(&format!("rows[{index}] FAILED:")),
            "stdout={stdout}"
        );
    }
    assert!(stdout.contains("1 != 0"), "stdout={stdout}");
    assert!(stdout.contains("3 != 0"), "stdout={stdout}");
}

#[test]
fn test_command_cover_writes_json() {
    let root = tempfile_project("tive_tests_cover");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "tive_tests_cover"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.tive"),
        "export func never_called() {\n    let untouched = 41\n    return untouched + 1\n}\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(
        root.join("tests/ok.tive"),
        "import std.test.{ assert_eq }\nimport \"../src/main.tive\" as app\nassert_eq(1, 1)\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["test", "--cover"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(
        stdout.contains("cover") || root.join(".optive/cover.json").is_file(),
        "stdout={stdout}"
    );
    assert!(
        root.join(".optive/cover.json").is_file(),
        "missing cover.json"
    );
    let report: serde_json::Value = serde_json::from_slice(
        &fs::read(root.join(".optive/cover.json")).expect("read cover report"),
    )
    .expect("parse cover report");
    let module = &report["files"]["src/main.tive"];
    assert!(
        module.is_object(),
        "report should use a stable project-relative module path: {report}"
    );
    let hit = module["hit"].as_u64().expect("module hit count");
    let exec = module["exec"].as_u64().expect("module executable count");
    assert!(
        exec > hit,
        "uncalled imported function lines must remain in the denominator: {module}"
    );
}

#[test]
fn test_command_fails_on_assertion() {
    let root = tempfile_project("tive_tests_fail");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "tive_tests_fail"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "print(1)\n").unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(
        root.join("tests/bad.tive"),
        "import std.test.{ assert_eq }\nassert_eq(1, 2)\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["test"], &root);
    assert_ne!(code, 0, "expected failure, stdout={stdout} stderr={stderr}");
    assert!(
        stdout.contains("FAILED") || stderr.contains("failed"),
        "stdout={stdout}\nstderr={stderr}"
    );
}

#[test]
fn test_command_passes_script_args_after_dashdash() {
    let root = tempfile_project("tive_tests_args");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "tive_tests_args"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "print(1)\n").unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(
        root.join("tests/args.tive"),
        r#"
import std.test.{ assert_eq }
let a = std.os.args()
assert_eq(a[len(a) - 1], "from-test")
"#,
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["test", "--", "from-test"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("test result: ok"), "stdout={stdout}");
}

#[test]
fn test_command_rejects_extra_positionals_without_dashdash() {
    let root = tempfile_project("tive_tests_extra");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "tive_tests_extra"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "print(1)\n").unwrap();

    let (code, _stdout, stderr) = run_optive(&["test", "a", "b"], &root);
    assert_eq!(code, 2, "stderr={stderr}");
    assert!(
        stderr.contains("too many arguments") || stderr.contains("Error:"),
        "stderr={stderr}"
    );
}

#[test]
fn check_ok_project_and_file() {
    let root = tempfile_project("check_ok");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "check_ok"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.tive"),
        "import \"helper.tive\".{ answer }\nprint(answer)\nprint(__package__)\n",
    )
    .unwrap();
    fs::write(root.join("src/helper.tive"), "export const answer = 1\n").unwrap();

    let (code, stdout, stderr) = run_optive(&["check"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(
        stdout.contains("check ok") || stdout.contains("ok "),
        "stdout={stdout}"
    );

    let file = root.join("src/main.tive");
    let (code, stdout, stderr) = run_optive(&["check", file.to_str().unwrap()], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
}

#[test]
fn check_undefined_name_exits_1() {
    let root = tempfile_project("check_undef");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "check_undef"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "print(no_such_name)\n").unwrap();

    let (code, stdout, stderr) = run_optive(&["check"], &root);
    assert_eq!(code, 1, "stdout={stdout}\nstderr={stderr}");
    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.contains("undefined name") || combined.contains("FAILED"),
        "out={combined}"
    );
}

#[test]
fn check_fstring_format_spec_expression_is_analyzed() {
    // `{expr:spec}` 曾只被当成文本：既不检查未定义名，也不计入「已使用」，
    // 于是 `f"{x:.2f}"` 会误报 x 未使用。
    let root = tempfile_project("check_fstring_spec");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "check_fstring_spec"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.tive"),
        "let x = 4000 / 60\nprint(f\"{x:.2f}\")\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["check"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(
        !stdout.contains("W1002"),
        "format-spec expression should count as a use: {stdout}"
    );

    fs::write(root.join("src/main.tive"), "print(f\"{missing:.2f}\")\n").unwrap();
    let (code, stdout, stderr) = run_optive(&["check"], &root);
    assert_eq!(
        code, 1,
        "undefined name inside a format spec must fail:\n{stdout}\n{stderr}"
    );
}

#[test]
fn check_reports_parse_error() {
    let root = tempfile_project("check_bad");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "check_bad"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.tive"), "let x =\n").unwrap();

    let (code, stdout, stderr) = run_optive(&["check"], &root);
    assert_ne!(code, 0, "stdout={stdout}");
    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.contains("error") || combined.contains("FAILED") || combined.contains("lex"),
        "out={combined}"
    );
}

#[test]
fn check_validates_question_operator_statically() {
    let root = tempfile_project("check_question");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "check_question"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.tive"),
        "func bad() -> num { return 1? }\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["check"], &root);
    assert_eq!(code, 1, "stdout={stdout}\nstderr={stderr}");
    assert!(
        format!("{stdout}{stderr}").contains("returning Result or Option"),
        "stdout={stdout}\nstderr={stderr}"
    );
}

#[test]
fn check_json_reports_codes_and_warning_policy() {
    let root = tempfile_project("check_json");
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"check_json\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.tive"),
        "import std.math.{ sin }\nprint(1)\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["check", "--json"], &root);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    let json: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON diagnostics");
    assert_eq!(json[0]["severity"], "warning");
    assert_eq!(json[0]["code"], "W1001");

    let (code, stdout, stderr) = run_optive(&["check", "--deny-warnings", "--json"], &root);
    assert_eq!(code, 1, "stdout={stdout}\nstderr={stderr}");
}

#[test]
fn check_reports_variant_match_diagnostics() {
    let root = tempfile_project("check_variant_match");
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"check_variant_match\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.tive"),
        r#"
variant Outcome {
    typed Ok(value: num)
    typed Err(message: text)
}
let value = Outcome.Ok(1)
match (value) {
    case Outcome.Ok(number) { print(number) }
}
"#,
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["check", "--json"], &root);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    let json: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON diagnostics");
    assert!(
        json.as_array()
            .is_some_and(
                |diagnostics| diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic["code"] == "W3001"
                        && diagnostic["message"]
                            .as_str()
                            .is_some_and(|message| message.contains("missing: Err")))
            )
    );

    let (code, stdout, stderr) = run_optive(&["check", "--deny-warnings"], &root);
    assert_eq!(code, 1, "stdout={stdout}\nstderr={stderr}");
    assert!(
        format!("{stdout}{stderr}").contains("W3001"),
        "stdout={stdout}\nstderr={stderr}"
    );
}

#[test]
fn check_rejects_unknown_loop_labels_before_codegen() {
    let root = tempfile_project("check_loop_label");
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"check_loop_label\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.tive"),
        "outer loop { if (true) { break misspelled } }\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["check", "--json"], &root);
    assert_eq!(code, 1, "stdout={stdout}\nstderr={stderr}");
    let json: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON diagnostics");
    assert!(json.as_array().is_some_and(|diagnostics| {
        diagnostics.iter().any(|diagnostic| {
            diagnostic["code"] == "E6002"
                && diagnostic["message"] == "unknown loop label `misspelled`"
        })
    }));
}

#[test]
fn check_fails_for_missing_modules() {
    let root = tempfile_project("check_missing_module");
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"check_missing_module\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.tive"),
        "import \"missing.tive\" as missing\nprint(missing)\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_optive(&["check"], &root);
    assert_eq!(code, 1, "stdout={stdout}\nstderr={stderr}");
    let combined = format!("{stdout}{stderr}");
    assert!(combined.contains("E2001"), "{combined}");
    assert!(combined.contains("cannot resolve module"), "{combined}");
    assert!(combined.contains("help:"), "{combined}");
}

#[test]
fn fmt_check_fails_when_dirty_and_passes_when_clean() {
    let root = tempfile_project("fmt_check");
    fs::write(
        root.join("Optive.toml"),
        r#"
[package]
name = "fmt_check"
entry = "src/main.tive"
"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    let dirty = "func add(a,b){\nreturn a+b\n}\n";
    fs::write(root.join("src/main.tive"), dirty).unwrap();

    let (code, stdout, stderr) = run_optive(&["fmt", "--check"], &root);
    assert_ne!(code, 0, "stdout={stdout}\nstderr={stderr}");
    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.contains("would reformat") || combined.contains("need formatting"),
        "out={combined}"
    );

    let (code, stdout, stderr) = run_optive(&["fmt"], &root);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    let (code, stdout, stderr) = run_optive(&["fmt", "--check"], &root);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
}

#[test]
fn python_option_requires_value_and_does_not_swallow_capability_flags() {
    let root = tempfile_project("python_option_validation");
    write_arg_echo_project(
        &root,
        "python_option_validation",
        "print(std.os.getenv(\"OPTIVE_PYTHON\"))\n",
    );

    for args in [
        &["run", "--python"][..],
        &["run", "--python", "--sandbox"][..],
        &["run", "--python", "--no-network"][..],
        &["run", "--python="][..],
        &["-c", "print(1)", "--python"][..],
        &["-c", "print(1)", "--python", "--sandbox"][..],
    ] {
        let (code, stdout, stderr) = run_optive(args, &root);
        assert_eq!(code, 2, "args={args:?}\nstdout={stdout}\nstderr={stderr}");
        assert!(
            stderr.contains("--python"),
            "args={args:?}\nstderr={stderr}"
        );
    }

    let (code, stdout, stderr) =
        run_optive(&["run", "--python", "fake-python", "--no-network"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    assert!(stdout.contains("fake-python"), "stdout={stdout}");

    let outside = root
        .parent()
        .unwrap()
        .join(format!("optive_python_outside_{}.txt", std::process::id()));
    fs::write(&outside, "secret").unwrap();
    let outside_text = outside.to_string_lossy().replace('\\', "/");
    write_arg_echo_project(
        &root,
        "python_option_validation",
        &format!("print(std.fs.read_text(\"{outside_text}\"))\n"),
    );
    let (code, stdout, stderr) =
        run_optive(&["run", "--python", "fake-python", "--sandbox"], &root);
    assert_ne!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(stderr.contains("sandbox"), "stderr={stderr}");
    let _ = fs::remove_file(&outside);
}

#[test]
fn custom_option_requires_value() {
    let root = tempfile_project("custom_option_validation");
    write_arg_echo_project(&root, "custom_option_validation", "print(1)\n");

    for args in [
        &["run", "--custom"][..],
        &["run", "--custom", "--sandbox"][..],
        &["run", "--custom", "--no-network"][..],
        &["run", "--custom="][..],
    ] {
        let (code, stdout, stderr) = run_optive(args, &root);
        assert_eq!(code, 2, "args={args:?}\nstdout={stdout}\nstderr={stderr}");
        assert!(
            stderr.contains("--custom"),
            "args={args:?}\nstderr={stderr}"
        );
    }
}

#[test]
fn capability_roots_normalize_dot_and_dotdot_components() {
    let root = tempfile_project("capability_root_normalization");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("data.txt"), "normalized-root-ok").unwrap();
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"capability_root_normalization\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/main.tive"),
        "print(std.fs.read_text(\"data.txt\"))\n",
    )
    .unwrap();

    for args in [
        &["run", "--sandbox=./src/.."][..],
        &["run", "--allow-path", "./src/.."][..],
        &["run", "--sandbox", "--allow-path", "./src/../src"][..],
    ] {
        let (code, stdout, stderr) = run_optive(args, &root);
        assert_eq!(code, 0, "args={args:?}\nstdout={stdout}\nstderr={stderr}");
        assert!(
            stdout.contains("normalized-root-ok"),
            "args={args:?}\nstdout={stdout}"
        );
    }

    // 规范化只作用于可信策略根；脚本里的 '..' 操作路径仍由运行时拒绝。
    fs::write(
        root.join("src/main.tive"),
        "print(std.fs.read_text(\"src/../data.txt\"))\n",
    )
    .unwrap();
    let (code, stdout, stderr) = run_optive(&["run", "--sandbox"], &root);
    assert_ne!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(
        stderr.contains("..") || stderr.contains("parent traversal"),
        "stderr={stderr}"
    );
}

#[test]
fn jobs_forms_and_errors_are_consistent_between_build_and_test() {
    let root = tempfile_project("jobs_option_parity");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Optive.toml"),
        "[package]\nname = \"jobs_option_parity\"\nentry = \"src/main.tive\"\n",
    )
    .unwrap();
    fs::write(root.join("src/main.tive"), "print(1)\n").unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(root.join("tests/smoke.tive"), "print(1)\n").unwrap();

    for args in [
        &["build", "--jobs=2"][..],
        &["build", "--jobs", "2"][..],
        &["test", "--jobs=2"][..],
        &["test", "--jobs", "2"][..],
    ] {
        let (code, stdout, stderr) = run_optive(args, &root);
        assert_eq!(code, 0, "args={args:?}\nstdout={stdout}\nstderr={stderr}");
    }

    for tail in [
        &["--jobs"][..],
        &["--jobs=0"][..],
        &["--jobs", "0"][..],
        &["--jobs", "abc"][..],
        &["--jobs", "--clean"][..],
    ] {
        let mut build_args = vec!["build"];
        build_args.extend_from_slice(tail);
        let (build_code, build_out, build_err) = run_optive(&build_args, &root);
        let mut test_args = vec!["test"];
        test_args.extend_from_slice(tail);
        let (test_code, test_out, test_err) = run_optive(&test_args, &root);
        assert_eq!(
            build_code, 2,
            "build args={tail:?}\nstdout={build_out}\nstderr={build_err}"
        );
        assert_eq!(
            test_code, 2,
            "test args={tail:?}\nstdout={test_out}\nstderr={test_err}"
        );
        assert_eq!(build_err, test_err, "args={tail:?}");
        assert!(
            build_err.contains("--jobs"),
            "args={tail:?}\nstderr={build_err}"
        );
    }
}

#[test]
fn top_level_help_includes_global_flags_and_all_commands() {
    let root = tempfile_project("help_top_level_complete");
    let (code, stdout, stderr) = run_optive(&["--help"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    let version = format!("Optive {}", env!("CARGO_PKG_VERSION"));
    for needle in [
        version.as_str(),
        "--color",
        "--no-color",
        "--custom",
        "--python",
        "--quiet",
        "--trust-deps",
        "Optive test",
        "Optive debug",
        "Optive dap",
        "Optive init",
        "Optive custom",
        "Optive repl",
        "index sync",
        "index change",
    ] {
        assert!(
            stdout.contains(needle),
            "missing {needle:?} in top-level help:\n{stdout}"
        );
    }
}

#[test]
fn build_help_explains_bundle_and_exe_artifacts() {
    let root = tempfile_project("help_build_artifacts");
    let (code, stdout, stderr) = run_optive(&["build", "--help"], &root);
    assert_eq!(code, 0, "stderr={stderr}\nstdout={stdout}");
    for needle in [
        "--bundle",
        "--exe",
        "app.tivb",
        "does not keep app.tivb",
        "--bundle --exe",
    ] {
        assert!(
            stdout.contains(needle),
            "build --help missing {needle:?}:\n{stdout}"
        );
    }
    let (_, via_help, _) = run_optive(&["help", "build"], &root);
    assert_eq!(
        via_help, stdout,
        "`help build` and `build --help` must match"
    );
}

#[test]
fn runtime_subcommand_help_includes_python_and_shared_capabilities() {
    let root = tempfile_project("help_runtime_caps");
    let flags = [
        "--quiet",
        "--python",
        "--sandbox",
        "--no-network",
        "--no-ffi",
        "--allow-ffi",
        "--allow-path",
        "--trust-deps",
        "--allow-dep-network",
        "--allow-dep-env",
        "--allow-dep-process",
        "--allow-dep-ffi",
    ];
    for topic in ["run", "up", "debug", "test", "repl"] {
        let (code, stdout, stderr) = run_optive(&[topic, "--help"], &root);
        assert_eq!(code, 0, "{topic}: stderr={stderr}\nstdout={stdout}");
        for flag in flags {
            assert!(
                stdout.contains(flag),
                "{topic} --help missing {flag}:\n{stdout}"
            );
        }
        let (_, via_help, _) = run_optive(&["help", topic], &root);
        assert_eq!(
            via_help, stdout,
            "`help {topic}` and `{topic} --help` must match"
        );
    }
    let (_, run_help, _) = run_optive(&["run", "--help"], &root);
    let (_, up_help, _) = run_optive(&["up", "--help"], &root);
    let run_caps: Vec<&str> = run_help
        .lines()
        .filter(|line| {
            line.trim_start().starts_with("--") && flags.iter().any(|flag| line.contains(flag))
        })
        .collect();
    let up_caps: Vec<&str> = up_help
        .lines()
        .filter(|line| {
            line.trim_start().starts_with("--") && flags.iter().any(|flag| line.contains(flag))
        })
        .collect();
    assert_eq!(
        run_caps, up_caps,
        "run/up must share the capability section"
    );
}

#[test]
fn debug_help_matches_interactive_help_and_lists_all_commands() {
    let root = tempfile_project("help_debug_parity");
    write_arg_echo_project(&root, "help_debug_parity", "print(1)\n");
    let (code, help_out, help_err) = run_optive(&["debug", "--help"], &root);
    assert_eq!(code, 0, "stderr={help_err}\nstdout={help_out}");
    for needle in [
        "help / h / ?",
        "continue / c / cont",
        "finish / out",
        "step / s",
        "stepi / si",
        "next / n",
        "break / b",
        "delete / d / clear",
        "backtrace / bt / where",
        "frame [N]",
        "print / p / eval",
        "locals / globals",
        "set name = expr",
        "fibers",
        "fiber all|main|N",
        "list / l",
        "disasm",
        "quit / q / exit",
    ] {
        assert!(
            help_out.contains(needle),
            "debug --help missing {needle:?}:\n{help_out}"
        );
    }

    let marker = "Debugger commands:";
    let help_section = help_out
        .split_once(marker)
        .map(|(_, rest)| format!("{marker}{rest}"))
        .unwrap_or_else(|| panic!("debug --help missing {marker:?}:\n{help_out}"));
    let (code, interactive, stderr) =
        run_optive_with_stdin(&["debug", "src/main.tive"], &root, "help\nquit\n");
    assert_eq!(code, 0, "stdout={interactive}\nstderr={stderr}");
    let start = interactive
        .find(marker)
        .unwrap_or_else(|| panic!("interactive help missing {marker:?}:\n{interactive}"));
    let after = &interactive[start..];
    let end = after.find("\n(dbg)").unwrap_or(after.len());
    let interactive_section = after[..end].trim_end();
    assert_eq!(
        interactive_section,
        help_section.trim_end(),
        "debug --help and interactive help must match"
    );
}

fn tempfile_project(name: &str) -> PathBuf {
    scratch("optive_test", name)
}

/// Run the Optive binary with a timeout so a broken stdio-server `--help` fails
/// the test instead of hanging the suite.
fn run_optive_with_timeout(
    args: &[&str],
    cwd: &std::path::Path,
    timeout: std::time::Duration,
) -> Option<(i32, String, String)> {
    let home = cwd.join(".optive_home");
    let _ = fs::create_dir_all(&home);
    let mut child = Command::new(common::cli::optive_bin())
        .args(args)
        .current_dir(cwd)
        .env("OPTIVE_HOME", &home)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < timeout => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let output = child.wait_with_output().ok()?;
    Some((
        output.status.code().unwrap_or(1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}
