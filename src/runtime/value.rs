use num_bigint::BigInt;
use num_rational::BigRational;
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::Result;
use crate::opcode::FunctionObject;
use crate::opcode::MacroObject;
use crate::runtime_ast::RuntimeAstNode;
use crate::shared::{Shared, SyncCell, WeakShared};

mod hash;
mod iter;
mod num;
mod objects;
mod ops;

pub(crate) use hash::args_join_space_in_vm;
pub use hash::{args_join_space, expect_i64, hash_value, value_key_to_value, variant_key_to_value};
pub use iter::{value_to_iterable, value_to_iterator_shared};
pub use num::number_literal;
pub(crate) use num::{int_value, neg_num, valid_number_body};
pub use objects::{builtin_repr, struct_display_name};
pub use ops::values_identical;
pub(crate) use ops::{bytes_contains, compare_values};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Num {
    Small(i64),
    /// 堆上整数 — 放在 `Arc` 后以保持 `Value` 紧凑。
    Int(Arc<BigInt>),
    /// 堆上有理数 — 放在 `Arc` 后以保持 `Value` 紧凑。
    Rat(Arc<BigRational>),
}

pub type BuiltinFn = Arc<dyn Fn(&mut crate::vm::Vm, &[Value]) -> Result<Value> + Send + Sync>;
pub type BuiltinKeywordFn =
    Arc<dyn Fn(&mut crate::vm::Vm, &[Value], &DictMap) -> Result<Value> + Send + Sync>;

/// 具名内建：短名用于 repr（`<builtin alloc>`），不含模块点分路径。
#[derive(Clone)]
pub struct BuiltinObject {
    pub name: Arc<str>,
    pub func: BuiltinFn,
    pub keyword_func: Option<BuiltinKeywordFn>,
    /// Explicit language captures: Rust closures are opaque to the cycle collector.
    pub roots: Vec<Value>,
}

#[derive(Clone, Default)]
pub struct ModuleObject {
    pub name: String,
    pub exports: HashMap<String, Value>,
    pub all_attrs: HashMap<String, Value>,
    pub children: HashMap<String, Shared<Self>>,
    pub is_user: bool,
    /// 用户模块：与 [`crate::opcode::ModuleGlobalEnv::globals`] 同一 `Arc` 格，
    /// 使 `m.x` 看见 `export var` 的后续赋值（勿 `SyncCell::clone` 快照）。
    pub live_globals: Option<Arc<SyncCell<HashMap<String, Value>>>>,
}

#[derive(Clone)]
pub struct DispatchTable {
    pub name: String,
    pub handlers: Shared<Vec<Value>>,
}

#[derive(Clone)]
pub enum IteratorKind {
    Range {
        current: i64,
        stop: i64,
        step: i64,
    },
    List {
        items: Vec<Value>,
        index: usize,
    },
    Zip {
        children: Vec<Shared<IteratorState>>,
    },
    Map {
        func: Arc<FunctionObject>,
        source: Shared<IteratorState>,
    },
    Filter {
        func: Arc<FunctionObject>,
        source: Shared<IteratorState>,
    },
    /// 生成器推导式：惰性求值 elem，可选 guards。
    GenExpr {
        source: Shared<IteratorState>,
        arity: usize,
        elem: Arc<FunctionObject>,
        guards: Vec<Arc<FunctionObject>>,
    },
    /// `repeat(x[, n])`：`n` 为 `None` 时无限重复。
    Repeat {
        value: Value,
        remaining: Option<usize>,
    },
    /// `cycle(xs)`：循环有限序列；空序列立即耗尽。
    Cycle {
        items: Vec<Value>,
        index: usize,
    },
    /// `for (v in ch)`：阻塞 recv，关闭后结束。
    Channel {
        channel: Shared<ChannelInner>,
    },
    /// `stream_take` / `std.iter.take`：最多产出 `remaining` 个元素。
    Take {
        remaining: usize,
        source: Shared<IteratorState>,
    },
    /// `std.iter.skip` / `drop`：先丢弃 `remaining` 个，再透传源。
    Skip {
        remaining: usize,
        source: Shared<IteratorState>,
    },
    /// `std.iter.enumerate`：产出 `[index, item]`（index 从 0）。
    Enumerate {
        index: usize,
        source: Shared<IteratorState>,
    },
    /// `std.iter.chain`：依次耗尽多个源。
    Chain {
        sources: Vec<Shared<IteratorState>>,
        current: usize,
    },
    /// `std.iter.accumulate`：逐步累积；`func` 为 `None` 时使用加法。
    Accumulate {
        func: Option<Arc<FunctionObject>>,
        source: Shared<IteratorState>,
        /// 尚未产出过的 `initial`；产出一次后清空。
        initial: Option<Value>,
        /// 最近一次累积值；首个元素到来前为 `None`。
        acc: Option<Value>,
    },
    /// `std.iter.pairwise`：相邻元素二元组。
    Pairwise {
        source: Shared<IteratorState>,
        prev: Option<Value>,
    },
    /// `std.iter.zip_longest`：最短序列耗尽后以 `fill` 补齐，全部耗尽即结束。
    ZipLongest {
        children: Vec<Shared<IteratorState>>,
        fill: Value,
        done: Vec<bool>,
    },
    /// `std.iter.flat_map`：映射后展平一层。
    FlatMap {
        func: Arc<FunctionObject>,
        source: Shared<IteratorState>,
        inner: Option<Shared<IteratorState>>,
    },
    /// 用户类型迭代器协议：对 `obj` 反复调用 `__next__`；耗尽时抛 `StopIteration`。
    User {
        obj: Value,
    },
    /// 用户生成器：调用含 `yield` 的 func/do 得到的惰性迭代器。
    Generator {
        func: Arc<FunctionObject>,
        locals: Vec<Value>,
        name_map: Option<FxHashMap<String, usize>>,
        local_consts: LocalConstState,
        pc: usize,
        exhausted: bool,
        yield_from: Option<Shared<IteratorState>>,
        /// yield 时从 VM 拆下的 try 帧（相对生成器入口深度）。
        paused_try: Vec<GeneratorTryFrame>,
        paused_iters: Vec<Shared<IteratorState>>,
        paused_fast_ret: Vec<usize>,
    },
}

/// Const metadata for one lexical local frame, indexed by fast-local slot.
#[derive(Clone, Default)]
pub struct LocalConstState {
    pub const_slots: FxHashSet<usize>,
    pub pending_slots: FxHashSet<usize>,
}

/// 与 VM `TryFrame` 对齐，存在生成器暂停状态里以免 `value`/`vm` 循环依赖。
#[derive(Clone)]
pub struct GeneratorTryFrame {
    pub catch_pc: usize,
    pub else_pc: usize,
    pub end_pc: usize,
    pub user_call_depth: usize,
    pub stack_sp: usize,
    pub iterators_len: usize,
    pub fast_ret_sp: usize,
}

#[derive(Clone)]
pub struct IteratorState {
    pub kind: IteratorKind,
}

#[derive(Clone, Default)]
pub struct DictMap {
    map: FxHashMap<ValueKey, Value>,
    order: Vec<ValueKey>,
}

/// 可哈希键的有序集合（保持插入顺序）。
#[derive(Clone, Default)]
pub struct SetMap {
    map: FxHashSet<ValueKey>,
    order: Vec<ValueKey>,
}

/// `deque`：双端队列（可选 `maxlen`，满时从另一端自动弹出）。
#[derive(Clone, Default)]
pub struct DequeInner {
    pub items: VecDeque<Value>,
    pub maxlen: Option<usize>,
}

/// 缓存的优先级键：数值按精确有理数比较，其余按显示串比较（与 `sorted(key=)` 同义）。
#[derive(Clone)]
pub struct HeapPriority {
    numeric: Option<num_rational::BigRational>,
    text: String,
}

impl HeapPriority {
    #[must_use]
    pub fn of(value: &Value) -> Self {
        match value {
            Value::Num(n) => Self {
                numeric: Some(n.to_rational()),
                text: n.to_string(),
            },
            other => Self {
                numeric: None,
                text: other.print_string(),
            },
        }
    }

    #[must_use]
    pub fn cmp_priority(&self, other: &Self) -> std::cmp::Ordering {
        match (&self.numeric, &other.numeric) {
            (Some(a), Some(b)) => a.cmp(b),
            _ => self.text.cmp(&other.text),
        }
    }
}

/// `heap` 条目：优先级 key 在 push/构造时求值一次并随元素缓存。
#[derive(Clone)]
pub struct HeapEntry {
    pub priority: HeapPriority,
    /// 插入序号：key 相等时按 FIFO 稳定弹出。
    pub seq: u64,
    pub value: Value,
}

/// `heap`：带缓存优先级的最小堆（`reverse` 时最大堆）。
#[derive(Clone, Default)]
pub struct HeapInner {
    pub entries: Vec<HeapEntry>,
    pub key: Option<Value>,
    pub reverse: bool,
    pub next_seq: u64,
}

#[derive(Clone)]
pub enum TaskState {
    Pending {
        callable: Value,
        args: Vec<Value>,
        kwargs: DictMap,
    },
    Running,
    /// 已挂起；纤程快照由 VM 侧 `task_fibers` 表持有。
    Suspended,
    Done(Value),
    Failed(Value),
}

pub struct TaskInner {
    pub state: TaskState,
    /// 归属的 `TaskGroup`（若有）：任务结束时自动 `done`。
    pub task_group: Option<Shared<SyncInner>>,
    /// 从调用方继承的 `with_timeout` 作用域（若有）；随任务迁移。
    pub timeouts: Vec<Arc<TimeoutScope>>,
    /// 协作式取消请求；在 await / sleep / 调度入口等检查点生效。
    pub cancelled: bool,
    /// Shared with flag values; no GC-managed references.
    pub cancel_signal: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub cooperative_cancel: bool,
    pub cooperative_depth: usize,
    /// 调试器停在该任务上：勿入就绪队列，直至会话 `continue`。
    pub debug_paused: bool,
    /// 已登记进调度器弱引用表（避免热路径重复加锁查表）。
    pub scheduler_noted: std::sync::atomic::AtomicBool,
}

/// 一次 `with (std.async.with_timeout(sec))` 进入所创建的作用域。
///
/// 作用域由进入它的纤程（主纤程或任务）的栈持有；`owner` 记录进入者键
/// （主纤程为 0，任务为 `TaskInner` 地址）。到期后：
/// - 拥有者纤程在作用域内的每个可取消/阻塞点都立即抛 `TimeoutError`；
/// - 作用域内创建并继承该作用域的子任务被取消，收到 `Cancelled`；
/// - `fired` 保证子任务只被级联取消一次。
///
/// `active` 在 `__exit__` 时清零，子任务不再受已退出作用域的截止时间约束。
pub struct TimeoutScope {
    /// 进程内唯一 id。
    pub id: u64,
    pub deadline: std::time::Instant,
    /// 进入该作用域的纤程键（主纤程为 0）。
    pub owner: usize,
    fired: std::sync::atomic::AtomicBool,
    active: std::sync::atomic::AtomicBool,
    /// 作用域内创建的子任务（弱引用，避免任务与作用域形成引用环）。
    children: parking_lot::Mutex<Vec<WeakShared<TaskInner>>>,
}

/// `capacity`: `None` = 无界；`Some(0)` = rendezvous；`Some(n)` = 有界 n。
#[derive(Clone)]
pub struct ChannelInner {
    pub queue: VecDeque<Value>,
    pub capacity: Option<usize>,
    pub closed: bool,
}

/// Stream 体：缓冲 channel `视图，或拉取包装（map/filter/take/from_gen`）。
#[derive(Clone)]
pub enum StreamInner {
    Channel(Shared<ChannelInner>),
    Iter(Shared<IteratorState>),
}

#[derive(Clone)]
pub struct MutexInner {
    pub value: Value,
    pub locked: bool,
}

/// `Mutex.lock()` 的守卫载荷：最后一个 `Shared` 释放时自动 `unlock`，
/// 避免 `m.lock().get()` 在 `GetAttr` 丢弃临时守卫后锁泄漏。
pub struct MutexGuardInner {
    mutex: Shared<MutexInner>,
    released: std::sync::atomic::AtomicBool,
    /// 释放锁时用于唤醒调度器上的同步等待者（守卫可能在 GC/析构时隐式释放）。
    scheduler: Option<std::sync::Weak<crate::runtime::scheduler::MnScheduler>>,
}

/// `Once.run` 生命周期。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OncePhase {
    Idle,
    Running,
    Done,
}

/// 其余并发原语（RWMutex / `WaitGroup` / Semaphore / Once / Barrier / Cond / `TaskGroup` / TimeoutCtx）的统一载荷。
#[derive(Clone)]
pub enum SyncInner {
    /// Read-only cancellation request flag for one task.
    CancelFlag {
        signal: Arc<std::sync::atomic::AtomicBool>,
    },
    /// 读写锁：`readers` 为当前活跃读者数，`writer` 为是否有写者持有。
    RWMutex {
        value: Value,
        readers: usize,
        writer: bool,
    },
    /// 等待组：`count` 降到 0 时唤醒所有 `wait()`。
    WaitGroup { count: i64 },
    /// 计数信号量：`permits` 为可用许可数。
    Semaphore { permits: i64 },
    /// 一次性执行：三态，避免并行下「done 但 value 未写入」。
    Once { phase: OncePhase, value: Value },
    /// 屏障：凑齐 `n` 个 `wait()` 后全部放行（`generation` 递增）。
    Barrier {
        n: i64,
        waiting: usize,
        generation: u64,
    },
    /// 条件变量：`signals` 为待消费的唤醒令牌，`waiters` 为当前等待者数。
    Cond { signals: i64, waiters: i64 },
    /// `std.async.taskgroup()`：作用域等待组；`run` 跟踪子任务，`__exit__` cancel+join。
    TaskGroup {
        count: i64,
        first_error: Option<Value>,
        cancel_requested: bool,
        tasks: Vec<Shared<TaskInner>>,
    },
    /// `std.async.with_timeout(sec)`：截止时刻；进入 `with` 后按作用域取消。
    TimeoutCtx {
        deadline: std::time::Instant,
        /// 已通过 `__enter__` 进入、尚未 `__exit__` 的作用域（栈）。
        scopes: Vec<Arc<TimeoutScope>>,
    },
    /// `std.sync.Atomic.num/bool`：互斥保护的原子槽。
    Atomic { value: Value },
}

/// `RWMutex` 的读/写守卫，支持 `with` 自动释放。
#[derive(Clone)]
pub enum SyncGuardInner {
    Read { mu: Shared<SyncInner> },
    Write { mu: Shared<SyncInner> },
}

/// Deeply immutable collection produced by compile-time execution. It keeps
/// list/dict/set behaviour without exposing the shared mutable cells used by
/// their runtime counterparts.
#[derive(Clone)]
pub enum FrozenValue {
    List(Arc<[Value]>),
    Dict(Arc<[(ValueKey, Value)]>),
    Set(Arc<[ValueKey]>),
}

#[derive(Clone)]
pub enum Value {
    None,
    Bool(bool),
    Num(Num),
    /// 定宽整数 / 浮点（与 `num` 并列）。
    Sized(crate::sized::SizedNum),
    /// 裸指针地址（宿主指针宽度）。
    Ptr(usize),
    /// `C.frompath` 得到的动态库句柄。
    DllHandle(Arc<crate::ffi::DllHandle>),
    Text(String),
    /// 裸类型句柄（`num`、`MyStruct` 等）— 与 `Text` 字符串值区分。
    TypeRef(String),
    List(Shared<Vec<Self>>),
    Dict(Shared<DictMap>),
    /// 可哈希值的有序集合。空集展示为 `{,}`（`{}` 仍是空字典）。
    Set(Shared<SetMap>),
    /// 双端队列（可选 maxlen）。
    Deque(Shared<DequeInner>),
    /// 优先队列（默认最小堆）。
    Heap(Shared<HeapInner>),
    Frozen(Arc<FrozenValue>),
    /// 不可变定长序列。空元组为 `()`。
    Tuple(Arc<[Self]>),
    /// 原始字节缓冲（非 Unicode 文本）。
    Bytes(Arc<Vec<u8>>),
    Iterator(Shared<IteratorState>),
    Function(Arc<FunctionObject>),
    GenericFunction(Arc<crate::opcode::GenericFunctionTemplate>),
    Macro(Arc<MacroObject>),
    Builtin(Arc<BuiltinObject>),
    Struct(Arc<StructInstance>),
    Module(Shared<ModuleObject>),
    RuntimeAst(Arc<RuntimeAstNode>),
    /// 词法 token（宏 token 串的元素）。
    Token(Arc<crate::frontend::token::Token>),
    Dispatch(Shared<DispatchTable>),
    Cell(Shared<Self>),
    /// 泛型结构体索引得到的特化类型句柄，如用于 `Box[num](v)` 的 `Box[num]`。
    TypeSpec(Arc<TypeSpecData>),
    /// 数值枚举成员，如 `Color.Red`。
    EnumMember(Arc<EnumMemberData>),
    /// 外层 variant 包装（双层包装）。
    Variant(Arc<VariantInstance>),
    /// 协作式任务句柄（`go` / `await`）。
    Task(Shared<TaskInner>),
    /// 通道（`Channel()` / `Channel(n)`）。
    Channel(Shared<ChannelInner>),
    /// 只拉取流（与 Channel 共用队列实现；无对外 `send`）。
    Stream(Shared<StreamInner>),
    /// 互斥锁（`Mutex(v)`）。
    Mutex(Shared<MutexInner>),
    /// `Mutex.lock()` 得到的守卫，可用于 `with`；最后一个引用释放时自动 unlock。
    MutexGuard(Shared<MutexGuardInner>),
    /// 其余并发原语（RWMutex/WaitGroup/Semaphore/Once/Barrier/Cond）。
    Sync(Shared<SyncInner>),
    /// `RWMutex` 读/写守卫。
    SyncGuard(Shared<SyncGuardInner>),
    /// 一等布局对象（模块属性如 `C.layout`）：规定 struct 字段的存放顺序/对齐规则。
    Layout(std::sync::Arc<crate::ffi_extra::LayoutObject>),
    #[cfg(feature = "python")]
    Python(Arc<crate::runtime::python::PythonObject>),
}

/// [`Value::TypeSpec`] 的堆载荷 — 移出 `Value` 枚举以保持栈表示紧凑。
#[derive(Debug, Clone)]
pub struct TypeSpecData {
    pub name: String,
    pub args: Vec<Value>,
}

#[derive(Clone)]
pub enum ValueKey {
    Bool(bool),
    NumInt(BigInt),
    /// 既约有理数 `(numer, denom)`。`Num::from_rational` 已把分母为 1 的
    /// 值收敛成整数，因此 `1/3` 与 `2/6`、`1` 与 `1/1` 会映射到同一个 key。
    NumRat(BigInt, BigInt),
    Text(String),
    /// 结构化 variant 键：定位于同一 variant 定义、case、泛型参数与可哈希 payload 快照。
    Variant(Arc<VariantKey>),
}

/// `ValueKey::Variant` 的不可变快照，避免之后修改 case 字段破坏字典/集合键。
#[derive(Clone)]
pub struct VariantKey {
    pub(super) kind: VariantKeyKind,
}

#[derive(Clone)]
pub(super) enum VariantKeyKind {
    /// 语言中 `Variant.Case(...)` 直接产生的内部 case 结构体值。
    CaseStruct {
        def: Arc<StructDef>,
        generic_args: Vec<VariantFieldKey>,
        fields: Vec<VariantFieldKey>,
    },
    /// 外层 `Variant(case_value)` 包装（`Value::Variant`）。
    Wrapped {
        inst_name: String,
        def: Arc<VariantDef>,
        case_idx: usize,
        generic_args: Vec<VariantFieldKey>,
        payload: VariantPayloadKey,
    },
}

#[derive(Clone)]
pub(super) enum VariantPayloadKey {
    /// variant 自身的内部 case 结构体：结构上按字段比较，不是普通 struct 身份。
    Case {
        case_def: Arc<StructDef>,
        generic_args: Vec<VariantFieldKey>,
        fields: Vec<VariantFieldKey>,
    },
    /// 由 Rust 侧 `wrap_variant` 构造的非 case-struct payload（语言内构造器始终走 Case）。
    Value(VariantFieldKey),
}

/// 可作为 variant payload 的不可变哈希键。覆盖 `hash_value` 支持的标量、字节、
/// 元组与嵌套 variant；列表/字典/集合/普通 struct/函数等不会进入此类型。
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum VariantFieldKey {
    None,
    Bool(bool),
    NumInt(BigInt),
    NumRat(BigInt, BigInt),
    Text(String),
    Bytes(Arc<Vec<u8>>),
    Tuple(Arc<[VariantFieldKey]>),
    Variant(Arc<VariantKey>),
    TypeRef(String),
    TypeSpec(String, Arc<[VariantFieldKey]>),
}

impl PartialEq for VariantKey {
    fn eq(&self, other: &Self) -> bool {
        match (&self.kind, &other.kind) {
            (
                VariantKeyKind::CaseStruct {
                    def: left,
                    generic_args: left_args,
                    fields: left_fields,
                },
                VariantKeyKind::CaseStruct {
                    def: right,
                    generic_args: right_args,
                    fields: right_fields,
                },
            ) => Arc::ptr_eq(left, right) && left_args == right_args && left_fields == right_fields,
            (
                VariantKeyKind::Wrapped {
                    def: left,
                    case_idx: left_case,
                    generic_args: left_args,
                    payload: left_payload,
                    ..
                },
                VariantKeyKind::Wrapped {
                    def: right,
                    case_idx: right_case,
                    generic_args: right_args,
                    payload: right_payload,
                    ..
                },
            ) => {
                Arc::ptr_eq(left, right)
                    && left_case == right_case
                    && left_args == right_args
                    && left_payload == right_payload
            }
            _ => false,
        }
    }
}

impl Eq for VariantKey {}

impl Hash for VariantKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // 身份比较用 Arc 指针，但哈希用定义名：相等键必同名，且保持确定性。
        match &self.kind {
            VariantKeyKind::CaseStruct {
                def,
                generic_args,
                fields,
            } => {
                0u8.hash(state);
                def.name.hash(state);
                generic_args.hash(state);
                fields.hash(state);
            }
            VariantKeyKind::Wrapped {
                def,
                case_idx,
                generic_args,
                payload,
                ..
            } => {
                1u8.hash(state);
                def.name.hash(state);
                case_idx.hash(state);
                generic_args.hash(state);
                payload.hash(state);
            }
        }
    }
}

impl PartialEq for VariantPayloadKey {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Case {
                    case_def: left,
                    generic_args: left_args,
                    fields: left_fields,
                },
                Self::Case {
                    case_def: right,
                    generic_args: right_args,
                    fields: right_fields,
                },
            ) => Arc::ptr_eq(left, right) && left_args == right_args && left_fields == right_fields,
            (Self::Value(left), Self::Value(right)) => left == right,
            _ => false,
        }
    }
}

impl Eq for VariantPayloadKey {}

impl Hash for VariantPayloadKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::Case {
                case_def,
                generic_args,
                fields,
            } => {
                0u8.hash(state);
                case_def.name.hash(state);
                generic_args.hash(state);
                fields.hash(state);
            }
            Self::Value(value) => {
                1u8.hash(state);
                value.hash(state);
            }
        }
    }
}

impl PartialEq for ValueKey {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Bool(left), Self::Bool(right)) => left == right,
            (Self::NumInt(left), Self::NumInt(right)) => left == right,
            (Self::NumRat(ln, ld), Self::NumRat(rn, rd)) => ln == rn && ld == rd,
            (Self::Text(left), Self::Text(right)) => left == right,
            (Self::Variant(left), Self::Variant(right)) => left == right,
            _ => false,
        }
    }
}

impl Eq for ValueKey {}

impl Hash for ValueKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Bool(value) => value.hash(state),
            Self::NumInt(value) => value.hash(state),
            Self::NumRat(numer, denom) => {
                numer.hash(state);
                denom.hash(state);
            }
            Self::Text(value) => value.hash(state),
            Self::Variant(value) => value.hash(state),
        }
    }
}

#[derive(Clone)]
pub struct EnumMemberInfo {
    pub name: String,
    pub value: Num,
}

#[derive(Clone)]
pub struct EnumDef {
    pub name: String,
    pub members: Vec<EnumMemberInfo>,
    /// 类型自身的方法表；`Enum.method` 在此查。
    pub methods: std::collections::HashMap<String, std::sync::Arc<crate::opcode::FunctionObject>>,
}

#[derive(Clone)]
pub struct EnumMemberData {
    pub def: Arc<EnumDef>,
    pub member_index: usize,
}

#[derive(Clone)]
pub struct VariantCaseDef {
    pub name: String,
    pub struct_name: String,
}

#[derive(Clone)]
pub struct VariantDef {
    pub name: String,
    pub type_params: Vec<(String, Option<crate::ast::Expr>)>,
    pub cases: Vec<VariantCaseDef>,
}

#[derive(Clone)]
pub struct VariantInstance {
    pub inst_name: String,
    pub def: Arc<VariantDef>,
    pub generic_args: Vec<Value>,
    pub case_idx: usize,
    pub payload: Value,
}

#[derive(Clone, Default)]
pub struct FieldTypeInfo {
    pub type_expr: Option<crate::ast::Expr>,
    pub strict: bool,
}

#[derive(Clone)]
pub struct StructDef {
    pub name: String,
    /// 用户可见类型名。内部 variant case 键使用 `\u{1f}` 分隔，显示时换成 `.`。
    pub display_name: String,
    pub base: Option<String>,
    pub fields: Vec<String>,
    pub mutable_fields: Vec<bool>,
    pub typed: bool,
    pub field_types: Vec<FieldTypeInfo>,
    /// Per-instance initializers, evaluated only for fields not supplied by the
    /// field constructor. Each receives the newly allocated instance as self.
    pub field_defaults: Vec<Option<Arc<crate::opcode::FunctionObject>>>,
    pub type_params: Vec<(String, Option<crate::ast::Expr>)>,
    /// `typed struct ... : <layout>` 计算出的本地布局；供 load / store / by-value FFI。
    pub native_layout: Option<std::sync::Arc<crate::ffi_extra::NativeStructLayout>>,
    /// 类型自身的方法表；`a.b` 在此查 `b`，不走全局点分键。
    pub methods: std::collections::HashMap<String, std::sync::Arc<crate::opcode::FunctionObject>>,
    pub overloads:
        std::collections::HashMap<String, Vec<std::sync::Arc<crate::opcode::FunctionObject>>>,
}

#[derive(Clone)]
pub struct StructInstance {
    pub def: Arc<StructDef>,
    pub slots: SyncCell<Vec<Value>>,
    pub generic_args: Vec<Value>,
}

/// variant case 的内部结构体名由 `Variant\u{1f}Case` 组成；普通用户 struct 不含该分隔符。
#[must_use]
pub(crate) fn is_variant_case_def(def: &StructDef) -> bool {
    def.name.contains('\u{1f}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use num_bigint::BigInt;

    #[test]
    fn num_from_int_literal() {
        let n = Num::from_literal("42").unwrap();
        assert_eq!(n.to_string(), "42");
    }

    #[test]
    fn num_from_negative() {
        let n = Num::from_literal("-7").unwrap();
        assert_eq!(n.to_string(), "-7");
    }

    #[test]
    fn num_from_rational() {
        let n = Num::from_literal("1/2").unwrap();
        assert_eq!(n.to_string(), "1/2");
    }

    #[test]
    fn num_is_zero() {
        assert!(Num::from_bigint(BigInt::from(0)).is_zero());
        assert!(!Num::from_bigint(BigInt::from(1)).is_zero());
    }

    #[test]
    fn value_truthy_none() {
        assert!(!Value::None.is_truthy());
    }

    #[test]
    fn value_truthy_empty_list() {
        assert!(!Value::List(Shared::new(vec![])).is_truthy());
    }

    #[test]
    fn value_add_nums() {
        let a = Value::Num(Num::Small(2));
        let b = Value::Num(Num::Small(3));
        assert_eq!(a.add(&b).unwrap().to_string(), "5");
    }

    #[test]
    fn value_add_strings() {
        let a = Value::Text("a".into());
        let b = Value::Text("b".into());
        assert_eq!(a.add(&b).unwrap().display_string(), "\"ab\"");
    }

    #[test]
    fn value_eq_ints() {
        let a = Value::Num(Num::Small(1));
        let b = Value::Num(Num::Small(1));
        assert!(a.eq(&b).unwrap());
    }

    #[test]
    fn value_key_from_text() {
        let v = Value::Text("k".into());
        assert!(ValueKey::from_value(&v).is_ok());
    }

    #[test]
    fn num_from_decimal_literal_forms() {
        assert_eq!(Num::from_literal(".5").unwrap().to_string(), "1/2");
        assert_eq!(Num::from_literal("1.").unwrap().to_string(), "1");
        assert_eq!(Num::from_literal("+1.25").unwrap().to_string(), "5/4");
        assert_eq!(Num::from_literal("1e-2").unwrap().to_string(), "1/100");
        assert_eq!(Num::from_literal("-2E3").unwrap().to_string(), "-2000");
    }

    #[test]
    fn num_rejects_malformed_and_huge_exponent_literals() {
        assert!(Num::from_literal("1e2147483647").is_err());
        assert!(Num::from_literal(".").is_err());
        assert!(Num::from_literal("1.2.3").is_err());
        assert!(Num::from_literal("1/0").is_err());
    }

    #[test]
    fn num_from_repeating_decimal_literal() {
        let cases = [
            ("0.(3)...", "1/3"),
            ("0.1(6)...", "1/6"),
            ("12.(3)...", "37/3"),
            ("1.2(0)...", "6/5"),
            ("-0.1(6)...", "-1/6"),
            ("123.123(4)...", "1108111/9000"),
            ("123.1234...", "1108111/9000"),
        ];
        for (text, expected) in cases {
            assert_eq!(
                Num::from_literal(text).unwrap().to_string(),
                expected,
                "{text}"
            );
        }
        for bad in [
            "...",
            "1...",
            "1....",
            "1.2()...",
            "1.2(3)",
            "1.2(3))...",
            "1.2(a)...",
            "1.2.3...",
        ] {
            assert!(Num::from_literal(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn serialized_number_text_roundtrip() {
        for text in ["0", "-12", "3/5", "-7/9"] {
            assert!(Num::check_serialized_text(text).is_ok(), "{text}");
            let n = Num::from_serialized_text(text).unwrap();
            assert_eq!(n.to_string(), text);
        }
        for bad in ["1e3", "1.5", "1/", "/2", "1/2/3", "abc"] {
            assert!(Num::check_serialized_text(bad).is_err(), "{bad}");
            assert!(Num::from_serialized_text(bad).is_err(), "{bad}");
        }
        assert!(Num::check_serialized_text(&"9".repeat(65_537)).is_err());
    }
}
