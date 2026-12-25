//! `std.re` 正则编译、匹配、查找与替换。

use std::collections::HashMap;
use std::sync::Arc;

use crate::Result;
use crate::shared::Shared;
use crate::value::{DictMap, ModuleObject, Num, Value, ValueKey};
use crate::vm::Vm;

use super::{builtin, expect_arity, expect_text, exports, submodule};

pub(super) fn build_re_module() -> Shared<ModuleObject> {
    submodule(
        "re",
        &[
            ("compile", builtin(re_compile)),
            ("search", builtin(re_search)),
            ("findall", builtin(re_findall)),
            ("sub", builtin(re_sub)),
            ("split", builtin(re_split)),
        ],
    )
}

/// 正则 pattern → 编译结果缓存。
///
/// 同一 pattern 在循环里反复用于 `search`/`findall`/`sub`/`split` 时，
/// 避免每次都重新编译。容量到上限后整体清空（简单、有界）。
fn cached_regex(pattern: &str) -> Result<Arc<regex::Regex>> {
    const CACHE_LIMIT: usize = 128;
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, Arc<regex::Regex>>>> =
        std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(re) = guard.get(pattern) {
        return Ok(re.clone());
    }
    let re = Arc::new(
        regex::Regex::new(pattern)
            .map_err(|e| crate::error::RuntimeError::value_err(format!("invalid regex: {e}")))?,
    );
    if guard.len() >= CACHE_LIMIT {
        guard.clear();
    }
    guard.insert(pattern.to_string(), re.clone());
    Ok(re)
}

fn re_compile(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let pat = expect_text("compile", args, 0)?;
    let re = regex::Regex::new(&pat)
        .map_err(|e| crate::error::RuntimeError::value_err(format!("invalid regex: {e}")))?;
    let re = Arc::new(re);
    let re_m = re.clone();
    let re_f = re.clone();
    let re_s = re.clone();
    let re_p = re;
    Ok(Value::Module(Shared::new(ModuleObject {
        name: "Pattern".into(),
        exports: exports(&[
            (
                "search",
                Value::builtin("search", move |vm, a| re_search_impl(vm, &re_m, a)),
            ),
            (
                "findall",
                Value::builtin("findall", move |_vm, a| {
                    let text = expect_text("findall", a, 0)?;
                    let out: Vec<Value> = re_f
                        .find_iter(&text)
                        .map(|m| Value::Text(m.as_str().to_string()))
                        .collect();
                    Ok(Value::List(Shared::new(out)))
                }),
            ),
            (
                "sub",
                Value::builtin("sub", move |_vm, a| {
                    if a.len() != 2 {
                        return Err(crate::error::RuntimeError::type_err(
                            "Pattern.sub requires (repl, text)",
                        ));
                    }
                    let repl = expect_text("sub", a, 0)?;
                    let text = expect_text("sub", a, 1)?;
                    Ok(Value::Text(
                        re_s.replace_all(&text, repl.as_str()).into_owned(),
                    ))
                }),
            ),
            (
                "split",
                Value::builtin("split", move |_vm, a| {
                    let text = expect_text("split", a, 0)?;
                    let out: Vec<Value> = re_p
                        .split(&text)
                        .map(|s| Value::Text(s.to_string()))
                        .collect();
                    Ok(Value::List(Shared::new(out)))
                }),
            ),
            ("pattern", Value::Text(pat)),
        ]),
        children: HashMap::new(),
        is_user: false,
        live_globals: None,
        ..Default::default()
    })))
}

fn re_search(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("search", args, 2)?;
    let pat = expect_text("search", args, 0)?;
    let text = expect_text("search", args, 1)?;
    let re = cached_regex(&pat)?;
    re_search_impl(vm, &re, &[Value::Text(text)])
}

fn re_search_impl(_vm: &mut Vm, re: &regex::Regex, args: &[Value]) -> Result<Value> {
    let text = expect_text("search", args, 0)?;
    let m = re.find(&text);
    Ok(match m {
        Some(mat) => {
            let mut d = DictMap::new();
            d.insert(
                ValueKey::Text("0".into()),
                Value::Text(mat.as_str().to_string()),
            );
            d.insert(
                ValueKey::Text("start".into()),
                Value::Num(Num::Small(mat.start() as i64)),
            );
            d.insert(
                ValueKey::Text("end".into()),
                Value::Num(Num::Small(mat.end() as i64)),
            );
            Value::Dict(Shared::new(d))
        }
        None => Value::None,
    })
}

fn re_findall(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("findall", args, 2)?;
    let pat = expect_text("findall", args, 0)?;
    let text = expect_text("findall", args, 1)?;
    let re = cached_regex(&pat)?;
    let out: Vec<Value> = re
        .find_iter(&text)
        .map(|m| Value::Text(m.as_str().to_string()))
        .collect();
    Ok(Value::List(Shared::new(out)))
}

fn re_sub(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("sub", args, 3)?;
    let pat = expect_text("sub", args, 0)?;
    let repl = expect_text("sub", args, 1)?;
    let text = expect_text("sub", args, 2)?;
    let re = cached_regex(&pat)?;
    Ok(Value::Text(
        re.replace_all(&text, repl.as_str()).into_owned(),
    ))
}

fn re_split(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("split", args, 2)?;
    let pat = expect_text("split", args, 0)?;
    let text = expect_text("split", args, 1)?;
    let re = cached_regex(&pat)?;
    let out: Vec<Value> = re
        .split(&text)
        .map(|s| Value::Text(s.to_string()))
        .collect();
    Ok(Value::List(Shared::new(out)))
}
