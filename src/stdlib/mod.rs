use std::collections::HashMap;
use std::sync::Arc;

use crate::Result;
use crate::shared::Shared;
use crate::value::{DictMap, ModuleObject, Num, Value};
use crate::vm::Vm;

pub(crate) use crate::value::value_key_to_value;

mod archive;
mod async_rt;
mod bin;
mod collections;
mod csv;
mod debug;
mod decos;
mod dict;
mod encoding;
mod exceptions;
mod format;
mod fs;
mod functional;
mod hash;
mod http_client;
mod http_server;
mod io;
mod iter;
mod json;
mod log;
mod math;
mod net;
mod os;
mod path;
mod productivity;
mod random;
mod regex;
mod serde_val;
mod sqlite;
mod test;
mod text;
mod time;
mod tokens_ast;
mod typing;
mod xml;

use async_rt::*;
use csv::*;
use debug::*;
use decos::*;
use encoding::*;
use exceptions::*;
use fs::*;
use functional::*;
use hash::*;
use iter::materialize_iter;
use json::*;
use os::*;
use path::*;
use regex::*;
use serde_val::*;
use time::*;
use tokens_ast::*;
use typing::*;
use xml::*;

/// `format_num` / `format` 字段的默认小数精度。
pub(crate) const DEFAULT_NUM_PRECISION: usize = 6;

pub fn build_std_module() -> Shared<ModuleObject> {
    let math = math::build_math_module();
    let io = io::build_io_module();
    let format = format::build_format_module();
    let iter = iter::build_iter_module();
    let dict = dict::build_dict_module();

    let ast = build_ast_module();

    let decos = build_decos_module();
    let variants = build_variants_module();

    let mut std_children = HashMap::new();
    std_children.insert("math".into(), math);
    std_children.insert("io".into(), io);
    std_children.insert("format".into(), format);
    std_children.insert("iter".into(), iter);
    std_children.insert("dict".into(), dict);
    std_children.insert("ast".into(), ast);
    std_children.insert("tokens".into(), build_tokens_module());
    std_children.insert("decos".into(), decos);
    std_children.insert("variants".into(), variants);
    std_children.insert("typing".into(), build_typing_module());
    std_children.insert("functional".into(), build_functional_module());
    std_children.insert(
        "collections".into(),
        collections::build_collections_module(),
    );
    std_children.insert("archive".into(), archive::build_archive_module());
    std_children.insert("bin".into(), bin::build_bin_module());
    std_children.insert("time".into(), build_time_module());
    std_children.insert("sync".into(), build_sync_module());
    std_children.insert("async".into(), build_async_module());
    std_children.insert("text".into(), text::build_text_module());
    std_children.insert("path".into(), build_path_module());
    std_children.insert("package".into(), build_package_module());
    std_children.insert("fs".into(), build_fs_module());
    std_children.insert("os".into(), build_os_module());
    std_children.insert("json".into(), build_json_module());
    std_children.insert("test".into(), test::build_test_module());
    std_children.insert("debug".into(), build_debug_module());
    std_children.insert("random".into(), random::build_random_module());
    for (name, module) in productivity::build_productivity_modules() {
        std_children.insert(name, module);
    }
    std_children.insert("re".into(), build_re_module());
    std_children.insert("hash".into(), build_hash_module());
    std_children.insert("exceptions".into(), build_exceptions_module());
    std_children.insert("language".into(), crate::ffi::build_language_module());
    std_children.insert("http".into(), http_client::build_http_module());
    std_children.insert("log".into(), log::build_log_module());
    std_children.insert("net".into(), net::build_net_module());
    std_children.insert("sqlite".into(), sqlite::build_sqlite_module());
    std_children.insert("encoding".into(), build_encoding_module());
    std_children.insert("csv".into(), build_csv_module());
    std_children.insert("toml".into(), build_toml_module());
    std_children.insert("yaml".into(), build_yaml_module());
    std_children.insert("xml".into(), build_xml_module());

    Shared::new(ModuleObject {
        name: "std".into(),
        exports: exports(&[("concat", builtin(std_concat))]),
        children: std_children,
        is_user: false,
        live_globals: None,
        ..Default::default()
    })
}

// ---------------------------------------------------------------------------
// 共享装配 helper（供各 stdlib 子模块复用）
// ---------------------------------------------------------------------------

pub(crate) fn exports(entries: &[(&str, Value)]) -> HashMap<String, Value> {
    entries
        .iter()
        .map(|(k, v)| {
            let named = match v {
                Value::Builtin(b) if b.name.as_ref() == "<anon>" => {
                    Value::Builtin(crate::value::BuiltinObject::new(*k, b.func.clone()))
                }
                other => other.clone(),
            };
            ((*k).to_string(), named)
        })
        .collect()
}

/// 未具名的 fn 指针 builtin；经 [`exports`] / [`submodule`] 时用导出名覆盖。
pub(crate) fn builtin(f: fn(&mut Vm, &[Value]) -> Result<Value>) -> Value {
    Value::builtin_fn("<anon>", f)
}

pub(crate) fn named_builtin(name: &str, f: fn(&mut Vm, &[Value]) -> Result<Value>) -> Value {
    Value::builtin_fn(name, f)
}

pub(crate) fn submodule(name: &str, entries: &[(&str, Value)]) -> Shared<ModuleObject> {
    Shared::new(ModuleObject {
        name: name.into(),
        exports: exports(entries),
        children: HashMap::new(),
        is_user: false,
        live_globals: None,
        ..Default::default()
    })
}

pub(crate) fn expect_arity(name: &str, args: &[Value], n: usize) -> Result<()> {
    if args.len() != n {
        return Err(crate::error::RuntimeError::type_err(format!(
            "{name} requires {n} argument{}",
            if n == 1 { "" } else { "s" }
        )));
    }
    Ok(())
}

pub(crate) fn expect_num_value(name: &str, args: &[Value], idx: usize) -> Result<Num> {
    let v = args.get(idx).ok_or_else(|| {
        crate::error::RuntimeError::type_err(format!("{name}: missing argument {idx}"))
    })?;
    match v {
        Value::Num(n) => Ok(n.clone()),
        _ => Err(crate::error::RuntimeError::type_err(format!(
            "{name}: argument must be num"
        ))),
    }
}

pub(crate) fn expect_num_f64(name: &str, args: &[Value], idx: usize) -> Result<f64> {
    expect_num_value(name, args, idx)?.to_f64_checked()
}

pub(crate) fn expect_int(name: &str, args: &[Value], idx: usize) -> Result<i64> {
    let v = args.get(idx).ok_or_else(|| {
        crate::error::RuntimeError::type_err(format!("{name}: missing argument {idx}"))
    })?;
    crate::value::expect_i64(name, v)
}

pub(crate) fn expect_text(name: &str, args: &[Value], idx: usize) -> Result<String> {
    match args.get(idx) {
        Some(Value::Text(s)) => Ok(s.clone()),
        _ => Err(crate::error::RuntimeError::type_err(format!(
            "{name}: argument must be text"
        ))),
    }
}

pub(crate) fn expect_bytes(name: &str, args: &[Value], idx: usize) -> Result<Arc<Vec<u8>>> {
    match args.get(idx) {
        Some(Value::Bytes(b)) => Ok(b.clone()),
        _ => Err(crate::error::RuntimeError::type_err(format!(
            "{name}: argument must be bytes"
        ))),
    }
}

pub(crate) fn expect_text_or_bytes(name: &str, args: &[Value], idx: usize) -> Result<Vec<u8>> {
    match args.get(idx) {
        Some(Value::Text(s)) => Ok(s.as_bytes().to_vec()),
        Some(Value::Bytes(_)) => Ok(expect_bytes(name, args, idx)?.as_ref().clone()),
        _ => Err(crate::error::RuntimeError::type_err(format!(
            "{name}: argument must be text or bytes"
        ))),
    }
}

pub(crate) fn expect_dict(name: &str, args: &[Value], idx: usize) -> Result<Shared<DictMap>> {
    match args.get(idx) {
        Some(Value::Dict(d)) => Ok(d.clone()),
        _ => Err(crate::error::RuntimeError::type_err(format!(
            "{name}: argument must be dict"
        ))),
    }
}

pub(crate) fn io_map(op: &str, err: impl std::fmt::Display) -> crate::error::RuntimeError {
    crate::error::RuntimeError::io_err(format!("{op}: {err}"))
}

pub(crate) fn float_from_f64(f: f64) -> Result<Num> {
    num_rational::BigRational::from_float(f)
        .map(Num::from_rational)
        .ok_or_else(|| crate::error::RuntimeError::value_err("non-finite floating-point result"))
}

fn std_concat(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let mut out = String::new();
    for arg in args {
        out.push_str(&arg.print_string());
    }
    Ok(Value::Text(out))
}

pub(crate) fn value_to_list(v: &Value) -> Result<Vec<Value>> {
    match v {
        Value::List(list) => Ok(list.borrow().clone()),
        Value::Text(s) => Ok(s.chars().map(|c| Value::Text(c.to_string())).collect()),
        _ => Err(crate::error::RuntimeError::type_err(
            "object is not iterable",
        )),
    }
}

pub(crate) fn expect_function(
    name: &str,
    args: &[Value],
    idx: usize,
) -> Result<Arc<crate::opcode::FunctionObject>> {
    match args.get(idx) {
        Some(Value::Function(f)) => Ok(f.clone()),
        _ => Err(crate::error::RuntimeError::type_err(format!(
            "{name}: argument must be a function"
        ))),
    }
}

/// Windows `canonicalize` 常带 `\\?\` 前缀；对外 API 剥掉以便与 `join` / 用户路径一致。
#[cfg(windows)]
fn strip_windows_extended_prefix(s: &str) -> String {
    crate::paths::strip_windows_verbatim_str(s).into_owned()
}
