//! Optive JIT：配置、热点状态机与 baseline 编译入口。
//!
//! - `OPTIVE_JIT` 模式与阈值配置（`off` / `baseline` / `auto`，默认 `auto`）；
//! - 轻量热点计数：函数入口调用计数 + 预算耗尽的循环采样（每函数原子计数，关闭时零开销）；
//! - 热点升级时用 [`lower::lower_function`] 生成 [`ir::JitIr`]，再由 Cranelift
//!   后端（[`codegen::compile_ir`]）编译为 native 入口并挂到 [`JitFunction`]；
//! - 解释器调用点（轻量调用 / 自调用）优先进入已编译函数，失败或遇到快路径之外的
//!   情况按 [`ir::DeoptPoint`] 回退解释器；解释器始终是参考语义。

pub mod codegen;
pub mod ir;
pub mod lower;
pub mod runtime;
pub mod values;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};

use codegen::CompiledFunction;
use lower::{Unsupported, UnsupportedKind};
use values::JitCallTarget;

/// 单个被调函数的宿主侧稳定记录（`JitCallTarget` 地址被调用点 IC 缓存）。
pub(crate) struct JitCallTargetEntry {
    /// 被调函数（物化解释器帧与解析全局环境时使用）。
    pub(crate) func: Arc<crate::opcode::FunctionObject>,
    /// 位于 `Box` 内的稳定调用目标（地址不随 `HashMap` 扩容变化）。
    pub(crate) target: Box<JitCallTarget>,
}

/// `auto` 模式下函数入口触发 JIT 编译的默认调用次数。
pub const DEFAULT_ENTRY_THRESHOLD: u32 = 1024;
/// 预算采样（默认每 8192 条指令一次）累计达到该次数时认为函数存在热循环。
pub const LOOP_SAMPLE_DEFAULT_THRESHOLD: u32 = 64;
/// 连续回退达到该次数后停用该函数的 native 入口（退化为解释执行），
/// 避免热路径上的冷指令导致每次调用都白付“进入 native + 物化回退帧”。
pub const BAIL_DEOPT_STREAK: u32 = 8;
/// 首次进入 JIT 时 scratch 预留的帧数；深度不够时由宿主扩容并由解释器重入。
pub const JIT_INITIAL_FRAME_CAPACITY: usize = 64;

/// JIT 执行模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitMode {
    /// 完全关闭，不计热点、不编译。
    Off,
    /// 只启用 baseline JIT（入口达到阈值或循环采样达到阈值即升级）。
    Baseline,
    /// 自动模式：达到阈值后启用 baseline JIT（与 `Baseline` 相同）。
    Auto,
}

impl JitMode {
    /// 解析 `OPTIVE_JIT` 取值；无法识别返回 `None`（由调用方决定回退与告警）。
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "0" | "false" | "no" => Some(Self::Off),
            "baseline" | "on" | "1" | "true" => Some(Self::Baseline),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Baseline => "baseline",
            Self::Auto => "auto",
        }
    }

    #[must_use]
    pub const fn enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// JIT 运行配置；每 `Vm` 一份，`fork_worker` 复制配置但重置统计。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JitConfig {
    pub mode: JitMode,
    /// 函数入口触发 JIT 编译的调用次数阈值。
    pub entry_threshold: u32,
    pub loop_sample_threshold: u32,
    /// 打印热点升级与资格判定结果到 stderr（排查用）。
    pub trace: bool,
}

impl JitConfig {
    /// 不读环境变量的默认配置：默认开启 JIT（`auto`）。
    #[must_use]
    pub const fn default_without_env() -> Self {
        Self {
            mode: JitMode::Auto,
            entry_threshold: DEFAULT_ENTRY_THRESHOLD,
            loop_sample_threshold: LOOP_SAMPLE_DEFAULT_THRESHOLD,
            trace: false,
        }
    }

    /// 关闭 JIT 的配置（测试对照 / `OPTIVE_JIT=off`）。
    #[must_use]
    pub const fn off() -> Self {
        Self {
            mode: JitMode::Off,
            entry_threshold: DEFAULT_ENTRY_THRESHOLD,
            loop_sample_threshold: LOOP_SAMPLE_DEFAULT_THRESHOLD,
            trace: false,
        }
    }

    /// 从环境变量读取：`OPTIVE_JIT`、`OPTIVE_JIT_THRESHOLD`、
    /// `OPTIVE_JIT_SAMPLE_THRESHOLD`、`OPTIVE_JIT_TRACE`。
    #[must_use]
    pub fn from_env() -> Self {
        let mut config = Self::default_without_env();
        if let Ok(raw) = std::env::var("OPTIVE_JIT") {
            match JitMode::parse(&raw) {
                Some(mode) => config.mode = mode,
                None => {
                    eprintln!(
                        "optive: unknown OPTIVE_JIT={raw:?} (use off|baseline|auto), falling back to auto"
                    );
                }
            }
        }
        if let Some(value) = env_u32("OPTIVE_JIT_THRESHOLD") {
            config.entry_threshold = value.max(1);
        }
        if let Some(value) = env_u32("OPTIVE_JIT_SAMPLE_THRESHOLD") {
            config.loop_sample_threshold = value.max(1);
        }
        if let Ok(raw) = std::env::var("OPTIVE_JIT_TRACE") {
            config.trace = matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "on" | "yes"
            );
        }
        config
    }
}

impl Default for JitConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

fn env_u32(name: &str) -> Option<u32> {
    std::env::var(name)
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .filter(|&value| value > 0)
}

/// 函数内循环 OSR 的编译产物（按 `(循环头 PC, 入口栈深)` 索引）。
#[derive(Clone, Debug)]
pub enum OsrVariant {
    /// 已编译的 OSR 入口（以循环头为入口，局部槽与入口栈槽由宿主预填）。
    Compiled(Arc<CompiledFunction>),
    /// 该循环头无法编译；后续不再重试，留在解释器执行。
    Unsupported,
}

/// 单个函数的 JIT 状态与热点计数。
///
/// 字段全部使用 `Relaxed` 原子：计数只需要最终可见，状态迁移用 CAS 保证只触发一次。
#[derive(Debug)]
pub struct JitFunction {
    calls: AtomicU32,
    samples: AtomicU32,
    state: AtomicU8,
    last_sample_pc: AtomicU32,
    /// 累计回退次数（诊断统计）。
    bails: AtomicU32,
    /// 最近一次回退的字节码 PC（诊断统计）。
    last_bail_pc: AtomicU32,
    /// 连续回退次数（成功原生返回清零），达到阈值后转入 `Deoptimized`。
    bail_streak: AtomicU32,
    compiled: OnceLock<Arc<CompiledFunction>>,
    /// 函数内热循环 OSR 产物：`(循环头 PC, 入口栈深) -> OsrVariant`。
    osr: OnceLock<std::sync::Mutex<HashMap<(u32, u32), OsrVariant>>>,
}

/// 函数 JIT 状态机：`Cold → Hot → Compiled | Unsupported`，原生入口可因
/// 连续回退转入 `Deoptimized`（停止进入 native，解释器继续执行）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum JitFunctionState {
    /// 尚未达到热点阈值。
    Cold = 0,
    /// 已达到热点阈值，正在或等待编译（同步编译期间短暂可见）。
    Hot = 1,
    /// 存在当前不支持的形状或编译失败，留在解释器执行；不再重复判定。
    Unsupported = 2,
    /// 已编译，可在调用点进入 native 入口。
    Compiled = 3,
    /// 已编译但连续回退过多：不再进入 native，始终解释执行。
    Deoptimized = 4,
}

impl JitFunctionState {
    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Hot,
            2 => Self::Unsupported,
            3 => Self::Compiled,
            4 => Self::Deoptimized,
            _ => Self::Cold,
        }
    }
}

impl JitFunction {
    #[must_use]
    pub fn new() -> Self {
        Self {
            calls: AtomicU32::new(0),
            samples: AtomicU32::new(0),
            state: AtomicU8::new(JitFunctionState::Cold as u8),
            last_sample_pc: AtomicU32::new(0),
            bails: AtomicU32::new(0),
            last_bail_pc: AtomicU32::new(0),
            bail_streak: AtomicU32::new(0),
            compiled: OnceLock::new(),
            osr: OnceLock::new(),
        }
    }

    #[must_use]
    pub fn state(&self) -> JitFunctionState {
        JitFunctionState::from_u8(self.state.load(Ordering::Relaxed))
    }

    #[must_use]
    pub fn calls(&self) -> u32 {
        self.calls.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn samples(&self) -> u32 {
        self.samples.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn last_sample_pc(&self) -> usize {
        self.last_sample_pc.load(Ordering::Relaxed) as usize
    }

    #[must_use]
    pub fn bails(&self) -> u32 {
        self.bails.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn last_bail_pc(&self) -> usize {
        self.last_bail_pc.load(Ordering::Relaxed) as usize
    }

    /// 记录一次连续回退；达到阈值后把 `Compiled` 转为 `Deoptimized`，
    /// 返回 `true` 表示本次完成了停用（调用方需推进共享 JIT 纪元）。
    pub fn note_bail(&self, pc: usize, streak_limit: u32) -> bool {
        self.bails.fetch_add(1, Ordering::Relaxed);
        self.last_bail_pc
            .store(u32::try_from(pc).unwrap_or(u32::MAX), Ordering::Relaxed);
        let streak = self
            .bail_streak
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        if streak < streak_limit.max(1) {
            return false;
        }
        self.state
            .compare_exchange(
                JitFunctionState::Compiled as u8,
                JitFunctionState::Deoptimized as u8,
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .is_ok()
    }

    /// 一次原生顶层调用正常返回：清零连续回退计数。
    #[inline]
    pub fn note_native_success(&self) {
        if self.bail_streak.load(Ordering::Relaxed) != 0 {
            self.bail_streak.store(0, Ordering::Relaxed);
        }
    }

    /// 记一次函数调用；达到阈值且仍是 `Cold` 时返回 `true`（仅一次）。
    pub fn count_call(&self, threshold: u32) -> bool {
        if self.state.load(Ordering::Relaxed) != JitFunctionState::Cold as u8 {
            return false;
        }
        let threshold = threshold.max(1);
        let total = self.calls.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        total >= threshold
            && self
                .state
                .compare_exchange(
                    JitFunctionState::Cold as u8,
                    JitFunctionState::Hot as u8,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                )
                .is_ok()
    }

    /// 记一次循环预算采样（`pc` 为采样时所在字节码 PC）；达到阈值触发升级。
    pub fn sample(&self, pc: usize, threshold: u32) -> bool {
        if self.state.load(Ordering::Relaxed) != JitFunctionState::Cold as u8 {
            return false;
        }
        self.last_sample_pc
            .store(u32::try_from(pc).unwrap_or(u32::MAX), Ordering::Relaxed);
        let threshold = threshold.max(1);
        let total = self
            .samples
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        total >= threshold
            && self
                .state
                .compare_exchange(
                    JitFunctionState::Cold as u8,
                    JitFunctionState::Hot as u8,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                )
                .is_ok()
    }

    /// 资格判定为当前不支持；保留在解释器执行。
    pub fn mark_unsupported(&self) {
        self.state
            .store(JitFunctionState::Unsupported as u8, Ordering::Relaxed);
    }

    /// 已编译入口；`None` 表示尚未编译（或已判定不支持）。
    #[inline]
    #[must_use]
    pub fn compiled(&self) -> Option<&Arc<CompiledFunction>> {
        self.compiled.get()
    }

    /// 可进入 native 的已编译入口：仅 `Compiled` 状态返回；`Deoptimized`
    /// 仍保留 `CompiledFunction` 元数据供回退物化，但不再接受新调用。
    #[inline]
    #[must_use]
    pub fn entry_compiled(&self) -> Option<&Arc<CompiledFunction>> {
        if self.state.load(Ordering::Acquire) == JitFunctionState::Compiled as u8 {
            self.compiled.get()
        } else {
            None
        }
    }

    /// 当前是否仍可进入 native 入口。
    #[inline]
    #[must_use]
    pub fn enterable(&self) -> bool {
        self.state.load(Ordering::Acquire) == JitFunctionState::Compiled as u8
    }

    /// 是否仍处于冷状态（尚未触发热点升级）。
    #[inline]
    #[must_use]
    pub fn is_cold(&self) -> bool {
        self.state.load(Ordering::Relaxed) == JitFunctionState::Cold as u8
    }

    /// 安装编译结果并切换到 `Compiled`（只应调用一次）。
    pub fn install_compiled(&self, compiled: Arc<CompiledFunction>) {
        let _ = self.compiled.set(compiled);
        self.state
            .store(JitFunctionState::Compiled as u8, Ordering::Release);
    }

    /// 查询某个循环头的 OSR 编译状态（`None` 表示尚未尝试）。
    #[must_use]
    pub(crate) fn osr_variant(&self, entry_pc: usize, entry_depth: u32) -> Option<OsrVariant> {
        let pc = u32::try_from(entry_pc).ok()?;
        let cell = self.osr.get()?;
        let map = cell.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&(pc, entry_depth)).cloned()
    }

    /// 记录某个循环头的 OSR 编译结果（同一循环头只保留首次结果）。
    pub(crate) fn install_osr_variant(
        &self,
        entry_pc: usize,
        entry_depth: u32,
        variant: OsrVariant,
    ) {
        let Ok(pc) = u32::try_from(entry_pc) else {
            return;
        };
        let cell = self
            .osr
            .get_or_init(|| std::sync::Mutex::new(HashMap::new()));
        let mut map = cell.lock().unwrap_or_else(|e| e.into_inner());
        map.entry((pc, entry_depth)).or_insert(variant);
    }
}

/// 把函数 lowering + 编译为 native 入口（由热点升级点调用）。
pub fn compile_function(
    func: &crate::opcode::FunctionObject,
) -> Result<Arc<CompiledFunction>, Unsupported> {
    compile_function_at(func, func.entry_pc, 0, false, false)
}

/// 从指定入口 PC 与入口操作数栈深度编译（用于循环头 OSR）。
pub fn compile_function_at(
    func: &crate::opcode::FunctionObject,
    entry_pc: usize,
    entry_depth: u32,
    seed_locals: bool,
    sync_return_slots: bool,
) -> Result<Arc<CompiledFunction>, Unsupported> {
    let ir = lower::lower_function_at(func, entry_pc, entry_depth, seed_locals, sync_return_slots)?;
    let ir = Arc::new(ir);
    match codegen::compile_ir(Arc::clone(&ir)) {
        Ok(compiled) => Ok(Arc::new(compiled)),
        Err(message) => Err(Unsupported {
            pc: 0,
            opcode: message,
            kind: UnsupportedKind::UnsupportedOpcode,
        }),
    }
}

impl Default for JitFunction {
    fn default() -> Self {
        Self::new()
    }
}

/// 单次顶层 JIT 调用的宿主侧复用缓冲（按活跃帧下标索引）。
#[derive(Debug, Default)]
pub struct JitScratch {
    /// 影子帧槽位：`frames[frame * frame_stride ..]`。
    pub frames: Vec<u64>,
    /// 回退操作数栈：`stacks[frame * stack_stride ..]`。
    pub stacks: Vec<u64>,
    /// 每帧回退 PC。
    pub pcs: Vec<u64>,
    /// 每帧回退操作数栈长度。
    pub lens: Vec<u64>,
    /// 每帧自调用实参数。
    pub argcs: Vec<u64>,
    /// 每帧的编译函数 ID（由被调帧序言写入）。
    pub funcs: Vec<u64>,
    /// 本次 native 调用使用的统一槽位跨度。
    pub frame_stride: usize,
    /// 本次 native 调用使用的统一操作数栈跨度。
    pub stack_stride: usize,
    /// 函数内 OSR 根帧中未被 native IR 引用、因而未预填的局部槽下标。
    /// 回退物化时跳过这些槽位，保留解释器帧里原有的（堆）值。
    pub(crate) osr_preserved: Vec<u32>,
}

/// 单个 `Vm` 的 JIT 运行期状态与统计。
pub struct JitVmState {
    pub config: JitConfig,
    /// 内联快路径检查的开关键；与 `config.mode.enabled()` 一致。
    pub enabled: bool,
    pub calls: u64,
    pub samples: u64,
    pub promotions: u64,
    pub eligible_hot: u64,
    pub unsupported_hot: u64,
    /// 成功编译为 native 的函数数。
    pub compiled: u64,
    /// 成功进入 JIT 的顶层调用次数。
    pub enters: u64,
    /// 顶层 JIT 调用回退解释器的次数（含自调用链整体回退）。
    pub bails: u64,
    /// 因帧深度上限回退的次数（宿主会扩容 scratch 后由解释器重入）。
    pub depth_bails: u64,
    /// 连续回退过多而停用 native 入口的函数数。
    pub deopts: u64,
    /// scratch 帧容量扩容次数。
    pub frame_grows: u64,
    /// CallGlobal 调用点 IC 慢路径解析次数。
    pub ic_misses: u64,
    /// LoadGlobal IC 命中次数。
    pub global_ic_hits: u64,
    /// LoadGlobal IC 未命中次数。
    pub global_ic_misses: u64,
    /// 原生循环头安全点检查次数。
    pub safepoints: u64,
    /// 成功编译消耗的纳秒数（累计）。
    pub compile_ns: u64,
    /// 宿主侧复用缓冲。
    pub scratch: JitScratch,
    /// 按编译函数 ID 持有的稳定调用目标（IC 缓存其地址）。
    pub(crate) call_targets: HashMap<u64, JitCallTargetEntry>,
    /// 调用点内联缓存槽（每槽 4 个 `u64`：`epoch`、`target` 与保留字段）。
    pub(crate) call_ic: Vec<u64>,
    /// LoadGlobal 内联缓存槽（每槽 4 个 `u64`：`epoch`、`val` 与保留字段）。
    pub(crate) global_ic: Vec<u64>,
    /// 当前 scratch 允许的 JIT 帧数（按需增长，初值远小于最大调用深度）。
    pub frame_capacity: usize,
    /// 顶层脚本 OSR：热循环采样后合成的脚本函数（只含无调用的简单循环）。
    pub script_jit: Option<Arc<crate::opcode::FunctionObject>>,
    /// 是否已经尝试过脚本 OSR 编译（无论成功失败都只尝试一次）。
    pub script_jit_attempted: bool,
    /// 顶层脚本采样已变热：编译推迟到下次 `run()` 入口（pc==0），
    /// 避免单次 run 在循环中途编译却永远无法切入的白付成本。
    pub script_jit_hot: bool,
    /// 每个 native 帧的有效模块全局环境（下标 = 帧深度）。
    pub(crate) frame_envs: Vec<Option<Arc<crate::opcode::ModuleGlobalEnv>>>,
    /// 函数内 OSR 待尝试目标：采样变热并完成入口编译后设置，在下一个
    /// 轻量函数循环回跳点被消费（只对当前调用帧生效）。
    pub(crate) func_osr_pending: Option<Arc<crate::opcode::FunctionObject>>,
    /// 常驻 native 调用上下文：避免每次进入 JIT 都重建并零初始化；
    /// 只有 scratch/IC 缓冲重新分配时才刷新其指针字段。
    pub(crate) ctx: values::JitCtx,
    /// `ctx` 的缓冲指针是否仍与当前 scratch / IC 缓冲匹配。
    pub(crate) ctx_ready: bool,
    /// 最近一次注册的调用目标缓存 `(func_id, kind, argc, target_ptr)`，
    /// 热调用点无需每次查询 HashMap。
    pub(crate) last_target: Option<(u64, u64, u64, u64)>,
    /// 按 `(函数名, 字节码 PC)` 聚合的回退次数，用于定位下一步应补齐的热点指令。
    pub(crate) bail_hotspots: HashMap<(String, usize), u64>,
    /// 当前触发次数最多的回退点。
    pub(crate) top_bail_function: String,
    pub(crate) top_bail_pc: u64,
    pub(crate) top_bail_opcode: String,
    pub(crate) top_bail_count: u64,
}

impl JitVmState {
    #[must_use]
    pub fn new(config: JitConfig) -> Self {
        let enabled = config.mode.enabled();
        Self {
            config,
            enabled,
            calls: 0,
            samples: 0,
            promotions: 0,
            eligible_hot: 0,
            unsupported_hot: 0,
            compiled: 0,
            enters: 0,
            bails: 0,
            depth_bails: 0,
            deopts: 0,
            frame_grows: 0,
            ic_misses: 0,
            global_ic_hits: 0,
            global_ic_misses: 0,
            safepoints: 0,
            compile_ns: 0,
            scratch: JitScratch::default(),
            call_targets: HashMap::new(),
            call_ic: Vec::new(),
            global_ic: Vec::new(),
            frame_capacity: JIT_INITIAL_FRAME_CAPACITY,
            script_jit: None,
            script_jit_attempted: false,
            script_jit_hot: false,
            frame_envs: Vec::new(),
            func_osr_pending: None,
            ctx: values::JitCtx::zeroed(),
            ctx_ready: false,
            last_target: None,
            bail_hotspots: HashMap::new(),
            top_bail_function: String::new(),
            top_bail_pc: 0,
            top_bail_opcode: String::new(),
            top_bail_count: 0,
        }
    }

    #[must_use]
    pub fn fork(&self) -> Self {
        Self::new(self.config.clone())
    }

    #[must_use]
    pub fn stats(&self) -> JitStats {
        JitStats {
            enabled: self.enabled,
            calls: self.calls,
            samples: self.samples,
            promotions: self.promotions,
            eligible_hot: self.eligible_hot,
            unsupported_hot: self.unsupported_hot,
            compiled: self.compiled,
            enters: self.enters,
            bails: self.bails,
            depth_bails: self.depth_bails,
            deopts: self.deopts,
            frame_grows: self.frame_grows,
            ic_misses: self.ic_misses,
            global_ic_hits: self.global_ic_hits,
            global_ic_misses: self.global_ic_misses,
            safepoints: self.safepoints,
            compile_ns: self.compile_ns,
            top_bail_pc: self.top_bail_pc,
            top_bail_count: self.top_bail_count,
        }
    }

    /// 按次数降序返回 `(函数名, 字节码 PC, 回退次数)`；并列时按名称与 PC 排序。
    #[must_use]
    pub fn bail_hotspots(&self) -> Vec<(String, usize, u64)> {
        let mut rows: Vec<(String, usize, u64)> = self
            .bail_hotspots
            .iter()
            .map(|((name, pc), count)| (name.clone(), *pc, *count))
            .collect();
        rows.sort_by(|left, right| {
            right
                .2
                .cmp(&left.2)
                .then_with(|| left.0.cmp(&right.0))
                .then_with(|| left.1.cmp(&right.1))
        });
        rows
    }
}

/// [`JitVmState`] 的可复制快照，供测试与诊断读取。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JitStats {
    pub enabled: bool,
    pub calls: u64,
    pub samples: u64,
    pub promotions: u64,
    pub eligible_hot: u64,
    pub unsupported_hot: u64,
    pub compiled: u64,
    pub enters: u64,
    pub bails: u64,
    pub depth_bails: u64,
    pub deopts: u64,
    pub frame_grows: u64,
    pub ic_misses: u64,
    pub global_ic_hits: u64,
    pub global_ic_misses: u64,
    pub safepoints: u64,
    pub compile_ns: u64,
    /// 触发次数最多的回退 PC 与累计次数（诊断用）。
    pub top_bail_pc: u64,
    pub top_bail_count: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modes_and_defaults_to_auto() {
        assert_eq!(JitMode::parse("off"), Some(JitMode::Off));
        assert_eq!(JitMode::parse("0"), Some(JitMode::Off));
        assert_eq!(JitMode::parse("baseline"), Some(JitMode::Baseline));
        assert_eq!(JitMode::parse("ON"), Some(JitMode::Baseline));
        assert_eq!(JitMode::parse(" auto "), Some(JitMode::Auto));
        assert_eq!(JitMode::parse("nonsense"), None);
        let default = JitConfig::default_without_env();
        assert_eq!(default.mode, JitMode::Auto);
        assert!(default.mode.enabled());
        assert!(!JitConfig::off().mode.enabled());
    }

    #[test]
    fn call_counter_promotes_once() {
        let function = JitFunction::new();
        assert!(!function.count_call(3));
        assert!(!function.count_call(3));
        assert!(function.count_call(3));
        assert_eq!(function.state(), JitFunctionState::Hot);
        assert!(!function.count_call(3));
        assert_eq!(function.calls(), 3);
    }

    #[test]
    fn sampling_promotes_on_threshold_and_records_pc() {
        let function = JitFunction::new();
        assert!(!function.sample(12, 2));
        assert!(function.sample(34, 2));
        assert_eq!(function.state(), JitFunctionState::Hot);
        assert_eq!(function.samples(), 2);
        assert_eq!(function.last_sample_pc(), 34);
        assert!(!function.sample(78, 2));
    }

    #[test]
    fn unsupported_is_terminal() {
        let function = JitFunction::new();
        function.mark_unsupported();
        assert_eq!(function.state(), JitFunctionState::Unsupported);
        assert!(!function.count_call(1));
        assert!(!function.sample(0, 1));
        assert_eq!(function.calls(), 0);
        assert_eq!(function.samples(), 0);
    }
}
