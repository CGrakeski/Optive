//! 字节码 → Optive IR 的骨架 lowering（M0）。
//!
//! M0 只支持单基本块直线代码：局部槽、常量、精确整数快路径、比较与
//! `CallRuntime` 慢路径。控制流、调用、异常、迭代器、动态名字等一律
//! 返回 [`Unsupported`]，由解释器继续执行；这些是后续里程碑的扩展点。

use std::collections::HashMap;
use std::fmt;

use super::ir::{
    BailoutId, Block, BlockId, CmpOp, DeoptPoint, IntOp, IrInst, JitIr, RuntimeSymbol, Terminator,
    VReg,
};
use crate::opcode::{FunctionObject, Instruction};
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

fn opcode_name(ins: &Instruction) -> String {
    let debug = format!("{ins:?}");
    debug
        .split(['(', ' ', '{'])
        .next()
        .unwrap_or("?")
        .to_string()
}

/// 检查整个函数是否属于 M0 lowering 的可用范围。
pub fn check_eligibility(func: &FunctionObject) -> Result<(), Unsupported> {
    if func.is_generator() {
        return Err(Unsupported {
            pc: func.entry_pc,
            opcode: "generator".into(),
            kind: UnsupportedKind::Generator,
        });
    }
    for (pc, ins) in func.body.iter().enumerate() {
        if let Some(kind) = classify(ins) {
            return Err(unsupported(pc, ins, kind));
        }
    }
    Ok(())
}

/// 指令分类；`None` 表示 M0 可 lowering。
fn classify(ins: &Instruction) -> Option<UnsupportedKind> {
    match ins {
        // --- 常量 / 栈 ---
        Instruction::PushSmall(_)
        | Instruction::Pop
        | Instruction::Ret
        | Instruction::RetFast(_) => None,
        Instruction::Push(Value::Bool(_) | Value::None | Value::Num(Num::Small(_))) => None,
        Instruction::Push(_) => Some(UnsupportedKind::UnsupportedOpcode),

        // --- 局部槽 ---
        Instruction::LoadFast(_)
        | Instruction::StoreFast(_)
        | Instruction::LoadFastSubImm { .. }
        | Instruction::LoadFastLeImm { .. }
        | Instruction::LoadFastLtImm { .. }
        | Instruction::LoadFastGtImm { .. }
        | Instruction::LoadFastEqImm { .. }
        | Instruction::LoadFastAddImmStore { .. }
        | Instruction::LoadFastAddStore { .. }
        | Instruction::LoadFastSqrGt { .. } => None,

        // --- 精确整数快路径 / 运行时慢路径 ---
        Instruction::Add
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
        | Instruction::Not => None,

        // --- 明确留待后续里程碑 ---
        Instruction::Label(_)
        | Instruction::Goto(_)
        | Instruction::GotoIf(_)
        | Instruction::GotoIfNot(_)
        | Instruction::LoopCountdown(_)
        | Instruction::And
        | Instruction::Or => Some(UnsupportedKind::ControlFlow),
        Instruction::Call { .. }
        | Instruction::CallSelf { .. }
        | Instruction::CallGlobal { .. }
        | Instruction::CallList
        | Instruction::CallEx
        | Instruction::MacroCall { .. }
        | Instruction::GoCall(_)
        | Instruction::GoCallEx
        | Instruction::GoValue => Some(UnsupportedKind::Call),
        Instruction::Throw
        | Instruction::Rethrow
        | Instruction::EnterTry { .. }
        | Instruction::EndTry
        | Instruction::PopTry
        | Instruction::PushExc
        | Instruction::ExcMatch(_)
        | Instruction::Snap => Some(UnsupportedKind::Exception),
        Instruction::IterNew
        | Instruction::IterNext
        | Instruction::IterEnd
        | Instruction::Yield
        | Instruction::YieldFrom => Some(UnsupportedKind::Iterator),
        Instruction::Load(_)
        | Instruction::Store(_)
        | Instruction::LoadGlobal(_)
        | Instruction::StoreGlobal(_)
        | Instruction::NewVar { .. }
        | Instruction::NewVarOrLoad(_)
        | Instruction::BindFast { .. }
        | Instruction::DelName(_)
        | Instruction::LoadMacro(_)
        | Instruction::RegisterExport(_)
        | Instruction::FindMod(_)
        | Instruction::FindModFile(_) => Some(UnsupportedKind::DynamicName),
        Instruction::StructNew { .. }
        | Instruction::VariantNew { .. }
        | Instruction::SetField(_)
        | Instruction::GetAttr(_)
        | Instruction::DelAttr(_)
        | Instruction::VecNew(_)
        | Instruction::DictNew(_)
        | Instruction::SetNew(_)
        | Instruction::TupleNew(_)
        | Instruction::Index
        | Instruction::IndexSet
        | Instruction::SliceGet
        | Instruction::SliceSet
        | Instruction::DelIndex
        | Instruction::ListAppend
        | Instruction::ListExtend
        | Instruction::DictSet
        | Instruction::SetAdd
        | Instruction::UnpackExact(_)
        | Instruction::UnpackRest { .. } => Some(UnsupportedKind::Aggregates),
        Instruction::Await
        | Instruction::Suspend
        | Instruction::SelectTryRecv
        | Instruction::SelectTrySend
        | Instruction::SelectPollTask
        | Instruction::SelectPollDeadline
        | Instruction::SelectIdle(_)
        | Instruction::SelectBegin(_)
        | Instruction::SelectNextIndex
        | Instruction::MakeDeadline
        | Instruction::TypeCheck
        | Instruction::ResolveFuncTypes
        | Instruction::IsInstance(_)
        | Instruction::IsList
        | Instruction::ListLen
        | Instruction::MatchEq
        | Instruction::In
        | Instruction::Is
        | Instruction::IsNot
        | Instruction::LoadFastModEq0 { .. } => Some(UnsupportedKind::HostBoundary),
        Instruction::EnterScope | Instruction::LeaveScope | Instruction::RetLeave => {
            Some(UnsupportedKind::Scope)
        }
        _ => Some(UnsupportedKind::UnsupportedOpcode),
    }
}

/// 把函数字节码 lowering 为 [`JitIr`]；失败时返回首个不支持点。
pub fn lower_function(func: &FunctionObject) -> Result<JitIr, Unsupported> {
    check_eligibility(func)?;
    let mut lower = Lowerer::new(func);
    lower.run(func)
}

struct Lowerer {
    reg_count: u32,
    stack: Vec<VReg>,
    insts: Vec<IrInst>,
    deopts: Vec<DeoptPoint>,
    deopt_by_pc: HashMap<usize, BailoutId>,
}

impl Lowerer {
    fn new(_func: &FunctionObject) -> Self {
        Self {
            reg_count: 0,
            stack: Vec::new(),
            insts: Vec::new(),
            deopts: Vec::new(),
            deopt_by_pc: HashMap::new(),
        }
    }

    fn alloc_reg(&mut self) -> VReg {
        let reg = VReg(self.reg_count);
        self.reg_count += 1;
        reg
    }

    fn emit(&mut self, inst: IrInst) {
        self.insts.push(inst);
    }

    fn slot_u32(slot: usize, pc: usize, ins: &Instruction) -> Result<u32, Unsupported> {
        u32::try_from(slot).map_err(|_| unsupported(pc, ins, UnsupportedKind::UnsupportedOpcode))
    }

    fn pop(&mut self, pc: usize, ins: &Instruction) -> Result<VReg, Unsupported> {
        self.stack
            .pop()
            .ok_or_else(|| unsupported(pc, ins, UnsupportedKind::UnsupportedOpcode))
    }

    /// 取得（或创建）`pc` 处的回退点；`stack_before` 是该指令执行前的操作数栈。
    fn deopt_at(&mut self, pc: usize, stack_before: &[VReg]) -> BailoutId {
        if let Some(id) = self.deopt_by_pc.get(&pc) {
            return *id;
        }
        let id = BailoutId(u32::try_from(self.deopts.len()).expect("bailout count fits u32"));
        self.deopts.push(DeoptPoint {
            pc,
            stack: stack_before.to_vec(),
        });
        self.deopt_by_pc.insert(pc, id);
        id
    }

    fn emit_load_slot(
        &mut self,
        slot: usize,
        pc: usize,
        ins: &Instruction,
    ) -> Result<VReg, Unsupported> {
        let slot = Self::slot_u32(slot, pc, ins)?;
        let dst = self.alloc_reg();
        self.emit(IrInst::LoadSlot { dst, slot });
        Ok(dst)
    }

    fn emit_const_int(&mut self, value: i64) -> VReg {
        let dst = self.alloc_reg();
        self.emit(IrInst::ConstInt { dst, value });
        dst
    }

    fn unbox_int(&mut self, src: VReg, on_fail: BailoutId) -> VReg {
        let dst = self.alloc_reg();
        self.emit(IrInst::UnboxInt { dst, src, on_fail });
        dst
    }

    fn lower_int_binary(
        &mut self,
        pc: usize,
        ins: &Instruction,
        op: IntOp,
    ) -> Result<(), Unsupported> {
        let snapshot = self.stack.clone();
        let bail = self.deopt_at(pc, &snapshot);
        let rhs = self.pop(pc, ins)?;
        let lhs = self.pop(pc, ins)?;
        let lhs_int = self.unbox_int(lhs, bail);
        let rhs_int = self.unbox_int(rhs, bail);
        let dst = self.alloc_reg();
        self.emit(IrInst::CheckedIntOp {
            dst,
            op,
            lhs: lhs_int,
            rhs: rhs_int,
            on_fail: bail,
        });
        self.stack.push(dst);
        Ok(())
    }

    fn lower_runtime_binary(
        &mut self,
        pc: usize,
        ins: &Instruction,
        symbol: RuntimeSymbol,
    ) -> Result<(), Unsupported> {
        let rhs = self.pop(pc, ins)?;
        let lhs = self.pop(pc, ins)?;
        let dst = self.alloc_reg();
        self.emit(IrInst::CallRuntime {
            dst: Some(dst),
            symbol,
            args: vec![lhs, rhs],
            pc,
        });
        self.stack.push(dst);
        Ok(())
    }

    fn lower_load_fused_imm_cmp(
        &mut self,
        pc: usize,
        ins: &Instruction,
        slot: usize,
        imm: i64,
        op: CmpOp,
    ) -> Result<(), Unsupported> {
        let snapshot = self.stack.clone();
        let bail = self.deopt_at(pc, &snapshot);
        let value = self.emit_load_slot(slot, pc, ins)?;
        let imm_reg = self.emit_const_int(imm);
        let lhs = self.unbox_int(value, bail);
        let rhs = self.unbox_int(imm_reg, bail);
        let dst = self.alloc_reg();
        self.emit(IrInst::IntCompare { dst, op, lhs, rhs });
        self.stack.push(dst);
        Ok(())
    }

    fn lower_fused_add_store(
        &mut self,
        pc: usize,
        ins: &Instruction,
        target_slot: usize,
        addend: Addend,
    ) -> Result<(), Unsupported> {
        let snapshot = self.stack.clone();
        let bail = self.deopt_at(pc, &snapshot);
        let lhs_reg = self.emit_load_slot(target_slot, pc, ins)?;
        let rhs_reg = match addend {
            Addend::Immediate(value) => self.emit_const_int(value),
            Addend::Slot(slot) => self.emit_load_slot(slot, pc, ins)?,
        };
        let lhs = self.unbox_int(lhs_reg, bail);
        let rhs = self.unbox_int(rhs_reg, bail);
        let dst = self.alloc_reg();
        self.emit(IrInst::CheckedIntOp {
            dst,
            op: IntOp::Add,
            lhs,
            rhs,
            on_fail: bail,
        });
        let slot = Self::slot_u32(target_slot, pc, ins)?;
        self.emit(IrInst::StoreSlot { slot, src: dst });
        Ok(())
    }

    fn run(&mut self, func: &FunctionObject) -> Result<JitIr, Unsupported> {
        let mut terminator = None;
        for (pc, ins) in func.body.iter().enumerate() {
            match ins {
                Instruction::PushSmall(value) => {
                    let dst = self.emit_const_int(*value);
                    self.stack.push(dst);
                }
                Instruction::Push(value) => match value {
                    Value::Bool(value) => {
                        let dst = self.alloc_reg();
                        self.emit(IrInst::ConstBool { dst, value: *value });
                        self.stack.push(dst);
                    }
                    Value::None => {
                        let dst = self.alloc_reg();
                        self.emit(IrInst::ConstNone { dst });
                        self.stack.push(dst);
                    }
                    Value::Num(Num::Small(value)) => {
                        let dst = self.emit_const_int(*value);
                        self.stack.push(dst);
                    }
                    _ => return Err(unsupported(pc, ins, UnsupportedKind::UnsupportedOpcode)),
                },
                Instruction::Pop => {
                    let src = self.pop(pc, ins)?;
                    self.emit(IrInst::Drop { src });
                }
                Instruction::LoadFast(slot) => {
                    let dst = self.emit_load_slot(*slot, pc, ins)?;
                    self.stack.push(dst);
                }
                Instruction::StoreFast(slot) => {
                    let src = self.pop(pc, ins)?;
                    let slot = Self::slot_u32(*slot, pc, ins)?;
                    self.emit(IrInst::StoreSlot { slot, src });
                }
                Instruction::LoadFastSubImm { slot, imm } => {
                    let snapshot = self.stack.clone();
                    let bail = self.deopt_at(pc, &snapshot);
                    let lhs_reg = self.emit_load_slot(*slot, pc, ins)?;
                    let rhs_reg = self.emit_const_int(*imm);
                    let lhs = self.unbox_int(lhs_reg, bail);
                    let rhs = self.unbox_int(rhs_reg, bail);
                    let dst = self.alloc_reg();
                    self.emit(IrInst::CheckedIntOp {
                        dst,
                        op: IntOp::Sub,
                        lhs,
                        rhs,
                        on_fail: bail,
                    });
                    self.stack.push(dst);
                }
                Instruction::LoadFastLeImm { slot, imm } => {
                    self.lower_load_fused_imm_cmp(pc, ins, *slot, *imm, CmpOp::Le)?;
                }
                Instruction::LoadFastLtImm { slot, imm } => {
                    self.lower_load_fused_imm_cmp(pc, ins, *slot, *imm, CmpOp::Lt)?;
                }
                Instruction::LoadFastGtImm { slot, imm } => {
                    self.lower_load_fused_imm_cmp(pc, ins, *slot, *imm, CmpOp::Gt)?;
                }
                Instruction::LoadFastEqImm { slot, imm } => {
                    self.lower_load_fused_imm_cmp(pc, ins, *slot, *imm, CmpOp::Eq)?;
                }
                Instruction::LoadFastAddImmStore { slot, imm } => {
                    self.lower_fused_add_store(pc, ins, *slot, Addend::Immediate(*imm))?;
                }
                Instruction::LoadFastAddStore { dst, src } => {
                    self.lower_fused_add_store(pc, ins, *dst, Addend::Slot(*src))?;
                }
                Instruction::LoadFastSqrGt { sqr_slot, rhs_slot } => {
                    let snapshot = self.stack.clone();
                    let bail = self.deopt_at(pc, &snapshot);
                    let first = self.emit_load_slot(*sqr_slot, pc, ins)?;
                    let second = self.emit_load_slot(*sqr_slot, pc, ins)?;
                    let rhs_reg = self.emit_load_slot(*rhs_slot, pc, ins)?;
                    let first = self.unbox_int(first, bail);
                    let second = self.unbox_int(second, bail);
                    let rhs = self.unbox_int(rhs_reg, bail);
                    let square = self.alloc_reg();
                    self.emit(IrInst::CheckedIntOp {
                        dst: square,
                        op: IntOp::Mul,
                        lhs: first,
                        rhs: second,
                        on_fail: bail,
                    });
                    let dst = self.alloc_reg();
                    self.emit(IrInst::IntCompare {
                        dst,
                        op: CmpOp::Gt,
                        lhs: square,
                        rhs,
                    });
                    self.stack.push(dst);
                }
                Instruction::Add | Instruction::AddNumNum => {
                    self.lower_int_binary(pc, ins, IntOp::Add)?;
                }
                Instruction::Sub | Instruction::SubNumNum => {
                    self.lower_int_binary(pc, ins, IntOp::Sub)?;
                }
                Instruction::Mul | Instruction::MulNumNum => {
                    self.lower_int_binary(pc, ins, IntOp::Mul)?;
                }
                Instruction::AddTextText | Instruction::AddListList => {
                    self.lower_runtime_binary(pc, ins, RuntimeSymbol::Add)?;
                }
                Instruction::Div | Instruction::DivNumNum => {
                    self.lower_runtime_binary(pc, ins, RuntimeSymbol::Div)?;
                }
                Instruction::Mod | Instruction::ModNumNum => {
                    self.lower_runtime_binary(pc, ins, RuntimeSymbol::Mod)?;
                }
                Instruction::Pow | Instruction::PowNumNum => {
                    self.lower_runtime_binary(pc, ins, RuntimeSymbol::Pow)?;
                }
                Instruction::Eq | Instruction::EqNumNum => {
                    self.lower_runtime_binary(pc, ins, RuntimeSymbol::Eq)?;
                }
                Instruction::Ne | Instruction::NeNumNum => {
                    self.lower_runtime_binary(pc, ins, RuntimeSymbol::Ne)?;
                }
                Instruction::Lt | Instruction::LtNumNum => {
                    self.lower_runtime_binary(pc, ins, RuntimeSymbol::Lt)?;
                }
                Instruction::Le | Instruction::LeNumNum => {
                    self.lower_runtime_binary(pc, ins, RuntimeSymbol::Le)?;
                }
                Instruction::Gt | Instruction::GtNumNum => {
                    self.lower_runtime_binary(pc, ins, RuntimeSymbol::Gt)?;
                }
                Instruction::Ge | Instruction::GeNumNum => {
                    self.lower_runtime_binary(pc, ins, RuntimeSymbol::Ge)?;
                }
                Instruction::Neg => {
                    let src = self.pop(pc, ins)?;
                    let dst = self.alloc_reg();
                    self.emit(IrInst::CallRuntime {
                        dst: Some(dst),
                        symbol: RuntimeSymbol::Neg,
                        args: vec![src],
                        pc,
                    });
                    self.stack.push(dst);
                }
                Instruction::Not => {
                    let src = self.pop(pc, ins)?;
                    let dst = self.alloc_reg();
                    self.emit(IrInst::CallRuntime {
                        dst: Some(dst),
                        symbol: RuntimeSymbol::Not,
                        args: vec![src],
                        pc,
                    });
                    self.stack.push(dst);
                }
                Instruction::Ret => {
                    let value = self.stack.pop();
                    terminator = Some(Terminator::Return { value });
                    break;
                }
                Instruction::RetFast(slot) => {
                    let dst = self.emit_load_slot(*slot, pc, ins)?;
                    terminator = Some(Terminator::Return { value: Some(dst) });
                    break;
                }
                _ => {
                    return Err(unsupported(
                        pc,
                        ins,
                        classify(ins).unwrap_or(UnsupportedKind::UnsupportedOpcode),
                    ))
                }
            }
        }
        let terminator = terminator.ok_or_else(|| Unsupported {
            pc: func.body.len(),
            opcode: "fallthrough".into(),
            kind: UnsupportedKind::ControlFlow,
        })?;
        let ir = JitIr {
            name: func.name.clone(),
            code_len: func.body.len(),
            entry_pc: func.entry_pc,
            param_count: func.params.len(),
            frame_slots: u32::try_from(func.frame_slots).unwrap_or(u32::MAX),
            reg_count: self.reg_count,
            blocks: vec![Block {
                id: BlockId(0),
                start_pc: func.entry_pc,
                insts: std::mem::take(&mut self.insts),
                terminator,
            }],
            deopts: std::mem::take(&mut self.deopts),
        };
        ir.validate().map_err(|message| Unsupported {
            pc: 0,
            opcode: message,
            kind: UnsupportedKind::UnsupportedOpcode,
        })?;
        Ok(ir)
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
        assert!(insts
            .iter()
            .any(|inst| matches!(inst, IrInst::UnboxInt { .. })));
        assert!(insts
            .iter()
            .any(|inst| matches!(inst, IrInst::CheckedIntOp { op: IntOp::Add, .. })));
        assert!(ir.deopts.iter().any(|deopt| deopt.pc == 2));
        println!("{ir}");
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
    fn reports_control_flow_as_unsupported() {
        let func = function(
            "func max(a, b) { if a > b { return a } return b }\nmax(1, 2)",
            "max",
        );
        let error = lower_function(&func).unwrap_err();
        assert_eq!(error.kind, UnsupportedKind::ControlFlow);
    }

    #[test]
    fn reports_call_as_unsupported() {
        let func = function("func g(x) { x + 1 }\nfunc f(x) { g(x) }\nf(1)", "f");
        let error = lower_function(&func).unwrap_err();
        assert_eq!(error.kind, UnsupportedKind::Call);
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
