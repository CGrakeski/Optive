//! JIT 运行时 helper 与宿主桥接的 C ABI 边界（M2）。
//!
//! helper 在 JIT 代码里以普通 native call 调用，语义是「能以内联值表示就返回
//! 结果，否则返回 [`JIT_BAIL`] 触发回退解释器」：错误、异常、挂起、精确数值
//! 提升等全部留给解释器按原字节码重新执行，保证语义单一来源。

use super::ir::RuntimeSymbol;
use super::values::{JIT_BAIL, JitCtx, jitval_to_value, value_to_jitval};
use crate::runtime::vm::Vm;

/// helper 导出符号名。
pub const SYM_RT_BINARY: &str = "optive_jit_rt_binary";
/// helper 导出符号名。
pub const SYM_RT_UNARY: &str = "optive_jit_rt_unary";
/// helper 导出符号名。
pub const SYM_SAFEPOINT: &str = "optive_jit_safepoint";
/// 全局读取 helper：`(ctx, idx) -> JitVal | JIT_BAIL`。
pub const SYM_RT_LOAD_GLOBAL: &str = "optive_jit_rt_load_global";
/// 全局写入 helper：`(ctx, idx, val) -> 0 成功 | 1 回退`。
pub const SYM_RT_STORE_GLOBAL: &str = "optive_jit_rt_store_global";
/// 调用点 IC 慢路径解析：`(ctx, site, global_idx, argc) -> *const JitCallTarget | 0`。
pub const SYM_RT_RESOLVE_CALL: &str = "optive_jit_rt_resolve_call";

/// 二元运算 helper：`(ctx, sym, a, b) -> JitVal | JIT_BAIL`。
///
/// # Safety
/// `ctx` 必须是宿主在本次 JIT 调用期间提供的有效 `JitCtx` 指针。
pub unsafe extern "C" fn jit_rt_binary(ctx: *mut JitCtx, op: u64, a: u64, b: u64) -> u64 {
    let Some(ctx) = (unsafe { ctx.as_ref() }) else {
        return JIT_BAIL;
    };
    if ctx.vm.is_null() {
        return JIT_BAIL;
    }
    let Some(symbol) = RuntimeSymbol::from_u64(op) else {
        return JIT_BAIL;
    };
    if symbol.is_unary() {
        return JIT_BAIL;
    }
    let (Some(av), Some(bv)) = (jitval_to_value(a), jitval_to_value(b)) else {
        return JIT_BAIL;
    };
    // SAFETY: 宿主保证 `vm` 在一次 JIT 调用期间有效；helper 不回调 JIT，
    // 且宿主在 native 调用期间不访问 `&mut Vm` 的其它引用。
    let vm = unsafe { &mut *(ctx.vm as *mut Vm) };
    match vm.jit_binary_op(symbol, av, bv) {
        Ok(value) => value_to_jitval(&value).unwrap_or(JIT_BAIL),
        Err(_) => JIT_BAIL,
    }
}

/// 一元运算 helper：`(ctx, sym, a) -> JitVal | JIT_BAIL`。
///
/// # Safety
/// `ctx` 必须是宿主在本次 JIT 调用期间提供的有效 `JitCtx` 指针。
pub unsafe extern "C" fn jit_rt_unary(ctx: *mut JitCtx, op: u64, a: u64) -> u64 {
    let Some(ctx) = (unsafe { ctx.as_ref() }) else {
        return JIT_BAIL;
    };
    if ctx.vm.is_null() {
        return JIT_BAIL;
    }
    let Some(symbol) = RuntimeSymbol::from_u64(op) else {
        return JIT_BAIL;
    };
    if !symbol.is_unary() {
        return JIT_BAIL;
    }
    let Some(av) = jitval_to_value(a) else {
        return JIT_BAIL;
    };
    // SAFETY: 同 [`jit_rt_binary`]。
    let vm = unsafe { &mut *(ctx.vm as *mut Vm) };
    match vm.jit_unary_op(symbol, av) {
        Ok(value) => value_to_jitval(&value).unwrap_or(JIT_BAIL),
        Err(_) => JIT_BAIL,
    }
}

/// 循环头协作安全点：`(ctx, work) -> 0 继续 | 1 回退`。
///
/// # Safety
/// `ctx` 必须是宿主在本次 JIT 调用期间提供的有效 `JitCtx` 指针。
pub unsafe extern "C" fn jit_rt_safepoint(ctx: *mut JitCtx, work: u64) -> u64 {
    let Some(ctx) = (unsafe { ctx.as_mut() }) else {
        return 1;
    };
    if ctx.vm.is_null() {
        return 1;
    }
    // SAFETY: 同 [`jit_rt_binary`]。
    let vm = unsafe { &mut *(ctx.vm as *mut Vm) };
    u64::from(vm.jit_safepoint(work))
}

/// 读取全局槽/名字绑定并转成内联 `JitVal`；不可内联或出错时返回 `JIT_BAIL`
/// （由解释器在该字节码 PC 重新执行以给出精确语义/错误）。
/// `frame` 为当前 native 帧下标，`site` 为调用点编号，宿主按全局访问纪元维护
/// 单值内联缓存。
///
/// # Safety
/// `ctx` 必须是宿主在本次 JIT 调用期间提供的有效 `JitCtx` 指针。
pub unsafe extern "C" fn jit_rt_load_global(
    ctx: *mut JitCtx,
    frame: u64,
    site: u64,
    idx: u64,
) -> u64 {
    let Some(ctx_ref) = (unsafe { ctx.as_ref() }) else {
        return JIT_BAIL;
    };
    if ctx_ref.vm.is_null() {
        return JIT_BAIL;
    }
    let (Ok(frame), Ok(site), Ok(idx)) = (
        usize::try_from(frame),
        usize::try_from(site),
        usize::try_from(idx),
    ) else {
        return JIT_BAIL;
    };
    // SAFETY: 同 [`jit_rt_binary`]。
    let vm = unsafe { &mut *(ctx_ref.vm as *mut Vm) };
    vm.jit_load_global_ic(ctx, frame, site, idx)
        .unwrap_or(JIT_BAIL)
}

/// 写入全局槽/名字绑定（值必须是内联 `JitVal`）；返回 0 成功，1 回退。
///
/// # Safety
/// `ctx` 必须是宿主在本次 JIT 调用期间提供的有效 `JitCtx` 指针。
pub unsafe extern "C" fn jit_rt_store_global(
    ctx: *mut JitCtx,
    frame: u64,
    idx: u64,
    val: u64,
) -> u64 {
    let Some(ctx_ref) = (unsafe { ctx.as_ref() }) else {
        return 1;
    };
    if ctx_ref.vm.is_null() {
        return 1;
    }
    let (Ok(frame), Ok(idx)) = (usize::try_from(frame), usize::try_from(idx)) else {
        return 1;
    };
    // SAFETY: 同 [`jit_rt_binary`]。
    let vm = unsafe { &mut *(ctx_ref.vm as *mut Vm) };
    u64::from(!vm.jit_store_global(ctx, frame, idx, val))
}

/// 解析 `CallGlobal` 调用点并更新 IC 槽；成功返回稳定存储的
/// [`super::values::JitCallTarget`] 指针，失败返回 0（调用点回退解释器）。
///
/// `frame` 为调用方 native 帧下标，被调帧环境记录在 `frame + 1`。
///
/// # Safety
/// `ctx` 必须是宿主在本次 JIT 调用期间提供的有效 `JitCtx` 指针。
pub unsafe extern "C" fn jit_rt_resolve_call(
    ctx: *mut JitCtx,
    frame: u64,
    site: u64,
    global_idx: u64,
    argc: u64,
) -> u64 {
    let Some(ctx_ref) = (unsafe { ctx.as_ref() }) else {
        return 0;
    };
    if ctx_ref.vm.is_null() {
        return 0;
    }
    let (Ok(frame), Ok(site), Ok(global_idx), Ok(argc)) = (
        usize::try_from(frame),
        usize::try_from(site),
        usize::try_from(global_idx),
        usize::try_from(argc),
    ) else {
        return 0;
    };
    // SAFETY: 同 [`jit_rt_binary`]。
    let vm = unsafe { &mut *(ctx_ref.vm as *mut Vm) };
    vm.jit_resolve_call_global(ctx, frame, site, global_idx, argc)
}
