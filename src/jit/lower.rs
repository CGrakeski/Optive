//! 字节码 → Optive IR 的 lowering（M2）。
//!
//! M1 在 M0 直线代码基础上支持结构化控制流（`Label` / `Goto` / `GotoIf` /
//! `GotoIfNot`）与原生自递归 `CallSelf`：
//!
//! - 先按 `Instruction::stack_effect` 做 CFG 可达性与栈深分析（汇合点深度必须
//!   一致），记录每个基本块的入口深度与最大栈深；
//! - 每个块入口把操作数栈从溢出槽重新装入 vreg，块结尾（`Jump`/`Branch`）把
//!   当前栈写回溢出槽，因此块内 vreg 定义都在块内，跨块状态经内存传递；
//! - 循环头块（回边目标）在入口插入 `Safepoint`，让出时回退到循环头 PC；
//! - 任何守卫 / helper / 自调用失败都对应一个字节码 PC 的回退点：回退后解释器
//!   从该 PC 重新执行，JIT 影子帧的局部槽与操作数栈快照即完整状态。

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering};

use super::ir::{
    BailoutId, Block, BlockId, CmpOp, DeoptPoint, IntOp, IrInst, JitIr, RuntimeSymbol, Terminator,
    VReg,
};
use super::values::{JIT_INT_MAX, JIT_INT_MIN, MAX_JIT_PARAMS, encode_int};
use crate::opcode::{FunctionObject, HOT_CALL_ARGC_NONE, Instruction};
use crate::value::{Num, Value};

/// 不支持 lowering 的原因分类（用于统计与日志）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnsupportedKind {
    Generator,
    ControlFlow,
    Call,
    Exception,
    Iterator,
    DynamicName,
    Aggregates,
    HostBoundary,
    Scope,
    /// 函数整体形态不适合轻量帧 JIT（非 lightweight、带捕获、参数绑定等）。
    FunctionShape,
    /// 常量或立即数超出内联整数可表示范围。
    Value,
    UnsupportedOpcode,
}

impl UnsupportedKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Generator => "generator",
            Self::ControlFlow => "control-flow",
            Self::Call => "call",
            Self::Exception => "exception",
            Self::Iterator => "iterator",
            Self::DynamicName => "dynamic-name",
            Self::Aggregates => "aggregates",
            Self::HostBoundary => "host-boundary",
            Self::Scope => "scope",
            Self::FunctionShape => "function-shape",
            Self::Value => "value",
            Self::UnsupportedOpcode => "unsupported-opcode",
        }
    }
}

/// 某条指令（或函数标志）暂时不能进入 JIT。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsupported {
    pub pc: usize,
    pub opcode: String,
    pub kind: UnsupportedKind,
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} at pc {} ({})",
            self.kind.as_str(),
            self.pc,
            self.opcode
        )
    }
}

impl std::error::Error for Unsupported {}

fn unsupported(pc: usize, ins: &Instruction, kind: UnsupportedKind) -> Unsupported {
    Unsupported {
        pc,
        opcode: opcode_name(ins),
        kind,
    }
}

pub(crate) fn opcode_name(ins: &Instruction) -> String {
    let debug = format!("{ins:?}");
    debug
        .split(['(', ' ', '{'])
        .next()
        .unwrap_or("?")
        .to_string()
}

/// 检查函数是否可以 lowering 为 M1 JIT IR。
pub fn check_eligibility(func: &FunctionObject) -> Result<(), Unsupported> {
    check_eligibility_at(func, func.entry_pc, 0)
}

/// 以指定入口 PC 与入口操作数栈深度检查可编译性（用于一次性脚本的循环头 OSR）。
pub fn check_eligibility_at(
    func: &FunctionObject,
    entry_pc: usize,
    entry_depth: u32,
) -> Result<(), Unsupported> {
    let analysis = analyze_function_at(func, entry_pc, entry_depth)?;
    let code = &func.body;
    for (pc, ins) in code.iter().enumerate() {
        if analysis.reachable[pc]
            && let Some(kind) = classify(ins)
        {
            return Err(unsupported(pc, ins, kind));
        }
    }
    check_shape(func)?;
    Ok(())
}

fn check_shape(func: &FunctionObject) -> Result<(), Unsupported> {
    let shape_error = |opcode: &str| Unsupported {
        pc: func.entry_pc,
        opcode: opcode.into(),
        kind: UnsupportedKind::FunctionShape,
    };
    if func.is_generator() {
        return Err(Unsupported {
            pc: func.entry_pc,
            opcode: "generator".into(),
            kind: UnsupportedKind::Generator,
        });
    }
    if func.frame_slots < func.params.len()
        || func.params.len() >= HOT_CALL_ARGC_NONE as usize
        || func.params.len() > MAX_JIT_PARAMS
    {
        return Err(shape_error("frame-slots"));
    }
    if func.lightweight() {
        if func.hot_call_argc == HOT_CALL_ARGC_NONE
            || func.hot_call_argc as usize != func.params.len()
        {
            return Err(shape_error("lightweight"));
        }
    } else if !heavy_jit_callable(func) {
        return Err(shape_error("heavy-function"));
    }
    Ok(())
}

/// 非 lightweight（含 `CallGlobal` 等）函数能否以原生帧执行：
/// 形参必须是无默认值/无类型检查/无变参的普通位置参数，且不使用名字表、
/// 帧跟踪、强返回类型或协作取消，不捕获闭包环境。
#[must_use]
pub fn heavy_jit_callable(func: &FunctionObject) -> bool {
    !func.is_generator()
        && !func.lightweight()
        && !func.is_builtin_body()
        && !func.cooperative_cancel
        && func.captured.is_none()
        && !func.uses_name_map()
        && !func.track_frames()
        && !func.return_strong()
        && func.variadic_param_index.is_none()
        && func.kwvariadic_param_index.is_none()
        && func.defaults.iter().all(Option::is_none)
        && func.params.iter().all(|param| {
            param.default_expr.is_none()
                && !param.type_strong
                && !param.implicit
                && !param.is_variadic
                && !param.is_kwvariadic
        })
}

/// 指令分类：当前仅异常控制流拒绝整个函数；其余未原生 lowering 的指令
/// 在出现位置生成冷回退点（`Terminator::Bailout`），让不常见的分支留在解释器。
fn classify(ins: &Instruction) -> Option<UnsupportedKind> {
    match ins {
        Instruction::Throw
        | Instruction::Rethrow
        | Instruction::EnterTry { .. }
        | Instruction::EndTry
        | Instruction::PopTry
        | Instruction::PushExc
        | Instruction::ExcMatch(_) => Some(UnsupportedKind::Exception),
        _ => None,
    }
}

/// 该指令是否由 lowering 原生处理（非冷回退点）。
fn is_natively_lowered(ins: &Instruction) -> bool {
    match ins {
        Instruction::PushSmall(_)
        | Instruction::Pop
        | Instruction::Ret
        | Instruction::RetFast(_)
        | Instruction::Label(_)
        | Instruction::Goto(_)
        | Instruction::GotoIf(_)
        | Instruction::GotoIfNot(_)
        | Instruction::LoopCountdown(_)
        | Instruction::LoadFast(_)
        | Instruction::StoreFast(_)
        | Instruction::BindFast {
            is_const: false, ..
        }
        | Instruction::LoadFastSubImm { .. }
        | Instruction::LoadFastLeImm { .. }
        | Instruction::LoadFastLtImm { .. }
        | Instruction::LoadFastGtImm { .. }
        | Instruction::LoadFastEqImm { .. }
        | Instruction::LoadFastAddImmStore { .. }
        | Instruction::LoadFastAddStore { .. }
        | Instruction::LoadFastSqrGt { .. }
        | Instruction::LoadFastModEq0 { .. }
        | Instruction::Add
        | Instruction::AddNumNum
        | Instruction::Sub
        | Instruction::SubNumNum
        | Instruction::Mul
        | Instruction::MulNumNum
        | Instruction::AddTextText
        | Instruction::AddListList
        | Instruction::Div
        | Instruction::DivNumNum
        | Instruction::Mod
        | Instruction::ModNumNum
        | Instruction::Pow
        | Instruction::PowNumNum
        | Instruction::BitAnd
        | Instruction::BitOr
        | Instruction::BitXor
        | Instruction::LShift
        | Instruction::RShift
        | Instruction::Eq
        | Instruction::EqNumNum
        | Instruction::Ne
        | Instruction::NeNumNum
        | Instruction::Lt
        | Instruction::LtNumNum
        | Instruction::Le
        | Instruction::LeNumNum
        | Instruction::Gt
        | Instruction::GtNumNum
        | Instruction::Ge
        | Instruction::GeNumNum
        | Instruction::Neg
        | Instruction::Not
        | Instruction::Invert
        | Instruction::TruthyNot
        | Instruction::CallSelf { .. }
        | Instruction::CallGlobal { .. }
        | Instruction::LoadGlobal(_)
        | Instruction::StoreGlobal(_) => true,
        Instruction::Push(value) => matches!(
            value,
            Value::Bool(_) | Value::None | Value::Num(Num::Small(_))
        ),
        _ => false,
    }
}

/// 未原生 lowering 且不属于异常拒绝集的指令：在出现位置生成冷回退。
fn is_cold_bailout(ins: &Instruction) -> bool {
    !is_natively_lowered(ins) && classify(ins).is_none()
}

/// CFG 分析结果：每个 PC 的入口栈深与可达性。
struct Analysis {
    depth_at: Vec<Option<u32>>,
    reachable: Vec<bool>,
    max_stack: u32,
}

fn analyze_function_at(
    func: &FunctionObject,
    entry: usize,
    entry_depth: u32,
) -> Result<Analysis, Unsupported> {
    let code = &func.body;
    let n = code.len();
    let mut analysis = Analysis {
        depth_at: vec![None; n],
        reachable: vec![false; n],
        max_stack: 0,
    };
    if n == 0 || entry >= n {
        return Ok(analysis);
    }
    let mut work: Vec<(usize, u32)> = vec![(entry, entry_depth)];
    while let Some((pc, depth)) = work.pop() {
        if pc >= n {
            continue;
        }
        if let Some(prev) = analysis.depth_at[pc] {
            if prev != depth {
                return Err(Unsupported {
                    pc,
                    opcode: "stack-depth-mismatch".into(),
                    kind: UnsupportedKind::ControlFlow,
                });
            }
            continue;
        }
        analysis.depth_at[pc] = Some(depth);
        analysis.reachable[pc] = true;
        analysis.max_stack = analysis.max_stack.max(depth);

        let ins = &code[pc];
        if is_cold_bailout(ins) {
            // 冷指令在 JIT 中直接回退解释器，后续字节码由解释器执行，
            // 不作为 JIT CFG 的可达块继续分析。
            continue;
        }
        use crate::compiler::stack_effect::StackEffect;
        match ins.stack_effect() {
            StackEffect::Adjust {
                pop,
                push,
                alt_push: None,
            } => {
                if depth < u32::from(pop) {
                    return Err(unsupported(pc, ins, UnsupportedKind::UnsupportedOpcode));
                }
                let next = depth - u32::from(pop) + u32::from(push);
                analysis.max_stack = analysis.max_stack.max(next);
                work.push((pc + 1, next));
            }
            StackEffect::Jump { target } => {
                work.push((target, depth));
            }
            StackEffect::CondJump { pop, target } => {
                if depth < u32::from(pop) {
                    return Err(unsupported(pc, ins, UnsupportedKind::UnsupportedOpcode));
                }
                let next = depth - u32::from(pop);
                work.push((pc + 1, next));
                work.push((target, next));
            }
            StackEffect::Exit { pop } => {
                if depth < u32::from(pop) {
                    return Err(unsupported(pc, ins, UnsupportedKind::UnsupportedOpcode));
                }
            }
            StackEffect::LoopCountdown { target } => {
                if depth < 1 {
                    return Err(unsupported(pc, ins, UnsupportedKind::UnsupportedOpcode));
                }
                // 计数器留在栈上走 fallthrough（减 1），退出分支弹出计数器。
                work.push((pc + 1, depth));
                work.push((target, depth - 1));
            }
            StackEffect::Adjust {
                alt_push: Some(_), ..
            } => {
                return Err(unsupported(
                    pc,
                    ins,
                    classify(ins).unwrap_or(UnsupportedKind::ControlFlow),
                ));
            }
            StackEffect::EnterTry { .. } | StackEffect::EndTry | StackEffect::PopTry => {
                return Err(unsupported(pc, ins, UnsupportedKind::Exception));
            }
        }
    }
    Ok(analysis)
}

/// 计算函数从入口（栈深 0）出发在 `target_pc` 处的帧内操作数栈深。
///
/// 用作函数内热循环 OSR 的入口深度（解释器操作数栈中调用方前缀之下的部分）。
/// 与 [`analyze_function_at`] 不同，这里不把冷回退指令当作终止，因为热循环头
/// 可能位于冷指令之后；遇到 try 区域或深度不一致返回 `None`，保守跳过 OSR。
#[must_use]
pub fn stack_depth_at(func: &FunctionObject, target_pc: usize) -> Option<u32> {
    use crate::compiler::stack_effect::StackEffect;
    let code = &func.body;
    let n = code.len();
    let start = func.entry_pc;
    if n == 0 || start >= n || target_pc >= n {
        return None;
    }
    let mut depths: Vec<Option<u32>> = vec![None; n];
    let mut work: Vec<(usize, u32)> = vec![(start, 0)];
    while let Some((pc, depth)) = work.pop() {
        if pc >= n {
            return None;
        }
        match depths[pc] {
            Some(prev) if prev != depth => return None,
            Some(_) => continue,
            None => depths[pc] = Some(depth),
        }
        match code[pc].stack_effect() {
            StackEffect::Adjust {
                pop,
                push,
                alt_push,
            } => {
                if depth < u32::from(pop) {
                    return None;
                }
                let base = depth - u32::from(pop);
                if let Some(alt) = alt_push {
                    work.push((pc + 1, base + u32::from(alt)));
                }
                work.push((pc + 1, base + u32::from(push)));
            }
            StackEffect::Jump { target } => work.push((target, depth)),
            StackEffect::CondJump { pop, target } => {
                if depth < u32::from(pop) {
                    return None;
                }
                let next = depth - u32::from(pop);
                work.push((pc + 1, next));
                work.push((target, next));
            }
            StackEffect::Exit { pop } => {
                if depth < u32::from(pop) {
                    return None;
                }
            }
            StackEffect::LoopCountdown { target } => {
                if depth < 1 {
                    return None;
                }
                work.push((pc + 1, depth));
                work.push((target, depth - 1));
            }
            StackEffect::EnterTry { .. } | StackEffect::EndTry | StackEffect::PopTry => {
                return None;
            }
        }
    }
    depths[target_pc]
}

/// 把函数字节码 lowering 为 [`JitIr`]；失败时返回首个不支持点。
pub fn lower_function(func: &FunctionObject) -> Result<JitIr, Unsupported> {
    lower_function_at(func, func.entry_pc, 0, false, false)
}

/// 从指定入口 PC 与入口栈深 lowering（不给普通函数入口使用）。
pub fn lower_function_at(
    func: &FunctionObject,
    entry: usize,
    entry_depth: u32,
    seed_locals: bool,
    sync_return_slots: bool,
) -> Result<JitIr, Unsupported> {
    check_eligibility_at(func, entry, entry_depth)?;
    let code = func.body.clone();
    let analysis = analyze_function_at(func, entry, entry_depth)?;
    if seed_locals {
        // OSR 变体的 `self_ref` 指向它自己（带 `entry_slots` 的入口），原生
        // `CallSelf` 会以普通调用约定重入而忽略形参寄存器，因此可达区域内
        // 出现自递归时拒绝该循环头 OSR（函数入口编译仍然可用）。
        for (pc, ins) in code.iter().enumerate() {
            if analysis.reachable[pc] && matches!(ins, Instruction::CallSelf { .. }) {
                return Err(unsupported(pc, ins, UnsupportedKind::ControlFlow));
            }
        }
    }
    if code.is_empty() || entry >= code.len() {
        return Err(Unsupported {
            pc: entry,
            opcode: "empty-body".into(),
            kind: UnsupportedKind::ControlFlow,
        });
    }

    // 1. 划分基本块：入口、跳转目标、跳转/终结指令之后都是 leader。
    let mut leaders: Vec<usize> = vec![entry];
    let mut is_leader = vec![false; code.len()];
    is_leader[entry] = true;
    let mark_leader = |pc: usize, leaders: &mut Vec<usize>, is_leader: &mut [bool]| {
        if pc < code.len() && analysis.reachable[pc] && !is_leader[pc] {
            is_leader[pc] = true;
            leaders.push(pc);
        }
    };
    for pc in 0..code.len() {
        if !analysis.reachable[pc] {
            continue;
        }
        match &code[pc] {
            Instruction::Goto(target)
            | Instruction::GotoIf(target)
            | Instruction::GotoIfNot(target) => {
                mark_leader(*target, &mut leaders, &mut is_leader);
                mark_leader(pc + 1, &mut leaders, &mut is_leader);
            }
            Instruction::Ret | Instruction::RetFast(_) => {
                mark_leader(pc + 1, &mut leaders, &mut is_leader);
            }
            Instruction::LoopCountdown(target) => {
                mark_leader(*target, &mut leaders, &mut is_leader);
                mark_leader(pc + 1, &mut leaders, &mut is_leader);
            }
            _ => {}
        }
    }

    // 2. 按入口可达性给基本块编号（入口 = bb0）。
    let mut block_of_pc: HashMap<usize, BlockId> = HashMap::new();
    let mut block_starts: Vec<usize> = Vec::new();
    let mut queue: VecDeque<usize> = VecDeque::new();
    block_of_pc.insert(entry, BlockId(0));
    block_starts.push(entry);
    queue.push_back(entry);
    while let Some(start) = queue.pop_front() {
        let (succs, _) = scan_block(&code, start);
        for succ in succs {
            if let std::collections::hash_map::Entry::Vacant(entry) = block_of_pc.entry(succ) {
                let id = BlockId(u32::try_from(block_starts.len()).map_err(|_| Unsupported {
                    pc: start,
                    opcode: "too-many-blocks".into(),
                    kind: UnsupportedKind::ControlFlow,
                })?);
                entry.insert(id);
                block_starts.push(succ);
                queue.push_back(succ);
            }
        }
    }

    // 3. 标记循环头（回边目标），这些块入口插入 Safepoint。
    let mut loop_headers = vec![false; code.len()];
    for pc in 0..code.len() {
        if !analysis.reachable[pc] {
            continue;
        }
        match &code[pc] {
            Instruction::Goto(target)
            | Instruction::GotoIf(target)
            | Instruction::GotoIfNot(target)
                if *target <= pc && *target < code.len() =>
            {
                loop_headers[*target] = true;
            }
            Instruction::LoopCountdown(target) if *target <= pc && *target < code.len() => {
                loop_headers[*target] = true;
            }
            _ => {}
        }
    }

    // 4. 逐块 lowering。
    let frame_slots = u32::try_from(func.frame_slots).map_err(|_| Unsupported {
        pc: 0,
        opcode: "frame-slots".into(),
        kind: UnsupportedKind::FunctionShape,
    })?;
    let mut lower = Lowerer {
        frame_slots,
        param_count: func.params.len(),
        reg_count: 0,
        deopts: Vec::new(),
    };
    let mut blocks = Vec::with_capacity(block_starts.len());
    for (index, &start) in block_starts.iter().enumerate() {
        let id = BlockId(u32::try_from(index).expect("block count fits u32"));
        let entry_depth = analysis.depth_at[start].unwrap_or(0);
        let is_loop_header = loop_headers[start];
        let block = lower.lower_block(
            &code,
            &analysis,
            &block_of_pc,
            id,
            start,
            entry_depth,
            is_loop_header,
        )?;
        blocks.push(block);
    }

    let max_stack = analysis.max_stack.max(1);
    // 形参由调用 ABI 寄存器传入；只有 OSR 预填的局部槽 / 入口栈槽需要经影子
    // 内存进入序言。
    let mut entry_slots = Vec::new();
    if seed_locals {
        entry_slots.extend(0..frame_slots);
    }
    let entry_depth = entry_depth.min(max_stack);
    entry_slots.extend(frame_slots..frame_slots.saturating_add(entry_depth));
    let mut ir = JitIr {
        name: func.name.clone(),
        code_len: code.len(),
        entry_pc: entry,
        param_count: func.params.len(),
        frame_slots,
        stack_slots: max_stack,
        max_stack,
        init_slots: Vec::new(),
        entry_slots,
        sync_return_slots,
        tick_slot: frame_slots.saturating_add(max_stack),
        reg_count: lower.reg_count,
        blocks,
        deopts: std::mem::take(&mut lower.deopts),
    };
    ir.init_slots = compute_init_slots(&ir);
    if seed_locals || entry_depth > 0 {
        // 循环头 OSR 的局部槽由宿主从解释器快照预填；入口操作数栈槽同样预填，
        // 序言不能把它们清零。普通入口（entry=0, seed_locals=false）保持原逻辑。
        ir.init_slots.retain(|slot| {
            let local_seeded = seed_locals && *slot < frame_slots;
            let entry_stack_seeded =
                *slot >= frame_slots && *slot < frame_slots.saturating_add(entry_depth);
            !local_seeded && !entry_stack_seeded
        });
    }
    optimize_value_kinds(&mut ir);
    ir.validate().map_err(|message| Unsupported {
        pc: 0,
        opcode: message,
        kind: UnsupportedKind::UnsupportedOpcode,
    })?;
    Ok(ir)
}

/// IR 值种类格：用于消除冗余的整数/布尔守卫与块内重复槽位读取。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ValKind {
    Unknown,
    Int,
    Bool,
    None,
}

impl ValKind {
    fn join(self, other: Self) -> Self {
        if self == other { self } else { Self::Unknown }
    }
}

fn runtime_symbol_kind(symbol: RuntimeSymbol) -> ValKind {
    match symbol {
        RuntimeSymbol::Add
        | RuntimeSymbol::Sub
        | RuntimeSymbol::Mul
        | RuntimeSymbol::Div
        | RuntimeSymbol::Mod
        | RuntimeSymbol::Pow
        | RuntimeSymbol::Neg
        | RuntimeSymbol::BitAnd
        | RuntimeSymbol::BitOr
        | RuntimeSymbol::BitXor
        | RuntimeSymbol::LShift
        | RuntimeSymbol::RShift
        | RuntimeSymbol::Invert => ValKind::Int,
        RuntimeSymbol::Eq
        | RuntimeSymbol::Ne
        | RuntimeSymbol::Lt
        | RuntimeSymbol::Le
        | RuntimeSymbol::Gt
        | RuntimeSymbol::Ge
        | RuntimeSymbol::Not
        | RuntimeSymbol::TruthyNot => ValKind::Bool,
    }
}

fn compare_cmp_op(symbol: RuntimeSymbol) -> Option<CmpOp> {
    Some(match symbol {
        RuntimeSymbol::Eq => CmpOp::Eq,
        RuntimeSymbol::Ne => CmpOp::Ne,
        RuntimeSymbol::Lt => CmpOp::Lt,
        RuntimeSymbol::Le => CmpOp::Le,
        RuntimeSymbol::Gt => CmpOp::Gt,
        RuntimeSymbol::Ge => CmpOp::Ge,
        _ => return None,
    })
}

fn inst_result_kind(inst: &IrInst) -> Option<(VReg, ValKind)> {
    match inst {
        IrInst::ConstInt { dst, .. } | IrInst::CheckedIntOp { dst, .. } => {
            Some((*dst, ValKind::Int))
        }
        IrInst::ConstBool { dst, .. }
        | IrInst::IntCompare { dst, .. }
        | IrInst::ToBool { dst, .. } => Some((*dst, ValKind::Bool)),
        IrInst::ConstNone { dst } => Some((*dst, ValKind::None)),
        IrInst::UnboxInt { dst, .. } => Some((*dst, ValKind::Int)),
        IrInst::CallRuntime {
            dst: Some(dst),
            symbol,
            ..
        } => Some((*dst, runtime_symbol_kind(*symbol))),
        IrInst::CallRuntime { dst: None, .. } => None,
        IrInst::CallSelf { dst, .. }
        | IrInst::CallGlobal { dst, .. }
        | IrInst::LoadGlobal { dst, .. } => Some((*dst, ValKind::Unknown)),
        _ => None,
    }
}

/// 数据流推导每个块入口的槽位种类，并据此消除：
/// - 已知为内联整数的 `UnboxInt`（原样使用源 vreg）；
/// - 已知为布尔编码的 `ToBool`（恒等映射到源 vreg）；
/// - 同块内 `StoreSlot` 之后对同一槽位的重复 `LoadSlot`（前递已存的值）。
fn optimize_value_kinds(ir: &mut JitIr) {
    let slots_n = ir.frame_slots.saturating_add(ir.stack_slots) as usize;
    if slots_n == 0 || ir.blocks.is_empty() {
        return;
    }
    let reg_count = ir.reg_count as usize;
    let mut entry_kinds = vec![ValKind::Unknown; slots_n];
    for &slot in &ir.init_slots {
        if let Some(kind) = entry_kinds.get_mut(slot as usize) {
            *kind = ValKind::None;
        }
    }

    // OSR 预填局部槽的类型特化：入口处一次性守卫「在 native 中被当作整数解箱」
    // 的槽位（UnboxInt），成功后循环体内这些槽位已知为内联整数，可消除每轮
    // 重复的 UnboxInt 守卫。
    let seeded_local = {
        let mut flags = vec![false; slots_n];
        if ir.entry_slots.iter().any(|&s| s < ir.frame_slots) {
            for &slot in &ir.entry_slots {
                if (slot as usize) < flags.len() && slot < ir.frame_slots {
                    flags[slot as usize] = true;
                }
            }
        }
        flags
    };
    if seeded_local.iter().any(|&flag| flag) {
        let mut int_used = vec![false; slots_n];
        let mut slot_of: Vec<Option<u32>> = vec![None; reg_count];
        for block in &ir.blocks {
            slot_of.fill(None);
            for inst in &block.insts {
                match inst {
                    IrInst::LoadSlot { dst, slot } => {
                        if (dst.0 as usize) < reg_count {
                            slot_of[dst.0 as usize] = Some(*slot);
                        }
                    }
                    IrInst::StoreSlot { slot, .. } => {
                        for cell in &mut slot_of {
                            if *cell == Some(*slot) {
                                *cell = None;
                            }
                        }
                    }
                    IrInst::UnboxInt { src, .. } => {
                        if let Some(slot) = slot_of.get(src.0 as usize).copied().flatten()
                            && (slot as usize) < slots_n
                            && seeded_local[slot as usize]
                        {
                            int_used[slot as usize] = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        let guard_slots: Vec<u32> = (0..slots_n)
            .filter(|&slot| int_used[slot])
            .map(|slot| slot as u32)
            .collect();
        if !guard_slots.is_empty() {
            let mut next_reg = reg_count;
            let mut preheader_insts: Vec<IrInst> = Vec::new();
            // 入口操作数栈槽也预填在影子内存中：为整型守卫失败回退准备
            // 完整的入口栈快照（自底向顶）。
            let entry_stack_slots: Vec<u32> = ir
                .entry_slots
                .iter()
                .copied()
                .filter(|&slot| slot >= ir.frame_slots)
                .collect();
            let mut stack_regs = Vec::with_capacity(entry_stack_slots.len());
            for slot in entry_stack_slots {
                let dst = VReg(u32::try_from(next_reg).expect("reg count fits u32"));
                next_reg += 1;
                preheader_insts.push(IrInst::LoadSlot { dst, slot });
                stack_regs.push(dst);
            }
            let bail_id = BailoutId(u32::try_from(ir.deopts.len()).expect("deopt count fits u32"));
            ir.deopts.push(DeoptPoint {
                pc: ir.entry_pc,
                stack: stack_regs,
            });
            for slot in guard_slots {
                let loaded = VReg(u32::try_from(next_reg).expect("reg count fits u32"));
                next_reg += 1;
                let checked = VReg(u32::try_from(next_reg).expect("reg count fits u32"));
                next_reg += 1;
                preheader_insts.push(IrInst::LoadSlot { dst: loaded, slot });
                preheader_insts.push(IrInst::UnboxInt {
                    dst: checked,
                    src: loaded,
                    on_fail: bail_id,
                });
            }
            ir.reg_count = u32::try_from(next_reg).expect("reg count fits u32");
            let old_blocks = std::mem::take(&mut ir.blocks);
            let mut shifted = Vec::with_capacity(old_blocks.len() + 1);
            shifted.push(Block {
                id: BlockId(0),
                start_pc: ir.entry_pc,
                insts: preheader_insts,
                terminator: Terminator::Jump(BlockId(1)),
            });
            for mut block in old_blocks {
                block.id = BlockId(block.id.0 + 1);
                match &mut block.terminator {
                    Terminator::Jump(target) => target.0 += 1,
                    Terminator::Branch {
                        then_block,
                        else_block,
                        ..
                    }
                    | Terminator::BranchInt {
                        then_block,
                        else_block,
                        ..
                    }
                    | Terminator::CmpBranch {
                        then_block,
                        else_block,
                        ..
                    } => {
                        then_block.0 += 1;
                        else_block.0 += 1;
                    }
                    Terminator::Return { .. } | Terminator::Bailout(_) => {}
                }
                shifted.push(block);
            }
            ir.blocks = shifted;
        }
    }
    let reg_count = ir.reg_count as usize;
    let mut scratch_kinds = vec![ValKind::Unknown; reg_count];

    let transfer =
        |block: &Block, in_kinds: &[ValKind], reg_kind: &mut [ValKind]| -> Vec<ValKind> {
            let mut slots = in_kinds.to_vec();
            reg_kind.fill(ValKind::Unknown);
            let mut slot_of: Vec<Option<u32>> = vec![None; reg_count];
            for inst in &block.insts {
                match inst {
                    IrInst::LoadSlot { dst, slot } => {
                        let kind = slots
                            .get(*slot as usize)
                            .copied()
                            .unwrap_or(ValKind::Unknown);
                        reg_kind[dst.0 as usize] = kind;
                        slot_of[dst.0 as usize] = Some(*slot);
                    }
                    IrInst::StoreSlot { slot, src } => {
                        for cell in &mut slot_of {
                            if *cell == Some(*slot) {
                                *cell = None;
                            }
                        }
                        if let Some(cell) = slots.get_mut(*slot as usize) {
                            *cell = reg_kind
                                .get(src.0 as usize)
                                .copied()
                                .unwrap_or(ValKind::Unknown);
                        }
                    }
                    IrInst::UnboxInt { dst, src, .. } => {
                        // 守卫成功即证明源值与对应槽位当前都是内联整数。
                        if let Some(cell) = reg_kind.get_mut(src.0 as usize) {
                            *cell = ValKind::Int;
                        }
                        if let Some(cell) = reg_kind.get_mut(dst.0 as usize) {
                            *cell = ValKind::Int;
                        }
                        if let Some(slot) = slot_of.get(src.0 as usize).copied().flatten()
                            && let Some(cell) = slots.get_mut(slot as usize)
                        {
                            *cell = ValKind::Int;
                        }
                    }
                    _ => {
                        if let Some((dst, kind)) = inst_result_kind(inst)
                            && (dst.0 as usize) < reg_kind.len()
                        {
                            reg_kind[dst.0 as usize] = kind;
                        }
                    }
                }
            }
            slots
        };

    let mut in_kinds: Vec<Option<Vec<ValKind>>> = vec![None; ir.blocks.len()];
    in_kinds[0] = Some(entry_kinds);
    loop {
        let mut changed = false;
        for index in 0..ir.blocks.len() {
            let Some(incoming) = in_kinds[index].clone() else {
                continue;
            };
            let out = transfer(&ir.blocks[index], &incoming, &mut scratch_kinds);
            let targets: Vec<usize> = ir.blocks[index]
                .terminator
                .block_targets()
                .into_iter()
                .map(|target| target.0 as usize)
                .collect();
            for target in targets {
                let merged = match &in_kinds[target] {
                    None => out.clone(),
                    Some(existing) => existing
                        .iter()
                        .zip(out.iter())
                        .map(|(left, right)| left.join(*right))
                        .collect(),
                };
                if in_kinds[target].as_ref() != Some(&merged) {
                    in_kinds[target] = Some(merged);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    let mut map: Vec<Option<VReg>> = vec![None; reg_count];
    let resolve = |map: &[Option<VReg>], reg: VReg| -> VReg {
        let mut current = reg;
        for _ in 0..64 {
            match map.get(current.0 as usize).copied().flatten() {
                Some(next) if next != current => current = next,
                _ => break,
            }
        }
        current
    };

    for (block, incoming) in ir.blocks.iter_mut().zip(in_kinds.iter()) {
        let Some(incoming) = incoming.clone() else {
            continue;
        };
        let mut slots = incoming;
        let mut slot_val: Vec<Option<VReg>> = vec![None; slots_n];
        let mut reg_slot: Vec<Option<u32>> = vec![None; reg_count];
        let mut reg_kind = vec![ValKind::Unknown; reg_count];
        let old_insts = std::mem::take(&mut block.insts);
        let mut new_insts = Vec::with_capacity(old_insts.len());
        for inst in &old_insts {
            match inst {
                IrInst::UnboxInt { dst, src, on_fail } => {
                    let src_r = resolve(&map, *src);
                    let kind = reg_kind
                        .get(src_r.0 as usize)
                        .copied()
                        .unwrap_or(ValKind::Unknown);
                    reg_kind[dst.0 as usize] = ValKind::Int;
                    if kind == ValKind::Int {
                        map[dst.0 as usize] = Some(src_r);
                    } else {
                        reg_kind[src_r.0 as usize] = ValKind::Int;
                        if let Some(slot) = reg_slot.get(src_r.0 as usize).copied().flatten()
                            && let Some(cell) = slots.get_mut(slot as usize)
                        {
                            *cell = ValKind::Int;
                        }
                        new_insts.push(IrInst::UnboxInt {
                            dst: *dst,
                            src: src_r,
                            on_fail: *on_fail,
                        });
                    }
                    if let Some(slot) = reg_slot.get(src_r.0 as usize).copied().flatten()
                        && (dst.0 as usize) < reg_slot.len()
                    {
                        reg_slot[dst.0 as usize] = Some(slot);
                    }
                }
                IrInst::ToBool { dst, src, on_fail } => {
                    let src_r = resolve(&map, *src);
                    let kind = reg_kind
                        .get(src_r.0 as usize)
                        .copied()
                        .unwrap_or(ValKind::Unknown);
                    reg_kind[dst.0 as usize] = ValKind::Bool;
                    if kind == ValKind::Bool {
                        map[dst.0 as usize] = Some(src_r);
                    } else {
                        new_insts.push(IrInst::ToBool {
                            dst: *dst,
                            src: src_r,
                            on_fail: *on_fail,
                        });
                    }
                }
                IrInst::LoadSlot { dst, slot } => {
                    if let Some(cached) = slot_val.get(*slot as usize).copied().flatten() {
                        let cached = resolve(&map, cached);
                        map[dst.0 as usize] = Some(cached);
                        reg_kind[dst.0 as usize] = reg_kind
                            .get(cached.0 as usize)
                            .copied()
                            .unwrap_or(ValKind::Unknown);
                    } else {
                        let kind = slots
                            .get(*slot as usize)
                            .copied()
                            .unwrap_or(ValKind::Unknown);
                        reg_kind[dst.0 as usize] = kind;
                        new_insts.push(IrInst::LoadSlot {
                            dst: *dst,
                            slot: *slot,
                        });
                    }
                    if (dst.0 as usize) < reg_slot.len() {
                        reg_slot[dst.0 as usize] = Some(*slot);
                    }
                }
                IrInst::StoreSlot { slot, src } => {
                    let src_r = resolve(&map, *src);
                    let kind = reg_kind
                        .get(src_r.0 as usize)
                        .copied()
                        .unwrap_or(ValKind::Unknown);
                    if let Some(cell) = slots.get_mut(*slot as usize) {
                        *cell = kind;
                    }
                    if let Some(cell) = slot_val.get_mut(*slot as usize) {
                        *cell = Some(src_r);
                    }
                    for cell in &mut reg_slot {
                        if *cell == Some(*slot) {
                            *cell = None;
                        }
                    }
                    new_insts.push(IrInst::StoreSlot {
                        slot: *slot,
                        src: src_r,
                    });
                }
                other => {
                    let mut inst = other.clone();
                    inst.for_each_use_mut(|reg| *reg = resolve(&map, *reg));
                    // 两侧都已知为内联整数时，比较可直接走 `IntCompare`，不再经过
                    // 运行时 helper 的类型检查快路径。
                    let specialized = match &inst {
                        IrInst::CallRuntime {
                            dst: Some(dst),
                            symbol,
                            args,
                            ..
                        } if args.len() == 2 => compare_cmp_op(*symbol).and_then(|op| {
                            let lhs_int =
                                reg_kind.get(args[0].0 as usize).copied() == Some(ValKind::Int);
                            let rhs_int =
                                reg_kind.get(args[1].0 as usize).copied() == Some(ValKind::Int);
                            (lhs_int && rhs_int).then_some(IrInst::IntCompare {
                                dst: *dst,
                                op,
                                lhs: args[0],
                                rhs: args[1],
                            })
                        }),
                        _ => None,
                    };
                    let inst = specialized.unwrap_or(inst);
                    if let Some((dst, kind)) = inst_result_kind(&inst) {
                        reg_kind[dst.0 as usize] = kind;
                    }
                    new_insts.push(inst);
                }
            }
        }
        block.insts = new_insts;
        block
            .terminator
            .for_each_use_mut(|reg| *reg = resolve(&map, *reg));
    }
    for deopt in &mut ir.deopts {
        for reg in &mut deopt.stack {
            *reg = resolve(&map, *reg);
        }
    }
}

/// 计算序言必须清零的槽位：从入口的形参槽出发做 must-written 数据流，
/// 汇合点取交集；任何在首次写入前被 `LoadSlot` 读取的槽都加入结果。
fn compute_init_slots(ir: &JitIr) -> Vec<u32> {
    let slot_limit = ir.frame_slots.saturating_add(ir.stack_slots);
    if slot_limit == 0 {
        return Vec::new();
    }
    let mut entry = BTreeSet::new();
    for slot in 0..ir.param_count.min(slot_limit as usize) {
        entry.insert(slot as u32);
    }
    let mut block_in: Vec<Option<BTreeSet<u32>>> = vec![None; ir.blocks.len()];
    block_in[0] = Some(entry);
    let mut needs_init = BTreeSet::new();
    let mut changed = true;
    while changed {
        changed = false;
        for (index, block) in ir.blocks.iter().enumerate() {
            let Some(in_set) = block_in[index].clone() else {
                continue;
            };
            let mut written = in_set;
            for inst in &block.insts {
                match inst {
                    IrInst::LoadSlot { slot, .. } if !written.contains(slot) => {
                        needs_init.insert(*slot);
                    }
                    IrInst::StoreSlot { slot, .. } => {
                        written.insert(*slot);
                    }
                    _ => {}
                }
            }
            for target in block.terminator.block_targets() {
                let target = target.0 as usize;
                let next = match &block_in[target] {
                    None => Some(written.clone()),
                    Some(existing) => {
                        let merged: BTreeSet<u32> =
                            existing.intersection(&written).copied().collect();
                        if &merged != existing {
                            Some(merged)
                        } else {
                            None
                        }
                    }
                };
                if let Some(next) = next {
                    block_in[target] = Some(next);
                    changed = true;
                }
            }
        }
    }
    needs_init.into_iter().collect()
}

/// 扫描块 `start`：返回后继块起始 PC 列表（按字节码顺序）与块内指令范围结束
/// （含终结指令的 PC）。
fn scan_block(code: &[Instruction], start: usize) -> (Vec<usize>, usize) {
    let mut pc = start;
    while pc < code.len() {
        match &code[pc] {
            Instruction::Goto(target) => {
                return (vec![*target], pc);
            }
            Instruction::GotoIf(target) | Instruction::GotoIfNot(target) => {
                let mut succs = Vec::new();
                if pc + 1 < code.len() {
                    succs.push(pc + 1);
                }
                if *target < code.len() {
                    succs.push(*target);
                }
                return (succs, pc);
            }
            Instruction::Ret | Instruction::RetFast(_) => {
                return (Vec::new(), pc);
            }
            Instruction::LoopCountdown(target) => {
                let mut succs = Vec::new();
                if pc + 1 < code.len() {
                    succs.push(pc + 1);
                }
                if *target < code.len() {
                    succs.push(*target);
                }
                return (succs, pc);
            }
            other if is_cold_bailout(other) => {
                return (Vec::new(), pc);
            }
            _ => pc += 1,
        }
    }
    (Vec::new(), pc.saturating_sub(1))
}

/// 全局调用点 ID 分配器（IC 槽按 ID 索引；编译失败时槽位空置无妨）。
static CALL_SITE_COUNTER: AtomicU32 = AtomicU32::new(0);

/// 当前已分配的调用点总数（宿主据此准备 IC 槽数组）。
#[must_use]
pub fn call_site_limit() -> u32 {
    CALL_SITE_COUNTER.load(Ordering::Acquire)
}

fn next_call_site() -> u32 {
    CALL_SITE_COUNTER.fetch_add(1, Ordering::AcqRel)
}

struct Lowerer {
    frame_slots: u32,
    param_count: usize,
    reg_count: u32,
    deopts: Vec<DeoptPoint>,
}

/// 单块 lowering 的临时状态。
struct BlockCtx {
    insts: Vec<IrInst>,
    stack: Vec<VReg>,
}

impl Lowerer {
    fn alloc_reg(&mut self) -> VReg {
        let reg = VReg(self.reg_count);
        self.reg_count += 1;
        reg
    }

    /// 创建 `pc` 处的回退点；`stack` 必须是该指令执行前的操作数栈。
    ///
    /// 回退点不能按 `pc` 跨块去重：块内 vreg 是块局部编号，同一字节码 PC 在
    /// 多个块中出现时（如循环条件在入口块与循环头块各 lowering 一次）各自的
    /// 栈槽 vreg 不同。
    fn deopt_at(&mut self, pc: usize, stack: &[VReg]) -> BailoutId {
        let id = BailoutId(u32::try_from(self.deopts.len()).expect("bailout count fits u32"));
        self.deopts.push(DeoptPoint {
            pc,
            stack: stack.to_vec(),
        });
        id
    }

    fn check_slot(&self, slot: usize, pc: usize, ins: &Instruction) -> Result<u32, Unsupported> {
        if slot >= self.frame_slots as usize {
            return Err(unsupported(pc, ins, UnsupportedKind::UnsupportedOpcode));
        }
        u32::try_from(slot).map_err(|_| unsupported(pc, ins, UnsupportedKind::UnsupportedOpcode))
    }

    fn check_const_int(&self, value: i64, pc: usize, ins: &Instruction) -> Result<(), Unsupported> {
        if !(JIT_INT_MIN..=JIT_INT_MAX).contains(&value) || encode_int(value).is_none() {
            return Err(unsupported(pc, ins, UnsupportedKind::Value));
        }
        Ok(())
    }

    fn emit_const_int(&mut self, block: &mut BlockCtx, value: i64) -> VReg {
        let dst = self.alloc_reg();
        block.insts.push(IrInst::ConstInt { dst, value });
        dst
    }

    fn emit_load_slot(&mut self, block: &mut BlockCtx, slot: u32) -> VReg {
        let dst = self.alloc_reg();
        block.insts.push(IrInst::LoadSlot { dst, slot });
        dst
    }

    fn emit_unbox_int(&mut self, block: &mut BlockCtx, src: VReg, on_fail: BailoutId) -> VReg {
        let dst = self.alloc_reg();
        block.insts.push(IrInst::UnboxInt { dst, src, on_fail });
        dst
    }

    fn pop(&self, block: &mut BlockCtx, pc: usize, ins: &Instruction) -> Result<VReg, Unsupported> {
        block
            .stack
            .pop()
            .ok_or_else(|| unsupported(pc, ins, UnsupportedKind::UnsupportedOpcode))
    }

    fn spill_stack(&mut self, block: &mut BlockCtx) {
        let base = self.frame_slots;
        for (i, &src) in block.stack.iter().enumerate() {
            let slot = base + u32::try_from(i).unwrap_or(u32::MAX);
            block.insts.push(IrInst::StoreSlot { slot, src });
        }
    }

    fn lower_int_binary(
        &mut self,
        block: &mut BlockCtx,
        pc: usize,
        ins: &Instruction,
        op: IntOp,
    ) -> Result<(), Unsupported> {
        let bail = self.deopt_at(pc, &block.stack);
        let rhs = self.pop(block, pc, ins)?;
        let lhs = self.pop(block, pc, ins)?;
        let lhs_int = self.emit_unbox_int(block, lhs, bail);
        let rhs_int = self.emit_unbox_int(block, rhs, bail);
        let dst = self.alloc_reg();
        block.insts.push(IrInst::CheckedIntOp {
            dst,
            op,
            lhs: lhs_int,
            rhs: rhs_int,
            on_fail: bail,
        });
        block.stack.push(dst);
        Ok(())
    }

    fn lower_runtime_binary(
        &mut self,
        block: &mut BlockCtx,
        pc: usize,
        ins: &Instruction,
        symbol: RuntimeSymbol,
    ) -> Result<(), Unsupported> {
        let bail = self.deopt_at(pc, &block.stack);
        let rhs = self.pop(block, pc, ins)?;
        let lhs = self.pop(block, pc, ins)?;
        let dst = self.alloc_reg();
        block.insts.push(IrInst::CallRuntime {
            dst: Some(dst),
            symbol,
            args: vec![lhs, rhs],
            pc,
            on_fail: bail,
        });
        block.stack.push(dst);
        Ok(())
    }

    fn lower_runtime_unary(
        &mut self,
        block: &mut BlockCtx,
        pc: usize,
        ins: &Instruction,
        symbol: RuntimeSymbol,
    ) -> Result<(), Unsupported> {
        let bail = self.deopt_at(pc, &block.stack);
        let src = self.pop(block, pc, ins)?;
        let dst = self.alloc_reg();
        block.insts.push(IrInst::CallRuntime {
            dst: Some(dst),
            symbol,
            args: vec![src],
            pc,
            on_fail: bail,
        });
        block.stack.push(dst);
        Ok(())
    }

    fn lower_load_fused_imm_cmp(
        &mut self,
        block: &mut BlockCtx,
        pc: usize,
        ins: &Instruction,
        slot: usize,
        imm: i64,
        op: CmpOp,
    ) -> Result<(), Unsupported> {
        let slot = self.check_slot(slot, pc, ins)?;
        self.check_const_int(imm, pc, ins)?;
        let bail = self.deopt_at(pc, &block.stack);
        let value = self.emit_load_slot(block, slot);
        let imm_reg = self.emit_const_int(block, imm);
        let lhs = self.emit_unbox_int(block, value, bail);
        let rhs = self.emit_unbox_int(block, imm_reg, bail);
        let dst = self.alloc_reg();
        block.insts.push(IrInst::IntCompare { dst, op, lhs, rhs });
        block.stack.push(dst);
        Ok(())
    }

    fn lower_fused_add_store(
        &mut self,
        block: &mut BlockCtx,
        pc: usize,
        ins: &Instruction,
        target_slot: usize,
        addend: Addend,
    ) -> Result<(), Unsupported> {
        let target = self.check_slot(target_slot, pc, ins)?;
        let rhs_slot = match addend {
            Addend::Immediate(value) => {
                self.check_const_int(value, pc, ins)?;
                None
            }
            Addend::Slot(slot) => Some(self.check_slot(slot, pc, ins)?),
        };
        let bail = self.deopt_at(pc, &block.stack);
        let lhs_reg = self.emit_load_slot(block, target);
        let rhs_reg = match rhs_slot {
            Some(slot) => self.emit_load_slot(block, slot),
            None => match addend {
                Addend::Immediate(value) => self.emit_const_int(block, value),
                Addend::Slot(_) => unreachable!(),
            },
        };
        let lhs = self.emit_unbox_int(block, lhs_reg, bail);
        let rhs = self.emit_unbox_int(block, rhs_reg, bail);
        let dst = self.alloc_reg();
        block.insts.push(IrInst::CheckedIntOp {
            dst,
            op: IntOp::Add,
            lhs,
            rhs,
            on_fail: bail,
        });
        block.insts.push(IrInst::StoreSlot {
            slot: target,
            src: dst,
        });
        Ok(())
    }

    fn lower_load_global(
        &mut self,
        block: &mut BlockCtx,
        pc: usize,
        ins: &Instruction,
        idx: usize,
    ) -> Result<(), Unsupported> {
        let idx = u32::try_from(idx).map_err(|_| unsupported(pc, ins, UnsupportedKind::Value))?;
        let bail = self.deopt_at(pc, &block.stack);
        let dst = self.alloc_reg();
        let site = next_call_site();
        block.insts.push(IrInst::LoadGlobal {
            dst,
            idx,
            site,
            pc,
            on_fail: bail,
        });
        block.stack.push(dst);
        Ok(())
    }

    fn lower_store_global(
        &mut self,
        block: &mut BlockCtx,
        pc: usize,
        ins: &Instruction,
        idx: usize,
    ) -> Result<(), Unsupported> {
        let idx = u32::try_from(idx).map_err(|_| unsupported(pc, ins, UnsupportedKind::Value))?;
        let bail = self.deopt_at(pc, &block.stack);
        let src = self.pop(block, pc, ins)?;
        let site = next_call_site();
        block.insts.push(IrInst::StoreGlobal {
            idx,
            site,
            src,
            pc,
            on_fail: bail,
        });
        Ok(())
    }

    fn lower_call_global(
        &mut self,
        block: &mut BlockCtx,
        pc: usize,
        ins: &Instruction,
        global_idx: usize,
        argc: usize,
    ) -> Result<(), Unsupported> {
        let global_idx =
            u32::try_from(global_idx).map_err(|_| unsupported(pc, ins, UnsupportedKind::Value))?;
        if block.stack.len() < argc {
            return Err(unsupported(pc, ins, UnsupportedKind::UnsupportedOpcode));
        }
        let bail = self.deopt_at(pc, &block.stack);
        let split = block.stack.len() - argc;
        let args = block.stack.split_off(split);
        let site = next_call_site();
        let dst = self.alloc_reg();
        block.insts.push(IrInst::CallGlobal {
            dst,
            args,
            global_idx,
            site,
            pc,
            on_fail: bail,
        });
        block.stack.push(dst);
        Ok(())
    }

    /// 把 `IntCompare` + `GotoIf(Not)` 折叠成直接消费原生比较位的终结指令。
    /// 只在比较结果没有被其它指令或回退栈引用时折叠，避免破坏 deopt 状态。
    fn try_fold_int_branch(
        &mut self,
        block: &mut BlockCtx,
        cond: VReg,
        is_not: bool,
        target_block: BlockId,
        fallthrough: BlockId,
    ) -> Option<Terminator> {
        let (dst, op, lhs, rhs) = match block.insts.last() {
            Some(IrInst::IntCompare { dst, op, lhs, rhs }) if *dst == cond => {
                (*dst, *op, *lhs, *rhs)
            }
            _ => return None,
        };
        if self.deopts.iter().any(|d| d.stack.contains(&dst)) {
            return None;
        }
        if block.insts[..block.insts.len() - 1].iter().any(|inst| {
            let mut used = false;
            inst.for_each_use(|reg| {
                if reg == dst {
                    used = true;
                }
            });
            used
        }) {
            return None;
        }
        block.insts.pop();
        // `negate` 已经把条件取反：`GotoIfNot` 命中时也应跳到 target。
        let (then_block, else_block) = (target_block, fallthrough);
        Some(Terminator::BranchInt {
            op,
            lhs,
            rhs,
            negate: is_not,
            then_block,
            else_block,
        })
    }

    /// 通用比较 + 条件跳转折叠：`CallRuntime` 比较结果仅被该分支使用时，
    /// 直接生成 `CmpBranch`，整数快路径不再物化 tagged bool 后二次判断。
    fn try_fold_cmp_branch(
        &mut self,
        block: &mut BlockCtx,
        cond: VReg,
        is_not: bool,
        target_block: BlockId,
        fallthrough: BlockId,
    ) -> Option<Terminator> {
        let (dst, symbol, args, on_fail) = match block.insts.last() {
            Some(IrInst::CallRuntime {
                dst: Some(dst),
                symbol,
                args,
                on_fail,
                ..
            }) if *dst == cond
                && args.len() == 2
                && matches!(
                    symbol,
                    RuntimeSymbol::Eq
                        | RuntimeSymbol::Ne
                        | RuntimeSymbol::Lt
                        | RuntimeSymbol::Le
                        | RuntimeSymbol::Gt
                        | RuntimeSymbol::Ge
                ) =>
            {
                (*dst, *symbol, args.clone(), *on_fail)
            }
            _ => return None,
        };
        if self.deopts.iter().any(|d| d.stack.contains(&dst)) {
            return None;
        }
        if block.insts[..block.insts.len() - 1].iter().any(|inst| {
            let mut used = false;
            inst.for_each_use(|reg| {
                if reg == dst {
                    used = true;
                }
            });
            used
        }) {
            return None;
        }
        block.insts.pop();
        Some(Terminator::CmpBranch {
            symbol,
            lhs: args[0],
            rhs: args[1],
            negate: is_not,
            on_fail,
            then_block: target_block,
            else_block: fallthrough,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_block(
        &mut self,
        code: &[Instruction],
        analysis: &Analysis,
        block_of_pc: &HashMap<usize, BlockId>,
        id: BlockId,
        start_pc: usize,
        entry_depth: u32,
        is_loop_header: bool,
    ) -> Result<Block, Unsupported> {
        let mut block = BlockCtx {
            insts: Vec::new(),
            stack: Vec::new(),
        };
        // 块入口：从溢出槽重新装入操作数栈。
        for i in 0..entry_depth {
            let slot = self.frame_slots + i;
            let v = self.emit_load_slot(&mut block, slot);
            block.stack.push(v);
        }
        if is_loop_header {
            let bail = self.deopt_at(start_pc, &block.stack);
            block.insts.push(IrInst::Safepoint {
                work: 1024,
                on_fail: bail,
            });
        }

        let mut pc = start_pc;
        let terminator;
        loop {
            if pc >= code.len() {
                return Err(Unsupported {
                    pc,
                    opcode: "fallthrough".into(),
                    kind: UnsupportedKind::ControlFlow,
                });
            }
            let ins = &code[pc];
            let expected_depth = analysis.depth_at[pc].ok_or_else(|| Unsupported {
                pc,
                opcode: opcode_name(ins),
                kind: UnsupportedKind::ControlFlow,
            })?;
            if block.stack.len() != expected_depth as usize {
                return Err(unsupported(pc, ins, UnsupportedKind::ControlFlow));
            }
            match ins {
                Instruction::Label(_) => {
                    pc += 1;
                }
                Instruction::PushSmall(value) => {
                    if encode_int(*value).is_none() {
                        // 超出内联整数范围：在该指令处冷回退解释器。
                        let bail = self.deopt_at(pc, &block.stack);
                        terminator = Terminator::Bailout(bail);
                        break;
                    }
                    let dst = self.emit_const_int(&mut block, *value);
                    block.stack.push(dst);
                    pc += 1;
                }
                Instruction::Push(value) => {
                    let inline = match value {
                        Value::Bool(value) => {
                            let dst = self.alloc_reg();
                            block.insts.push(IrInst::ConstBool { dst, value: *value });
                            block.stack.push(dst);
                            true
                        }
                        Value::None => {
                            let dst = self.alloc_reg();
                            block.insts.push(IrInst::ConstNone { dst });
                            block.stack.push(dst);
                            true
                        }
                        Value::Num(Num::Small(value)) if encode_int(*value).is_some() => {
                            let dst = self.emit_const_int(&mut block, *value);
                            block.stack.push(dst);
                            true
                        }
                        _ => false,
                    };
                    if !inline {
                        // 堆常量 / 超范围数值：在该指令处冷回退解释器。
                        let bail = self.deopt_at(pc, &block.stack);
                        terminator = Terminator::Bailout(bail);
                        break;
                    }
                    pc += 1;
                }
                Instruction::Pop => {
                    let src = self.pop(&mut block, pc, ins)?;
                    block.insts.push(IrInst::Drop { src });
                    pc += 1;
                }
                Instruction::LoadFast(slot) => {
                    let slot = self.check_slot(*slot, pc, ins)?;
                    let dst = self.emit_load_slot(&mut block, slot);
                    block.stack.push(dst);
                    pc += 1;
                }
                Instruction::StoreFast(slot) => {
                    let slot = self.check_slot(*slot, pc, ins)?;
                    let src = self.pop(&mut block, pc, ins)?;
                    block.insts.push(IrInst::StoreSlot { slot, src });
                    pc += 1;
                }
                Instruction::BindFast {
                    slot,
                    is_const: false,
                    ..
                } => {
                    // 轻量函数不使用名字表，非 const 绑定的语义等价于写入局部槽。
                    let slot = self.check_slot(*slot, pc, ins)?;
                    let src = self.pop(&mut block, pc, ins)?;
                    block.insts.push(IrInst::StoreSlot { slot, src });
                    pc += 1;
                }
                Instruction::LoadFastSubImm { slot, imm } => {
                    let slot = self.check_slot(*slot, pc, ins)?;
                    self.check_const_int(*imm, pc, ins)?;
                    let bail = self.deopt_at(pc, &block.stack);
                    let lhs_reg = self.emit_load_slot(&mut block, slot);
                    let rhs_reg = self.emit_const_int(&mut block, *imm);
                    let lhs = self.emit_unbox_int(&mut block, lhs_reg, bail);
                    let rhs = self.emit_unbox_int(&mut block, rhs_reg, bail);
                    let dst = self.alloc_reg();
                    block.insts.push(IrInst::CheckedIntOp {
                        dst,
                        op: IntOp::Sub,
                        lhs,
                        rhs,
                        on_fail: bail,
                    });
                    block.stack.push(dst);
                    pc += 1;
                }
                Instruction::LoadFastLeImm { slot, imm } => {
                    self.lower_load_fused_imm_cmp(&mut block, pc, ins, *slot, *imm, CmpOp::Le)?;
                    pc += 1;
                }
                Instruction::LoadFastLtImm { slot, imm } => {
                    self.lower_load_fused_imm_cmp(&mut block, pc, ins, *slot, *imm, CmpOp::Lt)?;
                    pc += 1;
                }
                Instruction::LoadFastGtImm { slot, imm } => {
                    self.lower_load_fused_imm_cmp(&mut block, pc, ins, *slot, *imm, CmpOp::Gt)?;
                    pc += 1;
                }
                Instruction::LoadFastEqImm { slot, imm } => {
                    self.lower_load_fused_imm_cmp(&mut block, pc, ins, *slot, *imm, CmpOp::Eq)?;
                    pc += 1;
                }
                Instruction::LoadFastAddImmStore { slot, imm } => {
                    self.lower_fused_add_store(
                        &mut block,
                        pc,
                        ins,
                        *slot,
                        Addend::Immediate(*imm),
                    )?;
                    pc += 1;
                }
                Instruction::LoadFastAddStore { dst, src } => {
                    self.lower_fused_add_store(&mut block, pc, ins, *dst, Addend::Slot(*src))?;
                    pc += 1;
                }
                Instruction::LoadFastSqrGt { sqr_slot, rhs_slot } => {
                    let sqr = self.check_slot(*sqr_slot, pc, ins)?;
                    let rhs_slot = self.check_slot(*rhs_slot, pc, ins)?;
                    let bail = self.deopt_at(pc, &block.stack);
                    let first = self.emit_load_slot(&mut block, sqr);
                    let second = self.emit_load_slot(&mut block, sqr);
                    let rhs_reg = self.emit_load_slot(&mut block, rhs_slot);
                    let first = self.emit_unbox_int(&mut block, first, bail);
                    let second = self.emit_unbox_int(&mut block, second, bail);
                    let rhs = self.emit_unbox_int(&mut block, rhs_reg, bail);
                    let square = self.alloc_reg();
                    block.insts.push(IrInst::CheckedIntOp {
                        dst: square,
                        op: IntOp::Mul,
                        lhs: first,
                        rhs: second,
                        on_fail: bail,
                    });
                    let dst = self.alloc_reg();
                    block.insts.push(IrInst::IntCompare {
                        dst,
                        op: CmpOp::Gt,
                        lhs: square,
                        rhs,
                    });
                    block.stack.push(dst);
                    pc += 1;
                }
                Instruction::LoadFastModEq0 { lhs_slot, rhs_slot } => {
                    let lhs_slot = self.check_slot(*lhs_slot, pc, ins)?;
                    let rhs_slot = self.check_slot(*rhs_slot, pc, ins)?;
                    let bail = self.deopt_at(pc, &block.stack);
                    let lhs_reg = self.emit_load_slot(&mut block, lhs_slot);
                    let rhs_reg = self.emit_load_slot(&mut block, rhs_slot);
                    let lhs = self.emit_unbox_int(&mut block, lhs_reg, bail);
                    let rhs = self.emit_unbox_int(&mut block, rhs_reg, bail);
                    let rem = self.alloc_reg();
                    block.insts.push(IrInst::CallRuntime {
                        dst: Some(rem),
                        symbol: RuntimeSymbol::Mod,
                        args: vec![lhs, rhs],
                        pc,
                        on_fail: bail,
                    });
                    let zero = self.emit_const_int(&mut block, 0);
                    let zero = self.emit_unbox_int(&mut block, zero, bail);
                    let dst = self.alloc_reg();
                    block.insts.push(IrInst::IntCompare {
                        dst,
                        op: CmpOp::Eq,
                        lhs: rem,
                        rhs: zero,
                    });
                    block.stack.push(dst);
                    pc += 1;
                }
                Instruction::Add | Instruction::AddNumNum => {
                    self.lower_int_binary(&mut block, pc, ins, IntOp::Add)?;
                    pc += 1;
                }
                Instruction::Sub | Instruction::SubNumNum => {
                    self.lower_int_binary(&mut block, pc, ins, IntOp::Sub)?;
                    pc += 1;
                }
                Instruction::Mul | Instruction::MulNumNum => {
                    self.lower_int_binary(&mut block, pc, ins, IntOp::Mul)?;
                    pc += 1;
                }
                Instruction::AddTextText | Instruction::AddListList => {
                    self.lower_runtime_binary(&mut block, pc, ins, RuntimeSymbol::Add)?;
                    pc += 1;
                }
                Instruction::Div | Instruction::DivNumNum => {
                    self.lower_runtime_binary(&mut block, pc, ins, RuntimeSymbol::Div)?;
                    pc += 1;
                }
                Instruction::Mod | Instruction::ModNumNum => {
                    self.lower_runtime_binary(&mut block, pc, ins, RuntimeSymbol::Mod)?;
                    pc += 1;
                }
                Instruction::Pow | Instruction::PowNumNum => {
                    self.lower_runtime_binary(&mut block, pc, ins, RuntimeSymbol::Pow)?;
                    pc += 1;
                }
                Instruction::BitAnd => {
                    self.lower_runtime_binary(&mut block, pc, ins, RuntimeSymbol::BitAnd)?;
                    pc += 1;
                }
                Instruction::BitOr => {
                    self.lower_runtime_binary(&mut block, pc, ins, RuntimeSymbol::BitOr)?;
                    pc += 1;
                }
                Instruction::BitXor => {
                    self.lower_runtime_binary(&mut block, pc, ins, RuntimeSymbol::BitXor)?;
                    pc += 1;
                }
                Instruction::LShift => {
                    self.lower_runtime_binary(&mut block, pc, ins, RuntimeSymbol::LShift)?;
                    pc += 1;
                }
                Instruction::RShift => {
                    self.lower_runtime_binary(&mut block, pc, ins, RuntimeSymbol::RShift)?;
                    pc += 1;
                }
                Instruction::Eq | Instruction::EqNumNum => {
                    self.lower_runtime_binary(&mut block, pc, ins, RuntimeSymbol::Eq)?;
                    pc += 1;
                }
                Instruction::Ne | Instruction::NeNumNum => {
                    self.lower_runtime_binary(&mut block, pc, ins, RuntimeSymbol::Ne)?;
                    pc += 1;
                }
                Instruction::Lt | Instruction::LtNumNum => {
                    self.lower_runtime_binary(&mut block, pc, ins, RuntimeSymbol::Lt)?;
                    pc += 1;
                }
                Instruction::Le | Instruction::LeNumNum => {
                    self.lower_runtime_binary(&mut block, pc, ins, RuntimeSymbol::Le)?;
                    pc += 1;
                }
                Instruction::Gt | Instruction::GtNumNum => {
                    self.lower_runtime_binary(&mut block, pc, ins, RuntimeSymbol::Gt)?;
                    pc += 1;
                }
                Instruction::Ge | Instruction::GeNumNum => {
                    self.lower_runtime_binary(&mut block, pc, ins, RuntimeSymbol::Ge)?;
                    pc += 1;
                }
                Instruction::Neg => {
                    self.lower_runtime_unary(&mut block, pc, ins, RuntimeSymbol::Neg)?;
                    pc += 1;
                }
                Instruction::Not => {
                    self.lower_runtime_unary(&mut block, pc, ins, RuntimeSymbol::Not)?;
                    pc += 1;
                }
                Instruction::Invert => {
                    self.lower_runtime_unary(&mut block, pc, ins, RuntimeSymbol::Invert)?;
                    pc += 1;
                }
                Instruction::TruthyNot => {
                    self.lower_runtime_unary(&mut block, pc, ins, RuntimeSymbol::TruthyNot)?;
                    pc += 1;
                }
                Instruction::CallSelf { argc } => {
                    if block.stack.len() < *argc {
                        return Err(unsupported(pc, ins, UnsupportedKind::UnsupportedOpcode));
                    }
                    if *argc != self.param_count {
                        // 实参个数与形参不一致时交由解释器处理（可能报错或转发）。
                        let bail = self.deopt_at(pc, &block.stack);
                        terminator = Terminator::Bailout(bail);
                        break;
                    }
                    let bail = self.deopt_at(pc, &block.stack);
                    let split = block.stack.len() - *argc;
                    let args = block.stack.split_off(split);
                    let dst = self.alloc_reg();
                    block.insts.push(IrInst::CallSelf {
                        dst,
                        args,
                        on_fail: bail,
                    });
                    block.stack.push(dst);
                    pc += 1;
                }
                Instruction::LoadGlobal(idx) => {
                    self.lower_load_global(&mut block, pc, ins, *idx)?;
                    pc += 1;
                }
                Instruction::StoreGlobal(idx) => {
                    self.lower_store_global(&mut block, pc, ins, *idx)?;
                    pc += 1;
                }
                Instruction::CallGlobal { global_idx, argc } => {
                    if *argc > MAX_JIT_PARAMS {
                        // 实参超过寄存器参数上限：该调用点保持为冷回退。
                        let bail = self.deopt_at(pc, &block.stack);
                        terminator = Terminator::Bailout(bail);
                        break;
                    }
                    self.lower_call_global(&mut block, pc, ins, *global_idx, *argc)?;
                    pc += 1;
                }
                Instruction::LoopCountdown(target) => {
                    // 计数器 > 0：栈顶替换为 counter - 1 并落入 pc+1；
                    // 否则弹出计数器跳到 target（浅一层栈深）。
                    let bail = self.deopt_at(pc, &block.stack);
                    let counter = self.pop(&mut block, pc, ins)?;
                    let counter_int = self.emit_unbox_int(&mut block, counter, bail);
                    let zero = self.emit_const_int(&mut block, 0);
                    let zero_int = self.emit_unbox_int(&mut block, zero, bail);
                    let cond = self.alloc_reg();
                    block.insts.push(IrInst::IntCompare {
                        dst: cond,
                        op: CmpOp::Gt,
                        lhs: counter_int,
                        rhs: zero_int,
                    });
                    let one = self.emit_const_int(&mut block, 1);
                    let one_int = self.emit_unbox_int(&mut block, one, bail);
                    let dec = self.alloc_reg();
                    block.insts.push(IrInst::CheckedIntOp {
                        dst: dec,
                        op: IntOp::Sub,
                        lhs: counter_int,
                        rhs: one_int,
                        on_fail: bail,
                    });
                    block.stack.push(dec);
                    self.spill_stack(&mut block);
                    let target_block = self.target_block(block_of_pc, *target, pc)?;
                    let fallthrough = self.target_block(block_of_pc, pc + 1, pc)?;
                    terminator = Terminator::Branch {
                        cond,
                        then_block: fallthrough,
                        else_block: target_block,
                    };
                    break;
                }
                Instruction::Goto(target) => {
                    let target_block = self.target_block(block_of_pc, *target, pc)?;
                    self.spill_stack(&mut block);
                    terminator = Terminator::Jump(target_block);
                    break;
                }
                Instruction::GotoIf(target) | Instruction::GotoIfNot(target) => {
                    let is_not = matches!(ins, Instruction::GotoIfNot(_));
                    let cond = self.pop(&mut block, pc, ins)?;
                    let target_block = self.target_block(block_of_pc, *target, pc)?;
                    let fallthrough = self.target_block(block_of_pc, pc + 1, pc)?;
                    if let Some(folded) = self.try_fold_int_branch(
                        &mut block,
                        cond,
                        is_not,
                        target_block,
                        fallthrough,
                    ) {
                        self.spill_stack(&mut block);
                        terminator = folded;
                        break;
                    }
                    if let Some(folded) = self.try_fold_cmp_branch(
                        &mut block,
                        cond,
                        is_not,
                        target_block,
                        fallthrough,
                    ) {
                        self.spill_stack(&mut block);
                        terminator = folded;
                        break;
                    }
                    let mut stack_with_cond = block.stack.clone();
                    stack_with_cond.push(cond);
                    let bail = self.deopt_at(pc, &stack_with_cond);
                    let truthy = self.alloc_reg();
                    block.insts.push(IrInst::ToBool {
                        dst: truthy,
                        src: cond,
                        on_fail: bail,
                    });
                    self.spill_stack(&mut block);
                    terminator = if is_not {
                        Terminator::Branch {
                            cond: truthy,
                            then_block: fallthrough,
                            else_block: target_block,
                        }
                    } else {
                        Terminator::Branch {
                            cond: truthy,
                            then_block: target_block,
                            else_block: fallthrough,
                        }
                    };
                    break;
                }
                Instruction::Ret => {
                    let value = block.stack.pop();
                    terminator = Terminator::Return { value };
                    break;
                }
                Instruction::RetFast(slot) => {
                    let slot = self.check_slot(*slot, pc, ins)?;
                    let value = self.emit_load_slot(&mut block, slot);
                    terminator = Terminator::Return { value: Some(value) };
                    break;
                }
                _ => {
                    if let Some(kind) = classify(ins) {
                        return Err(unsupported(pc, ins, kind));
                    }
                    // 冷指令：保持栈快照与 PC，直接交回解释器执行该指令。
                    let bail = self.deopt_at(pc, &block.stack);
                    terminator = Terminator::Bailout(bail);
                    break;
                }
            }
        }

        Ok(Block {
            id,
            start_pc,
            insts: block.insts,
            terminator,
        })
    }

    fn target_block(
        &self,
        block_of_pc: &HashMap<usize, BlockId>,
        target_pc: usize,
        from_pc: usize,
    ) -> Result<BlockId, Unsupported> {
        block_of_pc
            .get(&target_pc)
            .copied()
            .ok_or_else(|| Unsupported {
                pc: from_pc,
                opcode: format!("unmapped-target-{target_pc}"),
                kind: UnsupportedKind::ControlFlow,
            })
    }
}

enum Addend {
    Immediate(i64),
    Slot(usize),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compile;

    fn function(source: &str, name: &str) -> std::sync::Arc<FunctionObject> {
        let program = compile(source).expect("compile");
        program
            .functions
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("missing function {name}"))
    }

    #[test]
    fn lowers_straight_line_integer_function() {
        let func = function("func add(a, b) { a + b }\nadd(1, 2)", "add");
        let ir = lower_function(&func).expect("lower add");
        ir.validate().expect("valid ir");
        assert_eq!(ir.blocks.len(), 1);
        assert!(matches!(ir.blocks[0].terminator, Terminator::Return { .. }));
        let insts = &ir.blocks[0].insts;
        assert!(
            insts
                .iter()
                .any(|inst| matches!(inst, IrInst::UnboxInt { .. }))
        );
        assert!(
            insts
                .iter()
                .any(|inst| matches!(inst, IrInst::CheckedIntOp { op: IntOp::Add, .. }))
        );
        assert!(ir.deopts.iter().any(|deopt| deopt.pc == 2));
        println!("{ir}");
    }

    #[test]
    fn value_kind_pass_removes_redundant_unbox_and_slot_loads() {
        let func = function(
            "func chain(x) {\n    var a = x + 1\n    var b = a + 2\n    return b + 3\n}\nchain(1)",
            "chain",
        );
        let ir = lower_function(&func).expect("lower chain");
        ir.validate().expect("valid ir");
        let insts = &ir.blocks[0].insts;
        let unboxes = insts
            .iter()
            .filter(|inst| matches!(inst, IrInst::UnboxInt { .. }))
            .count();
        let loads = insts
            .iter()
            .filter(|inst| matches!(inst, IrInst::LoadSlot { .. }))
            .count();
        assert_eq!(unboxes, 1, "only the unknown param keeps UnboxInt: {ir}");
        assert_eq!(loads, 1, "local slot forwarding should drop reloads: {ir}");
    }

    #[test]
    fn lowers_constants_and_ret_fast() {
        let func = function("func id(x) { return x }\nid(1)", "id");
        let ir = lower_function(&func).expect("lower id");
        ir.validate().expect("valid ir");
        assert!(matches!(
            ir.blocks[0].terminator,
            Terminator::Return { value: Some(_) }
        ));
    }

    #[test]
    fn lowers_branching_function_with_multiple_blocks() {
        let func = function(
            "func max(a, b) { if a > b { return a } return b }\nmax(1, 2)",
            "max",
        );
        let ir = lower_function(&func).expect("lower max");
        ir.validate().expect("valid ir");
        assert!(ir.blocks.len() >= 3, "{ir}");
        assert!(ir.blocks.iter().any(|block| matches!(
            block.terminator,
            Terminator::Branch { .. } | Terminator::BranchInt { .. } | Terminator::CmpBranch { .. }
        )));
        assert!(
            ir.blocks
                .iter()
                .any(|block| matches!(block.terminator, Terminator::Return { .. }))
        );
        println!("{ir}");
    }

    #[test]
    fn folds_int_compare_into_direct_branch() {
        let func = function(
            "func cmp(n) { if n > 3 { return 1 } return 0 }\ncmp(4)",
            "cmp",
        );
        let ir = lower_function(&func).expect("lower cmp");
        ir.validate().expect("valid ir");
        assert!(
            ir.blocks
                .iter()
                .any(|block| matches!(block.terminator, Terminator::BranchInt { .. })),
            "{ir}"
        );
    }

    #[test]
    fn osr_variant_hoists_integer_guards_out_of_loop() {
        let func = function(
            "func spin(n) {\n var i = 0\n var s = 0\n while (i < n) {\n  s = s + i\n  i = i + 1\n }\n return s\n}\nspin(10)",
            "spin",
        );
        let header = func
            .body
            .iter()
            .enumerate()
            .find_map(|(pc, ins)| match ins {
                Instruction::Goto(target) if *target <= pc => Some(*target),
                _ => None,
            })
            .expect("loop header");
        let ir = lower_function_at(&func, header, 0, true, false).expect("lower osr");
        ir.validate().expect("valid osr ir");
        assert!(
            ir.blocks[0]
                .insts
                .iter()
                .any(|inst| matches!(inst, IrInst::UnboxInt { .. })),
            "{ir}"
        );
        for block in &ir.blocks[1..] {
            assert!(
                !block
                    .insts
                    .iter()
                    .any(|inst| matches!(inst, IrInst::UnboxInt { .. })),
                "loop block still has unbox guard:\n{ir}"
            );
        }
    }

    #[test]
    fn lowers_loop_with_safepoint_and_self_call() {
        let fib = function(
            "func fib(n) { if n < 2 { return n } return fib(n - 1) + fib(n - 2) }\nfib(10)",
            "fib",
        );
        let ir = lower_function(&fib).expect("lower fib");
        ir.validate().expect("valid fib ir");
        assert!(
            ir.blocks
                .iter()
                .flat_map(|b| b.insts.iter())
                .any(|inst| matches!(inst, IrInst::CallSelf { .. }))
        );

        let spin = function(
            "func spin(n) { var i = 0\n while (i < n) { i = i + 1 }\n return i }\nspin(10)",
            "spin",
        );
        let ir = lower_function(&spin).expect("lower spin");
        ir.validate().expect("valid spin ir");
        assert!(
            ir.blocks
                .iter()
                .flat_map(|b| b.insts.iter())
                .any(|inst| matches!(inst, IrInst::Safepoint { .. }))
        );
        println!("{ir}");
    }

    #[test]
    fn compiles_loop_and_recursive_functions() {
        for source in [
            "func add(a, b) { a + b }\nadd(1, 2)",
            "func spin(n) { var i = 0\n while (i < n) { i = i + 1 }\n return i }\nspin(10)",
            "func fib(n) { if n < 2 { return n } return fib(n - 1) + fib(n - 2) }\nfib(10)",
        ] {
            let name = source
                .split_whitespace()
                .nth(1)
                .unwrap()
                .split('(')
                .next()
                .unwrap();
            let func = function(source, name);
            let result = crate::jit::compile_function(&func);
            assert!(result.is_ok(), "compile {name} failed: {:?}", result.err());
        }
    }

    #[test]
    fn lowers_global_access_and_call_global_with_ic() {
        let func = function(
            "var g = 1\nfunc h(x) { x + 1 }\nfunc f(x) { g = g + x\n    return h(x) + g }\nf(1)",
            "f",
        );
        let ir = lower_function(&func).expect("lower f");
        ir.validate().expect("valid f ir");
        let insts: Vec<&IrInst> = ir.blocks.iter().flat_map(|blk| blk.insts.iter()).collect();
        assert!(
            insts
                .iter()
                .any(|inst| matches!(inst, IrInst::LoadGlobal { .. }))
        );
        assert!(
            insts
                .iter()
                .any(|inst| matches!(inst, IrInst::StoreGlobal { .. }))
        );
        assert!(
            insts
                .iter()
                .any(|inst| matches!(inst, IrInst::CallGlobal { .. }))
        );
    }

    #[test]
    fn lowers_loop_countdown_and_cold_fallback() {
        let count = function(
            "func countdown(n) { var s = 0\n loop (n) { s = s + 1 }\n return s }\ncountdown(3)",
            "countdown",
        );
        let ir = lower_function(&count).expect("lower countdown");
        ir.validate().expect("valid countdown ir");
        assert!(
            ir.blocks
                .iter()
                .flat_map(|blk| blk.insts.iter())
                .any(|inst| matches!(inst, IrInst::IntCompare { .. }))
        );
        assert!(
            ir.blocks
                .iter()
                .any(|blk| matches!(blk.terminator, Terminator::Branch { .. }))
        );

        // 结构体/容器访问是冷指令：函数仍可编译，在对应 PC 处以 Bailout 回退。
        let mix = function(
            "func mix(a) { var xs = [a, a + 1]\n    return xs[0] + xs[1] }\nmix(1)",
            "mix",
        );
        let ir = lower_function(&mix).expect("lower mix");
        ir.validate().expect("valid mix ir");
        assert!(
            ir.blocks
                .iter()
                .any(|blk| matches!(blk.terminator, Terminator::Bailout(_)))
        );
    }

    #[test]
    fn cold_struct_opcode_lowers_to_bailout() {
        let func = function(
            "struct Pair { let a\n let b }\nfunc sum_pair(x) { var p = Pair(x, x + 1)\n    return p.a + p.b }\nsum_pair(2)",
            "sum_pair",
        );
        let ir = lower_function(&func).expect("lower sum_pair");
        ir.validate().expect("valid sum_pair ir");
        assert!(
            ir.blocks
                .iter()
                .any(|blk| matches!(blk.terminator, Terminator::Bailout(_)))
        );
    }

    #[test]
    fn reports_exception_as_unsupported() {
        let func = function(
            "func f(x) { try { return x } catch (e) { return 0 } }\nf(1)",
            "f",
        );
        let error = lower_function(&func).unwrap_err();
        assert_eq!(error.kind, UnsupportedKind::Exception);
    }
}
