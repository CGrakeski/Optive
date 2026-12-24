//! CLI 二进制、git 与临时目录集成测试公共 helper。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Optive 二进制路径：优先使用 Cargo 在集成测试编译期注入的
/// `CARGO_BIN_EXE_Optive`，缺失时退回 `CARGO_TARGET_DIR`/`target` 布局。
pub fn optive_bin() -> PathBuf {
    if let Some(path) = option_env!("CARGO_BIN_EXE_Optive") {
        return PathBuf::from(path);
    }
    let target = std::env::var("CARGO_TARGET_DIR").unwrap_or_else(|_| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .to_string_lossy()
            .into_owned()
    });
    let mut p = PathBuf::from(target);
    p.push("debug");
    p.push(if cfg!(windows) {
        "Optive.exe"
    } else {
        "Optive"
    });
    p
}

/// 在 `cwd` 下运行 Optive；`env` 里的 `OPTIVE_HOME` 优先，
/// 否则隔离到 `<cwd>/.optive_home`（自动创建）。返回 `(code, stdout, stderr)`。
pub fn run_optive_env(args: &[&str], cwd: &Path, env: &[(&str, &str)]) -> (i32, String, String) {
    let home = env
        .iter()
        .find_map(|(key, value)| (*key == "OPTIVE_HOME").then(|| PathBuf::from(value)))
        .unwrap_or_else(|| cwd.join(".optive_home"));
    run_optive_cmd(args, cwd, &home, None, env)
}

/// 默认隔离 home（`<cwd>/.optive_home`）运行 Optive。
pub fn run_optive(args: &[&str], cwd: &Path) -> (i32, String, String) {
    run_optive_env(args, cwd, &[])
}

/// 使用指定 `OPTIVE_HOME` 运行 Optive（不设置 `OPTIVE_INDEX`）。
pub fn run_optive_with_home(
    args: &[&str],
    cwd: &Path,
    optive_home: &Path,
) -> (i32, String, String) {
    run_optive_cmd(args, cwd, optive_home, None, &[])
}

/// 使用指定 `OPTIVE_HOME` 与 `OPTIVE_INDEX` 运行 Optive。
pub fn run_optive_with_index(
    args: &[&str],
    cwd: &Path,
    optive_home: &Path,
    index_dir: &Path,
) -> (i32, String, String) {
    run_optive_cmd(args, cwd, optive_home, Some(index_dir), &[])
}

fn run_optive_cmd(
    args: &[&str],
    cwd: &Path,
    optive_home: &Path,
    index_dir: Option<&Path>,
    env: &[(&str, &str)],
) -> (i32, String, String) {
    let bin = optive_bin();
    assert!(
        bin.is_file(),
        "Optive binary missing at {}; build the Optive bin target first",
        bin.display()
    );
    let _ = fs::create_dir_all(optive_home);
    let mut cmd = Command::new(&bin);
    cmd.args(args).current_dir(cwd);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.env("OPTIVE_HOME", optive_home);
    if let Some(index_dir) = index_dir {
        cmd.env("OPTIVE_INDEX", index_dir);
    }
    let out = cmd.output().expect("spawn Optive");
    (
        out.status.code().unwrap_or(1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// 通过 stdin 输入驱动 Optive REPL；home 固定为 `<cwd>/.optive_home`。
pub fn run_optive_with_stdin(args: &[&str], cwd: &Path, input: &str) -> (i32, String, String) {
    let home = cwd.join(".optive_home");
    fs::create_dir_all(&home).unwrap();
    let mut child = Command::new(optive_bin())
        .args(args)
        .current_dir(cwd)
        .env("OPTIVE_HOME", &home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn Optive REPL");
    child
        .stdin
        .take()
        .expect("REPL stdin")
        .write_all(input.as_bytes())
        .expect("write REPL input");
    let output = child.wait_with_output().expect("wait for Optive REPL");
    (
        output.status.code().unwrap_or(1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// 以固定的测试作者/提交者身份运行 git 并断言成功。
pub fn git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "optive-test")
        .env("GIT_AUTHOR_EMAIL", "optive-test@example.com")
        .env("GIT_COMMITTER_NAME", "optive-test")
        .env("GIT_COMMITTER_EMAIL", "optive-test@example.com")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

/// 把绝对路径编成 git 认可的 `file:///` URL（Windows 下把 `\\?\C:\...` 归一为 `C:/...`）。
pub fn path_to_file_url(path: &Path) -> String {
    let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let mut s = canon.to_string_lossy().replace('\\', "/");
    if let Some(stripped) = s.strip_prefix("//?/") {
        s = stripped.to_string();
    }
    if s.starts_with('/') {
        format!("file://{s}")
    } else {
        format!("file:///{s}")
    }
}

/// 创建按 `{prefix}_{name}_{pid}` 命名的全新临时目录（存在则先清理）。
pub fn scratch(prefix: &str, name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("{prefix}_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}
