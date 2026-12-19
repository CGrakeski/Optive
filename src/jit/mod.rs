//! Optive JIT 基础设施（M0 骨架）。
//!
//! M0 落地三件事，尚不生成机器码、不改变执行语义：
//! - `OPTIVE_JIT` 模式与阈值配置（`off` / `baseline` / `auto`，分支默认 `auto`）；
//! - 轻量热点计数：函数入口调用计数 + 预算耗尽的循环采样（每函数原子计数，关闭时零开销）；
//! - 解释器字节码到 Optive IR 的资格判定与直线代码 lowering 骨架（见 [`ir`]、[`lower`]）。
//!
//! M1 起由 Cranelift 后端消费 [`ir::JitIr`]，并把热点函数的编译入口挂到
//! [`JitFunction`] 状态机上；解释器始终是参考语义。

pub mod ir;
pub mod lower;

use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};

/// `auto` 模式下函数入口触发 T1 编译的默认调用次数。
pub const TIER1_DEFAULT_THRESHOLD: u32 = 1024;
/// 预算采样（默认每 8192 条指令一次）累计达到该次数时认为函数存在热循环。
pub const LOOP_SAMPLE_DEFAULT_THRESHOLD: u32 = 64;

/// JIT 执行模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitMode {
    /// 完全关闭，不计热点、不编译。
    Off,
    /// 只跑 T1 baseline（入口达到阈值或循环采样达到阈值即升级）。
    Baseline,
    /// 分层：T1 之后可按反馈升级 T2（M1 阶段与 `Baseline` 行为一致）。
    Auto,
}

impl JitMode {
    /// 解析 `OPTIVE_JIT` 取值；无法识别返回 `None`（由调用方决定回退与告警）。
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "0" | "false" | "no" => Some(Self::Off),
            "baseline" | "on" | "1" | "true" => Some(Self::Baseline),
            "auto" | "tiered" => Some(Self::Auto),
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
    pub tier1_threshold: u32,
    pub loop_sample_threshold: u32,
    /// 打印热点升级与资格判定结果到 stderr（排查用）。
    pub trace: bool,
}

impl JitConfig {
    /// 不读环境变量的默认配置：`feat/jit` 分支默认开启 JIT（`auto`）。
    #[must_use]
    pub const fn default_without_env() -> Self {
        Self {
            mode: JitMode::Auto,
            tier1_threshold: TIER1_DEFAULT_THRESHOLD,
            loop_sample_threshold: LOOP_SAMPLE_DEFAULT_THRESHOLD,
            trace: false,
        }
    }

    /// 关闭 JIT 的配置（测试对照 / `OPTIVE_JIT=off`）。
    #[must_use]
    pub const fn off() -> Self {
        Self {
            mode: JitMode::Off,
            tier1_threshold: TIER1_DEFAULT_THRESHOLD,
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
            config.tier1_threshold = value.max(1);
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

/// 单个函数的 JIT 状态与热点计数。
///
/// 字段全部使用 `Relaxed` 原子：计数只需要最终可见，状态迁移用 CAS 保证只触发一次。
#[derive(Debug)]
pub struct JitFunction {
    calls: AtomicU32,
    samples: AtomicU32,
    state: AtomicU8,
    last_sample_pc: AtomicU32,
}

/// 函数 JIT 状态机（M0 停在 `Hot`/`Unsupported`；M1 增加 `Compiled` 入口）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum JitFunctionState {
    /// 尚未达到热点阈值。
    Cold = 0,
    /// 已达到热点阈值，等待编译（M0 只做资格判定并记录）。
    Hot = 1,
    /// 存在当前不支持的形状，留在解释器执行；不再重复判定。
    Unsupported = 2,
}

impl JitFunctionState {
    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Hot,
            2 => Self::Unsupported,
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
}

impl Default for JitFunction {
    fn default() -> Self {
        Self::new()
    }
}

/// 单个 `Vm` 的 JIT 运行期状态与统计。
#[derive(Debug)]
pub struct JitVmState {
    pub config: JitConfig,
    /// 内联快路径检查的开关键；与 `config.mode.enabled()` 一致。
    pub enabled: bool,
    pub calls: u64,
    pub samples: u64,
    pub promotions: u64,
    pub eligible_hot: u64,
    pub unsupported_hot: u64,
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
        }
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
