//! Optive JIT IR（M1）：虚拟寄存器、基本块、回退点与自调用。
//!
//! 约定（M1）：
//! - 所有 vreg 都持有 [`super::values`] 中的 `JitVal` 原始 `u64`（内联整数 /
//!   布尔 / none）；JIT 帧内没有堆引用，GC 不需要扫描 JIT 帧；
//! - `LoadSlot`/`StoreSlot` 直接读写 JIT 影子帧槽位内存：`slot < frame_slots`
//!   是局部槽，`slot >= frame_slots` 是操作数栈在控制流汇合点的溢出槽；
//! - 每个可能失败的点都带 `on_fail` 回退点：回退到解释器在该字节码 PC 重新
//!   执行，回退时影子帧内存与 `DeoptPoint::stack` 给出的操作数栈即完整状态；
//! - 基本块内的 vreg 定义都先于使用（跨块的值经溢出槽传递，在目标块入口重新
//!   `LoadSlot` 定义），后端可直接按块内 SSA 发射。

use std::fmt;

/// 虚拟寄存器（每个定义唯一）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VReg(pub u32);

impl fmt::Display for VReg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "%r{}", self.0)
    }
}

/// 基本块编号，等于它在 [`JitIr::blocks`] 中的下标。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockId(pub u32);

impl fmt::Display for BlockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bb{}", self.0)
    }
}

/// 回退点编号，等于它在 [`JitIr::deopts`] 中的下标。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BailoutId(pub u32);

impl fmt::Display for BailoutId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bail{}", self.0)
    }
}

/// 可内联快路径的精确整数运算；溢出或越出内联范围时通过 `on_fail` 回退。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntOp {
    Add,
    Sub,
    Mul,
}

impl IntOp {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Sub => "sub",
            Self::Mul => "mul",
        }
    }
}

/// 整数比较，不溢出、不改变精确数值语义。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Eq => "eq",
            Self::Ne => "ne",
            Self::Lt => "lt",
            Self::Le => "le",
            Self::Gt => "gt",
            Self::Ge => "ge",
        }
    }
}

/// 需要由运行时 helper 完整实现的通用运算（允许任意 Value 类型与错误/异常语义）。
/// helper 只对内联可表示的结果返回成功，否则返回 `JIT_BAIL` 触发回退。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum RuntimeSymbol {
    Add = 0,
    Sub = 1,
    Mul = 2,
    Div = 3,
    Mod = 4,
    Pow = 5,
    Eq = 6,
    Ne = 7,
    Lt = 8,
    Le = 9,
    Gt = 10,
    Ge = 11,
    Neg = 12,
    Not = 13,
    BitAnd = 14,
    BitOr = 15,
    BitXor = 16,
    LShift = 17,
    RShift = 18,
    Invert = 19,
    TruthyNot = 20,
}

impl RuntimeSymbol {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Add => "rt.add",
            Self::Sub => "rt.sub",
            Self::Mul => "rt.mul",
            Self::Div => "rt.div",
            Self::Mod => "rt.mod",
            Self::Pow => "rt.pow",
            Self::Eq => "rt.eq",
            Self::Ne => "rt.ne",
            Self::Lt => "rt.lt",
            Self::Le => "rt.le",
            Self::Gt => "rt.gt",
            Self::Ge => "rt.ge",
            Self::Neg => "rt.neg",
            Self::Not => "rt.not",
            Self::BitAnd => "rt.bitand",
            Self::BitOr => "rt.bitor",
            Self::BitXor => "rt.bitxor",
            Self::LShift => "rt.lshift",
            Self::RShift => "rt.rshift",
            Self::Invert => "rt.invert",
            Self::TruthyNot => "rt.truthy_not",
        }
    }

    /// 该符号是否为一元运算。
    #[must_use]
    pub const fn is_unary(self) -> bool {
        matches!(self, Self::Neg | Self::Not | Self::Invert | Self::TruthyNot)
    }

    /// 由 helper 传入的编码还原符号；未知编码返回 `None`。
    #[must_use]
    pub const fn from_u64(raw: u64) -> Option<Self> {
        Some(match raw {
            0 => Self::Add,
            1 => Self::Sub,
            2 => Self::Mul,
            3 => Self::Div,
            4 => Self::Mod,
            5 => Self::Pow,
            6 => Self::Eq,
            7 => Self::Ne,
            8 => Self::Lt,
            9 => Self::Le,
            10 => Self::Gt,
            11 => Self::Ge,
            12 => Self::Neg,
            13 => Self::Not,
            14 => Self::BitAnd,
            15 => Self::BitOr,
            16 => Self::BitXor,
            17 => Self::LShift,
            18 => Self::RShift,
            19 => Self::Invert,
            20 => Self::TruthyNot,
            _ => return None,
        })
    }
}

/// 一条 IR 指令（块内顺序执行）。
#[derive(Clone, Debug, PartialEq)]
pub enum IrInst {
    /// 构造内联整数（`value` 必须落在可表示范围内，lowering 已保证）。
    ConstInt {
        dst: VReg,
        value: i64,
    },
    ConstBool {
        dst: VReg,
        value: bool,
    },
    ConstNone {
        dst: VReg,
    },
    /// 读取 JIT 影子帧槽位（局部槽或操作数栈溢出槽）。
    LoadSlot {
        dst: VReg,
        slot: u32,
    },
    /// 写入 JIT 影子帧槽位（立即生效；回退时宿主据此物化局部槽）。
    StoreSlot {
        slot: u32,
        src: VReg,
    },
    /// 丢弃一个栈值。
    Drop {
        src: VReg,
    },
    /// 守卫：`src` 必须是内联整数，否则从 `on_fail` 回退解释器。
    /// 成功时 `dst` 与 `src` 同为已校验的整数编码。
    UnboxInt {
        dst: VReg,
        src: VReg,
        on_fail: BailoutId,
    },
    /// checked 整数运算（输入为已校验整数编码）；结果越界时从 `on_fail` 回退。
    CheckedIntOp {
        dst: VReg,
        op: IntOp,
        lhs: VReg,
        rhs: VReg,
        on_fail: BailoutId,
    },
    /// 整数比较；输入为已校验整数编码，输出布尔 `JitVal`。
    IntCompare {
        dst: VReg,
        op: CmpOp,
        lhs: VReg,
        rhs: VReg,
    },
    /// 把值规范化为布尔 `JitVal`；不支持的表示从 `on_fail` 回退。
    ToBool {
        dst: VReg,
        src: VReg,
        on_fail: BailoutId,
    },
    /// 通用慢路径：调用运行时 helper；helper 返回 `JIT_BAIL` 时从 `on_fail` 回退。
    CallRuntime {
        dst: Option<VReg>,
        symbol: RuntimeSymbol,
        args: Vec<VReg>,
        pc: usize,
        on_fail: BailoutId,
    },
    /// 自递归调用（`CallSelf`）：原生调用同一编译函数。
    /// 深度达到上限或子帧回退时从 `on_fail` 回退（物化调用链交解释器）。
    CallSelf {
        dst: VReg,
        args: Vec<VReg>,
        on_fail: BailoutId,
    },
    /// 全局/模块名字读取：调用运行时 helper，不可内联表示或出错时回退。
    LoadGlobal {
        dst: VReg,
        idx: u32,
        site: u32,
        pc: usize,
        on_fail: BailoutId,
    },
    /// 全局/模块名字写入：把内联值写回全局，helper 失败时从 `on_fail` 回退。
    StoreGlobal {
        idx: u32,
        site: u32,
        src: VReg,
        pc: usize,
        on_fail: BailoutId,
    },
    /// 命名全局函数调用（`CallGlobal`）：经调用点内联缓存解析被调函数，
    /// 成功后原生调用（轻量或重函数帧）；未命中且不可解析、深度超限或子帧
    /// 回退时从 `on_fail` 回退。
    CallGlobal {
        dst: VReg,
        args: Vec<VReg>,
        global_idx: u32,
        site: u32,
        pc: usize,
        on_fail: BailoutId,
    },
    /// 循环头协作安全点：计数到 `work` 次后调用运行时检查挂起 / GC / 采样；
    /// 需要让出时从 `on_fail` 回退解释器（在循环头重新执行）。
    Safepoint {
        work: u64,
        on_fail: BailoutId,
    },
}

impl IrInst {
    /// 本指令定义的虚拟寄存器。
    #[must_use]
    pub fn def(&self) -> Option<VReg> {
        match self {
            Self::ConstInt { dst, .. }
            | Self::ConstBool { dst, .. }
            | Self::ConstNone { dst }
            | Self::LoadSlot { dst, .. }
            | Self::UnboxInt { dst, .. }
            | Self::CheckedIntOp { dst, .. }
            | Self::IntCompare { dst, .. }
            | Self::ToBool { dst, .. }
            | Self::CallSelf { dst, .. }
            | Self::CallGlobal { dst, .. } => Some(*dst),
            Self::CallRuntime { dst, .. } => *dst,
            Self::LoadGlobal { dst, .. } => Some(*dst),
            Self::StoreSlot { .. }
            | Self::StoreGlobal { .. }
            | Self::Drop { .. }
            | Self::Safepoint { .. } => None,
        }
    }

    /// 遍历本指令读取的虚拟寄存器。
    pub fn for_each_use(&self, mut f: impl FnMut(VReg)) {
        match self {
            Self::ConstInt { .. }
            | Self::ConstBool { .. }
            | Self::ConstNone { .. }
            | Self::LoadSlot { .. }
            | Self::LoadGlobal { .. }
            | Self::Safepoint { .. } => {}
            Self::StoreSlot { src, .. } | Self::Drop { src } | Self::StoreGlobal { src, .. } => {
                f(*src)
            }
            Self::UnboxInt { src, .. } | Self::ToBool { src, .. } => f(*src),
            Self::CheckedIntOp { lhs, rhs, .. } | Self::IntCompare { lhs, rhs, .. } => {
                f(*lhs);
                f(*rhs);
            }
            Self::CallRuntime { args, .. }
            | Self::CallSelf { args, .. }
            | Self::CallGlobal { args, .. } => {
                for arg in args {
                    f(*arg);
                }
            }
        }
    }

    /// 遍历本指令读取的虚拟寄存器（可变版本，供 IR 优化改写引用）。
    pub fn for_each_use_mut(&mut self, mut f: impl FnMut(&mut VReg)) {
        match self {
            Self::ConstInt { .. }
            | Self::ConstBool { .. }
            | Self::ConstNone { .. }
            | Self::LoadSlot { .. }
            | Self::LoadGlobal { .. }
            | Self::Safepoint { .. } => {}
            Self::StoreSlot { src, .. } | Self::Drop { src } | Self::StoreGlobal { src, .. } => {
                f(src)
            }
            Self::UnboxInt { src, .. } | Self::ToBool { src, .. } => f(src),
            Self::CheckedIntOp { lhs, rhs, .. } | Self::IntCompare { lhs, rhs, .. } => {
                f(lhs);
                f(rhs);
            }
            Self::CallRuntime { args, .. }
            | Self::CallSelf { args, .. }
            | Self::CallGlobal { args, .. } => {
                for arg in args {
                    f(arg);
                }
            }
        }
    }

    /// 本指令引用的回退点。
    #[must_use]
    pub fn bailout(&self) -> Option<BailoutId> {
        match self {
            Self::UnboxInt { on_fail, .. }
            | Self::CheckedIntOp { on_fail, .. }
            | Self::ToBool { on_fail, .. }
            | Self::CallRuntime { on_fail, .. }
            | Self::CallSelf { on_fail, .. }
            | Self::LoadGlobal { on_fail, .. }
            | Self::StoreGlobal { on_fail, .. }
            | Self::CallGlobal { on_fail, .. }
            | Self::Safepoint { on_fail, .. } => Some(*on_fail),
            _ => None,
        }
    }
}

/// 基本块结尾。
#[derive(Clone, Debug, PartialEq)]
pub enum Terminator {
    Jump(BlockId),
    Branch {
        cond: VReg,
        then_block: BlockId,
        else_block: BlockId,
    },
    /// 整数比较结果直接驱动分支，不经过 tagged bool / `ToBool`。
    BranchInt {
        op: CmpOp,
        lhs: VReg,
        rhs: VReg,
        negate: bool,
        then_block: BlockId,
        else_block: BlockId,
    },
    /// 通用比较直接驱动分支：两侧均为内联整数时直接比较，否则调用运行时
    /// helper 比较，避免在条件分支上物化 tagged bool 再二次判断。
    CmpBranch {
        symbol: RuntimeSymbol,
        lhs: VReg,
        rhs: VReg,
        negate: bool,
        on_fail: BailoutId,
        then_block: BlockId,
        else_block: BlockId,
    },
    Return {
        value: Option<VReg>,
    },
    Bailout(BailoutId),
}

impl Terminator {
    pub fn for_each_use(&self, mut f: impl FnMut(VReg)) {
        match self {
            Self::Jump(_) | Self::Bailout(_) => {}
            Self::Branch { cond, .. } => f(*cond),
            Self::BranchInt { lhs, rhs, .. } | Self::CmpBranch { lhs, rhs, .. } => {
                f(*lhs);
                f(*rhs);
            }
            Self::Return { value } => {
                if let Some(value) = value {
                    f(*value);
                }
            }
        }
    }

    pub fn for_each_use_mut(&mut self, mut f: impl FnMut(&mut VReg)) {
        match self {
            Self::Jump(_) | Self::Bailout(_) => {}
            Self::Branch { cond, .. } => f(cond),
            Self::BranchInt { lhs, rhs, .. } | Self::CmpBranch { lhs, rhs, .. } => {
                f(lhs);
                f(rhs);
            }
            Self::Return { value } => {
                if let Some(value) = value {
                    f(value);
                }
            }
        }
    }

    #[must_use]
    pub fn block_targets(&self) -> Vec<BlockId> {
        match self {
            Self::Jump(target) => vec![*target],
            Self::Branch {
                then_block,
                else_block,
                ..
            } => vec![*then_block, *else_block],
            Self::BranchInt {
                then_block,
                else_block,
                ..
            }
            | Self::CmpBranch {
                then_block,
                else_block,
                ..
            } => vec![*then_block, *else_block],
            Self::Return { .. } | Self::Bailout(_) => Vec::new(),
        }
    }

    /// 终结指令自带的回退点（当前只有 `CmpBranch`）。
    pub fn bailout(&self) -> Option<BailoutId> {
        match self {
            Self::CmpBranch { on_fail, .. } => Some(*on_fail),
            _ => None,
        }
    }
}

/// 基本块：顺序指令 + 唯一结尾。
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub id: BlockId,
    /// 块入口对应的字节码 PC。
    pub start_pc: usize,
    pub insts: Vec<IrInst>,
    pub terminator: Terminator,
}

/// 回退到解释器的恢复信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeoptPoint {
    /// 回退后从该字节码 PC 继续执行（该 PC 的指令尚未在 JIT 中生效）。
    pub pc: usize,
    /// 进入该 PC 时操作数栈自底向顶的虚拟寄存器列表。
    pub stack: Vec<VReg>,
}

/// 一个已 lowering 的函数 IR。
#[derive(Clone, Debug, PartialEq)]
pub struct JitIr {
    pub name: String,
    pub code_len: usize,
    pub entry_pc: usize,
    pub param_count: usize,
    /// 影子帧局部槽数（与解释器轻量帧的 `frame_slots` 一致）。
    pub frame_slots: u32,
    /// 操作数栈溢出槽数（控制流汇合点经溢出槽传递栈值），位于
    /// `slot ∈ [frame_slots, frame_slots + stack_slots)`。
    pub stack_slots: u32,
    /// 回退操作数栈缓冲所需的最大栈深（含块入口深度 + 块内净增长）。
    pub max_stack: u32,
    /// 序言必须清零的局部/溢出槽（其余槽保证首次读取前已写入）。
    pub init_slots: Vec<u32>,
    /// 入口处由宿主经影子帧内存预填的槽（形参槽；OSR 时为局部槽与入口栈槽）。
    /// 序言从影子内存读取这些槽的初值；其余局部槽由块内定义，不再单独初始化。
    pub entry_slots: Vec<u32>,
    /// 正常 `Return` 前是否把所有局部槽同步回影子内存（脚本 OSR 需要，宿主
    /// 据此把 native 更新后的脚本局部槽写回解释器快照）。
    pub sync_return_slots: bool,
    /// 每个 native 帧专属的 safepoint 倒计时槽（`total_slots` 的最后一槽）。
    pub tick_slot: u32,
    pub reg_count: u32,
    /// 块编号与下标一一对应；入口恒为 `bb0`。
    pub blocks: Vec<Block>,
    pub deopts: Vec<DeoptPoint>,
}

impl JitIr {
    /// 单帧影子槽位总数（局部槽 + 溢出槽 + 每帧 safepoint 倒计时槽）。
    #[must_use]
    pub fn total_slots(&self) -> u32 {
        self.frame_slots
            .saturating_add(self.stack_slots)
            .saturating_add(1)
    }

    /// 该槽是否被任意 IR 指令读取或写入（`LoadSlot` / `StoreSlot`）。
    ///
    /// OSR 入口中用宿主解释器帧预填影子槽：不可内联（堆值）的槽若从未被
    /// native IR 触碰，就不必拒绝进入 native（填占位值且回退时不覆盖原值）。
    #[must_use]
    pub fn slot_referenced(&self, slot: u32) -> bool {
        self.blocks.iter().any(|block| {
            block.insts.iter().any(|inst| match inst {
                IrInst::LoadSlot { slot: s, .. } | IrInst::StoreSlot { slot: s, .. } => *s == slot,
                _ => false,
            })
        })
    }

    /// 每个 native 帧在解释器轻量帧中的槽位数（与 `call_self_lightweight` /
    /// `setup_lightweight_user_call_stack` 的 `frame_slots.max(argc)` 对齐）。
    #[must_use]
    pub fn lw_slots(&self) -> u32 {
        self.frame_slots.max(self.param_count as u32)
    }

    #[must_use]
    pub fn entry_block(&self) -> Option<&Block> {
        self.blocks.first()
    }

    #[must_use]
    pub fn block(&self, id: BlockId) -> Option<&Block> {
        self.blocks
            .get(id.0 as usize)
            .filter(|block| block.id == id)
    }

    #[must_use]
    pub fn deopt(&self, id: BailoutId) -> Option<&DeoptPoint> {
        self.deopts.get(id.0 as usize)
    }

    /// 检查 SSA 定义/使用范围、块引用与回退点编号都在界内，且变量槽不越界。
    pub fn validate(&self) -> Result<(), String> {
        if self.blocks.is_empty() {
            return Err("IR has no entry block".into());
        }
        if self
            .entry_block()
            .is_some_and(|b| b.start_pc != self.entry_pc)
        {
            return Err("entry block start_pc must equal entry_pc".into());
        }
        if self.reg_count == 0 && !self.blocks.is_empty() {
            // 允许无 vreg 的函数（例如只返回 none）。
        }
        let slot_limit = self.frame_slots.saturating_add(self.stack_slots);
        if self.tick_slot != slot_limit {
            return Err(format!(
                "tick slot {} must equal frame_slots + stack_slots ({slot_limit})",
                self.tick_slot
            ));
        }
        for &slot in &self.init_slots {
            if slot >= slot_limit {
                return Err(format!(
                    "init slot {slot} out of range (limit {slot_limit})"
                ));
            }
        }
        for &slot in &self.entry_slots {
            if slot >= slot_limit {
                return Err(format!(
                    "entry slot {slot} out of range (limit {slot_limit})"
                ));
            }
        }
        for (index, block) in self.blocks.iter().enumerate() {
            let expected = BlockId(u32::try_from(index).map_err(|_| "too many blocks")?);
            if block.id != expected {
                return Err(format!(
                    "block index {index} has mismatched id {}",
                    block.id
                ));
            }
            for inst in &block.insts {
                if let Some(def) = inst.def()
                    && def.0 >= self.reg_count
                {
                    return Err(format!("{} defines out-of-range {def}", block.id));
                }
                let mut error = None;
                inst.for_each_use(|reg| {
                    if reg.0 >= self.reg_count && error.is_none() {
                        error = Some(format!("{} uses out-of-range {reg}", block.id));
                    }
                });
                if let Some(error) = error {
                    return Err(error);
                }
                if let Some(bail) = inst.bailout()
                    && bail.0 as usize >= self.deopts.len()
                {
                    return Err(format!("{} references unknown {bail}", block.id));
                }
                if let IrInst::LoadSlot { slot, .. } | IrInst::StoreSlot { slot, .. } = inst
                    && *slot >= slot_limit
                {
                    return Err(format!(
                        "{} slot {slot} out of range (limit {slot_limit})",
                        block.id
                    ));
                }
            }
            let mut use_error = None;
            block.terminator.for_each_use(|reg| {
                if reg.0 >= self.reg_count && use_error.is_none() {
                    use_error = Some(format!("{} terminator uses out-of-range {reg}", block.id));
                }
            });
            if let Some(error) = use_error {
                return Err(error);
            }
            if let Some(bail) = block.terminator.bailout()
                && bail.0 as usize >= self.deopts.len()
            {
                return Err(format!("{} references unknown {bail}", block.id));
            }
            for target in block.terminator.block_targets() {
                if self.block(target).is_none() {
                    return Err(format!("{} targets unknown {target}", block.id));
                }
            }
        }
        for (index, deopt) in self.deopts.iter().enumerate() {
            if deopt.pc > self.code_len {
                return Err(format!("bail{index} pc={} exceeds code", deopt.pc));
            }
            if deopt.stack.len() > self.max_stack as usize {
                return Err(format!(
                    "bail{index} stack depth {} exceeds max_stack {}",
                    deopt.stack.len(),
                    self.max_stack
                ));
            }
            for reg in &deopt.stack {
                if reg.0 >= self.reg_count {
                    return Err(format!("bail{index} references out-of-range {reg}"));
                }
            }
        }
        Ok(())
    }
}

impl fmt::Display for JitIr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "func {} (params={}, frame_slots={}, stack_slots={}, regs={}, pc={}..{})",
            self.name,
            self.param_count,
            self.frame_slots,
            self.stack_slots,
            self.reg_count,
            self.entry_pc,
            self.code_len
        )?;
        for block in &self.blocks {
            writeln!(f, "  {} @pc{}:", block.id, block.start_pc)?;
            for inst in &block.insts {
                match inst {
                    IrInst::ConstInt { dst, value } => {
                        writeln!(f, "    {dst} = const.int {value}")?
                    }
                    IrInst::ConstBool { dst, value } => {
                        writeln!(f, "    {dst} = const.bool {value}")?
                    }
                    IrInst::ConstNone { dst } => writeln!(f, "    {dst} = const.none")?,
                    IrInst::LoadSlot { dst, slot } => writeln!(f, "    {dst} = load.slot {slot}")?,
                    IrInst::StoreSlot { slot, src } => writeln!(f, "    store.slot {slot}, {src}")?,
                    IrInst::Drop { src } => writeln!(f, "    drop {src}")?,
                    IrInst::UnboxInt { dst, src, on_fail } => {
                        writeln!(f, "    {dst} = unbox.int {src} else {on_fail}")?;
                    }
                    IrInst::CheckedIntOp {
                        dst,
                        op,
                        lhs,
                        rhs,
                        on_fail,
                    } => writeln!(
                        f,
                        "    {dst} = checked.{} {lhs}, {rhs} else {on_fail}",
                        op.as_str()
                    )?,
                    IrInst::IntCompare { dst, op, lhs, rhs } => {
                        writeln!(f, "    {dst} = int.{} {lhs}, {rhs}", op.as_str())?;
                    }
                    IrInst::ToBool { dst, src, on_fail } => {
                        writeln!(f, "    {dst} = to.bool {src} else {on_fail}")?;
                    }
                    IrInst::CallRuntime {
                        dst,
                        symbol,
                        args,
                        pc,
                        on_fail,
                    } => {
                        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
                        match dst {
                            Some(dst) => writeln!(
                                f,
                                "    {dst} = call {}({}) @pc{pc} else {on_fail}",
                                symbol.as_str(),
                                args.join(", ")
                            )?,
                            None => writeln!(
                                f,
                                "    call {}({}) @pc{pc} else {on_fail}",
                                symbol.as_str(),
                                args.join(", ")
                            )?,
                        }
                    }
                    IrInst::CallSelf { dst, args, on_fail } => {
                        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
                        writeln!(
                            f,
                            "    {dst} = call.self({}) else {on_fail}",
                            args.join(", ")
                        )?;
                    }
                    IrInst::LoadGlobal {
                        dst,
                        idx,
                        site,
                        pc,
                        on_fail,
                    } => writeln!(
                        f,
                        "    {dst} = load.global {idx} (site {site}) @pc{pc} else {on_fail}"
                    )?,
                    IrInst::StoreGlobal {
                        idx,
                        site,
                        src,
                        pc,
                        on_fail,
                    } => writeln!(
                        f,
                        "    store.global {idx} (site {site}), {src} @pc{pc} else {on_fail}"
                    )?,
                    IrInst::CallGlobal {
                        dst,
                        args,
                        global_idx,
                        site,
                        pc,
                        on_fail,
                    } => {
                        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
                        writeln!(
                            f,
                            "    {dst} = call.global {global_idx} (site {site}) @pc{pc}({}) else {on_fail}",
                            args.join(", ")
                        )?;
                    }
                    IrInst::Safepoint { work, on_fail } => {
                        writeln!(f, "    safepoint {work} else {on_fail}")?;
                    }
                }
            }
            match &block.terminator {
                Terminator::Jump(target) => writeln!(f, "    jump {target}")?,
                Terminator::Branch {
                    cond,
                    then_block,
                    else_block,
                } => writeln!(f, "    branch {cond}, {then_block}, {else_block}")?,
                Terminator::BranchInt {
                    op,
                    lhs,
                    rhs,
                    negate,
                    then_block,
                    else_block,
                } => writeln!(
                    f,
                    "    branch.int{negate} {} {lhs}, {rhs}, {then_block}, {else_block}",
                    op.as_str()
                )?,
                Terminator::CmpBranch {
                    symbol,
                    lhs,
                    rhs,
                    negate,
                    on_fail,
                    then_block,
                    else_block,
                } => writeln!(
                    f,
                    "    branch.cmp{negate} {} {lhs}, {rhs} else {on_fail}, {then_block}, {else_block}",
                    symbol.as_str()
                )?,
                Terminator::Return { value: Some(value) } => {
                    writeln!(f, "    return {value}")?;
                }
                Terminator::Return { value: None } => writeln!(f, "    return none")?,
                Terminator::Bailout(id) => writeln!(f, "    bailout {id}")?,
            }
        }
        for (index, deopt) in self.deopts.iter().enumerate() {
            let stack: Vec<String> = deopt.stack.iter().map(ToString::to_string).collect();
            writeln!(
                f,
                "  bail{index} @pc{} stack=[{}]",
                deopt.pc,
                stack.join(", ")
            )?;
        }
        Ok(())
    }
}
