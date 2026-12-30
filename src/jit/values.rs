//! JIT 值编码与 native 调用约定（M2）。
//!
//! JIT 寄存器 / 影子帧槽位里只存放可内联表示的原始值（`JitVal`，`u64`）：
//!
//! - 奇数：63 位有符号小整数 `(n << 1) | 1`，`n ∈ [-2^62, 2^62 - 1]`；
//! - `0`：`none`；`2`：`false`；`4`：`true`；
//! - 其它偶数（含 [`JIT_BAIL`] = `6`）：无效 / 回退哨兵。
//!
//! 任何无法表示的值（装箱整数、有理数、字符串、容器……）都在生成代码的守卫处
//! 或运行时 helper 返回 [`JIT_BAIL`] 时回退到解释器，由解释器按原语义重新执行该
//! 字节码指令。因此 JIT 帧内不存在堆引用，GC 无需扫描 JIT 帧。

/// `none` 的编码。
pub const JIT_NONE: u64 = 0;
/// `false` 的编码。
pub const JIT_FALSE: u64 = 2;
/// `true` 的编码。
pub const JIT_TRUE: u64 = 4;
/// 运行时 helper 无法以内联值表示结果时的哨兵（触发回退）。
pub const JIT_BAIL: u64 = 6;

/// 可内联表示的最小整数（包含）。
pub const JIT_INT_MIN: i64 = -(1i64 << 62);
/// 可内联表示的最大整数（包含）。
pub const JIT_INT_MAX: i64 = (1i64 << 62) - 1;

/// 单个 native 函数支持的最大形参个数（与寄存器调用约定一致）。
pub const MAX_JIT_PARAMS: usize = 8;

/// native 函数返回值：正常返回时为结果 `JitVal`，回退解释器时为 [`JIT_BAIL`]。
///
/// native 调用约定（C ABI）：
/// `(ctx: *mut JitCtx, depth_kind: u64, arg0..argN-1: u64) -> u64`
///
/// - `depth_kind = (depth << 3) | kind`，`depth` 为本帧在本次 native 调用链中的
///   下标（根帧 0），`kind` 为本帧入口类型（`JIT_FRAME_*`，低 3 位）；
/// - 形参直接经寄存器/栈传参，返回值直接作为函数结果，热路径不读写影子内存；
/// - 只有回退路径才把局部槽与调用链元数据写入 `JitCtx` 的缓冲。
///
/// 入口地址按原始地址保存，宿主按实参个数选择对应签名的函数指针调用。
pub type JitEntryRaw = usize;

/// 把整数编码为 `JitVal`；超出 63 位可表示范围时返回 `None`（调用方回退）。
#[inline]
#[must_use]
pub fn encode_int(n: i64) -> Option<u64> {
    if (JIT_INT_MIN..=JIT_INT_MAX).contains(&n) {
        Some(((n as u64) << 1) | 1)
    } else {
        None
    }
}

/// 解码 `JitVal` 整数（调用方保证 `v` 为奇数编码）。
#[inline]
#[must_use]
pub fn decode_int(v: u64) -> i64 {
    (v as i64) >> 1
}

/// `v` 是否为内联整数编码。
#[inline]
#[must_use]
pub fn is_int(v: u64) -> bool {
    (v & 1) == 1
}

/// 编码布尔值。
#[inline]
#[must_use]
pub fn encode_bool(b: bool) -> u64 {
    if b { JIT_TRUE } else { JIT_FALSE }
}

/// `JitVal` → 运行时 `Value`；非法编码返回 `None`。
#[must_use]
pub fn jitval_to_value(v: u64) -> Option<crate::value::Value> {
    match v {
        JIT_NONE => Some(crate::value::Value::None),
        JIT_FALSE => Some(crate::value::Value::Bool(false)),
        JIT_TRUE => Some(crate::value::Value::Bool(true)),
        _ if is_int(v) => Some(crate::value::Value::Num(crate::value::Num::Small(
            decode_int(v),
        ))),
        _ => None,
    }
}

/// 运行时 `Value` → `JitVal`；装箱值返回 `None`（调用方回退）。
#[must_use]
pub fn value_to_jitval(value: &crate::value::Value) -> Option<u64> {
    use crate::value::{Num, Value};
    match value {
        Value::None => Some(JIT_NONE),
        Value::Bool(b) => Some(encode_bool(*b)),
        Value::Num(Num::Small(n)) => encode_int(*n),
        _ => None,
    }
}

/// `JitVal` → 解释器栈槽语义。整数越界不可能（`encode_int` 已保证范围），
/// 非法编码返回 `None`。
#[must_use]
pub fn is_valid(v: u64) -> bool {
    is_int(v) || matches!(v, JIT_NONE | JIT_FALSE | JIT_TRUE)
}

/// 按形参个数把 `entry` 转为对应的 native 函数指针并调用。
///
/// # Safety
/// `entry` 必须指向按 `argc` 个形参编译的 native 入口，`ctx` 在调用期间有效，
/// `args.len() >= argc`。
#[inline]
pub unsafe fn invoke_entry(
    entry: JitEntryRaw,
    argc: usize,
    ctx: *mut JitCtx,
    depth_kind: u64,
    args: &[u64],
) -> u64 {
    // 每个分支使用对应的实参下标序列展开，避免运行期切片边界检查影响热入口。
    match argc {
        0 => {
            let f: extern "C" fn(*mut JitCtx, u64) -> u64 = unsafe { std::mem::transmute(entry) };
            f(ctx, depth_kind)
        }
        1 => {
            let f: extern "C" fn(*mut JitCtx, u64, u64) -> u64 =
                unsafe { std::mem::transmute(entry) };
            f(ctx, depth_kind, args[0])
        }
        2 => {
            let f: extern "C" fn(*mut JitCtx, u64, u64, u64) -> u64 =
                unsafe { std::mem::transmute(entry) };
            f(ctx, depth_kind, args[0], args[1])
        }
        3 => {
            let f: extern "C" fn(*mut JitCtx, u64, u64, u64, u64) -> u64 =
                unsafe { std::mem::transmute(entry) };
            f(ctx, depth_kind, args[0], args[1], args[2])
        }
        4 => {
            let f: extern "C" fn(*mut JitCtx, u64, u64, u64, u64, u64) -> u64 =
                unsafe { std::mem::transmute(entry) };
            f(ctx, depth_kind, args[0], args[1], args[2], args[3])
        }
        5 => {
            let f: extern "C" fn(*mut JitCtx, u64, u64, u64, u64, u64, u64) -> u64 =
                unsafe { std::mem::transmute(entry) };
            f(ctx, depth_kind, args[0], args[1], args[2], args[3], args[4])
        }
        6 => {
            let f: extern "C" fn(*mut JitCtx, u64, u64, u64, u64, u64, u64, u64) -> u64 =
                unsafe { std::mem::transmute(entry) };
            f(
                ctx, depth_kind, args[0], args[1], args[2], args[3], args[4], args[5],
            )
        }
        7 => {
            let f: extern "C" fn(*mut JitCtx, u64, u64, u64, u64, u64, u64, u64, u64) -> u64 =
                unsafe { std::mem::transmute(entry) };
            f(
                ctx, depth_kind, args[0], args[1], args[2], args[3], args[4], args[5], args[6],
            )
        }
        _ => {
            let f: extern "C" fn(*mut JitCtx, u64, u64, u64, u64, u64, u64, u64, u64, u64) -> u64 =
                unsafe { std::mem::transmute(entry) };
            f(
                ctx, depth_kind, args[0], args[1], args[2], args[3], args[4], args[5], args[6],
                args[7],
            )
        }
    }
}

/// native 帧入口类型：来自 `CallSelf` 自递归。
pub const JIT_FRAME_SELF: u64 = 1;
/// native 帧入口类型：来自 `CallGlobal` 的轻量调用（被调函数 lightweight）。
pub const JIT_FRAME_GLOBAL_LIGHT: u64 = 2;
/// native 帧入口类型：来自 `CallGlobal` 的重函数调用。
pub const JIT_FRAME_GLOBAL_HEAVY: u64 = 3;
/// native 帧入口类型：函数内热循环的栈上替换（OSR）根帧；局部槽与入口
/// 操作数栈均由影子内存预填，入口实参寄存器被忽略。
pub const JIT_FRAME_OSR: u64 = 4;

/// 单个调用点的内联缓存槽（`#[repr(C)]`，固定 32 字节）。
///
/// `epoch` 与宿主共享的 JIT 绑定纪元相等时 `target` 有效；`target` 为 0 表示
/// 上一次解析失败（例如被调函数尚未编译），需要经慢路径重新解析。
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct JitCallIc {
    pub epoch: u64,
    pub target: u64,
    pub _pad: [u64; 2],
}

/// 内联缓存槽字节大小（native 代码按 `site * JIT_CALL_IC_SIZE` 寻址；
/// 调用点 IC 与全局访问 IC 共用该槽宽）。
pub const JIT_CALL_IC_SIZE: u64 = 32;

impl JitCallIc {
    /// 尚未缓存的初始槽。
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            epoch: u64::MAX,
            target: 0,
            _pad: [0; 2],
        }
    }
}

/// 调用 IC 解析成功的被调目标（宿主侧稳定存储，首字段为入口地址）。
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct JitCallTarget {
    /// native 入口地址（`JitEntryFn as usize`）。
    pub entry: u64,
    /// 被调函数的编译 ID（对应 `CompiledFunction::func_id`）。
    pub func_id: u64,
    /// 被调帧类型：`JIT_FRAME_GLOBAL_LIGHT` 或 `JIT_FRAME_GLOBAL_HEAVY`。
    pub kind: u64,
    /// 参数个数（供宿主自检）。
    pub argc: u64,
}

/// JIT ↔ 宿主共享的调用上下文（`#[repr(C)]`，字段偏移由后端用
/// `core::mem::offset_of!` 读取）。
///
/// 一次顶层 JIT 调用可能包含多个 native 帧（`CallSelf` / `CallGlobal`）。
/// 第 `k` 帧：
/// - 形参与返回值走调用 ABI 的寄存器，热路径不写 `ctx`；
/// - 影子局部槽 + 操作数栈溢出槽位于 `frames[k * frame_stride ..]`，只在回退时写入；
/// - 回退快照的操作数栈位于 `stacks[k * stack_stride ..]`，长度 `lens[k]`，
///   回退字节码 PC 位于 `pcs[k]`，该帧发起调用时的实参数位于 `argcs[k]`。
///
/// 宿主在调用前把 `depth` 清零；只有最内层回退帧在自己的回退记录写入时设置
/// `depth = 帧下标 + 1`（父帧继续向上传播时不覆盖），宿主据此读出活跃帧数
/// （最内层回退帧的下标 = `depth - 1`）。
#[repr(C)]
pub struct JitCtx {
    /// `*mut Vm`（只由运行时 helper 解引用）。
    pub vm: *mut u8,
    /// 影子帧存储：`max_frames * frame_stride` 个 `u64`。
    pub frames: *mut u64,
    /// 回退操作数栈存储：`max_frames * stack_stride` 个 `u64`。
    pub stacks: *mut u64,
    /// 每帧回退 PC。
    pub pcs: *mut u64,
    /// 每帧回退操作数栈长度。
    pub lens: *mut u64,
    /// 每帧调用点实参数（用于物化调用链）。
    pub argcs: *mut u64,
    /// 每帧的编译函数 ID（由回退帧写入，`(func_id << 3) | kind`，
    /// 低 3 位携带本帧入口类型 `JIT_FRAME_*`）。
    pub funcs: *mut u64,
    /// 调用点内联缓存基址（`max_site * JIT_CALL_IC_SIZE` 字节）。
    pub call_ic: *mut u8,
    /// 指向共享 JIT 绑定纪元（`AtomicU64` 位模式）；native 代码按原子读校验 IC。
    pub epoch_ptr: *mut u64,
    /// 指向共享 JIT 全局访问纪元；native 代码按原子读校验 LoadGlobal IC。
    pub global_epoch_ptr: *mut u64,
    /// LoadGlobal 内联缓存基址（每槽 32 字节：`epoch`、`val` 与保留字段）。
    pub global_ic: *mut u8,
    /// 单次 native 调用中是否因帧深度上限回退（宿主据此扩容 scratch）。
    pub depth_overflow: u64,
    /// 单帧槽位跨度：所有已编译函数 `total_slots` 的全局最大值。
    pub frame_stride: u64,
    /// 单帧回退操作数栈跨度：所有已编译函数 `max_stack` 的全局最大值。
    pub stack_stride: u64,
    /// 回退帧数（入口 0；仅回退路径写入，正常返回不更新）。
    pub depth: u64,
    /// 本次顶层调用允许的最大帧数（达到后调用点在调用点回退）。
    pub max_frames: u64,
}

// SAFETY: JitCtx 的原始指针只指向所属 Vm 的 scratch / IC 缓冲或共享 GC
// 纪元，且只在 `&mut Vm` 的 native 调用期间经由该 Vm 串行使用；不跨线程
// 共享同一 Vm 的 JIT 运行态，但允许 Vm 本身像引入 JIT 前一样在线程间移动。
unsafe impl Send for JitCtx {}

impl JitCtx {
    /// 创建全零上下文（由宿主填写指针与容量后调用 native 入口）。
    #[must_use]
    pub fn zeroed() -> Self {
        Self {
            vm: std::ptr::null_mut(),
            frames: std::ptr::null_mut(),
            stacks: std::ptr::null_mut(),
            pcs: std::ptr::null_mut(),
            lens: std::ptr::null_mut(),
            argcs: std::ptr::null_mut(),
            funcs: std::ptr::null_mut(),
            call_ic: std::ptr::null_mut(),
            epoch_ptr: std::ptr::null_mut(),
            global_epoch_ptr: std::ptr::null_mut(),
            global_ic: std::ptr::null_mut(),
            depth_overflow: 0,
            frame_stride: 0,
            stack_stride: 0,
            depth: 0,
            max_frames: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{Num, Value};

    #[test]
    fn int_encoding_roundtrip_and_bounds() {
        for n in [
            0i64,
            1,
            -1,
            42,
            -42,
            JIT_INT_MAX,
            JIT_INT_MIN,
            1i64 << 40,
            -(1i64 << 40),
        ] {
            let v = encode_int(n).expect("representable");
            assert!(is_int(v));
            assert_eq!(decode_int(v), n);
            assert!(matches!(jitval_to_value(v), Some(Value::Num(Num::Small(m))) if m == n));
        }
        assert_eq!(encode_int(JIT_INT_MAX + 1), None);
        assert_eq!(encode_int(JIT_INT_MIN - 1), None);
        assert_eq!(encode_int(i64::MAX), None);
        assert_eq!(encode_int(i64::MIN), None);
    }

    #[test]
    fn primitive_encodings() {
        assert_eq!(encode_bool(false), JIT_FALSE);
        assert_eq!(encode_bool(true), JIT_TRUE);
        assert_eq!(value_to_jitval(&Value::None), Some(JIT_NONE));
        assert_eq!(value_to_jitval(&Value::Bool(true)), Some(JIT_TRUE));
        assert_eq!(value_to_jitval(&Value::Num(Num::Small(-7))), encode_int(-7));
        assert_eq!(value_to_jitval(&Value::Text("x".into())), None);
        assert!(is_valid(JIT_NONE));
        assert!(is_valid(JIT_FALSE));
        assert!(is_valid(JIT_TRUE));
        assert!(is_valid(encode_int(3).unwrap()));
        assert!(!is_valid(JIT_BAIL));
    }

    #[test]
    fn ordering_is_preserved_by_tagged_ints() {
        let samples = [-100i64, -1, 0, 1, 2, 100, JIT_INT_MAX, JIT_INT_MIN];
        for &a in &samples {
            for &b in &samples {
                let ta = encode_int(a).unwrap() as i64;
                let tb = encode_int(b).unwrap() as i64;
                assert_eq!(ta.cmp(&tb), a.cmp(&b), "a={a} b={b}");
            }
        }
    }
}
