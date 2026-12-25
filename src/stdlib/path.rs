//! `std.path` 路径操作与名称规范化。

use crate::shared::Shared;
use crate::value::{ModuleObject, Value};
use crate::vm::Vm;
use crate::Result;

#[cfg(windows)]
use super::strip_windows_extended_prefix;
use super::{builtin, expect_text, submodule};

pub(super) fn build_path_module() -> Shared<ModuleObject> {
    submodule(
        "path",
        &[
            ("join", builtin(path_join)),
            ("basename", builtin(path_basename)),
            ("dirname", builtin(path_dirname)),
            ("extension", builtin(path_extension)),
            ("stem", builtin(path_stem)),
            ("is_absolute", builtin(path_is_absolute)),
            ("abspath", builtin(path_abspath)),
            ("normalize", builtin(path_normalize)),
            ("splitext", builtin(path_splitext)),
        ],
    )
}

fn path_join(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let parts: Vec<String> = args
        .iter()
        .map(crate::runtime::value::Value::print_string)
        .collect();
    if parts.is_empty() {
        return Ok(Value::Text(String::new()));
    }
    // Windows：首段为盘符/UNC/`\\?\` 绝对路径时用原生 PathBuf，避免与 `/` join 混斜杠
    // （`abspath` 曾返回 `\\?\…` 时 `is_dir`/`exists` 会全假）。
    #[cfg(windows)]
    {
        let first = std::path::Path::new(&parts[0]);
        let looks_win_abs = first.is_absolute()
            || parts[0].starts_with(r"\\?\")
            || (parts[0].len() >= 2
                && parts[0].as_bytes().get(1) == Some(&b':')
                && parts[0]
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphabetic));
        if looks_win_abs {
            let mut buf = std::path::PathBuf::from(&parts[0]);
            for p in parts.iter().skip(1) {
                if p.is_empty() {
                    continue;
                }
                buf.push(p.trim_start_matches(['/', '\\']));
            }
            return Ok(Value::Text(buf.to_string_lossy().into_owned()));
        }
    }
    // 相对路径段仍用 `/`，跨平台可移植。
    Ok(Value::Text(parts.join("/")))
}

fn path_map_text(
    name: &str,
    args: &[Value],
    map: impl FnOnce(&std::path::Path) -> String,
) -> Result<Value> {
    let p = expect_text(name, args, 0)?;
    Ok(Value::Text(map(std::path::Path::new(&p))))
}

fn path_os_str_component(
    name: &str,
    args: &[Value],
    pick: impl FnOnce(&std::path::Path) -> Option<&std::ffi::OsStr>,
) -> Result<Value> {
    path_map_text(name, args, |p| {
        pick(p).and_then(|s| s.to_str()).unwrap_or("").to_string()
    })
}

macro_rules! define_path_os_components {
    ($(($fn_name:ident, $api:literal, $pick:expr)),+ $(,)?) => {
        $(
            fn $fn_name(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
                path_os_str_component($api, args, $pick)
            }
        )+
    };
}

define_path_os_components! {
    (path_basename, "basename", |p: &std::path::Path| p.file_name()),
    (path_extension, "extension", |p: &std::path::Path| p.extension()),
    (path_stem, "stem", |p: &std::path::Path| p.file_stem()),
}

fn path_dirname(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    path_map_text("dirname", args, |p| {
        p.parent()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string()
    })
}

fn path_is_absolute(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    // 纯词法判断，不触盘，不受沙箱限制。
    let p = expect_text("is_absolute", args, 0)?;
    Ok(Value::Bool(std::path::Path::new(&p).is_absolute()))
}

fn path_abspath(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let p = expect_text("abspath", args, 0)?;
    let abs = vm.caps.canonical_host_path("abspath", &p)?;
    #[cfg(windows)]
    let out = strip_windows_extended_prefix(&abs.to_string_lossy());
    #[cfg(not(windows))]
    let out = abs.to_string_lossy().into_owned();
    Ok(Value::Text(out))
}

fn normalize_pathbuf(path: std::path::PathBuf) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for comp in path.components() {
        match comp {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn path_normalize(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let p = expect_text("normalize", args, 0)?;
    Ok(Value::Text(
        normalize_pathbuf(std::path::PathBuf::from(p))
            .to_string_lossy()
            .to_string(),
    ))
}

fn path_splitext(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let p = expect_text("splitext", args, 0)?;
    let path = std::path::Path::new(&p);
    let (root, ext) = if let Some(ext) = path.extension().and_then(|s| s.to_str()) {
        let full = p.trim_end_matches(ext).trim_end_matches('.');
        (full.to_string(), ext.to_string())
    } else {
        (p, String::new())
    };
    Ok(Value::List(Shared::new(vec![
        Value::Text(root),
        Value::Text(ext),
    ])))
}
