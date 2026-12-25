//! 运行时能力开关的 CLI 解析：`--sandbox[=DIR]` / `--no-network` / `--allow-path DIR`。
//!
//! 这些标志在 `Optive <script>` / `-c` / `run` / `up` / `debug` / `test` 等运行路径上生效，
//! 构造 [`optive::caps::Capabilities`] 注入 VM，让不可信脚本 / 依赖在受控边界内运行。
//! 其它子命令（`fmt` / `new` / `init` / `add` …）不运行用户代码，故不消费这些标志。

use std::path::{Component, Path, PathBuf};

use optive::caps::{Capabilities, DepGrant, FsPolicy};

/// 拆分长选项：`--name=value` 返回 `("--name", Some("value"))`，
/// `--name` 返回 `("--name", None)`；非长选项或裸 `--` 返回 `None`。
pub fn split_long_option(arg: &str) -> Option<(&str, Option<&str>)> {
    if !arg.starts_with("--") || arg == "--" {
        return None;
    }
    match arg.split_once('=') {
        Some((name, value)) => Some((name, Some(value))),
        None => Some((arg, None)),
    }
}

/// 读取长选项的值（内联或下一个参数），返回（值，下一个待处理下标）。
/// 空值、缺失值以及下一个参数以 `-` 开头（疑似另一个 flag）都视为缺少值。
pub fn take_long_option_value<'a>(
    args: &'a [String],
    index: usize,
    inline: Option<&'a str>,
    option: &str,
) -> Result<(&'a str, usize), String> {
    if let Some(value) = inline {
        return if valid_option_value(value) {
            Ok((value, index + 1))
        } else {
            Err(format!("{option} requires a value"))
        };
    }
    match args.get(index + 1) {
        Some(value) if valid_option_value(value) => Ok((value.as_str(), index + 2)),
        _ => Err(format!("{option} requires a value")),
    }
}

fn valid_option_value(value: &str) -> bool {
    !value.is_empty() && !value.starts_with('-')
}

/// 解析正整数值选项；`option` 用于统一错误文案（如 `--jobs`）。
pub fn parse_positive_usize(option: &str, value: &str) -> Result<usize, String> {
    let parsed = value
        .parse::<usize>()
        .map_err(|_| format!("{option} must be a positive integer"))?;
    if parsed == 0 {
        return Err(format!("{option} must be at least 1"));
    }
    Ok(parsed)
}

/// 从参数中剥离所有 `option VALUE` / `option=VALUE`，只做校验与取值，
/// 不产生环境变量等副作用。后面的出现覆盖前面的值。
pub fn take_value_option(
    args: &[String],
    option: &str,
) -> Result<(Option<String>, Vec<String>), String> {
    let mut value = None;
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        if let Some((name, inline)) = split_long_option(args[i].as_str())
            && name == option
        {
            let (found, next) = take_long_option_value(args, i, inline, option)?;
            value = Some(found.to_string());
            i = next;
            continue;
        }
        out.push(args[i].clone());
        i += 1;
    }
    Ok((value, out))
}

/// 规范化可信策略根：相对 `cwd` 解析，消去 `.` / `..`，去掉 Windows
/// verbatim 前缀。仅用于 `FsPolicy` 的根；脚本操作路径仍由运行时拒绝 `..`。
pub fn normalize_policy_root(root: &Path, cwd: &Path) -> PathBuf {
    let joined = if root.is_absolute() {
        root.to_path_buf()
    } else {
        cwd.join(root)
    };
    let joined = optive::paths::strip_windows_verbatim_path(joined);
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    optive::paths::strip_windows_verbatim_path(normalized)
}

fn resolve_policy_root(root: &Path, cwd: &Path) -> Result<PathBuf, String> {
    let candidate = if root.is_absolute() {
        root.to_path_buf()
    } else {
        cwd.join(root)
    };
    if !candidate.is_dir() {
        return Err(format!(
            "path is not an existing directory: {}",
            candidate.display()
        ));
    }
    match std::fs::canonicalize(&candidate) {
        Ok(canonical) => Ok(optive::paths::strip_windows_verbatim_path(canonical)),
        Err(_) => Ok(normalize_policy_root(&candidate, cwd)),
    }
}

/// 从参数切片中剥离能力标志，返回（能力集，剩余参数）。
///
/// 支持：
/// - `--sandbox`：禁网 + 禁改环境 + 禁 FFI + 文件系统限制在 cwd
/// - `--sandbox=DIR`：同上，但限制在 DIR
/// - `--no-network`：仅禁网
/// - `--allow-path DIR`：把 DIR 加入文件系统允许根（可重复；不改变网络/环境）
/// - `--allow-ffi`：仅在无文件系统限制时允许 FFI；受限模式仍拒绝路径 loader
/// - `--no-ffi`：禁止原生 FFI（即使非 sandbox）
/// - `--no-ffi` 与 `--allow-ffi` 互斥（`--sandbox --allow-ffi` 仍合法）
/// - `--trust-deps`：第三方依赖继承入口能力（默认最小权限）
/// - `--allow-dep-network` / `--allow-dep-env` / `--allow-dep-process` / `--allow-dep-ffi`：精细授权依赖
pub fn parse_caps(
    args: &[String],
) -> Result<(Capabilities, Vec<String>), Box<dyn std::error::Error>> {
    let mut no_network = false;
    let mut env_off = false;
    let mut process_off = false;
    let mut ffi_off = false;
    let mut ffi_on = false;
    let mut saw_no_ffi = false;
    let mut saw_allow_ffi = false;
    let mut sandbox = false;
    let mut dep_grant = DepGrant::none();
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut remaining: Vec<String> = Vec::new();
    let mut python: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if let Some((name, inline)) = split_long_option(a.as_str()) {
            if name == "--python" {
                let (value, next) = take_long_option_value(args, i, inline, "--python")?;
                python = Some(value.to_string());
                i = next;
                continue;
            }
            if name == "--allow-path" {
                let (value, next) = take_long_option_value(args, i, inline, "--allow-path")?;
                roots.push(PathBuf::from(value));
                i = next;
                continue;
            }
        }
        match a.as_str() {
            "--no-network" => no_network = true,
            "--no-ffi" => {
                saw_no_ffi = true;
                ffi_off = true;
            }
            "--allow-ffi" => {
                saw_allow_ffi = true;
                ffi_on = true;
            }
            "--trust-deps" => dep_grant.trust_all = true,
            "--allow-dep-network" => dep_grant.network = true,
            "--allow-dep-env" => dep_grant.env = true,
            "--allow-dep-process" => dep_grant.process = true,
            "--allow-dep-ffi" => dep_grant.ffi = true,
            "--sandbox" => {
                sandbox = true;
                no_network = true;
                env_off = true;
                process_off = true;
                ffi_off = true;
                roots.push(std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
            }
            s if s.starts_with("--sandbox=") => {
                sandbox = true;
                no_network = true;
                env_off = true;
                process_off = true;
                ffi_off = true;
                let dir = &s["--sandbox=".len()..];
                roots.push(if dir.is_empty() {
                    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                } else {
                    PathBuf::from(dir)
                });
            }
            other => remaining.push(other.to_string()),
        }
        i += 1;
    }

    if saw_no_ffi && saw_allow_ffi {
        return Err("--no-ffi and --allow-ffi cannot be used together".into());
    }

    let mut caps = Capabilities::full();
    if no_network {
        caps.network = false;
    }
    if env_off {
        caps.env = false;
    }
    if process_off {
        caps.process = false;
    }
    let cwd = std::env::current_dir()?;
    let roots: Vec<PathBuf> = roots
        .iter()
        .map(|root| resolve_policy_root(root, &cwd))
        .collect::<Result<_, _>>()?;
    if !roots.is_empty() {
        caps.fs = if sandbox {
            FsPolicy::Scoped {
                read_write: roots,
                read_only: Vec::new(),
            }
        } else {
            FsPolicy::Allow(roots)
        };
    }
    // `--allow-ffi` 打开语言层开关；文件系统受限时 frompath 仍会拒绝路径 loader。
    if ffi_off {
        caps.ffi = false;
    }
    if ffi_on {
        caps.ffi = true;
    }
    caps.dep_grant = dep_grant;
    if let Some(executable) = python {
        // SAFETY: CLI startup applies validated environment overrides before running user code.
        unsafe {
            std::env::set_var("OPTIVE_PYTHON", executable);
        }
    }
    Ok((caps, remaining))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_and_allow_dep_flags() {
        let args = vec!["--trust-deps".into(), "script.tive".into()];
        let (caps, rest) = parse_caps(&args).unwrap();
        assert!(caps.dep_grant.trust_all);
        assert_eq!(rest, vec!["script.tive"]);

        let args = vec![
            "--allow-dep-network".into(),
            "--allow-dep-env".into(),
            "run".into(),
        ];
        let (caps, _) = parse_caps(&args).unwrap();
        assert!(caps.dep_grant.network);
        assert!(caps.dep_grant.env);
        assert!(!caps.dep_grant.ffi);
        assert!(!caps.dep_grant.process);
        assert!(!caps.dep_grant.trust_all);

        let args = vec!["--allow-dep-process".into(), "run".into()];
        let (caps, _) = parse_caps(&args).unwrap();
        assert!(caps.dep_grant.process);
        assert!(!caps.dep_grant.network);
    }

    #[test]
    fn no_ffi_and_allow_ffi_are_mutex() {
        let err = parse_caps(&["--no-ffi".into(), "--allow-ffi".into(), "x.tive".into()])
            .unwrap_err()
            .to_string();
        assert!(err.contains("--no-ffi"), "{err}");
        assert!(err.contains("--allow-ffi"), "{err}");
        assert!(err.contains("cannot be used together"), "{err}");

        let err = parse_caps(&["--sandbox".into(), "--no-ffi".into(), "--allow-ffi".into()])
            .unwrap_err()
            .to_string();
        assert!(err.contains("cannot be used together"), "{err}");
    }

    #[test]
    fn allow_ffi_still_overrides_sandbox() {
        let (caps, _) = parse_caps(&["--sandbox".into(), "--allow-ffi".into()]).unwrap();
        assert!(caps.ffi);
        let (caps, _) = parse_caps(&["--no-ffi".into()]).unwrap();
        assert!(!caps.ffi);
    }

    #[test]
    fn parse_caps_rejects_python_without_value_or_with_flag_like_value() {
        for args in [
            vec!["--python".to_string()],
            vec!["--python".to_string(), "--sandbox".to_string()],
            vec!["--python".to_string(), "--no-network".to_string()],
            vec!["--python=".to_string()],
        ] {
            let err = parse_caps(&args).unwrap_err().to_string();
            assert!(err.contains("--python"), "args={args:?} err={err}");
        }
    }

    #[test]
    fn parse_caps_does_not_set_python_env_before_validation_finishes() {
        let before = std::env::var_os("OPTIVE_PYTHON");
        let err = parse_caps(&[
            "--python".into(),
            "fake-python".into(),
            "--no-ffi".into(),
            "--allow-ffi".into(),
        ])
        .unwrap_err()
        .to_string();
        assert!(err.contains("cannot be used together"), "{err}");
        assert_eq!(
            std::env::var_os("OPTIVE_PYTHON"),
            before,
            "failed parse must not write OPTIVE_PYTHON"
        );
    }

    #[test]
    fn parse_caps_normalizes_dotdot_policy_roots() {
        let base = std::env::temp_dir().join(format!(
            "optive_caps_normalize_{}_{}",
            std::process::id(),
            line!()
        ));
        let root = base.join("root");
        let src = root.join("src");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&src).unwrap();

        let sandbox_arg = format!("--sandbox={}", src.join("..").display());
        let (caps, _) = parse_caps(&[sandbox_arg]).unwrap();
        let sandbox_root = match caps.fs {
            FsPolicy::Scoped { read_write, .. } => {
                assert_eq!(read_write.len(), 1);
                read_write[0].clone()
            }
            _ => panic!("expected scoped fs"),
        };
        assert!(sandbox_root.is_dir());
        assert_eq!(
            sandbox_root.canonicalize().unwrap(),
            root.canonicalize().unwrap()
        );
        assert!(
            !sandbox_root.components().any(|c| matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )),
            "normalized root still has dot components: {}",
            sandbox_root.display()
        );

        let (caps, _) =
            parse_caps(&["--allow-path".into(), src.join("..").display().to_string()]).unwrap();
        match caps.fs {
            FsPolicy::Allow(roots) => {
                assert_eq!(roots, vec![sandbox_root]);
            }
            _ => panic!("expected allow fs"),
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn normalize_policy_root_resolves_relative_dot_and_dotdot_components() {
        let cwd = if cfg!(windows) {
            PathBuf::from(r"C:\work\project")
        } else {
            PathBuf::from("/work/project")
        };
        assert_eq!(normalize_policy_root(Path::new("./src/.."), &cwd), cwd);
        assert_eq!(
            normalize_policy_root(Path::new("src/../src/."), &cwd),
            cwd.join("src")
        );
        assert_eq!(
            normalize_policy_root(Path::new("a/b/../../c"), &cwd),
            cwd.join("c")
        );
        let absolute = cwd.join("src").join("..").join("tests");
        assert_eq!(normalize_policy_root(&absolute, &cwd), cwd.join("tests"));
    }

    #[cfg(windows)]
    #[test]
    fn normalize_policy_root_strips_windows_verbatim_prefix() {
        let cwd = PathBuf::from(r"C:\work\project");
        assert_eq!(
            normalize_policy_root(Path::new(r"\\?\C:\work\project\src\.."), &cwd),
            PathBuf::from(r"C:\work\project")
        );
        assert_eq!(
            normalize_policy_root(Path::new(r"\\?\UNC\server\share\src\.."), &cwd),
            PathBuf::from(r"\\server\share")
        );
    }

    #[test]
    fn take_value_option_removes_both_forms_and_validates_values() {
        let args: Vec<String> = ["run", "--python", "/usr/bin/python3", "--sandbox"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let (value, rest) = take_value_option(&args, "--python").unwrap();
        assert_eq!(value.as_deref(), Some("/usr/bin/python3"));
        assert_eq!(rest, vec!["run", "--sandbox"]);

        let args: Vec<String> = ["run", "--custom=a,b", "x"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let (value, rest) = take_value_option(&args, "--custom").unwrap();
        assert_eq!(value.as_deref(), Some("a,b"));
        assert_eq!(rest, vec!["run", "x"]);

        let args: Vec<String> = ["--python", "first", "--python=second"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let (value, rest) = take_value_option(&args, "--python").unwrap();
        assert_eq!(value.as_deref(), Some("second"));
        assert!(rest.is_empty());

        for args in [
            vec!["--python"],
            vec!["--python", "--sandbox"],
            vec!["--python="],
            vec!["--custom"],
            vec!["--custom", "--no-network"],
            vec!["--custom="],
        ] {
            let args: Vec<String> = args.into_iter().map(str::to_string).collect();
            let option = if args[0].starts_with("--python") {
                "--python"
            } else {
                "--custom"
            };
            let err = take_value_option(&args, option).unwrap_err();
            assert_eq!(err, format!("{option} requires a value"), "args={args:?}");
        }
    }
}
