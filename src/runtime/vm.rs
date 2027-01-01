use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::Result;
use crate::builtins;
use crate::error::RuntimeError;
use crate::exceptions;
use crate::module;
use crate::opcode::{CompiledProgram, FunctionObject, Instruction, MacroObject, ModuleGlobalEnv};
use crate::traceback;
use crate::type_registry;
use crate::types::{self, type_value_display};
use crate::value::{
    BuiltinFn, ChannelInner, DictMap, DispatchTable, FrozenValue, GeneratorTryFrame, IteratorKind,
    IteratorState, LocalConstState, ModuleObject, MutexInner, Num, TaskInner, TaskState, Value,
    ValueKey, compare_values, values_identical,
};

use crate::scheduler::{self, MnScheduler};
use crate::shared::{Shared, SharedMap, SharedTable, SyncCell};
use crossbeam_deque::Worker;

mod calls;
mod concurrency;
mod debug;
mod debug_helpers;
mod execute;
mod hot;
mod iter;
mod jit;
mod support;
mod validate;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputStream {
    Stdout,
    Stderr,
}

type OutputCallback = dyn Fn(OutputStream, &str) + Send + Sync;

#[derive(Clone)]
pub struct OutputSink(Arc<SyncCell<Arc<OutputCallback>>>);

impl OutputSink {
    pub fn new(f: impl Fn(OutputStream, &str) + Send + Sync + 'static) -> Self {
        Self(Arc::new(SyncCell::new(Arc::new(f))))
    }

    fn write(&self, stream: OutputStream, text: &str) {
        // Release the configuration lock before invoking user code (which may reenter).
        let callback = self.0.borrow().clone();
        callback(stream, text);
    }
}

impl Default for OutputSink {
    fn default() -> Self {
        Self::new(|stream, text| {
            use std::io::Write;
            match stream {
                OutputStream::Stdout => {
                    let _ = std::io::stdout().write_all(text.as_bytes());
                    let _ = std::io::stdout().flush();
                }
                OutputStream::Stderr => {
                    let _ = std::io::stderr().write_all(text.as_bytes());
                    let _ = std::io::stderr().flush();
                }
            }
        })
    }
}
/// 运行时可见的已安装依赖包。
#[derive(Debug, Clone)]
pub struct DepPackage {
    pub path: std::path::PathBuf,
    pub id: String,
}

/// A user module's runtime identity. Import spelling and aliases deliberately do
/// not participate: the same file in the same resolved package is initialized
/// once, while files from different package versions can never collide.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModuleId {
    pub package_id: String,
    pub path: std::path::PathBuf,
}

/// 操作数栈紧凑槽：Int/Bool/Empty 内联存储，其余装箱；比完整 [Value] 更省拷贝与空间。
#[derive(Clone)]
enum StackVal {
    Empty,
    Bool(bool),
    Int(i64),
    /// 用户函数：避免每次 Load/Call 经 `Heap(Box<Value::Function>)` 分配。
    Func(Arc<FunctionObject>),
    Heap(Box<Value>),
}

/// 迭代器的剩余长度提示，只用于容器预分配；不精确时返回 `None`。
fn iterator_len_hint(kind: &IteratorKind) -> Option<usize> {
    match kind {
        IteratorKind::Range {
            current,
            stop,
            step,
        } => {
            if *step == 0 {
                return Some(0);
            }
            let (dist, stride) = if *step > 0 {
                ((*stop as i128) - (*current as i128), *step as i128)
            } else {
                ((*current as i128) - (*stop as i128), -(*step as i128))
            };
            if dist <= 0 {
                Some(0)
            } else {
                usize::try_from((dist - 1) / stride + 1).ok()
            }
        }
        IteratorKind::List { items, index } => Some(items.len().saturating_sub(*index)),
        IteratorKind::Take { remaining, source } => {
            Some((*remaining).min(iterator_len_hint(&source.borrow().kind).unwrap_or(usize::MAX)))
        }
        IteratorKind::Skip { remaining, source } => {
            iterator_len_hint(&source.borrow().kind).map(|n| n.saturating_sub(*remaining))
        }
        IteratorKind::Map { source, .. }
        | IteratorKind::Filter { source, .. }
        | IteratorKind::GenExpr { source, .. }
        | IteratorKind::Enumerate { source, .. } => iterator_len_hint(&source.borrow().kind),
        _ => None,
    }
}

/// JIT 顶层调用结果（[`Vm::jit_invoke`]）。
enum JitInvokeOutcome {
    /// 正常返回，值为 `JitVal`。
    Returned(u64),
    /// 回退解释器；`total` 为活跃 native 帧数（记录已写入 scratch）。
    Bailed { total: usize },
    /// 帧深度上限触发的回退；宿主扩大 scratch 后仍按普通回退物化帧链。
    DepthOverflow { total: usize },
    /// 内部一致性错误。
    Corrupt(String),
}

/// native 调用链根帧的进入方式（物化解释器帧链时决定首帧形态）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JitRootEntry {
    /// 解释器 `Call` / `CallGlobal` 进入轻量函数。
    Light,
    /// 解释器轻量 `CallSelf` 进入当前函数。
    SelfRec,
    /// 解释器 `call_value` 进入重函数。
    Heavy,
    /// 轻量函数热循环的栈上替换（根帧即解释器当前活跃轻量帧）。
    Osr,
}

/// 重函数 JIT 顶层调用结果。
enum JitHeavyOutcome {
    /// 条件不满足，交由解释器常规路径处理（未修改 VM 状态）。
    NotTaken,
    /// native 执行成功返回值。
    Returned(Value),
    /// 已物化解释器帧链（VM 已切换到回退帧，调用方不应再推结果）。
    Bailed,
}

/// 解释器栈槽 → [crate::jit::values] 内联值；堆值返回 `None`（不能进入 JIT）。
fn stackval_to_jitval(sv: &StackVal) -> Option<u64> {
    use crate::jit::values::{JIT_NONE, encode_bool, encode_int};
    match sv {
        StackVal::Empty => Some(JIT_NONE),
        StackVal::Bool(b) => Some(encode_bool(*b)),
        StackVal::Int(n) => encode_int(*n),
        _ => None,
    }
}

/// [crate::jit::values] 内联值 → 解释器栈槽；非法编码返回 `None`。
fn jitval_to_stackval(v: u64) -> Option<StackVal> {
    use crate::jit::values::{JIT_FALSE, JIT_NONE, JIT_TRUE, decode_int, is_int};
    if is_int(v) {
        return Some(StackVal::Int(decode_int(v)));
    }
    match v {
        JIT_NONE => Some(StackVal::Empty),
        JIT_FALSE => Some(StackVal::Bool(false)),
        JIT_TRUE => Some(StackVal::Bool(true)),
        _ => None,
    }
}

/// 热循环控制流（模块级；不可放在 impl 内）。
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum HotFlow {
    Cont = 0,
    Cold = 1,
    PendingRet = 2,
    Fail = 3,
    /// 已切换 `hot_ops`（如轻量 `Call`），外层须 `continue 'outer` 刷新切片。
    Switched = 4,
    /// 一次性脚本的循环回跳点：可尝试从当前循环头进入 native OSR。
    ScriptOsr = 5,
}

/// `run_interpreter` 出口：正常值、任务已挂起、或调试器请求暂停。
enum InterpreterResult {
    Value(Option<Value>),
    Suspended,
    DebugBreak,
    /// 生成器 `yield` / `yield from` 产出一个值后挂起。
    Yielded(Value),
}

/// 当前正在跑的调度任务边界（挂起时裁剪到此水位）。
///
/// 同时保存**本 worker 宿主**在切入任务前的代码指针。纤程可能在 helper 上
/// `setup_user_call`（当时 `saved_code` 为空），再被主线程偷走；挂起/结束时必须
/// 恢复当前宿主状态，不能用另一线程帧里的 `saved_*`。
struct TaskRunCtx {
    task: Shared<TaskInner>,
    stop_ucf: usize,
    stop_locals: usize,
    stop_nts: usize,
    stop_stack: usize,
    stop_func_stack: usize,
    stop_func_frames: usize,
    stop_try: usize,
    stop_iters: usize,
    stop_fast_ret: usize,
    stop_lw_bases: usize,
    stop_lw_sp: usize,
    stop_lw_depth: usize,
    stop_lw_base: usize,
    stop_lw_entry_pc: usize,
    stop_lw_frame_slots: usize,
    host_code: Arc<Vec<Instruction>>,
    host_hot_ops: Arc<[u8]>,
    host_hot_args: Arc<[i64]>,
    host_pc: usize,
    host_line_map: Arc<Vec<usize>>,
    host_column_map: Arc<Vec<usize>>,
    /// 任务切入前宿主的轻量函数归属；capture 时归还，避免宿主/任务串味。
    host_lightweight_func: Option<Arc<FunctionObject>>,
}

/// 挂起任务的纤程快照。
pub(crate) struct TaskFiber {
    callback_context: crate::runtime::services::CallbackContext,
    /// Exception state belongs to this fiber, including a catch that suspends.
    active_exception: Option<Value>,
    code: Arc<Vec<Instruction>>,
    hot_ops: Arc<[u8]>,
    hot_args: Arc<[i64]>,
    pc: usize,
    active_line_map: Arc<Vec<usize>>,
    active_column_map: Arc<Vec<usize>>,
    stack: Vec<StackVal>,
    locals_stack: Vec<Vec<Value>>,
    name_to_slot: Vec<Option<FxHashMap<String, usize>>>,
    local_consts: Vec<LocalConstState>,
    user_call_frames: Vec<UserCallFrame>,
    func_stack: Vec<Arc<FunctionObject>>,
    func_frames: Vec<FuncFrame>,
    try_stack: Vec<TryFrame>,
    iterators: Vec<ActiveIter>,
    fast_ret_pcs: Vec<usize>,
    lw_slots: Vec<StackVal>,
    lw_bases: Vec<usize>,
    lw_base: usize,
    /// 相对宿主 `stop_lw_depth` 的增量；重函数暂停脚本帧时可为负。
    lw_depth: isize,
    lw_entry_pc: usize,
    lw_frame_slots: usize,
    /// 任务挂起时正在执行的轻量函数；`pc` 是其 hot ops 流的索引。
    /// 不随纤程保存的话，多任务下恢复会套用到其它函数的指令流上。
    active_lightweight_func: Option<Arc<FunctionObject>>,
    /// 卸荷 FFI pending（随纤程迁移，不能只挂在 Vm 上）。
    ffi_wait: Option<std::sync::Arc<crate::ffi_pool::FfiPending>>,
    native_wait: Option<Arc<crate::runtime::io_pool::Pending>>,
    /// `go builtin(...)` 卸荷后：恢复时再 poll 同一 Builtin，勿跑宿主字节码。
    retry_poll: Option<(Value, Vec<Value>, DictMap)>,
    /// Barrier/Cond 挂起后重试：已登记等待，勿再次 +1。
    sync_wait_resume: Option<SyncWaitResume>,
}

/// 同步原语在 `block_suspend` + Call 重试之间保留的登记状态。
#[derive(Clone)]
enum SyncWaitResume {
    Barrier {
        id: usize,
        generation: u64,
        /// 带超时等待的原始截止时刻（`None` = 无限等待）。
        until: Option<std::time::Instant>,
    },
    Cond {
        id: usize,
        until: Option<std::time::Instant>,
    },
    /// Cond 已收到信号或超时，正在重新获取 mutex；挂起后勿再次登记 waiter / unlock。
    CondRelock {
        id: usize,
        /// `true` = 被 signal/broadcast 唤醒，`false` = 超时。
        woken: bool,
    },
    /// `std.time.sleep` 协作切片：截止时刻，随纤程迁移。
    Sleep {
        until: std::time::Instant,
    },
    /// `Channel.recv_timeout`：原始截止时刻，随纤程迁移。
    ChannelRecvTimeout {
        until: std::time::Instant,
    },
    /// `Channel.send_timeout`：原始截止时刻；`sent` 记录 rendezvous 是否已入队。
    ChannelSendTimeout {
        until: std::time::Instant,
        sent: bool,
    },
    /// `Semaphore.acquire_timeout`：原始截止时刻，随纤程迁移。
    SemaphoreTimeout {
        until: std::time::Instant,
    },
}

/// 辅助宏：从环境变量读取正的 usize，带缓存或不带缓存。
macro_rules! env_usize {
    (cached $name:ident, $env:literal, $default:expr) => {
        fn $name() -> usize {
            static CACHED: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
            *CACHED.get_or_init(|| {
                std::env::var($env)
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .filter(|&n| n > 0)
                    .unwrap_or($default)
            })
        }
    };
    ($name:ident, $env:literal, $default:expr) => {
        fn $name() -> usize {
            std::env::var($env)
                .ok()
                .and_then(|s| s.parse().ok())
                .filter(|&n| n > 0)
                .unwrap_or($default)
        }
    };
}

env_usize!(suspend_budget_default, "OPTIVE_SUSPEND_BUDGET", 8_192);
env_usize!(cached max_call_depth, "OPTIVE_MAX_CALL_DEPTH", 10_000);
env_usize!(cached gc_auto_threshold, "OPTIVE_GC_THRESHOLD", 8_192);

#[inline]
fn clamp_suspend_budget(n: usize) -> usize {
    // tick_budget 无检查递减；预算必须 ≥1。
    n.max(1)
}

// 预分配容量常量 — 避免热路径扩容，控制初始内存占用。
const STACK_INIT_CAP: usize = 256;
const CALL_ARGS_BUF_INIT_CAP: usize = 8;
const FAST_RET_PCS_INIT_CAP: usize = 128;
const LW_SLOTS_INIT_CAP: usize = 1024;
const LW_BASES_INIT_CAP: usize = 128;
/// M:N 死锁检测：连续「全局静默」轮次阈值（每轮 ≈ `wait_brief` 2ms）。
const MN_DEADLOCK_IDLE_ROUNDS: u32 = 50;
/// Idle waits are bounded so host cancellation and GC safepoints remain responsive.
const COOP_SLEEP_SLICE: std::time::Duration = std::time::Duration::from_millis(10);
/// select 空转时单次睡到最近截止时间的上限。
const SELECT_IDLE_CAP_MS: u64 = 10;

const MAX_BYTECODE_OPERAND: usize = 1_000_000;

impl StackVal {
    #[inline]
    fn from_value(v: Value) -> Self {
        match v {
            Value::None => Self::Empty,
            Value::Bool(b) => Self::Bool(b),
            Value::Num(Num::Small(n)) => Self::Int(n),
            Value::Function(f) => Self::Func(f),
            other => Self::Heap(Box::new(other)),
        }
    }

    #[inline]
    fn into_value(self) -> Value {
        match self {
            Self::Empty => Value::None,
            Self::Bool(b) => Value::Bool(b),
            Self::Int(n) => Value::Num(Num::Small(n)),
            Self::Func(f) => Value::Function(f),
            Self::Heap(b) => *b,
        }
    }

    #[inline]
    fn to_value(&self) -> Value {
        match self {
            Self::Empty => Value::None,
            Self::Bool(b) => Value::Bool(*b),
            Self::Int(n) => Value::Num(Num::Small(*n)),
            Self::Func(f) => Value::Function(f.clone()),
            Self::Heap(b) => (**b).clone(),
        }
    }

    /// 复制栈槽：内联变体按位复制；`Func` 只增 Arc 引用；堆变体 Clone。
    #[inline(always)]
    fn copy_imm(&self) -> Self {
        match self {
            Self::Empty => Self::Empty,
            Self::Bool(b) => Self::Bool(*b),
            Self::Int(n) => Self::Int(*n),
            Self::Func(f) => Self::Func(f.clone()),
            Self::Heap(v) => Self::Heap(Box::new((**v).clone())),
        }
    }

    #[inline(always)]
    fn is_truthy(&self) -> bool {
        match self {
            Self::Empty => false,
            Self::Bool(b) => *b,
            Self::Int(n) => *n != 0,
            Self::Func(_) => true,
            Self::Heap(b) => b.is_truthy(),
        }
    }
}

pub use validate::validate_program;

/// 一次 `resume_generator` 的宿主水位，yield 时按此裁剪 try/iterators。
struct GeneratorRunFrame {
    stop_try: usize,
    stop_iters: usize,
    stop_fast_ret: usize,
    stop_ucf: usize,
    stop_stack: usize,
}

#[derive(Clone)]
struct UserCallFrame {
    saved_code: Option<Arc<Vec<Instruction>>>,
    saved_hot_ops: Option<Arc<[u8]>>,
    saved_hot_args: Option<Arc<[i64]>>,
    saved_pc: usize,
    saved_line_map: Option<Arc<Vec<usize>>>,
    saved_column_map: Option<Arc<Vec<usize>>>,
    /// 轻量调用不再逐个切换 code/hot/maps 的 Arc；只保存前一个函数所有者。
    saved_lightweight_func: Option<Arc<FunctionObject>>,
    func: Arc<FunctionObject>,
    pushed_func_stack: bool,
    /// 本帧是否压了 `locals_stack` / `name_to_slot`（轻量叶调用为 false）。
    pushed_name_frame: bool,
    /// 重函数帧的局部变量帧在 `locals_stack` 中的下标（轻量帧为 0）。
    locals_base: usize,
    /// 进入本帧前的轻量深度；重函数会把 `lw_depth` 置 0，返回时恢复。
    saved_lw_depth: usize,
    saved_lw_base: usize,
    /// Capabilities active in the caller. Restored when this frame returns so a
    /// dependency's restrictions never leak into the host (or a sibling package).
    saved_caps: crate::caps::Capabilities,
}

#[derive(Clone)]
pub struct FuncFrame {
    pub name: String,
    pub file: String,
    pub line: usize,
}

/// 运行时错误栈的一帧（最旧调用在前）。
#[derive(Clone, Debug)]
pub struct ErrorStackFrame {
    pub func: String,
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub source: Option<Arc<str>>,
}

/// 字节码虚拟机（**非稳定**实现细节）。宿主应使用 [`crate::embed`]，不要依赖本结构字段。
struct MacroEvalScope {
    bindings: HashMap<String, Value>,
    environment: Option<Arc<crate::opcode::ModuleGlobalEnv>>,
}

#[derive(Clone)]
pub(crate) struct TryFrame {
    catch_pc: usize,
    else_pc: usize,
    end_pc: usize,
    /// 进入 try 时的 `user_call_frames` 深度；catch 时展开超出部分。
    user_call_depth: usize,
    /// 进入 try 时的操作数栈深度。
    stack_sp: usize,
    /// 进入 try 时的活动迭代器数量。
    iterators_len: usize,
    /// 进入 try 时的轻量 `CallSelf` 深度（`fast_ret_sp`）。
    fast_ret_sp: usize,
}

pub struct Vm {
    pub code: Arc<Vec<Instruction>>,
    /// 与 code 等长的紧凑热操作码。
    hot_ops: Arc<[u8]>,
    hot_args: Arc<[i64]>,
    /// 主操作数栈存储区；有效元素个数由 `stack_sp` 限定（超出部分为复用缓冲）。
    stack: Vec<StackVal>,
    /// 逻辑栈顶下标；热路径用下标读写替代 `Vec::push/pop`。
    stack_sp: usize,
    pub globals: SharedMap,
    pub locals_stack: Vec<Vec<Value>>,
    pub name_to_slot: Vec<Option<FxHashMap<String, usize>>>,
    local_consts: Vec<LocalConstState>,
    pub func_stack: Vec<Arc<FunctionObject>>,
    pub func_frames: Vec<FuncFrame>,
    pub pc: usize,
    pub active_line_map: Arc<Vec<usize>>,
    pub active_column_map: Arc<Vec<usize>>,
    pub struct_defs: SharedTable<Arc<crate::value::StructDef>>,
    struct_constructions: Vec<(Arc<crate::value::StructInstance>, Vec<bool>)>,
    pub enum_defs: SharedTable<Arc<crate::value::EnumDef>>,
    pub variant_defs: SharedTable<Arc<crate::value::VariantDef>>,
    pub functions: SharedTable<Arc<FunctionObject>>,
    pub macros: SharedTable<Arc<MacroObject>>,
    /// 本程序声明的 const macro 名：编译期展开后声明已移除，
    /// 运行期调用到时给出"编译期宏不能在运行期调用"专用错误。
    pub(crate) const_macro_names: Box<FxHashSet<String>>,
    pub(crate) try_stack: Vec<TryFrame>,
    /// Synchronous host-to-language calls must not execute their caller's catch.
    sync_call_floors: Vec<(usize, usize, usize, usize)>,
    pub(crate) active_exception: Option<Value>,
    /// Host exceptions temporarily hidden while a scheduler invocation runs a task.
    scheduler_exception_roots: Vec<Value>,
    pub(crate) iterators: Vec<ActiveIter>,
    pub(crate) const_names: FxHashSet<String>,
    /// 已声明但尚未执行到对应 store 的 const 名（允许先引用后赋值）。
    pub(crate) pending_const: FxHashSet<String>,
    pub module_cache: FxHashMap<ModuleId, Shared<ModuleObject>>,
    pub builtin_modules: FxHashMap<String, Shared<ModuleObject>>,
    pub module_init_exports: Option<Shared<HashMap<String, Value>>>,
    macro_eval_scopes: Vec<MacroEvalScope>,
    convert_tables: FxHashMap<String, Shared<DispatchTable>>,
    pub source_file: String,
    /// 当前执行中的顶层代码块源文本（REPL / 脚本 / 调试器）。
    pub current_source: Option<Arc<str>>,
    /// 运行失败 unwind 前捕获；供错误格式化消费。
    pub(crate) last_error_stack: Vec<ErrorStackFrame>,
    /// `await` 重抛失败任务时，`last_error_stack` 已含任务内完整调用栈；
    /// 下一次 `record_error_stack` 应保留它而不是用主纤程单帧覆盖。
    pub(crate) keep_task_error_stack: bool,
    pub import_base: std::path::PathBuf,
    /// 依赖可见性：`(parent_package_id, name) → 包根`
    pub dep_map: std::collections::HashMap<(String, String), DepPackage>,
    /// 当前执行模块所属包（`__root__` 或 content id）
    pub current_package_id: String,
    /// 当前包根目录（依赖包内模块解析用）
    pub package_root: Option<std::path::PathBuf>,
    /// Precompiled modules from a `.tivb`, if this VM is executing one.
    pub bundle: Option<std::sync::Arc<crate::compiler::bundle::BundleImage>>,
    pub overload_tables: SharedTable<Vec<Arc<FunctionObject>>>,
    pub(crate) primitive_methods: FxHashMap<String, FxHashMap<String, BuiltinFn>>,
    user_call_frames: Vec<UserCallFrame>,
    /// 活动轻量函数的单一所有者；为 Some 时其代码/热码/行表覆盖模块字段。
    /// 放在冷调用状态区，避免扰动 Vm 顶部热字段的布局。
    active_lightweight_func: Option<Arc<FunctionObject>>,
    user_call_deferred: bool,
    /// 嵌套 `call_user_function` 已把任务纤程挂起；外层 Call 不得把 dummy None 当返回值。
    pub(crate) nested_user_call_suspended: bool,
    script_global_names: Vec<String>,
    script_globals: Vec<Value>,
    /// `script_global_names` 的名字 → 下标；避免动态名字访问时线性扫描。
    script_global_index: FxHashMap<String, usize>,
    /// 脚本顶层快局部槽数；0 表示未启用。
    script_frame_slots: usize,
    /// 脚本快局部 → `script_global_names` 下标。
    script_local_to_global: Vec<(usize, usize)>,
    /// 本 OS 线程私有的全局函数 `Arc`（拷贝热字节码），避免跨核争用同一 `FunctionObject`。
    local_fn_hot: Vec<Option<Arc<FunctionObject>>>,
    /// 定义处绑定注解时优先从此模块环境取名（方法/导入后再绑定时用）。
    pub(crate) annotation_bind_env: Option<Arc<crate::opcode::ModuleGlobalEnv>>,
    local_frame_pool: Vec<Vec<Value>>,
    call_args_buf: Vec<Value>,
    /// 轻量 `CallSelf` 调用链保存的返回 PC（缓冲复用，见 `fast_ret_sp`）。
    fast_ret_pcs: Vec<usize>,
    /// `fast_ret_pcs` 已用深度；push/pop 不走 `Vec::push/pop`。
    fast_ret_sp: usize,
    /// 轻量 `CallSelf` 使用的快局部槽数组。
    lw_slots: Vec<StackVal>,
    /// 每层快路径帧在 `lw_slots` 中的起始下标栈（缓冲复用）。
    lw_bases: Vec<usize>,
    /// `lw_bases` 已用深度。
    lw_bases_sp: usize,
    /// `lw_slots` 已用长度；截断时只改此计数，避免对尾部槽位 drop/resize。
    lw_sp: usize,
    /// 当前帧在 `lw_slots` 中的基址；LoadFast 相对此偏移取槽。
    lw_base: usize,
    /// 嵌套 `CallSelf` 深度；为 0 表示未进入快路径局部帧。
    lw_depth: usize,
    /// `CallSelf` 进入时的入口 PC；返回时与 `func_stack` 等状态一并恢复。
    lw_entry_pc: usize,
    lw_frame_slots: usize,
    /// 缓存的 `max_call_depth()`，避免热路径每次读 `OnceLock`。
    cached_max_depth: usize,
    /// 热路径 Ret 延迟完成：保存 (`leave_scope`, result) 待外层解释循环处理。
    pending_ret: Option<(bool, StackVal)>,
    /// 热路径是否已失败；用 bool 避免每次错误路径都 `Option::take`。
    hot_failed: bool,
    /// 与 `hot_failed` 配套的详细错误；失败时由外层取出。
    hot_error: Option<RuntimeError>,
    /// 跨 worker 共享的环收集器（Weak 跟踪 + 并发标记状态）。
    pub gc: std::sync::Arc<crate::gc::SharedGc>,
    /// 自动 GC 跟踪表阈值（每 Vm 可覆盖，避免测试改进程环境）。
    gc_threshold: usize,
    /// `:: list[T]` 等强绑定后挂在列表对象上的元素契约（按 Rc 指针键）。
    pub(crate) list_element_contracts: FxHashMap<usize, Value>,
    pub(crate) dict_contracts: FxHashMap<usize, (Value, Value)>,
    pub(crate) set_element_contracts: FxHashMap<usize, Value>,
    /// 已编译程序中的协议定义（供运行时 `is_a` / `:: Protocol`）。
    pub(crate) protocols: SharedTable<Arc<crate::protocol::ProtocolDef>>,
    /// M:1 协作调度就绪队列（`OPTIVE_WORKERS<=1` 时使用，保留确定性顺序）。
    pub(crate) ready_tasks: VecDeque<Shared<TaskInner>>,
    /// 挂起任务的纤程快照（M:1 本地）；M:N 时改走 `mn.fibers`。
    task_fibers: FxHashMap<usize, TaskFiber>,
    /// M:N 调度器（始终存在；worker 数见 `OPTIVE_WORKERS`）。
    pub(crate) mn: Arc<MnScheduler>,
    /// 本 OS 线程的 work-stealing 本地队列。
    local_worker: Worker<Shared<TaskInner>>,
    /// `mn.worker_count > 1` 时为真并行。
    mn_parallel: bool,
    /// `Vm::new` 主实例为 true；helper fork 为 false（仅主实例负责 shutdown）。
    mn_primary: bool,
    pub(crate) in_ffi_callback: bool,
    /// M:N 死锁检测：连续「全局静默」轮次计数（仅主实例使用）。
    mn_idle_rounds: u32,
    /// 已同步过的 helper 全局写入序号（主线程 overlay 缓存）。
    seen_global_write_seq: u64,
    /// 当前 select 轮次的伪随机 case 次序（`SelectBegin` / `SelectNextIndex`）。
    select_fair_order: Vec<usize>,
    select_fair_pos: usize,
    /// select 公平性 PRNG 状态。
    select_rng: u64,
    /// 任务纤程命中调试停点；主解释循环应返回 `DebugBreak`。
    debug_break_requested: bool,
    /// 因调试而停住的任务（不在就绪队列，待 continue 再入队）。
    debug_paused_tasks: Vec<Shared<TaskInner>>,
    /// STW 失败后的自动 GC 冷却：在此之前且 `tracked_count` 未超过记录值时跳过。
    gc_auto_cooldown_until: Option<std::time::Instant>,
    /// 冷却期内允许提前重试的下限：仅当 `tracked_count >` 此值时才无视时间冷却。
    gc_auto_cooldown_hold_count: usize,
    /// `scheduler_run_task` 嵌套深度；>0 时阻塞应挂起当前任务而非再入调度。
    sched_depth: u32,
    /// 同步原语请求「挂起并重试当前 Call」（由 `call_value` 武装栈/PC）。
    pub(crate) block_suspend: bool,
    /// 本次 `block_suspend` 来自同步原语等待（`wait_or_deadlock`）：挂起时进入调度器挂起表。
    pub(crate) sync_blocked: bool,
    /// 检查阻塞条件前读取的 `MnScheduler::state_epoch`；`u64::MAX` 表示未记录。
    pub(crate) sync_wait_epoch: u64,
    /// `arm_call_retry` 已把 callee/args 压回并回绕 PC；Call 勿再压返回值。
    /// 与 `request_cooperative_yield` 区分：后者挂起前仍须压入本次真实返回值。
    call_retry_armed: bool,
    /// 与 helper worker 共享的 FFI 运行时开关（串行 / 卸荷线程数）。
    ffi_cfg: std::sync::Arc<crate::ffi::FfiRuntimeConfig>,
    /// 卸荷中的 pending（任务重试 Builtin 时取回）。
    ffi_wait: Option<std::sync::Arc<crate::ffi_pool::FfiPending>>,
    native_wait: Option<Arc<crate::runtime::io_pool::Pending>>,
    /// `call_value_poll` 里 Builtin 卸荷后，随 `capture_fiber` 写入 `retry_poll`。
    pending_poll_retry: Option<(Value, Vec<Value>, DictMap)>,
    /// Barrier/Cond 挂起重试令牌（亦随 `TaskFiber` 迁移）。
    sync_wait_resume: Option<SyncWaitResume>,
    /// Main-context timed wait; running tasks must return at its deadline even in M:N.
    native_wait_deadline: Option<std::time::Instant>,
    /// 主纤程当前已进入的 `with_timeout` 作用域栈（任务的作用域在 `TaskInner` 上）。
    main_timeouts: Vec<Arc<crate::value::TimeoutScope>>,
    /// 热循环安全点检测到超时，待解释循环转为 `TimeoutError`（或子任务 `Cancelled`）。
    pending_timeout: bool,
    /// 当前调度任务上下文；`None` 表示主纤程。
    task_ctx: Option<TaskRunCtx>,
    /// 每片最多执行的字节码条数。
    suspend_budget: usize,
    /// 本片剩余预算。
    budget_left: usize,
    /// 任务请求挂起（显式 `suspend` 或预算耗尽）。
    pending_suspend: bool,
    /// 主纤程预算耗尽，需跑一轮就绪队列。
    pending_main_yield: bool,
    /// M:1 热 `StoreGlobal` 跳过了 `SharedMap` 同步；调度其它纤程前需 flush。
    script_globals_map_dirty: bool,
    /// 正在 `advance_iterator` 恢复生成器。
    generator_resuming: bool,
    /// 当前恢复的生成器状态（供 Yield/YieldFrom 写回）。
    active_generator: Option<Shared<IteratorState>>,
    /// 嵌套 resume 的入口深度（对齐 `capture_fiber` 的 stop_*）。
    generator_run: Vec<GeneratorRunFrame>,
    /// Yield 刚产出的值，由 `run_interpreter` 转为 `InterpResult::Yielded`。
    pending_gen_yield: Option<Value>,
    /// 调试会话状态；`None` 时热路径仅多一次空检查。
    pub debug: Option<Shared<crate::debug::DebugState>>,
    /// `debug.is_some()` 的布尔缓存，热路径避免加载 Option 指针。
    pub(crate) debug_active: bool,
    /// `Optive test --cover`；与 debug 分开，不改热调用路径。
    pub cover: Option<Shared<crate::coverage::CoverageState>>,
    pub(crate) cover_active: bool,
    /// `std.test.each` 行结果，供测试运行器打印。
    pub test_case_log: Vec<String>,
    /// `std.test.tmp_dir` 创建的目录，用例结束后删。
    pub test_tmp_dirs: Vec<std::path::PathBuf>,
    /// `!const_names.is_empty()` 的布尔缓存，热路径 `StoreFast` 零额外加载。
    pub(crate) has_const_names: bool,
    /// `!pending_const.is_empty()` 缓存，避免热 `StoreGlobal` 每次查 HashSet。
    pub(crate) has_pending_const: bool,
    /// 运行时能力隔离：网络 / 文件系统 / 环境变量网关。默认全开。
    pub caps: crate::caps::Capabilities,
    /// 入口/项目宿主能力；依赖模块初始化会临时换成 `restrict_for_dependency`。
    pub host_caps: crate::caps::Capabilities,
    /// 若设置，`std.os.args()` 返回此列表（`run`/`up` 注入入口可见 argv）。
    pub argv_override: Option<Vec<String>>,
    output_sink: OutputSink,
    debug_eval_budget: Option<usize>,
    /// 宿主取消标志（embedding）；不进入热分派。
    pub(crate) host_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    pub metrics: Option<Shared<crate::metrics::Metrics>>,
    pub(crate) metrics_active: bool,
    /// JIT 配置、热点状态与统计（M0：只计数；不改变解释执行）。
    jit: crate::jit::JitVmState,
}

#[derive(Clone)]
pub(crate) struct EvalSnapshot {
    pub(crate) globals: SharedMap,
    pub(crate) locals_stack: Vec<Vec<Value>>,
    pub(crate) name_to_slot: Vec<Option<FxHashMap<String, usize>>>,
    local_consts: Vec<LocalConstState>,
    code: Arc<Vec<Instruction>>,
    hot_ops: Arc<[u8]>,
    hot_args: Arc<[i64]>,
    active_line_map: Arc<Vec<usize>>,
    active_column_map: Arc<Vec<usize>>,
    pc: usize,
    stack: Vec<StackVal>,
    functions: FxHashMap<String, Arc<FunctionObject>>,
    macros: FxHashMap<String, Arc<MacroObject>>,
    struct_defs: FxHashMap<String, Arc<crate::value::StructDef>>,
    enum_defs: FxHashMap<String, Arc<crate::value::EnumDef>>,
    variant_defs: FxHashMap<String, Arc<crate::value::VariantDef>>,
    script_global_names: Vec<String>,
    script_globals: Vec<Value>,
    script_frame_slots: usize,
    script_local_to_global: Vec<(usize, usize)>,
    lw_slots: Vec<StackVal>,
    lw_bases: Vec<usize>,
    lw_bases_sp: usize,
    lw_sp: usize,
    lw_base: usize,
    lw_depth: usize,
}

pub(crate) struct ActiveIter {
    state: Shared<IteratorState>,
}

enum StepAction {
    Push(Value),
    PushSmall(i64),
    Pop,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    LShift,
    RShift,
    Neg,
    Invert,
    Not,
    TruthyNot,
    And,
    Or,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    Is,
    IsNot,
    Load(String),
    LoadGlobal(usize),
    LoadMacro(String),
    Store(String),
    StoreGlobal(usize),
    NewVar {
        name: String,
        is_const: bool,
    },
    NewVarOrLoad(String),
    LoadFast(usize),
    StoreFast(usize),
    LoadFastSubImm {
        slot: usize,
        imm: i64,
    },
    LoadFastLeImm {
        slot: usize,
        imm: i64,
    },
    LoadFastLtImm {
        slot: usize,
        imm: i64,
    },
    LoadFastGtImm {
        slot: usize,
        imm: i64,
    },
    LoadFastEqImm {
        slot: usize,
        imm: i64,
    },
    LoadFastAddImmStore {
        slot: usize,
        imm: i64,
    },
    LoadFastAddStore {
        dst: usize,
        src: usize,
    },
    LoadFastSqrGt {
        sqr_slot: usize,
        rhs_slot: usize,
    },
    LoadFastModEq0 {
        lhs_slot: usize,
        rhs_slot: usize,
    },
    BindFast {
        slot: usize,
        name: String,
        is_const: bool,
    },
    EnterScope,
    LeaveScope,
    Label,
    Goto(usize),
    GotoIf(usize),
    GotoIfNot(usize),
    LoopCountdown(usize),
    Call {
        argc: usize,
    },
    CallGlobal {
        global_idx: usize,
        argc: usize,
    },
    CallSelf {
        argc: usize,
    },
    CallList,
    CallEx,
    MacroCall {
        argc: usize,
    },
    ListAppend,
    ListExtend,
    DictSet,
    SetAdd,
    Ret,
    RetFast(usize),
    RetLeave,
    VecNew(usize),
    DictNew(usize),
    SetNew(usize),
    TupleNew(usize),
    Index,
    IndexSet,
    SliceGet,
    SliceSet,
    DelIndex,
    DelName(String),
    DelAttr(String),
    GetAttr(String),
    StructNew {
        name: String,
        argc: usize,
    },
    VariantNew {
        name: String,
    },
    SetField(String),
    IterNew,
    IterNext,
    IterEnd,
    Throw,
    PushExc,
    EnterTry {
        catch_label: usize,
        else_label: usize,
        end_label: usize,
    },
    EndTry,
    PopTry,
    ExcMatch(String),
    IsList,
    ListLen,
    IsInstance(String),
    MatchEq,
    UnpackExact(usize),
    UnpackRest {
        before: usize,
        after: usize,
    },
    Rethrow,
    TypeCheck,
    /// 栈顶 Function：定义处求值并缓存类型注解。
    ResolveFuncTypes,
    FindMod(Vec<String>),
    FindModFile(String),
    RegisterExport(String),
    GoCall {
        argc: usize,
    },
    GoCallEx,
    GoValue,
    Await,
    Suspend,
    Yield,
    YieldFrom,
    SelectTryRecv,
    SelectTrySend,
    SelectPollTask,
    MakeDeadline,
    SelectPollDeadline,
    SelectIdle(usize),
    SelectBegin(usize),
    SelectNextIndex,
}

pub(crate) struct ModuleInitSnapshot {
    pub(crate) globals: SharedMap,
    pub(crate) functions: FxHashMap<String, Arc<FunctionObject>>,
    pub(crate) macros: FxHashMap<String, Arc<MacroObject>>,
    pub(crate) struct_defs: FxHashMap<String, Arc<crate::value::StructDef>>,
    pub(crate) overload_tables: FxHashMap<String, Vec<Arc<FunctionObject>>>,
    pub(crate) const_names: FxHashSet<String>,
    pub(crate) module_init_exports: Option<Shared<HashMap<String, Value>>>,
    pub(crate) code: Arc<Vec<Instruction>>,
    pub(crate) pc: usize,
    pub(crate) script_global_names: Vec<String>,
    pub(crate) script_globals: Vec<Value>,
    pub(crate) script_frame_slots: usize,
    pub(crate) script_local_to_global: Vec<(usize, usize)>,
    lw_slots: Vec<StackVal>,
    lw_bases: Vec<usize>,
    lw_bases_sp: usize,
    lw_sp: usize,
    lw_base: usize,
    lw_depth: usize,
}

impl Vm {
    #[must_use]
    pub fn new() -> Self {
        Self::with_workers(scheduler::configured_workers())
    }

    /// 构造指定 OS worker 数的 Vm（`1` = M:1；`>1` = M:N）。测试与嵌入宿主可绕过环境变量。
    #[must_use]
    pub fn with_workers(workers: usize) -> Self {
        Self::with_workers_gc(workers, crate::gc::GcMode::from_env())
    }

    /// 覆盖自动 GC 跟踪表阈值（测试用；不影响进程环境变量）。
    pub fn with_gc_threshold(mut self, threshold: usize) -> Self {
        self.gc_threshold = threshold.max(1);
        self
    }

    /// helper 线程认领任务的次数（M:1 为 0）。
    #[must_use]
    pub fn helper_runs(&self) -> usize {
        self.mn.helper_runs()
    }

    /// 覆盖 JIT 配置（测试 / 嵌入宿主）。对已启动的 helper worker 不追溯。
    #[must_use]
    pub fn with_jit_config(mut self, config: crate::jit::JitConfig) -> Self {
        self.jit = crate::jit::JitVmState::new(config);
        self
    }

    /// 覆盖协作切片预算（测试用；勿用进程级 `OPTIVE_SUSPEND_BUDGET`，以免污染并行测试）。
    pub fn with_suspend_budget(mut self, budget: usize) -> Self {
        let b = clamp_suspend_budget(budget);
        self.suspend_budget = b;
        self.budget_left = b;
        self
    }

    /// Per-VM instruction budget for bounded validation runs. Native calls and
    /// helper VMs are outside this counter; use one worker for validation.
    pub fn with_instruction_budget(mut self, budget: usize) -> Self {
        self.debug_eval_budget = Some(budget);
        self
    }

    pub fn set_output_sink(&mut self, sink: OutputSink) {
        // Workers share this cell, not a stale snapshot of the previous callback.
        let callback = sink.0.borrow().clone();
        *self.output_sink.0.borrow_mut() = callback;
    }

    pub fn set_host_cancel(&mut self, flag: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        self.host_cancel = Some(flag);
    }

    /// 安装入口能力，并记住宿主基线供依赖模块降权。
    pub fn install_caps(&mut self, caps: crate::caps::Capabilities) {
        self.host_caps = caps.clone();
        self.caps = caps;
    }

    pub fn write_output(&self, stream: OutputStream, text: &str) {
        self.output_sink.write(stream, text);
    }

    /// 指定 worker 数与 GC 模式（helper 与主线程共享同一 `SharedGc`）。
    #[must_use]
    pub fn with_workers_gc(workers: usize, gc_mode: crate::gc::GcMode) -> Self {
        Self::with_workers_gc_shared(
            workers,
            std::sync::Arc::new(crate::gc::SharedGc::with_mode(gc_mode)),
        )
    }

    /// 同 [`Self::with_workers_gc`]，并固定并行 marker 线程数（测试 / 基准）。
    #[must_use]
    pub fn with_workers_gc_markers(
        workers: usize,
        gc_mode: crate::gc::GcMode,
        markers: usize,
    ) -> Self {
        Self::with_workers_gc_shared(
            workers,
            std::sync::Arc::new(crate::gc::SharedGc::with_mode_markers(gc_mode, markers)),
        )
    }

    #[must_use]
    fn with_workers_gc_shared(workers: usize, gc: std::sync::Arc<crate::gc::SharedGc>) -> Self {
        let workers = workers.max(1);
        let mut vm = Self {
            code: Arc::new(Vec::new()),
            hot_ops: Arc::from([]),
            hot_args: Arc::from([]),
            active_lightweight_func: None,
            stack: Vec::with_capacity(STACK_INIT_CAP),
            stack_sp: 0,
            globals: SharedMap::new(),
            locals_stack: Vec::new(),
            name_to_slot: Vec::new(),
            local_consts: Vec::new(),
            func_stack: Vec::new(),
            func_frames: Vec::new(),
            pc: 0,
            active_line_map: Arc::new(Vec::new()),
            active_column_map: Arc::new(Vec::new()),
            struct_defs: SharedTable::new(),
            struct_constructions: Vec::new(),
            enum_defs: SharedTable::new(),
            variant_defs: SharedTable::new(),
            functions: SharedTable::new(),
            macros: SharedTable::new(),
            const_macro_names: Box::default(),
            try_stack: Vec::new(),
            sync_call_floors: Vec::new(),
            active_exception: None,
            scheduler_exception_roots: Vec::new(),
            iterators: Vec::new(),
            const_names: FxHashSet::default(),
            pending_const: FxHashSet::default(),
            module_cache: FxHashMap::default(),
            builtin_modules: FxHashMap::default(),
            module_init_exports: None,
            macro_eval_scopes: Vec::new(),
            convert_tables: FxHashMap::default(),
            source_file: "<script>".into(),
            current_source: None,
            last_error_stack: Vec::new(),
            keep_task_error_stack: false,
            import_base: std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
            dep_map: std::collections::HashMap::new(),
            current_package_id: "__root__".into(),
            package_root: None,
            bundle: None,
            overload_tables: SharedTable::new(),
            primitive_methods: FxHashMap::default(),
            user_call_frames: Vec::new(),
            user_call_deferred: false,
            nested_user_call_suspended: false,
            script_global_names: Vec::new(),
            script_globals: Vec::new(),
            script_global_index: FxHashMap::default(),
            script_frame_slots: 0,
            script_local_to_global: Vec::new(),
            local_fn_hot: Vec::new(),
            annotation_bind_env: None,
            local_frame_pool: Vec::new(),
            call_args_buf: Vec::with_capacity(CALL_ARGS_BUF_INIT_CAP),
            fast_ret_pcs: Vec::with_capacity(FAST_RET_PCS_INIT_CAP),
            fast_ret_sp: 0,
            lw_slots: Vec::with_capacity(LW_SLOTS_INIT_CAP),
            lw_bases: Vec::with_capacity(LW_BASES_INIT_CAP),
            lw_bases_sp: 0,
            lw_sp: 0,
            lw_base: 0,
            lw_depth: 0,
            lw_entry_pc: 0,
            lw_frame_slots: 0,
            cached_max_depth: max_call_depth(),
            pending_ret: None,
            hot_failed: false,
            hot_error: None,
            gc,
            gc_threshold: gc_auto_threshold(),
            list_element_contracts: FxHashMap::default(),
            dict_contracts: FxHashMap::default(),
            set_element_contracts: FxHashMap::default(),
            protocols: SharedTable::new(),
            ready_tasks: VecDeque::new(),
            task_fibers: FxHashMap::default(),
            mn: {
                // placeholder; overwritten below after stealer registration
                MnScheduler::new(1)
            },
            local_worker: scheduler::new_local_worker(),
            mn_parallel: false,
            mn_primary: true,
            mn_idle_rounds: 0,
            seen_global_write_seq: 0,
            select_fair_order: Vec::new(),
            select_fair_pos: 0,
            select_rng: 0x00C0_FFEE_u64 ^ std::time::Instant::now().elapsed().as_nanos() as u64,
            debug_break_requested: false,
            debug_paused_tasks: Vec::new(),
            gc_auto_cooldown_until: None,
            gc_auto_cooldown_hold_count: 0,
            sched_depth: 0,
            block_suspend: false,
            sync_blocked: false,
            sync_wait_epoch: u64::MAX,
            call_retry_armed: false,
            ffi_cfg: crate::ffi::FfiRuntimeConfig::from_env(),
            ffi_wait: None,
            native_wait: None,
            pending_poll_retry: None,
            sync_wait_resume: None,
            native_wait_deadline: None,
            main_timeouts: Vec::new(),
            pending_timeout: false,
            task_ctx: None,
            in_ffi_callback: false,
            suspend_budget: clamp_suspend_budget(suspend_budget_default()),
            budget_left: clamp_suspend_budget(suspend_budget_default()),
            pending_suspend: false,
            pending_main_yield: false,
            script_globals_map_dirty: false,
            generator_resuming: false,
            active_generator: None,
            generator_run: Vec::new(),
            pending_gen_yield: None,
            debug: None,
            debug_active: false,
            cover: None,
            cover_active: false,
            test_case_log: Vec::new(),
            test_tmp_dirs: Vec::new(),
            has_const_names: false,
            has_pending_const: false,
            caps: crate::caps::Capabilities::full(),
            host_caps: crate::caps::Capabilities::full(),
            argv_override: None,
            output_sink: OutputSink::default(),
            debug_eval_budget: None,
            host_cancel: None,
            metrics: None,
            metrics_active: false,
            jit: crate::jit::JitVmState::new(crate::jit::JitConfig::from_env()),
        };
        let mn = MnScheduler::new(workers);
        mn.register_stealer(vm.local_worker.stealer());
        vm.mn = mn;
        vm.mn_parallel = workers > 1;
        builtins::install_globals(&mut vm);
        type_registry::install_core_types(&mut vm);
        crate::enum_variant::install_standard_variants(&mut vm);
        module::install_std(&mut vm);
        if vm.mn_parallel {
            let started = vm.spawn_helper_workers();
            if started + 1 < workers {
                eprintln!(
                    "optive: 仅 {started}/{} 个 helper worker 启动成功，并行能力下降",
                    workers.saturating_sub(1)
                );
            }
            if started == 0 {
                // 一个 helper 都起不来：回退 M:1，避免任务无人执行。
                eprintln!("optive: helper worker 全部启动失败，回退为单 worker（M:1）");
                vm.mn.shrink_to_single();
                vm.mn_parallel = false;
            }
        }
        crate::gc::install_current_gc(vm.gc.clone());
        vm
    }

    #[cfg(feature = "python")]
    pub(crate) fn python_runtime(&self) -> Option<Arc<crate::runtime::python::Port>> {
        self.ffi_cfg.python_runtime()
    }

    #[cfg(feature = "python")]
    pub(crate) fn attach_python_runtime(&self, port: Arc<crate::runtime::python::Port>) {
        self.ffi_cfg.attach_python_runtime(port);
    }

    /// 强制全局 FFI 锁（等同 `OPTIVE_FFI_SERIAL=1`）。
    /// 写入与 helper 共享的配置，使已 fork 的 worker 立刻生效。
    pub fn with_ffi_serial(self, serial: bool) -> Self {
        self.ffi_cfg.set_serial(serial);
        self
    }

    /// FFI 卸荷池线程数；`0` 关闭卸荷（默认）。等同 `OPTIVE_FFI_THREADS`。
    pub fn with_ffi_threads(self, n: usize) -> Self {
        self.ffi_cfg.set_threads(n);
        self
    }

    pub(crate) fn ffi_serial(&self) -> bool {
        self.ffi_cfg.serial()
    }

    pub(crate) fn ffi_threads(&self) -> usize {
        self.ffi_cfg.threads()
    }

    /// 仅在任务纤程内卸荷（可 `block_suspend` 让出 worker）。
    pub(crate) const fn can_offload_ffi(&self) -> bool {
        self.sched_depth > 0 && self.task_ctx.is_some()
    }

    pub(crate) fn set_ffi_wait(&mut self, pending: std::sync::Arc<crate::ffi_pool::FfiPending>) {
        self.ffi_wait = Some(pending);
    }

    pub(crate) fn ffi_wait_still_pending(&self) -> bool {
        match &self.ffi_wait {
            Some(p) => !p.is_ready(),
            None => false,
        }
    }

    pub(crate) fn take_ready_ffi_wait(
        &mut self,
    ) -> Option<std::result::Result<(crate::ffi::RetStorage, i32), String>> {
        let p = self.ffi_wait.as_ref()?.clone();
        let ready = p.try_take()?;
        self.ffi_wait = None;
        Some(ready)
    }

    /// 将 v 中的堆容器（List / Dict / Iterator / Cell / Struct）登记到 GC 跟踪表。
    /// 新建容器后调用，以便后续 collect 能发现并清扫未达环。
    pub(crate) fn track_value(&mut self, v: &Value) {
        match v {
            Value::List(rc) => self.gc.track_list(rc),
            Value::Dict(rc) => self.gc.track_dict(rc),
            Value::Set(rc) => self.gc.track_set(rc),
            Value::Deque(rc) => self.gc.track_deque(rc),
            Value::Heap(rc) => self.gc.track_heap(rc),
            Value::Iterator(rc) => self.gc.track_iter(rc),
            Value::Cell(rc) => self.gc.track_cell(rc),
            Value::Struct(rc) => self.gc.track_struct(rc),
            _ => {}
        }
    }

    /// 跟踪表过大时自动清扫环，避免无人调用 `gc()` 时 Weak 表无限增长。
    fn maybe_auto_gc(&mut self) {
        let count = self.gc.tracked_count();
        let requested = self.mn_parallel && self.mn_primary && self.mn.take_gc_request();
        if count < self.gc_threshold && !requested {
            return;
        }
        // Helper 不发起 STW：只登记请求并修剪死 Weak，避免与 primary 双端握手死锁。
        if self.mn_parallel && !self.mn_primary {
            self.mn.request_gc();
            let _ = self.gc.prune_dead();
            return;
        }
        // STW 失败后冷却：避免 tracked_count 仍超阈时反复打满 begin_stw 超时。
        if let Some(until) = self.gc_auto_cooldown_until
            && std::time::Instant::now() < until
            && count <= self.gc_auto_cooldown_hold_count
        {
            if requested {
                self.mn.request_gc();
            }
            return;
        }
        self.gc_collect();
    }

    /// 标记-清扫环收集：从根出发标记可达堆对象，再清空不可达容器内部。
    /// - `OPTIVE_GC_MODE=concurrent`（默认）：M:N 大堆走并发协议；M:1/小堆自适应 STW
    /// - `OPTIVE_GC_MODE=stw`：强制完整 STW 标记+清扫
    /// - M:N helper 调用时转为 `request_gc` + `prune_dead`（仅 primary 做 STW）
    pub fn gc_collect(&mut self) -> usize {
        use crate::gc::GcMode;
        use std::sync::atomic::Ordering;
        if self.mn_parallel && !self.mn_primary {
            self.mn.request_gc();
            return self.gc.prune_dead();
        }
        let t0 = std::time::Instant::now();
        let gc = self.gc.clone();
        let Some(_collect_guard) = gc.collect_lock.try_lock() else {
            // 已有收集在进行
            return 0;
        };
        let need_stw = self.mn_parallel;
        let stw_ok = if need_stw { self.mn.begin_stw() } else { true };

        let cleared = if stw_ok {
            #[cfg(feature = "python")]
            let can_collect = crate::runtime::python::collect_at_safepoint(self);
            #[cfg(not(feature = "python"))]
            let can_collect = true;
            let cleared = if can_collect {
                match gc.mode() {
                    GcMode::Stw => gc.collect_stw_inner(self),
                    GcMode::Concurrent => self.gc_collect_concurrent_phased(),
                }
            } else {
                0
            };
            if need_stw {
                self.mn.end_stw();
            }
            self.gc_auto_cooldown_until = None;
            self.gc_auto_cooldown_hold_count = 0;
            cleared
        } else {
            // 握手失败：冷却后重试，不永久跳过环收集。
            let n = self.mn.note_stw_failure();
            gc.stw_fallback_count.fetch_add(1, Ordering::Relaxed);
            if n == 1 || n.is_multiple_of(64) {
                eprintln!("optive: GC stop-the-world 超时（累计 {n} 次），本轮回退冷却后重试");
            }
            let hold = gc.tracked_count();
            self.gc_auto_cooldown_hold_count = hold;
            self.gc_auto_cooldown_until = Some(std::time::Instant::now() + Self::gc_stw_cooldown());
            0
        };

        let collect_ns = t0.elapsed().as_nanos() as u64;
        let stw_ns = gc.last_stw_ns.load(Ordering::Relaxed);
        if stw_ok {
            gc.note_collect_stats(stw_ns, collect_ns, cleared);
        } else {
            gc.last_collect_ns.store(collect_ns, Ordering::Relaxed);
        }
        cleared
    }

    /// concurrent：Prepare(STW 中) → 放行 mutator 并并行标记 → Terminate+Sweep(再 STW)。
    /// `last_stw_ns` 只累计真实停顿（prepare + terminate/sweep），不含并发标记段。
    ///
    /// 自适应：无并行 mutator，或跟踪对象过少时，并发协议的握手/线程开销大于收益，
    /// 直接走与 `stw` 相同的 `collect_stw_inner`，使默认 `concurrent` 在常见负载下接近 STW。
    fn gc_collect_concurrent_phased(&mut self) -> usize {
        use std::sync::atomic::Ordering;

        // M:1：没有可与标记重叠的 mutator，STW 严格更优。
        if !self.mn_parallel {
            return self.gc.collect_stw_inner(self);
        }
        // 小堆：thread spawn + 双段握手主导墙钟。
        const CONCURRENT_MIN_TRACKED: usize = 256;
        if self.gc.tracked_count() < CONCURRENT_MIN_TRACKED {
            return self.gc.collect_stw_inner(self);
        }

        let mut stw_ns = 0u64;

        // Prepare（已在外层 STW 中）
        let prep_t0 = std::time::Instant::now();
        self.gc.concurrent_prepare_roots(self);
        stw_ns += prep_t0.elapsed().as_nanos() as u64;

        // 放行 mutator，进入并发标记（此段不算 STW）
        self.mn.end_stw();
        self.gc.concurrent_mark_drain();
        // 终止前在 mutator 仍跑时尽量排空脏卡，缩短第二段 STW。
        for _ in 0..8 {
            if self.gc.concurrent_flush_dirty_to_gray() == 0 {
                break;
            }
            self.gc.concurrent_mark_drain();
        }

        // 终止 + 清扫：再停世界
        let term_t0 = std::time::Instant::now();
        let stw2 = self.mn.begin_stw();
        if !stw2 {
            self.gc.set_marking(false);
            let n = self.mn.note_stw_failure();
            self.gc.stw_fallback_count.fetch_add(1, Ordering::Relaxed);
            if n == 1 || n.is_multiple_of(64) {
                eprintln!("optive: GC terminate STW 超时（累计 {n} 次），本轮回退冷却后重试");
            }
            let hold = self.gc.tracked_count();
            self.gc_auto_cooldown_hold_count = hold;
            self.gc_auto_cooldown_until = Some(std::time::Instant::now() + Self::gc_stw_cooldown());
            let stw3 = self.mn.begin_stw();
            let cleared = if stw3 {
                self.gc.collect_stw_inner(self)
            } else {
                0
            };
            stw_ns += term_t0.elapsed().as_nanos() as u64;
            self.gc.last_stw_ns.store(stw_ns, Ordering::Relaxed);
            return cleared;
        }
        let cleared = match self.gc.concurrent_terminate(self) {
            Some(marked) => self.gc.sweep_marked(&marked),
            None => {
                // 脏卡未收敛：完整 STW 收集，避免带着不完整 marked 清扫。
                self.gc.collect_stw_inner(self)
            }
        };
        stw_ns += term_t0.elapsed().as_nanos() as u64;
        self.gc.last_stw_ns.store(stw_ns, Ordering::Relaxed);
        // 保持 STW，由外层 end_stw
        cleared
    }

    fn gc_stw_cooldown() -> std::time::Duration {
        // 短冷却即可抑制风暴；勿与 STW 超时同量级（否则对照墙钟被冷却主导）。
        std::env::var("OPTIVE_GC_COOLDOWN_MS")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|&n: &u64| n > 0)
            .map_or(
                std::time::Duration::from_millis(50),
                std::time::Duration::from_millis,
            )
    }

    /// 将本 Vm 局部根推入工作表（不含共享 fiber / parked / scheduled）。
    pub(crate) fn gc_push_local_roots(&self, worklist: &mut Vec<Value>) {
        for v in self.stack.get(..self.stack_sp).unwrap_or(&[]) {
            worklist.push(v.to_value());
        }
        for v in &self.lw_slots[..self.lw_sp.min(self.lw_slots.len())] {
            worklist.push(v.to_value());
        }
        for frame in &self.locals_stack {
            for v in frame {
                worklist.push(v.clone());
            }
        }
        for v in &self.script_globals {
            worklist.push(v.clone());
        }
        for v in self.globals.values() {
            worklist.push(v.clone());
        }
        let push_func = |worklist: &mut Vec<Value>, f: &Arc<FunctionObject>| {
            worklist.push(Value::Function(f.clone()));
            if let Some(cap) = &f.captured {
                worklist.extend(cap.values().cloned());
            }
        };
        for f in self.functions.values() {
            push_func(worklist, &f);
        }
        for f in &self.func_stack {
            push_func(worklist, f);
        }
        for def in self.struct_defs.values() {
            for f in def.field_defaults.iter().flatten() {
                push_func(worklist, f);
            }
        }
        for (instance, _) in &self.struct_constructions {
            worklist.push(Value::Struct(instance.clone()));
        }
        if let Some(exc) = &self.active_exception {
            worklist.push(exc.clone());
        }
        worklist.extend(self.scheduler_exception_roots.iter().cloned());
        worklist.extend(self.mn.sleeping_task_values());
        for it in &self.iterators {
            worklist.push(Value::Iterator(it.state.clone()));
        }
        for dt in self.convert_tables.values() {
            worklist.push(Value::Dispatch(dt.clone()));
        }
        for fns in self.overload_tables.values() {
            for f in fns {
                push_func(worklist, &f);
            }
        }
        for m in self.module_cache.values() {
            worklist.push(Value::Module(m.clone()));
        }
        for m in self.builtin_modules.values() {
            worklist.push(Value::Module(m.clone()));
        }
        if let Some(e) = &self.module_init_exports {
            for v in e.borrow().values() {
                worklist.push(v.clone());
            }
        }
        for scope in &self.macro_eval_scopes {
            worklist.extend(scope.bindings.values().cloned());
            if let Some(environment) = &scope.environment {
                worklist.extend(environment.globals.borrow().values().cloned());
            }
        }
        for fr in &self.user_call_frames {
            if let Some(cap) = &fr.func.captured {
                worklist.extend(cap.values().cloned());
            }
        }
        // JIT native 调用链持有被调函数与模块全局环境（尚未物化为解释器帧）。
        for entry in self.jit.call_targets.values() {
            push_func(worklist, &entry.func);
        }
        for env in self.jit.frame_envs.iter().flatten() {
            worklist.extend(env.globals.borrow().values().cloned());
        }
        if let Some(generator) = &self.active_generator {
            worklist.push(Value::Iterator(generator.clone()));
        }
        if let Some(v) = &self.pending_gen_yield {
            worklist.push(v.clone());
        }
        worklist.extend(self.gc.ffi_pins_snapshot());
    }

    fn gc_push_fiber_roots(fiber: &TaskFiber, worklist: &mut Vec<Value>) {
        if let Some((callable, args, kwargs)) = &fiber.retry_poll {
            worklist.push(callable.clone());
            worklist.extend(args.iter().cloned());
            worklist.extend(kwargs.values().cloned());
        }
        if let Some(exc) = &fiber.active_exception {
            worklist.push(exc.clone());
        }
        for v in &fiber.stack {
            worklist.push(v.to_value());
        }
        for frame in &fiber.locals_stack {
            for v in frame {
                worklist.push(v.clone());
            }
        }
        for v in &fiber.lw_slots {
            worklist.push(v.to_value());
        }
        for f in &fiber.func_stack {
            worklist.push(Value::Function(f.clone()));
            if let Some(cap) = &f.captured {
                worklist.extend(cap.values().cloned());
            }
        }
        for it in &fiber.iterators {
            worklist.push(Value::Iterator(it.state.clone()));
        }
        for fr in &fiber.user_call_frames {
            if let Some(cap) = &fr.func.captured {
                worklist.extend(cap.values().cloned());
            }
        }
    }

    /// 完整根集：本地 + 就绪队列 + fiber 仓；M:N 再加 parked helper 根与已调度任务弱表。
    pub(crate) fn gc_push_all_roots(&self, worklist: &mut Vec<Value>) {
        self.services().push_roots(worklist);
        #[cfg(feature = "python")]
        crate::runtime::python::roots(&self.gc, worklist);
        self.gc_push_local_roots(worklist);
        for t in &self.ready_tasks {
            worklist.push(Value::Task(t.clone()));
        }
        for fiber in self.task_fibers.values() {
            Self::gc_push_fiber_roots(fiber, worklist);
        }
        if self.mn_parallel {
            {
                let fibers = self.mn.fibers.lock();
                for fiber in fibers.values() {
                    Self::gc_push_fiber_roots(fiber, worklist);
                }
            }
            worklist.extend(self.mn.take_parked_roots());
            worklist.extend(self.mn.scheduled_task_values());
        }
    }

    /// 安全点：发布本 Vm 根快照并响应 STW。
    pub(crate) fn poll_gc_safepoint(&mut self) {
        if !self.mn_parallel {
            return;
        }
        if !self
            .mn
            .stw_requested
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return;
        }
        let mut roots = Vec::new();
        self.gc_push_local_roots(&mut roots);
        self.mn.poll_safepoint_with_roots(Some(roots));
    }

    pub fn register_builtin_module(&mut self, name: &str, module: Shared<ModuleObject>) {
        self.builtin_modules.insert(name.to_string(), module);
    }

    pub(crate) fn snapshot_for_module_init(&self) -> ModuleInitSnapshot {
        ModuleInitSnapshot {
            globals: self.globals.clone(),
            functions: self.functions.snapshot_map(),
            macros: self.macros.snapshot_map(),
            struct_defs: self.struct_defs.snapshot_map(),
            overload_tables: self.overload_tables.snapshot_map(),
            const_names: self.const_names.clone(),
            module_init_exports: self.module_init_exports.clone(),
            code: self.code.clone(),
            pc: self.pc,
            script_global_names: self.script_global_names.clone(),
            script_globals: self.script_globals.clone(),
            script_frame_slots: self.script_frame_slots,
            script_local_to_global: self.script_local_to_global.clone(),
            lw_slots: self.lw_slots.clone(),
            lw_bases: self.lw_bases.clone(),
            lw_bases_sp: self.lw_bases_sp,
            lw_sp: self.lw_sp,
            lw_base: self.lw_base,
            lw_depth: self.lw_depth,
        }
    }

    pub(crate) fn begin_module_init(
        &mut self,
        snap: &ModuleInitSnapshot,
        package_name: &str,
    ) -> Shared<HashMap<String, Value>> {
        // 模块 init 换新表，避免 clear 共享 Arc 误伤调用方 / 其他 worker
        self.globals = SharedMap::new();
        self.const_names.clear();
        self.has_const_names = false;
        self.pending_const.clear();
        self.has_pending_const = false;
        self.op_clear();
        self.locals_stack.clear();
        self.name_to_slot.clear();
        self.local_consts.clear();
        self.func_stack.clear();
        self.active_lightweight_func = None;
        self.func_frames.clear();
        self.active_line_map = Arc::new(Vec::new());
        self.active_column_map = Arc::new(Vec::new());
        self.try_stack.clear();
        self.active_exception = None;
        self.iterators.clear();

        builtins::install_globals(self);
        type_registry::install_core_types(self);
        // 新 globals 表也要挂上内置模块根（std 等），否则模块内
        // `std.text.codepoints(s)` 这类全限定路径会解析成 None，
        // 而顶层脚本里同样的写法是可用的。
        let builtin_roots: Vec<(String, Shared<ModuleObject>)> = self
            .builtin_modules
            .iter()
            .map(|(name, module)| (name.clone(), module.clone()))
            .collect();
        for (name, module) in builtin_roots {
            self.globals.insert(name, Value::Module(module));
        }
        self.globals
            .insert("__package__".into(), Value::Text(package_name.to_string()));

        // 勿把调用方脚本快帧 flush 进模块 SharedMap；load_program 会重建模块帧。
        self.script_frame_slots = 0;
        self.script_local_to_global.clear();
        self.lw_bases_sp = 0;
        self.lw_sp = 0;
        self.lw_base = 0;
        self.lw_depth = 0;
        self.local_fn_hot.clear();

        let exports = Shared::new(HashMap::new());
        self.module_init_exports = Some(exports.clone());

        self.functions.replace_with(snap.functions.clone());
        self.macros.replace_with(snap.macros.clone());
        self.struct_defs.replace_with(snap.struct_defs.clone());
        self.overload_tables
            .replace_with(snap.overload_tables.clone());
        exports
    }

    pub(crate) fn finish_module_init(
        &mut self,
        snap: ModuleInitSnapshot,
        new_functions: HashMap<String, Arc<FunctionObject>>,
        new_macros: HashMap<String, Arc<MacroObject>>,
        new_struct_defs: HashMap<String, Arc<crate::value::StructDef>>,
        new_overloads: FxHashMap<String, Vec<Arc<FunctionObject>>>,
    ) {
        self.globals = snap.globals;
        self.functions.replace_with(snap.functions);
        self.macros.replace_with(snap.macros);
        self.struct_defs.replace_with(snap.struct_defs);
        self.overload_tables.replace_with(snap.overload_tables);
        self.const_names = snap.const_names;
        self.has_const_names = !self.const_names.is_empty();
        self.module_init_exports = snap.module_init_exports;
        self.code = snap.code;
        let hot = crate::hot_code::HotCode::encode(&self.code);
        self.hot_ops = hot.ops;
        self.hot_args = hot.args;
        self.pc = snap.pc;
        self.op_clear();
        self.locals_stack.clear();
        self.name_to_slot.clear();
        self.local_consts.clear();
        self.func_stack.clear();
        self.active_lightweight_func = None;
        self.func_frames.clear();
        self.active_line_map = Arc::new(Vec::new());
        self.active_column_map = Arc::new(Vec::new());
        self.try_stack.clear();
        self.active_exception = None;
        self.iterators.clear();
        self.functions.extend(new_functions);
        self.macros.extend(new_macros);
        self.struct_defs.extend(new_struct_defs);
        self.overload_tables.extend(new_overloads);
        self.script_global_names = snap.script_global_names;
        self.script_globals = snap.script_globals;
        self.rebuild_script_global_index();
        self.script_frame_slots = snap.script_frame_slots;
        self.script_local_to_global = snap.script_local_to_global;
        self.lw_slots = snap.lw_slots;
        self.lw_bases = snap.lw_bases;
        self.lw_bases_sp = snap.lw_bases_sp;
        self.lw_sp = snap.lw_sp;
        self.lw_base = snap.lw_base;
        self.lw_depth = snap.lw_depth;
        // 模块 run 填过 local_fn_hot；必须按调用方平行槽重建，否则 CallGlobal 会打到未挂 env 的模块函数。
        self.rebuild_local_fn_hot();
    }

    pub fn load_program(&mut self, program: CompiledProgram) -> Result<()> {
        self.gc.bump_jit_epoch();
        validate_program(&program)?;
        // 每个代码块使用全新操作数栈与调用状态——REPL 复用同一 Vm，
        // 不得把先前表达式的结果残留到后续语句之下。
        self.op_clear();
        self.user_call_frames.clear();
        self.func_stack.clear();
        self.func_frames.clear();
        self.locals_stack.clear();
        self.name_to_slot.clear();
        self.local_consts.clear();
        self.try_stack.clear();
        self.active_exception = None;
        self.user_call_deferred = false;
        self.fast_ret_sp = 0;
        self.lw_bases_sp = 0;
        self.lw_sp = 0;
        self.lw_base = 0;
        self.lw_depth = 0;
        self.pending_ret = None;
        self.hot_failed = false;
        self.hot_error = None;
        self.last_error_stack.clear();

        self.code = Arc::new(program.code);
        self.hot_ops = program.hot.ops.clone();
        self.hot_args = program.hot.args.clone();
        self.active_line_map = Arc::new(program.line_map);
        self.active_column_map = Arc::new(program.column_map);
        self.struct_defs.extend(program.struct_defs);
        self.enum_defs.extend(program.enum_defs);
        self.variant_defs.extend(program.variant_defs);
        self.functions.extend(program.functions);
        self.macros.extend(program.macros);
        self.const_macro_names
            .extend(program.const_macro_names.iter().cloned());
        self.overload_tables.extend(program.overload_tables);
        self.protocols.extend(program.protocols);
        self.globals
            .insert("__package__".into(), Value::Text("__main__".into()));
        // 换程序后旧脚本的 OSR 产物与采样意图全部失效，避免切入上一份字节码。
        self.jit.script_jit = None;
        self.jit.script_jit_attempted = false;
        self.jit.script_jit_hot = false;
        self.jit.func_osr_pending = None;
        self.pc = 0;
        // REPL 多次 load：热 Store 可能只写平行槽；重建表前刷入 SharedMap，
        // 否则下一行读到 NewVar 的 none（如 `acc = acc + 5`）。
        self.flush_script_globals_to_map();
        self.script_frame_slots = program.script_frame_slots;
        self.script_local_to_global = program.script_local_to_global;
        self.init_script_globals(program.global_names);
        self.prepare_script_fast_frame();
        type_registry::install_core_types(self);
        Ok(())
    }

    /// 重置解释器执行状态（保留已加载程序与全局定义），供 benchmark / REPL 复用同一 VM。
    pub fn reset_execution(&mut self) {
        self.pc = 0;
        self.op_clear();
        self.locals_stack.clear();
        self.name_to_slot.clear();
        self.local_consts.clear();
        self.user_call_frames.clear();
        self.func_stack.clear();
        self.func_frames.clear();
        self.try_stack.clear();
        self.active_exception = None;
        self.iterators.clear();
        self.user_call_deferred = false;
        self.fast_ret_sp = 0;
        self.lw_slots.clear();
        self.lw_bases_sp = 0;
        self.lw_sp = 0;
        self.lw_base = 0;
        self.lw_depth = 0;
        self.lw_entry_pc = 0;
        self.lw_frame_slots = 0;
        self.pending_ret = None;
        self.jit.func_osr_pending = None;
        self.hot_failed = false;
        self.hot_error = None;
        self.local_fn_hot.clear();
        self.prepare_script_fast_frame();
    }

    /// 清掉顶层 `const` 绑定并回到入口，使同一已加载程序可再跑一遍。
    ///
    /// 保留 M:N worker 池。`reset_execution` 不够：`const` 仍在 `const_names` 里。
    pub fn reset_script_bindings(&mut self) {
        self.reset_execution();
        self.const_names.clear();
        self.has_const_names = false;
        self.pending_const.clear();
        self.has_pending_const = false;
    }

    pub(crate) fn snapshot_module_global_env(&mut self) -> ModuleGlobalEnv {
        self.flush_script_fast_locals();
        self.flush_script_globals_to_map();
        let mut map = self.globals.deep_clone();
        // 顶层热路径可能只更新 script_globals；快照前合并。
        // 槽为 none 时勿覆盖 SharedMap 里已有的非 none（NewVar 初值 none + Store 只写了 map）。
        for (idx, name) in self.script_global_names.iter().enumerate() {
            if name.is_empty() {
                continue;
            }
            if let Some(v) = self.script_globals.get(idx) {
                if matches!(v, Value::None)
                    && map.get(name).is_some_and(|x| !matches!(x, Value::None))
                {
                    continue;
                }
                map.insert(name.clone(), v.clone());
            }
        }
        ModuleGlobalEnv {
            global_names: self.script_global_names.clone(),
            globals: std::sync::Arc::new(crate::shared::SyncCell::new(map.into_iter().collect())),
            package_id: self.current_package_id.clone(),
            package_root: self.package_root.clone(),
            finalized: true,
        }
    }

    /// Package owning the currently executing user function. Module functions keep
    /// their defining package identity even when called by the root program or by a
    /// function from another package. Compile/cache placeholder environments have an
    /// empty identity and deliberately fall back to the ambient module context.
    pub(crate) fn active_package_id(&self) -> &str {
        self.user_call_frames
            .iter()
            .rev()
            .filter_map(|frame| frame.func.module_env.as_deref())
            .map(|env| env.package_id.as_str())
            .find(|id| !id.is_empty())
            .unwrap_or(self.current_package_id.as_str())
    }

    pub fn run(&mut self) -> Result<Value> {
        self.fail_if_host_cancelled()?;
        // 脚本 OSR 仅在入口（pc==0）编译：上一轮采样变热登记的意图在这里兑现，
        // 编译完即可从入口切入 native。单次 run 的场景永远不会走到这里，零额外成本。
        if self.jit.script_jit_hot && self.pc == 0 && self.jit.script_jit.is_none() {
            self.maybe_compile_script();
        }
        if let Some(result) = self.try_jit_script_call() {
            return result;
        }
        match self.run_interpreter(None)? {
            InterpreterResult::Value(Some(v)) => Ok(v),
            InterpreterResult::Value(None) => Ok(self.stack_top()),
            InterpreterResult::Suspended => Err(RuntimeError::msg(
                "internal error: main fiber suspended unexpectedly",
            )),
            InterpreterResult::DebugBreak => Err(RuntimeError::msg(
                "internal error: debug break without debugger session",
            )),
            InterpreterResult::Yielded(_) => Err(RuntimeError::msg(
                "internal error: generator yield outside iterator",
            )),
        }
    }

    /// 调试会话：跑到断点/步进停点，或程序结束。
    pub fn run_until_debug_break(&mut self) -> Result<Option<Value>> {
        self.resume_debug_paused_tasks();
        match self.run_interpreter(None)? {
            InterpreterResult::Value(Some(v)) => Ok(Some(v)),
            InterpreterResult::Value(None) => Ok(Some(self.stack_top())),
            InterpreterResult::DebugBreak => Ok(None),
            InterpreterResult::Suspended => Err(RuntimeError::msg(
                "internal error: main fiber suspended unexpectedly",
            )),
            InterpreterResult::Yielded(_) => Err(RuntimeError::msg(
                "internal error: generator yield outside iterator",
            )),
        }
    }

    fn resume_debug_paused_tasks(&mut self) {
        let paused = std::mem::take(&mut self.debug_paused_tasks);
        self.debug_break_requested = false;
        for task in paused {
            {
                let mut inner = task.borrow_mut();
                inner.debug_paused = false;
            }
            self.enqueue_task(task);
        }
    }

    /// 任务命中调试停点：挂起纤程且不入就绪队列，并通知主循环。
    fn park_task_for_debug(&mut self) {
        let Some(ctx) = self.task_ctx.take() else {
            self.debug_break_requested = true;
            return;
        };
        let task = ctx.task.clone();
        let key = Self::task_ptr_key(&task);
        let fiber = self.capture_fiber(&ctx);
        self.fiber_insert(key, fiber);
        {
            let mut inner = task.borrow_mut();
            inner.state = TaskState::Suspended;
            inner.debug_paused = true;
        }
        if !self
            .debug_paused_tasks
            .iter()
            .any(|t| Shared::ptr_eq(t, &task))
        {
            self.debug_paused_tasks.push(task);
        }
        self.debug_break_requested = true;
    }

    #[inline]
    fn check_debug_pause(&mut self) -> Option<InterpreterResult> {
        let dbg = self.debug.clone()?;
        let mut state = dbg.borrow_mut();
        if crate::debug::should_pause(self, &mut state) {
            crate::debug::mark_stopped(self, &mut state);
            return Some(InterpreterResult::DebugBreak);
        }
        None
    }

    /// 完成 `pending_ret` 里的返回：恢复调用者帧并压入返回值。
    /// 热路径与冷路径（`step()` 执行 Ret/RetFast 回退）共用。
    fn finish_pending_return(
        &mut self,
        until_depth: Option<usize>,
    ) -> Result<Option<InterpreterResult>> {
        if self.user_call_frames.is_empty() {
            self.flush_script_fast_locals();
        }
        if self.lw_depth > 0 && self.fast_ret_sp == 0 {
            self.pop_lightweight_frame();
        }
        let (leave, result_sv) = self
            .pending_ret
            .take()
            .expect("pending_ret set when finishing a pending return (theoretically unreachable)");
        let result = result_sv.into_value();
        if let Some(ret) = self.complete_user_return_instruction(leave, result)? {
            return Ok(Some(InterpreterResult::Value(Some(ret))));
        }
        if until_depth.is_some_and(|d| self.user_call_frames.len() == d) {
            return Ok(Some(InterpreterResult::Value(self.op_last_value())));
        }
        Ok(None)
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        if self.mn_primary {
            self.services().close_all();
        }
        if self.mn_primary && self.mn_parallel {
            self.mn.shutdown();
        }
    }
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod bytecode_validation_tests {
    use super::*;

    #[test]
    fn load_program_rejects_forged_hot_bytecode() {
        let mut program = crate::compile("1\n").expect("test program should compile");
        let mut ops = program.hot.ops.to_vec();
        assert!(!ops.is_empty());
        ops[0] = crate::hot_code::H_RET_FAST_IF_LT_IMM;
        program.hot.ops = std::sync::Arc::from(ops);

        let error = Vm::new().load_program(program).unwrap_err();
        assert!(error.to_string().contains("hot encoding does not match"));
    }

    #[test]
    fn load_program_rejects_unreasonable_frame_sizes() {
        let mut program = crate::compile("1\n").expect("test program should compile");
        program.script_frame_slots = MAX_BYTECODE_OPERAND + 1;

        let error = Vm::new().load_program(program).unwrap_err();
        assert!(error.to_string().contains("resource limit"));
    }

    #[test]
    fn load_program_rejects_fast_slots_outside_the_declared_frame() {
        let mut program = crate::compile("1\n").expect("test program should compile");
        program.code[0] = Instruction::LoadFast(0);
        program.hot = crate::hot_code::HotCode::encode(&program.code);
        program.script_frame_slots = 0;

        let error = Vm::new().load_program(program).unwrap_err();
        assert!(error.to_string().contains("exceeds frame size"));
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
mod python_layout_guards {
    use super::*;
    #[cfg(feature = "python")]
    #[test]
    fn dropping_independent_python_context_keeps_parent_services_open() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let closed = Arc::new(AtomicBool::new(false));
        let signal = closed.clone();
        let service = crate::runtime::services::Service::new(move || {
            signal.store(true, Ordering::Release);
        });
        let vm = Vm::with_workers(1);
        vm.services().register(&service);
        drop(vm.fork_python_context());
        assert!(!closed.load(Ordering::Acquire));
        drop(vm);
        assert!(closed.load(Ordering::Acquire));
    }
    #[test]
    fn ordinary_value_and_call_layouts_match_the_pre_bridge_baseline() {
        assert_eq!(std::mem::size_of::<Value>(), 32);
        assert_eq!(std::mem::align_of::<Value>(), 8);
        assert_eq!(std::mem::size_of::<StackVal>(), 16);
        assert_eq!(std::mem::align_of::<StackVal>(), 8);
        // 608 → 616：新增 `jit: Arc<JitFunction>` 热点状态（M0）。
        assert_eq!(std::mem::size_of::<FunctionObject>(), 616);
        assert_eq!(std::mem::align_of::<FunctionObject>(), 8);
        assert_eq!(std::mem::size_of::<RuntimeError>(), 40);
        assert_eq!(std::mem::size_of::<crate::ffi::FfiRuntimeConfig>(), 16);
        assert_eq!(std::mem::align_of::<crate::ffi::FfiRuntimeConfig>(), 8);
        #[cfg(all(target_os = "windows", feature = "mn"))]
        // 2384 → 2392：新增 const_macro_names 注册表（Box<FxHashSet>，
        // 编译期宏运行期调用诊断，E_CONST_MACRO_RUNTIME），有意为之。
        // 2392 → 2592：新增 JIT 运行期状态（`JitVmState`：配置、统计与
        // 回退缓冲 `JitScratch` 的 5 个 `Vec`），有意为之。
        // 2592 → 2752：M2 新增调用目标表、调用点 IC 缓冲与每帧模块环境（3 个容器
        // 字段 + `JitScratch` 新增的帧函数/入口类型缓冲与跨度字段），有意为之。
        // 2752 → 2840：P0/P1 新增 JIT 统计计数、LoadGlobal IC 缓冲与 scratch 帧容量，
        // 有意为之。
        // 2840 → 2848：顶层脚本 OSR 的脚本函数与尝试标记，有意为之。
        // 2848 → 3128：JIT 常驻上下文 `JitCtx` / 调用目标缓存 / 回退热点统计
        // （`script_jit_hot`、`ctx`、`ctx_ready`、`last_target`、`bail_hotspots`
        // 与 top-bail 字段、`deopts` 计数），有意为之。
        // 3128 → 3176：`with_timeout` 作用域栈 `main_timeouts` 与热循环超时标记
        // `pending_timeout`（R05 方案 A），有意为之。
        // 3176 → 3192：函数内循环 OSR 的 `func_osr_pending` 与 scratch 保留槽表，有意为之。
        // 3208 → 3192：删除 `main_delivered_timeouts`（超时投递改为作用域归属，不再按
        // 纤程记录已投递超时），有意为之。
        assert_eq!(std::mem::size_of::<Vm>(), 3192);
    }
}

// Keep foreign truth protocols in the existing cold path used by user structs.
