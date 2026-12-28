//! 按源码哈希落盘编译结果（不复用 `Optive.cache` 的 tip/id 语义）。
//!
//! 缓存可序列化的编译结果（含函数、struct/enum/variant、宏、协议等定义）。
//! 泛型模板等尚未覆盖的结构会使 `encode` 返回具体原因；加载后仍跑
//! `validate_program`。格式对不上则丢弃。

use std::collections::HashMap;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use crate::Result;
use crate::ast::{BinaryOp, Expr, ExprKind, FuncParam, ProtocolMember, SourceLoc, UnaryOp};
use crate::hot_code::HotCode;
use crate::opcode::{
    CompiledProgram, FuncFlags, FunctionObject, Instruction, MacroObject, ModuleGlobalEnv,
};
use crate::protocol::ProtocolDef;
use crate::shared::SyncCell;
use crate::value::{
    EnumDef, EnumMemberInfo, FieldTypeInfo, FrozenValue, Num, StructDef, Value, ValueKey,
    VariantCaseDef, VariantDef, value_key_to_value,
};

const MAGIC: &[u8; 4] = b"TIVC";
const FORMAT: u16 = crate::versions::BYTECODE_FORMAT_VERSION;
/// 单段缓存字符串 / 字节常量上限，防止畸形 `.tivc` 申请超大缓冲。
const MAX_CACHE_BLOB: u32 = 16 * 1024 * 1024;
/// 整文件上限。
const MAX_CACHE_FILE: usize = 32 * 1024 * 1024;
const MAX_CACHE_ITEMS: u32 = 1_000_000;
/// Limit recursive constants such as nested tuples in untrusted cache files.
const MAX_VALUE_DEPTH: usize = 128;
// Function decoding has substantially larger stack frames than scalar tuples,
// particularly in debug builds on Windows. Bound that recursion separately.
const MAX_FUNCTION_DEPTH: usize = 16;

thread_local! { static FUNCTION_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
struct FunctionDepth;
impl FunctionDepth {
    fn enter() -> Result<Self> {
        FUNCTION_DEPTH.with(|depth| {
            if depth.get() >= MAX_FUNCTION_DEPTH {
                return Err(crate::RuntimeError::msg(
                    "cached function nesting is too deep",
                ));
            }
            depth.set(depth.get() + 1);
            Ok(Self)
        })
    }
}
impl Drop for FunctionDepth {
    fn drop(&mut self) {
        FUNCTION_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

static STORES: AtomicU64 = AtomicU64::new(0);
static HITS: AtomicU64 = AtomicU64::new(0);

#[must_use]
pub fn stats() -> (u64, u64) {
    (STORES.load(Ordering::Relaxed), HITS.load(Ordering::Relaxed))
}

pub fn cache_enabled() -> bool {
    match std::env::var("OPTIVE_BC_CACHE") {
        Ok(v) => {
            let t = v.trim();
            !(t == "0" || t.eq_ignore_ascii_case("off") || t.eq_ignore_ascii_case("false"))
        }
        Err(_) => true,
    }
}

/// 真实源文件才落盘。`<repl>` / `<script>` / 测试标签一律跳过，避免污染与竞态。
#[must_use]
pub fn should_use(file: &str) -> bool {
    cache_enabled() && !(file.starts_with('<') && file.ends_with('>'))
}

pub fn reset_stats() {
    STORES.store(0, Ordering::Relaxed);
    HITS.store(0, Ordering::Relaxed);
}

pub fn cache_dir() -> PathBuf {
    if let Ok(p) = std::env::var("OPTIVE_BC_DIR") {
        let p = PathBuf::from(p);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    if let Ok(h) = std::env::var("OPTIVE_HOME") {
        let h = h.trim();
        if !h.is_empty() {
            return PathBuf::from(h).join("bc");
        }
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".optive")
        .join("bc")
}

pub fn key(version: &str, file: &str, source: &str, dep_ids: &str) -> String {
    let mut h = Sha256::new();
    h.update(version.as_bytes());
    h.update([0]);
    h.update(file.as_bytes());
    h.update([0]);
    h.update(source.as_bytes());
    h.update([0]);
    h.update(dep_ids.as_bytes());
    hex::encode(h.finalize())
}

pub fn load(path: &Path) -> Option<CompiledProgram> {
    let size = fs::metadata(path).ok()?.len();
    if size > MAX_CACHE_FILE as u64 {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    decode(&bytes).ok()
}

pub fn encode_program(prog: &CompiledProgram) -> Result<Vec<u8>> {
    encode(prog)
}

pub fn decode_program(bytes: &[u8]) -> Result<CompiledProgram> {
    decode(bytes)
}

pub fn store(path: &Path, prog: &CompiledProgram) -> bool {
    let Ok(bytes) = encode(prog) else {
        return false;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(path, bytes).is_ok()
}

pub fn note_store() {
    STORES.fetch_add(1, Ordering::Relaxed);
}

pub fn note_hit() {
    HITS.fetch_add(1, Ordering::Relaxed);
}

/// 行/列并行数组必须与（紧化后的）指令一一对应。旧编译器给被删除的
/// Label 也写过一条位置信息，使数组比代码长、诊断行号整体滞后一格；
/// 遇到这类旧缓存直接判为失效并重新编译，而不是继续用错的行号。
/// 程序级（decode）与函数级（read_func）都必须校验。
fn validate_maps(code_len: usize, line_map: &[usize], column_map: &[usize]) -> Result<()> {
    if (!line_map.is_empty() && line_map.len() != code_len)
        || (!column_map.is_empty() && column_map.len() != code_len)
    {
        return Err(crate::RuntimeError::msg(
            "bytecode cache line/column map length mismatch",
        ));
    }
    Ok(())
}

fn encode(prog: &CompiledProgram) -> Result<Vec<u8>> {
    if !prog.generic_functions.is_empty() {
        return Err(crate::error::RuntimeError::msg(
            "uncacheable program shape: generic functions are not supported",
        ));
    }
    let mut w = Vec::new();
    w.extend_from_slice(MAGIC);
    w.extend_from_slice(&FORMAT.to_le_bytes());
    write_str(&mut w, env!("CARGO_PKG_VERSION"));
    write_hot(&mut w, &prog.hot)?;
    write_usizes(&mut w, &prog.line_map);
    write_usizes(&mut w, &prog.column_map);
    write_strs(&mut w, &prog.global_names);
    write_strs(&mut w, &prog.const_macro_names);
    write_u32(&mut w, prog.script_frame_slots as u32);
    write_u32(&mut w, prog.script_local_to_global.len() as u32);
    for &(loc, glob) in &prog.script_local_to_global {
        write_u32(&mut w, loc as u32);
        write_u32(&mut w, glob as u32);
    }
    write_ins_slice(&mut w, &prog.code)?;
    write_u32(&mut w, prog.functions.len() as u32);
    for (name, f) in &prog.functions {
        write_func(&mut w, name, f)?;
    }
    write_macro_map(&mut w, &prog.macros)?;
    write_struct_map(&mut w, &prog.struct_defs)?;
    write_enum_map(&mut w, &prog.enum_defs)?;
    write_variant_map(&mut w, &prog.variant_defs)?;
    write_func_vec_map(&mut w, &prog.overload_tables)?;
    write_protocol_map(&mut w, &prog.protocols)?;
    Ok(w)
}

fn decode(bytes: &[u8]) -> Result<CompiledProgram> {
    if bytes.len() > MAX_CACHE_FILE {
        return Err(crate::RuntimeError::msg(
            "bytecode cache exceeds maximum size",
        ));
    }
    let mut r = Cursor::new(bytes);
    let mut mag = [0u8; 4];
    r.read_exact(&mut mag)
        .map_err(|_| crate::error::RuntimeError::msg("truncated bytecode cache"))?;
    if &mag != MAGIC {
        return Err(crate::error::RuntimeError::msg("bad bytecode cache magic"));
    }
    let fmt = read_u16(&mut r)?;
    if fmt != FORMAT {
        return Err(crate::error::RuntimeError::msg("bytecode cache format"));
    }
    let ver = read_str(&mut r)?;
    if ver != env!("CARGO_PKG_VERSION") {
        return Err(crate::error::RuntimeError::msg("bytecode cache version"));
    }
    // Parse the serialized hot stream for format compatibility, but never
    // trust it: cache and bundle files are inputs, while hot dispatch contains
    // unchecked reads. Rebuild it deterministically from the cold instructions.
    let _serialized_hot = read_hot(&mut r)?;
    let line_map = read_usizes(&mut r)?;
    let column_map = read_usizes(&mut r)?;
    let global_names = read_strs(&mut r)?;
    let const_macro_names = read_strs(&mut r)?;
    let script_frame_slots = read_u32(&mut r)? as usize;
    let nflush = read_counted_len(&mut r, MAX_CACHE_ITEMS)?;
    let mut script_local_to_global = Vec::with_capacity(nflush);
    for _ in 0..nflush {
        let loc = read_u32(&mut r)? as usize;
        let glob = read_u32(&mut r)? as usize;
        script_local_to_global.push((loc, glob));
    }
    let code = read_ins_vec(&mut r)?;
    validate_maps(code.len(), &line_map, &column_map)?;
    let nfunc = read_counted_len(&mut r, MAX_CACHE_ITEMS)?;
    let mut functions = HashMap::new();
    for _ in 0..nfunc {
        let (name, f) = read_func(&mut r)?;
        functions.insert(name, Arc::new(f));
    }
    let macros = read_macro_map(&mut r)?;
    let struct_defs = read_struct_map(&mut r)?;
    let enum_defs = read_enum_map(&mut r)?;
    let variant_defs = read_variant_map(&mut r)?;
    let overload_tables = read_func_vec_map(&mut r)?;
    let protocols = read_protocol_map(&mut r)?;
    let mut prog = CompiledProgram::new();
    prog.code = code;
    prog.hot = HotCode::encode(&prog.code);
    prog.line_map = line_map;
    prog.column_map = column_map;
    prog.global_names = global_names;
    prog.const_macro_names = const_macro_names;
    prog.script_frame_slots = script_frame_slots;
    prog.script_local_to_global = script_local_to_global;
    prog.functions = functions;
    prog.macros = macros;
    prog.struct_defs = struct_defs;
    prog.enum_defs = enum_defs;
    prog.variant_defs = variant_defs;
    prog.overload_tables = overload_tables;
    prog.protocols = protocols;
    if r.position() as usize != bytes.len() {
        return Err(crate::RuntimeError::msg(
            "bytecode cache has trailing bytes",
        ));
    }
    crate::vm::validate_program(&prog)?;
    Ok(prog)
}

fn write_func(w: &mut Vec<u8>, name: &str, f: &FunctionObject) -> Result<()> {
    let _depth = FunctionDepth::enter()?;
    if f.captured.is_some() {
        return Err(crate::error::RuntimeError::msg(
            "uncacheable function: closure captures",
        ));
    }
    write_str(w, name);
    w.push(f.flags.bits());
    w.push(u8::from(f.cooperative_cancel));
    match &f.display_name {
        Some(name) => {
            w.push(1);
            write_str(w, name);
        }
        None => w.push(0),
    }
    write_u32(w, f.entry_pc as u32);
    write_u32(w, f.frame_slots as u32);
    write_u32(w, f.fast_locals as u32);
    write_u32(w, f.entry_label as u32);
    w.extend_from_slice(&f.hot_call_argc.to_le_bytes());
    write_params(w, &f.params)?;
    write_hot(w, &f.hot)?;
    write_ins_slice(w, &f.body)?;
    write_usizes(w, &f.line_map);
    write_usizes(w, &f.column_map);
    write_opt_u32(w, f.variadic_param_index);
    write_opt_u32(w, f.kwvariadic_param_index);
    write_str(w, &f.source_file);
    match &f.module_env {
        None => w.push(0),
        Some(env) => {
            w.push(1);
            write_strs(w, &env.global_names);
        }
    }
    write_opt_expr(w, f.return_type.as_ref())?;
    write_opt_expr(w, f.return_wrapper.as_ref())?;
    write_u32(w, f.defaults.len() as u32);
    for default in &f.defaults {
        match default {
            None => w.push(0),
            Some(value) => {
                w.push(1);
                encode_value(w, value)?;
            }
        }
    }
    Ok(())
}

fn write_params(w: &mut Vec<u8>, params: &[FuncParam]) -> Result<()> {
    write_u32(w, params.len() as u32);
    for p in params {
        if p.pattern.is_some() {
            return Err(crate::error::RuntimeError::msg(
                "uncacheable function parameter: destructuring pattern",
            ));
        }
        write_str(w, &p.name);
        w.push(u8::from(p.is_variadic));
        w.push(u8::from(p.is_kwvariadic));
        w.push(u8::from(p.implicit));
        w.push(u8::from(p.type_strong));
        write_opt_expr(w, p.type_expr.as_ref())?;
        write_opt_expr(w, p.default_expr.as_ref())?;
    }
    Ok(())
}

fn read_params(r: &mut Cursor<&[u8]>) -> Result<Vec<FuncParam>> {
    let nparams = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut params = Vec::with_capacity(nparams);
    for _ in 0..nparams {
        params.push(FuncParam {
            name: read_str(r)?,
            pattern: None,
            is_variadic: read_u8(r)? != 0,
            is_kwvariadic: read_u8(r)? != 0,
            implicit: read_u8(r)? != 0,
            type_expr: read_opt_expr(r)?,
            type_strong: read_u8(r)? != 0,
            default_expr: read_opt_expr(r)?,
        });
    }
    Ok(params)
}

fn read_func(r: &mut Cursor<&[u8]>) -> Result<(String, FunctionObject)> {
    let _depth = FunctionDepth::enter()?;
    let name = read_str(r)?;
    let flags = FuncFlags::from_bits(read_u8(r)?);
    let cooperative_cancel = match read_u8(r)? {
        0 => false,
        1 => true,
        _ => {
            return Err(crate::RuntimeError::msg(
                "invalid cooperative cancellation flag",
            ));
        }
    };
    let display_name = match read_u8(r)? {
        0 => None,
        1 => Some(read_str(r)?),
        _ => return Err(crate::RuntimeError::msg("invalid display name flag")),
    };
    let entry_pc = read_u32(r)? as usize;
    let frame_slots = read_u32(r)? as usize;
    let fast_locals = read_u32(r)? as usize;
    let entry_label = read_u32(r)? as usize;
    let mut argc_buf = [0u8; 2];
    r.read_exact(&mut argc_buf)
        .map_err(|_| crate::error::RuntimeError::msg("truncated function"))?;
    let hot_call_argc = u16::from_le_bytes(argc_buf);
    let params = read_params(r)?;
    let _serialized_hot = read_hot(r)?;
    let body = read_ins_vec(r)?;
    let hot = HotCode::encode(&body);
    let line_map = read_usizes(r)?;
    let column_map = read_usizes(r)?;
    validate_maps(body.len(), &line_map, &column_map)?;
    let variadic_param_index = read_opt_u32(r)?;
    let kwvariadic_param_index = read_opt_u32(r)?;
    let source_file = read_str(r)?;
    let module_env = if read_u8(r)? == 0 {
        None
    } else {
        let names = read_strs(r)?;
        Some(Arc::new(ModuleGlobalEnv {
            global_names: names,
            globals: Arc::new(SyncCell::new(HashMap::new())),
            package_id: String::new(),
            package_root: None,
            finalized: false,
        }))
    };
    let return_type = read_opt_expr(r)?;
    let return_wrapper = read_opt_expr(r)?;
    let ndefaults = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut defaults = Vec::with_capacity(ndefaults);
    for _ in 0..ndefaults {
        defaults.push(match read_u8(r)? {
            0 => None,
            1 => Some(decode_value(r)?),
            _ => return Err(crate::RuntimeError::msg("invalid default value flag")),
        });
    }
    Ok((
        name.clone(),
        FunctionObject {
            hot,
            entry_pc,
            frame_slots,
            fast_locals,
            entry_label,
            hot_call_argc,
            flags,
            name,
            display_name,
            cooperative_cancel,
            params,
            body: Arc::new(body),
            line_map: Arc::new(line_map),
            column_map: Arc::new(column_map),
            variadic_param_index,
            kwvariadic_param_index,
            defaults,
            captured: None,
            return_type,
            return_wrapper,
            param_types: Vec::new(),
            return_type_value: None,
            module_env,
            source: None,
            source_file,
            jit: Arc::new(crate::jit::JitFunction::new()),
        },
    ))
}

fn sorted_keys<V>(map: &HashMap<String, V>) -> Vec<&String> {
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    keys
}

fn write_opt_str(w: &mut Vec<u8>, value: Option<&str>) {
    match value {
        None => w.push(0),
        Some(text) => {
            w.push(1);
            write_str(w, text);
        }
    }
}

fn read_opt_str(r: &mut Cursor<&[u8]>) -> Result<Option<String>> {
    match read_u8(r)? {
        0 => Ok(None),
        1 => Ok(Some(read_str(r)?)),
        _ => Err(crate::error::RuntimeError::msg(
            "invalid optional string flag",
        )),
    }
}

fn write_bools(w: &mut Vec<u8>, values: &[bool]) {
    write_u32(w, values.len() as u32);
    for &value in values {
        w.push(u8::from(value));
    }
}

fn read_bools(r: &mut Cursor<&[u8]>) -> Result<Vec<bool>> {
    let n = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(read_u8(r)? != 0);
    }
    Ok(out)
}

fn write_macro(w: &mut Vec<u8>, macro_obj: &MacroObject) -> Result<()> {
    write_str(w, &macro_obj.name);
    write_str(w, &macro_obj.param_name);
    write_func(w, &macro_obj.function.name, &macro_obj.function)
}

fn read_macro(r: &mut Cursor<&[u8]>) -> Result<MacroObject> {
    let name = read_str(r)?;
    let param_name = read_str(r)?;
    let (_, function) = read_func(r)?;
    Ok(MacroObject {
        name,
        param_name,
        function: Arc::new(function),
    })
}

fn write_macro_map(w: &mut Vec<u8>, map: &HashMap<String, Arc<MacroObject>>) -> Result<()> {
    let keys = sorted_keys(map);
    write_u32(w, keys.len() as u32);
    for key in keys {
        write_str(w, key);
        write_macro(w, &map[key])?;
    }
    Ok(())
}

fn read_macro_map(r: &mut Cursor<&[u8]>) -> Result<HashMap<String, Arc<MacroObject>>> {
    let n = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut out = HashMap::with_capacity(n);
    for _ in 0..n {
        let key = read_str(r)?;
        out.insert(key, Arc::new(read_macro(r)?));
    }
    Ok(out)
}

fn write_func_map(w: &mut Vec<u8>, map: &HashMap<String, Arc<FunctionObject>>) -> Result<()> {
    let keys = sorted_keys(map);
    write_u32(w, keys.len() as u32);
    for key in keys {
        let func = &map[key];
        write_func(w, key, func)?;
    }
    Ok(())
}

fn read_func_map(r: &mut Cursor<&[u8]>) -> Result<HashMap<String, Arc<FunctionObject>>> {
    let n = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut out = HashMap::with_capacity(n);
    for _ in 0..n {
        let (name, func) = read_func(r)?;
        out.insert(name, Arc::new(func));
    }
    Ok(out)
}

fn write_func_vec_map(
    w: &mut Vec<u8>,
    map: &HashMap<String, Vec<Arc<FunctionObject>>>,
) -> Result<()> {
    let keys = sorted_keys(map);
    write_u32(w, keys.len() as u32);
    for key in keys {
        write_str(w, key);
        let funcs = &map[key];
        write_u32(w, funcs.len() as u32);
        for func in funcs {
            write_func(w, &func.name, func)?;
        }
    }
    Ok(())
}

fn read_func_vec_map(r: &mut Cursor<&[u8]>) -> Result<HashMap<String, Vec<Arc<FunctionObject>>>> {
    let n = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut out = HashMap::with_capacity(n);
    for _ in 0..n {
        let key = read_str(r)?;
        let count = read_counted_len(r, MAX_CACHE_ITEMS)?;
        let mut funcs = Vec::with_capacity(count);
        for _ in 0..count {
            let (_, func) = read_func(r)?;
            funcs.push(Arc::new(func));
        }
        out.insert(key, funcs);
    }
    Ok(out)
}

fn write_type_params(w: &mut Vec<u8>, params: &[(String, Option<Expr>)]) -> Result<()> {
    write_u32(w, params.len() as u32);
    for (name, bound) in params {
        write_str(w, name);
        write_opt_expr(w, bound.as_ref())?;
    }
    Ok(())
}

fn read_type_params(r: &mut Cursor<&[u8]>) -> Result<Vec<(String, Option<Expr>)>> {
    let n = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push((read_str(r)?, read_opt_expr(r)?));
    }
    Ok(out)
}

fn write_struct_map(w: &mut Vec<u8>, map: &HashMap<String, Arc<StructDef>>) -> Result<()> {
    let keys = sorted_keys(map);
    write_u32(w, keys.len() as u32);
    for key in keys {
        write_str(w, key);
        write_struct_def(w, &map[key])?;
    }
    Ok(())
}

fn read_struct_map(r: &mut Cursor<&[u8]>) -> Result<HashMap<String, Arc<StructDef>>> {
    let n = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut out = HashMap::with_capacity(n);
    for _ in 0..n {
        let key = read_str(r)?;
        out.insert(key, Arc::new(read_struct_def(r)?));
    }
    Ok(out)
}

fn write_struct_def(w: &mut Vec<u8>, def: &StructDef) -> Result<()> {
    if def.native_layout.is_some() {
        return Err(crate::error::RuntimeError::msg(
            "uncacheable struct: native layout is not supported",
        ));
    }
    write_str(w, &def.name);
    write_str(w, &def.display_name);
    write_opt_str(w, def.base.as_deref());
    write_strs(w, &def.fields);
    write_bools(w, &def.mutable_fields);
    w.push(u8::from(def.typed));
    write_u32(w, def.field_types.len() as u32);
    for info in &def.field_types {
        write_opt_expr(w, info.type_expr.as_ref())?;
        w.push(u8::from(info.strict));
    }
    write_type_params(w, &def.type_params)?;
    write_u32(w, def.field_defaults.len() as u32);
    for default in &def.field_defaults {
        match default {
            None => w.push(0),
            Some(func) => {
                w.push(1);
                write_func(w, &func.name, func)?;
            }
        }
    }
    write_func_map(w, &def.methods)?;
    write_func_vec_map(w, &def.overloads)?;
    Ok(())
}

fn read_struct_def(r: &mut Cursor<&[u8]>) -> Result<StructDef> {
    let name = read_str(r)?;
    let display_name = read_str(r)?;
    let base = read_opt_str(r)?;
    let fields = read_strs(r)?;
    let mutable_fields = read_bools(r)?;
    let typed = read_u8(r)? != 0;
    let ntypes = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut field_types = Vec::with_capacity(ntypes);
    for _ in 0..ntypes {
        field_types.push(FieldTypeInfo {
            type_expr: read_opt_expr(r)?,
            strict: read_u8(r)? != 0,
        });
    }
    let type_params = read_type_params(r)?;
    let ndefaults = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut field_defaults = Vec::with_capacity(ndefaults);
    for _ in 0..ndefaults {
        field_defaults.push(match read_u8(r)? {
            0 => None,
            1 => Some(Arc::new(read_func(r)?.1)),
            _ => return Err(crate::RuntimeError::msg("invalid default function flag")),
        });
    }
    let methods = read_func_map(r)?;
    let overloads = read_func_vec_map(r)?;
    Ok(StructDef {
        name,
        display_name,
        base,
        fields,
        mutable_fields,
        typed,
        field_types,
        field_defaults,
        type_params,
        native_layout: None,
        methods,
        overloads,
    })
}

fn write_num(w: &mut Vec<u8>, number: &Num) -> Result<()> {
    let text = number.to_string();
    Num::check_serialized_text(&text).map_err(crate::RuntimeError::msg)?;
    write_str(w, &text);
    Ok(())
}

fn read_num(r: &mut Cursor<&[u8]>) -> Result<Num> {
    Num::from_serialized_text(&read_str(r)?).map_err(crate::RuntimeError::msg)
}

fn write_enum_map(w: &mut Vec<u8>, map: &HashMap<String, Arc<EnumDef>>) -> Result<()> {
    let keys = sorted_keys(map);
    write_u32(w, keys.len() as u32);
    for key in keys {
        write_str(w, key);
        let def = &map[key];
        write_str(w, &def.name);
        write_u32(w, def.members.len() as u32);
        for member in &def.members {
            write_str(w, &member.name);
            write_num(w, &member.value)?;
        }
        // `members` 方法由编译器按 EnumDef 自动生成（函数体捕获 EnumMember 值），
        // 加载时用解码出的成员表重建，避免把指向旧 EnumDef 的闭包写进缓存。
        let user_methods: HashMap<String, Arc<FunctionObject>> = def
            .methods
            .iter()
            .filter(|(name, _)| name.as_str() != "members")
            .map(|(name, func)| (name.clone(), func.clone()))
            .collect();
        write_func_map(w, &user_methods)?;
    }
    Ok(())
}

fn read_enum_map(r: &mut Cursor<&[u8]>) -> Result<HashMap<String, Arc<EnumDef>>> {
    let n = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut out = HashMap::with_capacity(n);
    for _ in 0..n {
        let key = read_str(r)?;
        let name = read_str(r)?;
        let n_members = read_counted_len(r, MAX_CACHE_ITEMS)?;
        let mut members = Vec::with_capacity(n_members);
        for _ in 0..n_members {
            members.push(EnumMemberInfo {
                name: read_str(r)?,
                value: read_num(r)?,
            });
        }
        let mut methods = read_func_map(r)?;
        let mut def = EnumDef {
            name,
            members,
            methods: HashMap::new(),
        };
        let placeholder = Arc::new(def.clone());
        for (mname, func) in
            crate::enum_variant::builtin_enum_method_entries(&def.name, &placeholder)
        {
            methods.insert(mname, func);
        }
        def.methods = methods;
        out.insert(key, Arc::new(def));
    }
    Ok(out)
}

fn write_variant_map(w: &mut Vec<u8>, map: &HashMap<String, Arc<VariantDef>>) -> Result<()> {
    let keys = sorted_keys(map);
    write_u32(w, keys.len() as u32);
    for key in keys {
        let def = &map[key];
        write_str(w, key);
        write_str(w, &def.name);
        write_type_params(w, &def.type_params)?;
        write_u32(w, def.cases.len() as u32);
        for case in &def.cases {
            write_str(w, &case.name);
            write_str(w, &case.struct_name);
        }
    }
    Ok(())
}

fn read_variant_map(r: &mut Cursor<&[u8]>) -> Result<HashMap<String, Arc<VariantDef>>> {
    let n = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut out = HashMap::with_capacity(n);
    for _ in 0..n {
        let key = read_str(r)?;
        let name = read_str(r)?;
        let type_params = read_type_params(r)?;
        let n_cases = read_counted_len(r, MAX_CACHE_ITEMS)?;
        let mut cases = Vec::with_capacity(n_cases);
        for _ in 0..n_cases {
            cases.push(VariantCaseDef {
                name: read_str(r)?,
                struct_name: read_str(r)?,
            });
        }
        out.insert(
            key,
            Arc::new(VariantDef {
                name,
                type_params,
                cases,
            }),
        );
    }
    Ok(out)
}

fn write_protocol_map(w: &mut Vec<u8>, map: &HashMap<String, Arc<ProtocolDef>>) -> Result<()> {
    let keys = sorted_keys(map);
    write_u32(w, keys.len() as u32);
    for key in keys {
        let def = &map[key];
        write_str(w, key);
        write_str(w, &def.name);
        write_strs(w, &def.methods);
        write_u32(w, def.fields.len() as u32);
        for (name, mutable) in &def.fields {
            write_str(w, name);
            w.push(u8::from(*mutable));
        }
        write_u32(w, def.members.len() as u32);
        for member in &def.members {
            match member {
                ProtocolMember::Method {
                    name,
                    params,
                    return_type,
                    return_strong,
                } => {
                    w.push(0);
                    write_str(w, name);
                    write_params(w, params)?;
                    write_opt_expr(w, return_type.as_ref())?;
                    w.push(u8::from(*return_strong));
                }
                ProtocolMember::Field {
                    name,
                    mutable,
                    type_expr,
                    type_strong,
                } => {
                    w.push(1);
                    write_str(w, name);
                    w.push(u8::from(*mutable));
                    write_opt_expr(w, type_expr.as_ref())?;
                    w.push(u8::from(*type_strong));
                }
            }
        }
    }
    Ok(())
}

fn read_protocol_map(r: &mut Cursor<&[u8]>) -> Result<HashMap<String, Arc<ProtocolDef>>> {
    let n = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut out = HashMap::with_capacity(n);
    for _ in 0..n {
        let key = read_str(r)?;
        let name = read_str(r)?;
        let methods = read_strs(r)?;
        let n_fields = read_counted_len(r, MAX_CACHE_ITEMS)?;
        let mut fields = Vec::with_capacity(n_fields);
        for _ in 0..n_fields {
            fields.push((read_str(r)?, read_u8(r)? != 0));
        }
        let n_members = read_counted_len(r, MAX_CACHE_ITEMS)?;
        let mut members = Vec::with_capacity(n_members);
        for _ in 0..n_members {
            members.push(match read_u8(r)? {
                0 => ProtocolMember::Method {
                    name: read_str(r)?,
                    params: read_params(r)?,
                    return_type: read_opt_expr(r)?,
                    return_strong: read_u8(r)? != 0,
                },
                1 => ProtocolMember::Field {
                    name: read_str(r)?,
                    mutable: read_u8(r)? != 0,
                    type_expr: read_opt_expr(r)?,
                    type_strong: read_u8(r)? != 0,
                },
                _ => return Err(crate::RuntimeError::msg("invalid protocol member tag")),
            });
        }
        out.insert(
            key,
            Arc::new(ProtocolDef {
                name,
                methods,
                fields,
                members,
            }),
        );
    }
    Ok(out)
}

fn write_opt_expr(w: &mut Vec<u8>, expr: Option<&Expr>) -> Result<()> {
    match expr {
        None => {
            w.push(0);
            Ok(())
        }
        Some(expr) => {
            w.push(1);
            write_expr(w, expr, 0)
        }
    }
}

fn read_opt_expr(r: &mut Cursor<&[u8]>) -> Result<Option<Expr>> {
    match read_u8(r)? {
        0 => Ok(None),
        1 => Ok(Some(read_expr(r, 0)?)),
        _ => Err(crate::RuntimeError::msg("invalid optional expression flag")),
    }
}

fn write_expr(w: &mut Vec<u8>, expr: &Expr, depth: usize) -> Result<()> {
    if depth > MAX_VALUE_DEPTH {
        return Err(crate::RuntimeError::msg(
            "cached expression nesting is too deep",
        ));
    }
    write_u32(w, expr.loc.line as u32);
    write_u32(w, expr.loc.column as u32);
    match &expr.kind {
        ExprKind::Number(text) => {
            w.push(1);
            write_str(w, text);
        }
        ExprKind::String(text) => {
            w.push(2);
            write_str(w, text);
        }
        ExprKind::Bool(value) => {
            w.push(3);
            w.push(u8::from(*value));
        }
        ExprKind::None => w.push(4),
        ExprKind::Var(name) => {
            w.push(5);
            write_str(w, name);
        }
        ExprKind::Placeholder => w.push(6),
        ExprKind::Unary { op, operand } => {
            w.push(7);
            w.push(match op {
                UnaryOp::Neg => 1,
                UnaryOp::Not => 2,
                UnaryOp::TruthyNot => 3,
                UnaryOp::Invert => 4,
            });
            write_expr(w, operand, depth + 1)?;
        }
        ExprKind::Binary { op, left, right } => {
            w.push(8);
            w.push(binary_op_tag(*op));
            write_expr(w, left, depth + 1)?;
            write_expr(w, right, depth + 1)?;
        }
        ExprKind::Member { object, field } => {
            w.push(9);
            write_expr(w, object, depth + 1)?;
            write_str(w, field);
        }
        ExprKind::Index { object, index } => {
            w.push(10);
            write_expr(w, object, depth + 1)?;
            write_expr(w, index, depth + 1)?;
        }
        ExprKind::List(items) => {
            w.push(11);
            write_expr_vec(w, items, depth + 1)?;
        }
        ExprKind::Tuple(items) => {
            w.push(12);
            write_expr_vec(w, items, depth + 1)?;
        }
        ExprKind::Dict(pairs) => {
            w.push(13);
            write_u32(w, pairs.len() as u32);
            for (key, value) in pairs {
                write_expr(w, key, depth + 1)?;
                write_expr(w, value, depth + 1)?;
            }
        }
        ExprKind::Set(items) => {
            w.push(14);
            write_expr_vec(w, items, depth + 1)?;
        }
        ExprKind::Bytes(bytes) => {
            w.push(15);
            write_u32(w, bytes.len() as u32);
            w.extend_from_slice(bytes);
        }
        ExprKind::Call { callee, args } => {
            w.push(16);
            write_expr(w, callee, depth + 1)?;
            write_u32(w, args.len() as u32);
            for arg in args {
                write_opt_str(w, arg.name.as_deref());
                w.push(u8::from(arg.is_splat));
                w.push(u8::from(arg.is_kwsplat));
                write_expr(w, &arg.value, depth + 1)?;
            }
        }
        ExprKind::TypeConvert { type_expr, value } => {
            w.push(17);
            write_expr(w, type_expr, depth + 1)?;
            write_expr(w, value, depth + 1)?;
        }
        ExprKind::IfThenElse {
            cond,
            then_expr,
            else_expr,
        } => {
            w.push(18);
            write_expr(w, cond, depth + 1)?;
            write_expr(w, then_expr, depth + 1)?;
            write_expr(w, else_expr, depth + 1)?;
        }
        ExprKind::Slice {
            object,
            start,
            end,
            step,
        } => {
            w.push(19);
            write_expr(w, object, depth + 1)?;
            write_opt_expr_at(w, start.as_deref(), depth + 1)?;
            write_opt_expr_at(w, end.as_deref(), depth + 1)?;
            write_opt_expr_at(w, step.as_deref(), depth + 1)?;
        }
        _ => {
            return Err(crate::error::RuntimeError::msg(
                "uncacheable expression in bytecode: only type annotations and simple defaults are supported",
            ));
        }
    }
    Ok(())
}

fn write_opt_expr_at(w: &mut Vec<u8>, expr: Option<&Expr>, depth: usize) -> Result<()> {
    match expr {
        None => {
            w.push(0);
            Ok(())
        }
        Some(expr) => {
            w.push(1);
            write_expr(w, expr, depth)
        }
    }
}

fn write_expr_vec(w: &mut Vec<u8>, items: &[Expr], depth: usize) -> Result<()> {
    write_u32(w, items.len() as u32);
    for item in items {
        write_expr(w, item, depth)?;
    }
    Ok(())
}

fn read_opt_expr_at(r: &mut Cursor<&[u8]>, depth: usize) -> Result<Option<Expr>> {
    match read_u8(r)? {
        0 => Ok(None),
        1 => Ok(Some(read_expr(r, depth)?)),
        _ => Err(crate::RuntimeError::msg("invalid optional expression flag")),
    }
}

fn read_expr_vec(r: &mut Cursor<&[u8]>, depth: usize) -> Result<Vec<Expr>> {
    let n = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(read_expr(r, depth)?);
    }
    Ok(out)
}

fn read_expr(r: &mut Cursor<&[u8]>, depth: usize) -> Result<Expr> {
    if depth > MAX_VALUE_DEPTH {
        return Err(crate::RuntimeError::msg(
            "cached expression nesting is too deep",
        ));
    }
    let line = read_u32(r)? as usize;
    let column = read_u32(r)? as usize;
    let kind = match read_u8(r)? {
        1 => ExprKind::Number(read_str(r)?),
        2 => ExprKind::String(read_str(r)?),
        3 => ExprKind::Bool(read_u8(r)? != 0),
        4 => ExprKind::None,
        5 => ExprKind::Var(read_str(r)?),
        6 => ExprKind::Placeholder,
        7 => ExprKind::Unary {
            op: match read_u8(r)? {
                1 => UnaryOp::Neg,
                2 => UnaryOp::Not,
                3 => UnaryOp::TruthyNot,
                4 => UnaryOp::Invert,
                _ => return Err(crate::RuntimeError::msg("invalid unary operator tag")),
            },
            operand: Box::new(read_expr(r, depth + 1)?),
        },
        8 => ExprKind::Binary {
            op: read_binary_op(r)?,
            left: Box::new(read_expr(r, depth + 1)?),
            right: Box::new(read_expr(r, depth + 1)?),
        },
        9 => ExprKind::Member {
            object: Box::new(read_expr(r, depth + 1)?),
            field: read_str(r)?,
        },
        10 => ExprKind::Index {
            object: Box::new(read_expr(r, depth + 1)?),
            index: Box::new(read_expr(r, depth + 1)?),
        },
        11 => ExprKind::List(read_expr_vec(r, depth + 1)?),
        12 => ExprKind::Tuple(read_expr_vec(r, depth + 1)?),
        13 => {
            let n = read_counted_len(r, MAX_CACHE_ITEMS)?;
            let mut pairs = Vec::with_capacity(n);
            for _ in 0..n {
                pairs.push((read_expr(r, depth + 1)?, read_expr(r, depth + 1)?));
            }
            ExprKind::Dict(pairs)
        }
        14 => ExprKind::Set(read_expr_vec(r, depth + 1)?),
        15 => {
            let n = read_counted_len(r, MAX_CACHE_BLOB)?;
            let mut bytes = vec![0u8; n];
            r.read_exact(&mut bytes)
                .map_err(|_| crate::RuntimeError::msg("truncated bytes expression"))?;
            ExprKind::Bytes(bytes)
        }
        16 => {
            let callee = Box::new(read_expr(r, depth + 1)?);
            let n = read_counted_len(r, MAX_CACHE_ITEMS)?;
            let mut args = Vec::with_capacity(n);
            for _ in 0..n {
                args.push(crate::ast::CallArg {
                    name: read_opt_str(r)?,
                    is_splat: read_u8(r)? != 0,
                    is_kwsplat: read_u8(r)? != 0,
                    value: read_expr(r, depth + 1)?,
                });
            }
            ExprKind::Call { callee, args }
        }
        17 => ExprKind::TypeConvert {
            type_expr: Box::new(read_expr(r, depth + 1)?),
            value: Box::new(read_expr(r, depth + 1)?),
        },
        18 => ExprKind::IfThenElse {
            cond: Box::new(read_expr(r, depth + 1)?),
            then_expr: Box::new(read_expr(r, depth + 1)?),
            else_expr: Box::new(read_expr(r, depth + 1)?),
        },
        19 => ExprKind::Slice {
            object: Box::new(read_expr(r, depth + 1)?),
            start: read_opt_expr_at(r, depth + 1)?.map(Box::new),
            end: read_opt_expr_at(r, depth + 1)?.map(Box::new),
            step: read_opt_expr_at(r, depth + 1)?.map(Box::new),
        },
        tag => {
            return Err(crate::error::RuntimeError::msg(format!(
                "bad cached expression tag {tag}"
            )));
        }
    };
    Ok(Expr::new(SourceLoc::new(line, column), kind))
}

fn binary_op_tag(op: BinaryOp) -> u8 {
    match op {
        BinaryOp::Add => 1,
        BinaryOp::Sub => 2,
        BinaryOp::Mul => 3,
        BinaryOp::Div => 4,
        BinaryOp::Mod => 5,
        BinaryOp::Pow => 6,
        BinaryOp::BitAnd => 7,
        BinaryOp::BitOr => 8,
        BinaryOp::BitXor => 9,
        BinaryOp::LShift => 10,
        BinaryOp::RShift => 11,
        BinaryOp::Eq => 12,
        BinaryOp::Ne => 13,
        BinaryOp::Lt => 14,
        BinaryOp::Le => 15,
        BinaryOp::Gt => 16,
        BinaryOp::Ge => 17,
        BinaryOp::In => 18,
        BinaryOp::Is => 19,
        BinaryOp::IsNot => 20,
        BinaryOp::And => 21,
        BinaryOp::Or => 22,
    }
}

fn read_binary_op(r: &mut Cursor<&[u8]>) -> Result<BinaryOp> {
    Ok(match read_u8(r)? {
        1 => BinaryOp::Add,
        2 => BinaryOp::Sub,
        3 => BinaryOp::Mul,
        4 => BinaryOp::Div,
        5 => BinaryOp::Mod,
        6 => BinaryOp::Pow,
        7 => BinaryOp::BitAnd,
        8 => BinaryOp::BitOr,
        9 => BinaryOp::BitXor,
        10 => BinaryOp::LShift,
        11 => BinaryOp::RShift,
        12 => BinaryOp::Eq,
        13 => BinaryOp::Ne,
        14 => BinaryOp::Lt,
        15 => BinaryOp::Le,
        16 => BinaryOp::Gt,
        17 => BinaryOp::Ge,
        18 => BinaryOp::In,
        19 => BinaryOp::Is,
        20 => BinaryOp::IsNot,
        21 => BinaryOp::And,
        22 => BinaryOp::Or,
        _ => return Err(crate::RuntimeError::msg("invalid binary operator tag")),
    })
}

fn write_hot(w: &mut Vec<u8>, hot: &HotCode) -> Result<()> {
    write_u32(w, hot.ops.len() as u32);
    w.extend_from_slice(&hot.ops);
    write_u32(w, hot.args.len() as u32);
    for a in hot.args.iter() {
        w.extend_from_slice(&a.to_le_bytes());
    }
    Ok(())
}

fn read_hot(r: &mut Cursor<&[u8]>) -> Result<HotCode> {
    let n = read_counted_len(r, MAX_CACHE_BLOB)?;
    let mut ops = vec![0u8; n];
    r.read_exact(&mut ops)
        .map_err(|_| crate::error::RuntimeError::msg("truncated hot ops"))?;
    let m = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut args = Vec::with_capacity(m);
    for _ in 0..m {
        args.push(read_i64(r)?);
    }
    Ok(HotCode {
        ops: ops.into(),
        args: args.into(),
    })
}

fn write_ins_slice(w: &mut Vec<u8>, code: &[Instruction]) -> Result<()> {
    write_u32(w, code.len() as u32);
    for ins in code {
        encode_ins(w, ins)?;
    }
    Ok(())
}

fn read_ins_vec(r: &mut Cursor<&[u8]>) -> Result<Vec<Instruction>> {
    let n = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(decode_ins(r)?);
    }
    Ok(out)
}

fn encode_value(w: &mut Vec<u8>, v: &Value) -> Result<()> {
    encode_value_at_depth(w, v, 0)
}

fn encode_value_at_depth(w: &mut Vec<u8>, v: &Value, depth: usize) -> Result<()> {
    if depth > MAX_VALUE_DEPTH {
        return Err(crate::error::RuntimeError::msg(
            "cached constant nesting is too deep",
        ));
    }
    match v {
        Value::None => w.push(0),
        Value::Bool(b) => {
            w.push(1);
            w.push(u8::from(*b));
        }
        Value::Num(Num::Small(n)) => {
            w.push(2);
            w.extend_from_slice(&n.to_le_bytes());
        }
        Value::Text(s) => {
            w.push(3);
            write_str(w, s);
        }
        Value::TypeRef(s) => {
            w.push(4);
            write_str(w, s);
        }
        Value::Bytes(b) => {
            w.push(5);
            write_u32(w, b.len() as u32);
            w.extend_from_slice(b);
        }
        Value::Function(f) => {
            w.push(6);
            write_func(w, &f.name, f)?;
        }
        Value::Macro(m) => {
            w.push(13);
            write_macro(w, m)?;
        }
        Value::GenericFunction(_) => {
            return Err(crate::error::RuntimeError::msg(
                "uncacheable constant value: generic function",
            ));
        }
        Value::Num(n) => {
            w.push(7);
            let text = n.to_string();
            Num::check_serialized_text(&text).map_err(crate::RuntimeError::msg)?;
            write_str(w, &text);
        }
        Value::Sized(number) => {
            w.push(12);
            let (tag, bits) = number.storage_bits();
            w.push(tag);
            w.extend_from_slice(&bits.to_le_bytes());
        }
        Value::Tuple(items) => {
            w.push(8);
            write_u32(w, items.len() as u32);
            for item in items.iter() {
                encode_value_at_depth(w, item, depth + 1)?;
            }
        }
        Value::Frozen(frozen) => match frozen.as_ref() {
            FrozenValue::List(items) => {
                w.push(9);
                write_u32(w, items.len() as u32);
                for item in items.iter() {
                    encode_value_at_depth(w, item, depth + 1)?;
                }
            }
            FrozenValue::Dict(items) => {
                w.push(10);
                write_u32(w, items.len() as u32);
                for (key, value) in items.iter() {
                    encode_value_at_depth(w, &value_key_to_value(key), depth + 1)?;
                    encode_value_at_depth(w, value, depth + 1)?;
                }
            }
            FrozenValue::Set(items) => {
                w.push(11);
                write_u32(w, items.len() as u32);
                for key in items.iter() {
                    encode_value_at_depth(w, &value_key_to_value(key), depth + 1)?;
                }
            }
        },
        other => {
            return Err(crate::error::RuntimeError::msg(format!(
                "uncacheable constant value: {}",
                other.type_name()
            )));
        }
    }
    Ok(())
}

fn decode_value(r: &mut Cursor<&[u8]>) -> Result<Value> {
    decode_value_at_depth(r, 0)
}

fn decode_value_at_depth(r: &mut Cursor<&[u8]>, depth: usize) -> Result<Value> {
    if depth > MAX_VALUE_DEPTH {
        return Err(crate::error::RuntimeError::msg(
            "cached constant nesting is too deep",
        ));
    }
    match read_u8(r)? {
        0 => Ok(Value::None),
        1 => Ok(Value::Bool(read_u8(r)? != 0)),
        2 => Ok(Value::Num(Num::Small(read_i64(r)?))),
        3 => Ok(Value::Text(read_str(r)?)),
        4 => Ok(Value::TypeRef(read_str(r)?)),
        5 => {
            let n = read_counted_len(r, MAX_CACHE_BLOB)?;
            let mut b = vec![0u8; n];
            r.read_exact(&mut b)
                .map_err(|_| crate::error::RuntimeError::msg("truncated bytes const"))?;
            Ok(Value::Bytes(Arc::new(b)))
        }
        6 => {
            let (_name, f) = read_func(r)?;
            Ok(Value::Function(Arc::new(f)))
        }
        7 => Ok(Value::Num(
            Num::from_serialized_text(&read_str(r)?).map_err(crate::RuntimeError::msg)?,
        )),
        12 => {
            let tag = read_u8(r)?;
            let bits = read_i64(r)? as u64;
            Ok(Value::Sized(crate::sized::SizedNum::from_storage_bits(
                tag, bits,
            )?))
        }
        13 => Ok(Value::Macro(Arc::new(read_macro(r)?))),
        8 => {
            let len = read_counted_len(r, MAX_CACHE_ITEMS)?;
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                items.push(decode_value_at_depth(r, depth + 1)?);
            }
            Ok(Value::Tuple(Arc::from(items.into_boxed_slice())))
        }
        9 => {
            let len = read_counted_len(r, MAX_CACHE_ITEMS)?;
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                items.push(decode_value_at_depth(r, depth + 1)?);
            }
            Ok(Value::Frozen(Arc::new(FrozenValue::List(items.into()))))
        }
        10 => {
            let len = read_counted_len(r, MAX_CACHE_ITEMS)?;
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                let key = ValueKey::from_value(&decode_value_at_depth(r, depth + 1)?)?;
                let value = decode_value_at_depth(r, depth + 1)?;
                items.push((key, value));
            }
            Ok(Value::Frozen(Arc::new(FrozenValue::Dict(items.into()))))
        }
        11 => {
            let len = read_counted_len(r, MAX_CACHE_ITEMS)?;
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                items.push(ValueKey::from_value(&decode_value_at_depth(r, depth + 1)?)?);
            }
            Ok(Value::Frozen(Arc::new(FrozenValue::Set(items.into()))))
        }
        _ => Err(crate::error::RuntimeError::msg("bad cached value tag")),
    }
}

fn encode_ins(w: &mut Vec<u8>, ins: &Instruction) -> Result<()> {
    use Instruction::*;
    let unit = |w: &mut Vec<u8>, t: u8| w.push(t);
    match ins {
        Push(v) => {
            w.push(1);
            encode_value(w, v)?;
        }
        PushSmall(n) => {
            w.push(2);
            w.extend_from_slice(&n.to_le_bytes());
        }
        Pop => unit(w, 3),
        Add => unit(w, 4),
        AddNumNum => unit(w, 5),
        AddTextText => unit(w, 6),
        AddListList => unit(w, 7),
        Sub => unit(w, 8),
        SubNumNum => unit(w, 9),
        Mul => unit(w, 10),
        MulNumNum => unit(w, 11),
        Div => unit(w, 12),
        DivNumNum => unit(w, 13),
        Mod => unit(w, 14),
        ModNumNum => unit(w, 15),
        Pow => unit(w, 16),
        PowNumNum => unit(w, 17),
        BitAnd => unit(w, 18),
        BitOr => unit(w, 19),
        BitXor => unit(w, 20),
        LShift => unit(w, 21),
        RShift => unit(w, 22),
        Neg => unit(w, 23),
        Invert => unit(w, 24),
        Not => unit(w, 25),
        TruthyNot => unit(w, 26),
        And => unit(w, 27),
        Or => unit(w, 28),
        Eq => unit(w, 29),
        EqNumNum => unit(w, 30),
        Ne => unit(w, 31),
        NeNumNum => unit(w, 32),
        Lt => unit(w, 33),
        LtNumNum => unit(w, 34),
        Le => unit(w, 35),
        LeNumNum => unit(w, 36),
        Gt => unit(w, 37),
        GtNumNum => unit(w, 38),
        Ge => unit(w, 39),
        GeNumNum => unit(w, 40),
        In => unit(w, 41),
        Is => unit(w, 42),
        IsNot => unit(w, 43),
        Load(s) => {
            w.push(44);
            write_str(w, s);
        }
        LoadGlobal(i) => {
            w.push(45);
            write_u32(w, *i as u32);
        }
        LoadMacro(name) => {
            w.push(131);
            write_str(w, name);
        }
        MacroCall { argc } => {
            w.push(132);
            write_u32(w, *argc as u32);
        }
        Store(s) => {
            w.push(46);
            write_str(w, s);
        }
        StoreGlobal(i) => {
            w.push(47);
            write_u32(w, *i as u32);
        }
        NewVar { name, is_const } => {
            w.push(48);
            write_str(w, name);
            w.push(u8::from(*is_const));
        }
        NewVarOrLoad(s) => {
            w.push(49);
            write_str(w, s);
        }
        LoadFast(i) => {
            w.push(50);
            write_u32(w, *i as u32);
        }
        StoreFast(i) => {
            w.push(51);
            write_u32(w, *i as u32);
        }
        LoadFastSubImm { slot, imm } => {
            w.push(52);
            write_u32(w, *slot as u32);
            w.extend_from_slice(&imm.to_le_bytes());
        }
        LoadFastLeImm { slot, imm } => {
            w.push(53);
            write_u32(w, *slot as u32);
            w.extend_from_slice(&imm.to_le_bytes());
        }
        LoadFastLtImm { slot, imm } => {
            w.push(123);
            write_u32(w, *slot as u32);
            w.extend_from_slice(&imm.to_le_bytes());
        }
        LoadFastGtImm { slot, imm } => {
            w.push(124);
            write_u32(w, *slot as u32);
            w.extend_from_slice(&imm.to_le_bytes());
        }
        LoadFastEqImm { slot, imm } => {
            w.push(125);
            write_u32(w, *slot as u32);
            w.extend_from_slice(&imm.to_le_bytes());
        }
        LoadFastAddImmStore { slot, imm } => {
            w.push(126);
            write_u32(w, *slot as u32);
            w.extend_from_slice(&imm.to_le_bytes());
        }
        LoadFastAddStore { dst, src } => {
            w.push(129);
            write_u32(w, *dst as u32);
            write_u32(w, *src as u32);
        }
        LoadFastSqrGt { sqr_slot, rhs_slot } => {
            w.push(127);
            write_u32(w, *sqr_slot as u32);
            write_u32(w, *rhs_slot as u32);
        }
        LoadFastModEq0 { lhs_slot, rhs_slot } => {
            w.push(128);
            write_u32(w, *lhs_slot as u32);
            write_u32(w, *rhs_slot as u32);
        }
        BindFast {
            slot,
            name,
            is_const,
        } => {
            w.push(54);
            write_u32(w, *slot as u32);
            write_str(w, name);
            w.push(u8::from(*is_const));
        }
        EnterScope => unit(w, 55),
        LeaveScope => unit(w, 56),
        Label(i) => {
            w.push(57);
            write_u32(w, *i as u32);
        }
        Goto(i) => {
            w.push(58);
            write_u32(w, *i as u32);
        }
        GotoIf(i) => {
            w.push(59);
            write_u32(w, *i as u32);
        }
        GotoIfNot(i) => {
            w.push(60);
            write_u32(w, *i as u32);
        }
        LoopCountdown(i) => {
            w.push(61);
            write_u32(w, *i as u32);
        }
        Call { argc } => {
            w.push(62);
            write_u32(w, *argc as u32);
        }
        CallGlobal { global_idx, argc } => {
            w.push(63);
            write_u32(w, *global_idx as u32);
            write_u32(w, *argc as u32);
        }
        CallSelf { argc } => {
            w.push(64);
            write_u32(w, *argc as u32);
        }
        CallList => unit(w, 65),
        CallEx => unit(w, 66),
        ListAppend => unit(w, 67),
        ListExtend => unit(w, 68),
        DictSet => unit(w, 69),
        SetAdd => unit(w, 70),
        Ret => unit(w, 71),
        RetFast(i) => {
            w.push(72);
            write_u32(w, *i as u32);
        }
        RetLeave => unit(w, 73),
        VecNew(i) => {
            w.push(74);
            write_u32(w, *i as u32);
        }
        DictNew(i) => {
            w.push(75);
            write_u32(w, *i as u32);
        }
        SetNew(i) => {
            w.push(76);
            write_u32(w, *i as u32);
        }
        TupleNew(i) => {
            w.push(77);
            write_u32(w, *i as u32);
        }
        Index => unit(w, 78),
        IndexSet => unit(w, 79),
        SliceGet => unit(w, 80),
        SliceSet => unit(w, 81),
        DelIndex => unit(w, 82),
        DelName(s) => {
            w.push(83);
            write_str(w, s);
        }
        DelAttr(s) => {
            w.push(84);
            write_str(w, s);
        }
        GetAttr(s) => {
            w.push(85);
            write_str(w, s);
        }
        StructNew { name, argc } => {
            w.push(133);
            write_str(w, name);
            write_u32(w, *argc as u32);
        }
        VariantNew { name } => {
            w.push(134);
            write_str(w, name);
        }
        SetField(s) => {
            w.push(86);
            write_str(w, s);
        }
        IterNew => unit(w, 87),
        IterNext => unit(w, 88),
        IterEnd => unit(w, 89),
        Throw => unit(w, 90),
        PushExc => unit(w, 92),
        EnterTry {
            catch_label,
            else_label,
            end_label,
        } => {
            w.push(93);
            write_u32(w, *catch_label as u32);
            write_u32(w, *else_label as u32);
            write_u32(w, *end_label as u32);
        }
        EndTry => unit(w, 94),
        PopTry => unit(w, 95),
        ExcMatch(s) => {
            w.push(96);
            write_str(w, s);
        }
        IsList => unit(w, 97),
        ListLen => unit(w, 98),
        IsInstance(s) => {
            w.push(99);
            write_str(w, s);
        }
        MatchEq => unit(w, 100),
        UnpackExact(i) => {
            w.push(101);
            write_u32(w, *i as u32);
        }
        UnpackRest { before, after } => {
            w.push(102);
            write_u32(w, *before as u32);
            write_u32(w, *after as u32);
        }
        Rethrow => unit(w, 103),
        TypeCheck => unit(w, 104),
        ResolveFuncTypes => unit(w, 105),
        FindMod(parts) => {
            w.push(106);
            write_strs(w, parts);
        }
        FindModFile(s) => {
            w.push(107);
            write_str(w, s);
        }
        RegisterExport(s) => {
            w.push(108);
            write_str(w, s);
        }
        GoCall(i) => {
            w.push(109);
            write_u32(w, *i as u32);
        }
        GoValue => unit(w, 110),
        GoCallEx => unit(w, 130),
        Await => unit(w, 111),
        Suspend => unit(w, 112),
        Yield => unit(w, 113),
        YieldFrom => unit(w, 114),
        SelectTryRecv => unit(w, 115),
        SelectTrySend => unit(w, 116),
        SelectPollTask => unit(w, 117),
        MakeDeadline => unit(w, 118),
        SelectPollDeadline => unit(w, 119),
        SelectIdle(i) => {
            w.push(120);
            write_u32(w, *i as u32);
        }
        SelectBegin(i) => {
            w.push(121);
            write_u32(w, *i as u32);
        }
        SelectNextIndex => unit(w, 122),
    }
    Ok(())
}

fn decode_ins(r: &mut Cursor<&[u8]>) -> Result<Instruction> {
    use Instruction::*;
    Ok(match read_u8(r)? {
        1 => Push(decode_value(r)?),
        2 => PushSmall(read_i64(r)?),
        3 => Pop,
        4 => Add,
        5 => AddNumNum,
        6 => AddTextText,
        7 => AddListList,
        8 => Sub,
        9 => SubNumNum,
        10 => Mul,
        11 => MulNumNum,
        12 => Div,
        13 => DivNumNum,
        14 => Mod,
        15 => ModNumNum,
        16 => Pow,
        17 => PowNumNum,
        18 => BitAnd,
        19 => BitOr,
        20 => BitXor,
        21 => LShift,
        22 => RShift,
        23 => Neg,
        24 => Invert,
        25 => Not,
        26 => TruthyNot,
        27 => And,
        28 => Or,
        29 => Eq,
        30 => EqNumNum,
        31 => Ne,
        32 => NeNumNum,
        33 => Lt,
        34 => LtNumNum,
        35 => Le,
        36 => LeNumNum,
        37 => Gt,
        38 => GtNumNum,
        39 => Ge,
        40 => GeNumNum,
        41 => In,
        42 => Is,
        43 => IsNot,
        44 => Load(read_str(r)?),
        45 => LoadGlobal(read_u32(r)? as usize),
        46 => Store(read_str(r)?),
        47 => StoreGlobal(read_u32(r)? as usize),
        48 => NewVar {
            name: read_str(r)?,
            is_const: read_u8(r)? != 0,
        },
        49 => NewVarOrLoad(read_str(r)?),
        50 => LoadFast(read_u32(r)? as usize),
        51 => StoreFast(read_u32(r)? as usize),
        52 => LoadFastSubImm {
            slot: read_u32(r)? as usize,
            imm: read_i64(r)?,
        },
        53 => LoadFastLeImm {
            slot: read_u32(r)? as usize,
            imm: read_i64(r)?,
        },
        123 => LoadFastLtImm {
            slot: read_u32(r)? as usize,
            imm: read_i64(r)?,
        },
        124 => LoadFastGtImm {
            slot: read_u32(r)? as usize,
            imm: read_i64(r)?,
        },
        125 => LoadFastEqImm {
            slot: read_u32(r)? as usize,
            imm: read_i64(r)?,
        },
        126 => LoadFastAddImmStore {
            slot: read_u32(r)? as usize,
            imm: read_i64(r)?,
        },
        129 => LoadFastAddStore {
            dst: read_u32(r)? as usize,
            src: read_u32(r)? as usize,
        },
        127 => LoadFastSqrGt {
            sqr_slot: read_u32(r)? as usize,
            rhs_slot: read_u32(r)? as usize,
        },
        128 => LoadFastModEq0 {
            lhs_slot: read_u32(r)? as usize,
            rhs_slot: read_u32(r)? as usize,
        },
        54 => BindFast {
            slot: read_u32(r)? as usize,
            name: read_str(r)?,
            is_const: read_u8(r)? != 0,
        },
        55 => EnterScope,
        56 => LeaveScope,
        57 => Label(read_u32(r)? as usize),
        58 => Goto(read_u32(r)? as usize),
        59 => GotoIf(read_u32(r)? as usize),
        60 => GotoIfNot(read_u32(r)? as usize),
        61 => LoopCountdown(read_u32(r)? as usize),
        62 => Call {
            argc: read_u32(r)? as usize,
        },
        63 => CallGlobal {
            global_idx: read_u32(r)? as usize,
            argc: read_u32(r)? as usize,
        },
        64 => CallSelf {
            argc: read_u32(r)? as usize,
        },
        65 => CallList,
        66 => CallEx,
        67 => ListAppend,
        68 => ListExtend,
        69 => DictSet,
        70 => SetAdd,
        71 => Ret,
        72 => RetFast(read_u32(r)? as usize),
        73 => RetLeave,
        74 => VecNew(read_u32(r)? as usize),
        75 => DictNew(read_u32(r)? as usize),
        76 => SetNew(read_u32(r)? as usize),
        77 => TupleNew(read_u32(r)? as usize),
        78 => Index,
        79 => IndexSet,
        80 => SliceGet,
        81 => SliceSet,
        82 => DelIndex,
        83 => DelName(read_str(r)?),
        84 => DelAttr(read_str(r)?),
        85 => GetAttr(read_str(r)?),
        86 => SetField(read_str(r)?),
        87 => IterNew,
        88 => IterNext,
        89 => IterEnd,
        90 => Throw,
        92 => PushExc,
        93 => EnterTry {
            catch_label: read_u32(r)? as usize,
            else_label: read_u32(r)? as usize,
            end_label: read_u32(r)? as usize,
        },
        94 => EndTry,
        95 => PopTry,
        96 => ExcMatch(read_str(r)?),
        97 => IsList,
        98 => ListLen,
        99 => IsInstance(read_str(r)?),
        100 => MatchEq,
        101 => UnpackExact(read_u32(r)? as usize),
        102 => UnpackRest {
            before: read_u32(r)? as usize,
            after: read_u32(r)? as usize,
        },
        103 => Rethrow,
        104 => TypeCheck,
        105 => ResolveFuncTypes,
        106 => FindMod(read_strs(r)?),
        107 => FindModFile(read_str(r)?),
        108 => RegisterExport(read_str(r)?),
        109 => GoCall(read_u32(r)? as usize),
        110 => GoValue,
        130 => GoCallEx,
        111 => Await,
        112 => Suspend,
        113 => Yield,
        114 => YieldFrom,
        115 => SelectTryRecv,
        116 => SelectTrySend,
        117 => SelectPollTask,
        118 => MakeDeadline,
        119 => SelectPollDeadline,
        120 => SelectIdle(read_u32(r)? as usize),
        121 => SelectBegin(read_u32(r)? as usize),
        122 => SelectNextIndex,
        131 => LoadMacro(read_str(r)?),
        132 => MacroCall {
            argc: read_u32(r)? as usize,
        },
        133 => StructNew {
            name: read_str(r)?,
            argc: read_u32(r)? as usize,
        },
        134 => VariantNew { name: read_str(r)? },
        t => {
            return Err(crate::error::RuntimeError::msg(format!(
                "bad cached instruction tag {t}"
            )));
        }
    })
}

fn write_u32(w: &mut Vec<u8>, n: u32) {
    w.extend_from_slice(&n.to_le_bytes());
}
fn write_str(w: &mut Vec<u8>, s: &str) {
    write_u32(w, s.len() as u32);
    w.extend_from_slice(s.as_bytes());
}
fn write_strs(w: &mut Vec<u8>, ss: &[String]) {
    write_u32(w, ss.len() as u32);
    for s in ss {
        write_str(w, s);
    }
}
fn write_usizes(w: &mut Vec<u8>, xs: &[usize]) {
    write_u32(w, xs.len() as u32);
    for x in xs {
        write_u32(w, *x as u32);
    }
}
fn write_opt_u32(w: &mut Vec<u8>, v: Option<usize>) {
    match v {
        None => w.push(0),
        Some(n) => {
            w.push(1);
            write_u32(w, n as u32);
        }
    }
}

fn read_u8(r: &mut Cursor<&[u8]>) -> Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)
        .map_err(|_| crate::error::RuntimeError::msg("truncated cache"))?;
    Ok(b[0])
}
fn read_u16(r: &mut Cursor<&[u8]>) -> Result<u16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)
        .map_err(|_| crate::error::RuntimeError::msg("truncated cache"))?;
    Ok(u16::from_le_bytes(b))
}
fn read_u32(r: &mut Cursor<&[u8]>) -> Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)
        .map_err(|_| crate::error::RuntimeError::msg("truncated cache"))?;
    Ok(u32::from_le_bytes(b))
}
fn read_i64(r: &mut Cursor<&[u8]>) -> Result<i64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)
        .map_err(|_| crate::error::RuntimeError::msg("truncated cache"))?;
    Ok(i64::from_le_bytes(b))
}
fn remaining_bytes(r: &Cursor<&[u8]>) -> u64 {
    (r.get_ref().len() as u64).saturating_sub(r.position())
}

fn read_counted_len(r: &mut Cursor<&[u8]>, max: u32) -> Result<usize> {
    let n = read_u32(r)?;
    if n > max || u64::from(n) > remaining_bytes(r) {
        return Err(crate::error::RuntimeError::msg(
            "bytecode cache blob too large",
        ));
    }
    Ok(n as usize)
}

fn read_str(r: &mut Cursor<&[u8]>) -> Result<String> {
    let n = read_counted_len(r, MAX_CACHE_BLOB)?;
    let mut b = vec![0u8; n];
    r.read_exact(&mut b)
        .map_err(|_| crate::error::RuntimeError::msg("truncated string"))?;
    String::from_utf8(b).map_err(|_| crate::error::RuntimeError::msg("cached string not utf-8"))
}
fn read_strs(r: &mut Cursor<&[u8]>) -> Result<Vec<String>> {
    let n = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(read_str(r)?);
    }
    Ok(out)
}
fn read_usizes(r: &mut Cursor<&[u8]>) -> Result<Vec<usize>> {
    let n = read_counted_len(r, MAX_CACHE_ITEMS)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(read_u32(r)? as usize);
    }
    Ok(out)
}
fn read_opt_u32(r: &mut Cursor<&[u8]>) -> Result<Option<usize>> {
    Ok(if read_u8(r)? == 0 {
        None
    } else {
        Some(read_u32(r)? as usize)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::Vm;

    #[test]
    fn stale_mismatched_line_map_is_rejected() {
        // 旧编译器给被删除的 Label 也写位置信息，line_map 会长于 code。
        // 这类缓存必须失效重编译，否则诊断行号会整体滞后一格。
        let mut prog = CompiledProgram::new();
        prog.code.push(Instruction::Ret);
        prog.hot = HotCode::encode(&prog.code);
        prog.line_map = vec![1, 2];
        prog.column_map = vec![1];
        let bytes = encode(&prog).expect("encode");
        let err = decode(&bytes).err().expect("mismatch rejected");
        assert!(
            err.message().contains("length mismatch"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn function_level_mismatched_maps_are_rejected() {
        // 函数级 line_map/column_map 同样必须与函数体指令数一致；
        // 旧编译器写出的错位函数缓存在函数体内报错时行号仍是错的。
        let mut bytes = Vec::new();
        write_str(&mut bytes, "f");
        bytes.extend_from_slice(&[0, 0, 0]); // flags, cancellation, display
        for _ in 0..4 {
            write_u32(&mut bytes, 0);
        }
        bytes.extend_from_slice(&0u16.to_le_bytes()); // hot_call_argc
        write_u32(&mut bytes, 0); // params
        let body = vec![Instruction::Ret];
        let hot = HotCode::encode(&body);
        write_u32(&mut bytes, hot.ops.len() as u32);
        bytes.extend_from_slice(&hot.ops);
        write_u32(&mut bytes, hot.args.len() as u32);
        for a in hot.args.iter() {
            bytes.extend_from_slice(&a.to_le_bytes());
        }
        write_ins_slice(&mut bytes, &body).expect("write body");
        write_usizes(&mut bytes, &[1, 2]); // line_map 比指令数长
        write_usizes(&mut bytes, &[1]);
        let error = read_func(&mut Cursor::new(&bytes))
            .err()
            .expect("function-level mismatch rejected");
        assert!(error.message().contains("length mismatch"), "{error}");
    }

    #[test]
    fn nested_function_decoder_has_a_shared_depth_limit() {
        let mut bytes = Vec::new();
        for _ in 0..130 {
            write_str(&mut bytes, "f");
            bytes.extend_from_slice(&[0, 0, 0]); // flags, cancellation, display
            for _ in 0..4 {
                write_u32(&mut bytes, 0);
            }
            bytes.extend_from_slice(&0u16.to_le_bytes());
            for _ in 0..3 {
                write_u32(&mut bytes, 0);
            } // params, hot ops, hot args
            write_u32(&mut bytes, 1);
            bytes.extend_from_slice(&[1, 6]); // Push(Function(...))
        }
        let error = read_func(&mut Cursor::new(&bytes))
            .err()
            .expect("nested functions rejected");
        assert!(error.message().contains("nesting"), "{error}");
    }

    #[test]
    fn key_changes_with_source_and_version() {
        let a = key("0.2.0", "a.tive", "1+1", "");
        let b = key("0.2.0", "a.tive", "1+2", "");
        let c = key("0.2.1", "a.tive", "1+1", "");
        assert_ne!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn special_files_skip_cache() {
        assert!(!should_use("<repl>"));
        assert!(!should_use("<script>"));
        assert!(!should_use("<test>"));
        assert_eq!(should_use("src/main.tive"), cache_enabled());
    }

    #[test]
    fn roundtrip_simple_program() {
        let src = "func add(a, b) { a + b }\nadd(1, 2)\n";
        let prog = crate::compile(src).expect("compile");
        let bytes = encode(&prog).expect("encode");
        let back = decode(&bytes).expect("decode");
        assert_eq!(back.functions.len(), prog.functions.len());
        assert_eq!(back.code.len(), prog.code.len());
        assert_eq!(back.hot.ops.len(), prog.hot.ops.len());
        assert_eq!(back.script_frame_slots, prog.script_frame_slots);
        assert_eq!(back.script_local_to_global, prog.script_local_to_global);
        let mut vm = Vm::new();
        vm.load_program(back).expect("load");
        let v = vm.run().expect("run");
        assert_eq!(v.display_string(), "3");
    }

    #[test]
    fn roundtrip_named_and_expanded_go_calls() {
        let source = r#"
func add(x, y) { return x + y }
let a = go add(x = 40, y = 2)
let b = go add(*[40], **{"y": 2})
(await a) + (await b)
"#;
        let program = crate::compile(source).expect("compile");
        let bytes = encode(&program).expect("encode");
        let program = decode(&bytes).expect("decode");
        let mut vm = Vm::with_workers(1);
        vm.load_program(program).expect("load");
        assert_eq!(vm.run().expect("run").display_string(), "84");
    }

    #[test]
    fn decode_rebuilds_untrusted_hot_bytecode() {
        let mut prog = crate::compile("1 + 2\n").expect("compile");
        let expected = HotCode::encode(&prog.code);
        let mut forged_ops = prog.hot.ops.to_vec();
        forged_ops[0] = crate::hot_code::H_RET_FAST_IF_LT_IMM;
        prog.hot.ops = Arc::from(forged_ops);

        let bytes = encode(&prog).expect("encode forged cache fixture");
        let back = decode(&bytes).expect("decode");
        assert_eq!(back.hot.ops.as_ref(), expected.ops.as_ref());
        assert_eq!(back.hot.args.as_ref(), expected.args.as_ref());
    }

    #[test]
    fn roundtrip_script_fast_locals() {
        let src = "var sum = 0\nsum = sum + 1\nsum\n";
        let prog = crate::compile(src).expect("compile");
        assert!(prog.script_frame_slots > 0);
        let bytes = encode(&prog).expect("encode");
        let back = decode(&bytes).expect("decode");
        assert_eq!(back.script_frame_slots, prog.script_frame_slots);
        assert_eq!(back.script_local_to_global, prog.script_local_to_global);
        let mut vm = Vm::new();
        vm.load_program(back).expect("load");
        let v = vm.run().expect("run");
        assert_eq!(v.display_string(), "1");
    }

    #[test]
    fn roundtrip_folded_const_tuple_and_wide_numbers() {
        let src = r#"
const func square(x) { return x * x }
const BIG = 123456789012345678901234567890
const RATIO = 1 / 3
const RESULTS = (square(12), BIG, RATIO)
RESULTS
"#;
        let prog = crate::compile(src).expect("compile const program");
        assert!(!prog.functions.contains_key("square"));
        assert!(
            !prog
                .code
                .iter()
                .any(|ins| matches!(ins, Instruction::Call { .. }))
        );

        let dir = std::env::temp_dir().join(format!(
            "optive_const_tivc_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).expect("create cache test dir");
        let path = dir.join("const-results.tivc");
        assert!(store(&path, &prog), "folded constants must be cacheable");
        assert!(path.is_file(), "a .tivc file must be written");
        let back = load(&path).expect("load folded constants from .tivc");
        let mut vm = Vm::new();
        vm.load_program(back).expect("load");
        let value = vm.run().expect("run cached program");
        assert_eq!(
            value.display_string(),
            "(144, 123456789012345678901234567890, 1/3)"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn roundtrip_frozen_compile_time_collections() {
        let src = r#"
const DATA = [[1, 2], {"answer": 42}, {3, 5}]
DATA
"#;
        let prog = crate::compile(src).expect("compile frozen constants");
        let bytes = encode(&prog).expect("encode frozen constants");
        let back = decode(&bytes).expect("decode frozen constants");
        let mut vm = Vm::new();
        vm.load_program(back).expect("load");
        let value = vm.run().expect("run");
        assert_eq!(
            value.display_string(),
            "frozen[frozen[1, 2], frozen{\"answer\": 42}, frozenset{3, 5}]"
        );
    }

    #[test]
    fn roundtrip_struct_enum_variant_defaults_and_annotations() {
        let src = r#"
struct Point {
    let x: num
    let y = 10
}
enum Color { Red = 1 Green Blue }
variant Maybe {
    typed Some(value: num)
    Err = typed struct { value: text }
}
func add(a, b = 2) -> num {
    return a + b
}
let p = Point(1)
let m = Maybe.Some(5)
match (m) {
    case Maybe.Some(v) { add(p.x + p.y + v) - 1 }
    case Maybe.Err(_e) { 0 }
}
"#;
        let prog = crate::compile(src).expect("compile");
        assert!(!prog.struct_defs.is_empty());
        assert!(!prog.enum_defs.is_empty());
        assert!(!prog.variant_defs.is_empty());
        let bytes = encode(&prog).expect("encode definitions");
        let back = decode(&bytes).expect("decode definitions");
        assert_eq!(back.struct_defs.len(), prog.struct_defs.len());
        assert_eq!(back.enum_defs.len(), prog.enum_defs.len());
        assert_eq!(back.variant_defs.len(), prog.variant_defs.len());
        let mut vm = Vm::new();
        vm.load_program(back).expect("load");
        let value = vm.run().expect("run decoded program");
        assert_eq!(value.display_string(), "17");
    }

    #[test]
    fn roundtrip_macro_declaration() {
        let src = r#"
macro identity(tokens) {
    return std.tokens.parse(tokens)
}
1 + 2
"#;
        let prog = crate::compile(src).expect("compile macro program");
        let bytes = encode(&prog).expect("encode macro program");
        let back = decode(&bytes).expect("decode macro program");
        let mut vm = Vm::new();
        vm.load_program(back).expect("load");
        assert_eq!(vm.run().expect("run").display_string(), "3");
    }

    #[test]
    fn store_load_file_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "optive_bc_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&dir);
        let src = "1 + 2\n";
        let prog = crate::compile(src).expect("compile");
        let path = dir.join("t.tivc");
        assert!(store(&path, &prog));
        let loaded = load(&path).expect("load");
        let mut vm = Vm::new();
        vm.load_program(loaded).expect("load vm");
        assert_eq!(vm.run().expect("run").display_string(), "3");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn second_run_hits_disk_cache() {
        if !cache_enabled() {
            return;
        }
        static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "optive_bc_hit_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&dir);
        let prev = std::env::var("OPTIVE_BC_DIR").ok();
        // SAFETY: serialized by ENV; this test restores or removes the variable at the end.
        unsafe {
            std::env::set_var("OPTIVE_BC_DIR", &dir);
        }
        reset_stats();
        let src = "func add(a, b) { a + b }\nadd(2, 3)\n";
        let file = dir.join("hit.tive");
        fs::write(&file, src).unwrap();
        let file_s = file.to_str().unwrap();
        let mut vm = crate::vm::Vm::new();
        let v = crate::run_source_in_vm(&mut vm, src, file_s).expect("first run");
        assert_eq!(v.display_string(), "5");
        let (stores, hits) = stats();
        assert!(
            stores >= 1,
            "expected a store, got stores={stores} hits={hits}"
        );
        let mut vm2 = crate::vm::Vm::new();
        let v2 = crate::run_source_in_vm(&mut vm2, src, file_s).expect("second run");
        assert_eq!(v2.display_string(), "5");
        let (_stores2, hits2) = stats();
        assert!(
            hits2 > hits,
            "second run should hit cache (hits {hits} -> {hits2})"
        );
        // SAFETY: restores the previous environment value for this test.
        unsafe {
            match prev {
                Some(p) => std::env::set_var("OPTIVE_BC_DIR", p),
                None => std::env::remove_var("OPTIVE_BC_DIR"),
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
