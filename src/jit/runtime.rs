//! JIT 运行时 helper 与宿主桥接的 C ABI 边界（M1）。
//!
//! helper 在 JIT 代码里以普通 native call 调用，语义是「能以内联值表示就返回
//! 结果，否则返回 [`JIT_BAIL`] 触发回退解释器」：错误、异常、挂起、精确数值
//! 提升等全部留给解释器按原字节码重新执行，保证语义单一来源。

use super::ir::RuntimeSymbol;
use super::values::{jitval_to_value, value_to_jitval, JitCtx, JIT_BAIL};
use crate::runtime::vm::Vm;

/// helper 导出符号名。
pub const SYM_RT_BINARY: &str = "optive_jit_rt_binary";
/// helper 导出符号名。
pub const SYM_RT_UNARY: &str = "optive_jit_rt_unary";
/// helper 导出符号名。
pub const SYM_SAFEPOINT: &str = "optive_jit_safepoint";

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
