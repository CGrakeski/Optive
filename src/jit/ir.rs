//! Optive JIT IR 骨架（M0）：虚拟寄存器 SSA、基本块与回退点。
//!
//! M0 只定义数据结构、不变量与可读打印；控制流、调用、异常、OSR 在后续里程碑扩展。
//!
//! 约定：
//! - `LoadSlot { slot }` 读取解释器帧槽，结果是一个未定型的值；
//! - 精确数值的慢路径不在 IR 内联实现：`UnboxInt` 与 `CheckedIntOp` 通过
//!   `BailoutId` 回到对应字节码 PC，由解释器按原语义执行；`CallRuntime`
//!   表示调用运行时 helper（M1 由后端绑定到同一个 Rust 实现）；
//! - 局部槽由 JIT 即时写回解释器帧（影子帧），deopt 时只需把操作数栈的
//!   [`DeoptPoint::stack`] 写回解释器栈。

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

/// 可内联快路径的精确整数运算；溢出时通过 `on_fail` 回退。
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeSymbol {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Neg,
    Not,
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
        }
    }
}

/// 一条 IR 指令（块内顺序执行）。
#[derive(Clone, Debug, PartialEq)]
pub enum IrInst {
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
    /// 读取当前解释器帧槽（局部槽同步由后端保证）。
    LoadSlot {
        dst: VReg,
        slot: u32,
    },
    /// 写入解释器帧槽（即时生效，影子帧）。
    StoreSlot {
        slot: u32,
        src: VReg,
    },
    /// 丢弃一个栈值。
    Drop {
        src: VReg,
    },
    /// 守卫：`src` 必须是内联整数，否则从 `on_fail` 回退解释器。
    UnboxInt {
        dst: VReg,
        src: VReg,
        on_fail: BailoutId,
    },
    /// checked 整数运算；溢出（需要 BigInt 提升）时从 `on_fail` 回退。
    CheckedIntOp {
        dst: VReg,
        op: IntOp,
        lhs: VReg,
        rhs: VReg,
        on_fail: BailoutId,
    },
    /// 整数比较，输入已由 [`IrInst::UnboxInt`] 定型。
    IntCompare {
        dst: VReg,
        op: CmpOp,
        lhs: VReg,
        rhs: VReg,
    },
    /// 通用慢路径：调用运行时 helper，由解释器语义实现负责类型、错误与异常。
    CallRuntime {
        dst: Option<VReg>,
        symbol: RuntimeSymbol,
        args: Vec<VReg>,
        pc: usize,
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
            | Self::IntCompare { dst, .. } => Some(*dst),
            Self::CallRuntime { dst, .. } => *dst,
            Self::StoreSlot { .. } | Self::Drop { .. } => None,
        }
    }

    /// 遍历本指令读取的虚拟寄存器。
    pub fn for_each_use(&self, mut f: impl FnMut(VReg)) {
        match self {
            Self::ConstInt { .. } | Self::ConstBool { .. } | Self::ConstNone { .. } => {}
            Self::LoadSlot { .. } => {}
            Self::StoreSlot { src, .. } | Self::Drop { src } => f(*src),
            Self::UnboxInt { src, .. } => f(*src),
            Self::CheckedIntOp { lhs, rhs, .. } | Self::IntCompare { lhs, rhs, .. } => {
                f(*lhs);
                f(*rhs);
            }
            Self::CallRuntime { args, .. } => {
                for arg in args {
                    f(*arg);
                }
            }
        }
    }

    /// 本指令引用的回退点。
    #[must_use]
    pub fn bailout(&self) -> Option<BailoutId> {
        match self {
            Self::UnboxInt { on_fail, .. } | Self::CheckedIntOp { on_fail, .. } => Some(*on_fail),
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
            Self::Return { value } => {
                if let Some(value) = value {
                    f(*value);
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
            Self::Return { .. } | Self::Bailout(_) => Vec::new(),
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
    pub frame_slots: u32,
    pub reg_count: u32,
    /// 块编号与下标一一对应；入口恒为 `bb0`。
    pub blocks: Vec<Block>,
    pub deopts: Vec<DeoptPoint>,
}

impl JitIr {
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

    /// 检查 SSA 定义/使用、块引用与回退点编号都在界内。
    pub fn validate(&self) -> Result<(), String> {
        if self.blocks.is_empty() {
            return Err("IR has no entry block".into());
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
                if let Some(def) = inst.def() {
                    if def.0 >= self.reg_count {
                        return Err(format!("{} defines out-of-range {def}", block.id));
                    }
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
                if let Some(bail) = inst.bailout() {
                    if bail.0 as usize >= self.deopts.len() {
                        return Err(format!("{} references unknown {bail}", block.id));
                    }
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
            "func {} (params={}, frame_slots={}, regs={}, pc={}..{})",
            self.name,
            self.param_count,
            self.frame_slots,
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
                    IrInst::CallRuntime {
                        dst,
                        symbol,
                        args,
                        pc,
                    } => {
                        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
                        match dst {
                            Some(dst) => writeln!(
                                f,
                                "    {dst} = call {}({}) @pc{pc}",
                                symbol.as_str(),
                                args.join(", ")
                            )?,
                            None => writeln!(
                                f,
                                "    call {}({}) @pc{pc}",
                                symbol.as_str(),
                                args.join(", ")
                            )?,
                        }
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
