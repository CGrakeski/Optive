//! 紧凑热操作码：与 `Instruction` 等长并行，热循环只 match `u8`，避开巨型枚举分发。

use std::sync::Arc;

use crate::opcode::Instruction;
use crate::value::{Num, Value};

pub const H_PUSH_SMALL: u8 = 0;
pub const H_LOAD_FAST: u8 = 1;
pub const H_ADD_NUM: u8 = 2;
pub const H_SUB_NUM: u8 = 3;
pub const H_MUL_NUM: u8 = 4;
pub const H_DIV_NUM: u8 = 5;
pub const H_LE: u8 = 6;
pub const H_LT: u8 = 7;
pub const H_GT: u8 = 8;
pub const H_GE: u8 = 9;
pub const H_EQ: u8 = 10;
pub const H_NE: u8 = 11;
pub const H_GOTO: u8 = 12;
pub const H_GOTO_IF: u8 = 13;
pub const H_GOTO_IF_NOT: u8 = 14;
pub const H_CALL_SELF: u8 = 15;
pub const H_RET: u8 = 16;
pub const H_RET_LEAVE: u8 = 17;
pub const H_RET_FAST: u8 = 18;
pub const H_LABEL: u8 = 19;
pub const H_ADD_TEXT: u8 = 20;
pub const H_ADD_LIST: u8 = 21;
pub const H_STORE_FAST: u8 = 22;
pub const H_LOOP_COUNTDOWN: u8 = 23;
pub const H_LOAD_FAST_SUB_IMM: u8 = 24;
pub const H_LOAD_FAST_LE_IMM: u8 = 25;
pub const H_MOD_NUM: u8 = 26;
pub const H_LOAD_GLOBAL: u8 = 27;
pub const H_STORE_GLOBAL: u8 = 28;
pub const H_CALL: u8 = 29;
pub const H_CALL_GLOBAL: u8 = 30;
pub const H_PUSH_BOOL: u8 = 31;
pub const H_LOAD_FAST_LT_IMM: u8 = 32;
pub const H_LOAD_FAST_GT_IMM: u8 = 33;
pub const H_LOAD_FAST_EQ_IMM: u8 = 34;
pub const H_LOAD_FAST_ADD_IMM_STORE: u8 = 35;
pub const H_LOAD_FAST_SQR_GT: u8 = 36;
pub const H_LOAD_FAST_MOD_EQ0: u8 = 37;
pub const H_LOAD_FAST_ADD_STORE: u8 = 38;
/// `CallSelf(1)` whose sole argument is `local[slot] - imm`.
/// The following hot slot is skipped, preserving the one-to-one cold-code map.
pub const H_CALL_SELF_FAST_SUB_IMM: u8 = 39;
/// `local[slot] < imm` followed by `GotoIfNot`; the skipped slot stores target.
pub const H_GOTO_IF_NOT_FAST_LT_IMM: u8 = 40;
/// Guard clause: `local[slot] < imm`, then return a fast local when true.
pub const H_RET_FAST_IF_LT_IMM: u8 = 41;
/// Numeric addition immediately returned by the current function.
pub const H_ADD_NUM_RET: u8 = 42;
/// Two local loads, an integer comparison and a conditional branch.
pub const H_LOCAL_CMP_BRANCH: u8 = 43;
/// Two local operands, followed by Add/Sub/Mul/Mod. The original arithmetic
/// opcode stays at pc+2; an optional store destination stays at pc+3.
pub const H_LOCAL_ARITH: u8 = 44;
pub const H_LOCAL_ARITH_IMM: u8 = 45;
pub const H_LOCAL_ARITH_STORE: u8 = 46;
pub const H_LOCAL_ARITH_IMM_STORE: u8 = 47;
/// PushSmall followed by arithmetic on an existing integer stack operand.
pub const H_STACK_ARITH_IMM: u8 = 48;
pub const H_STACK_ARITH_IMM_STORE: u8 = 49;
pub const H_COLD: u8 = 255;

#[derive(Clone, Default)]
pub struct HotCode {
    pub ops: Arc<[u8]>,
    pub args: Arc<[i64]>,
}

impl HotCode {
    #[must_use]
    pub fn empty() -> Self {
        Self {
            ops: Arc::from([]),
            args: Arc::from([]),
        }
    }

    #[must_use]
    pub fn encode(code: &[Instruction]) -> Self {
        let mut ops = Vec::with_capacity(code.len());
        let mut args = Vec::with_capacity(code.len());
        // BindFast also registers name -> slot when the function needs name lookup
        // (notably __make_closure__ upgrading an enclosing local to a shared Cell).
        // Encoding it as H_STORE_FAST would silently skip that semantic side effect.
        let uses_name_map = crate::opcode::function_uses_name_map(code);
        for (index, ins) in code.iter().enumerate() {
            if matches!(ins, Instruction::Add | Instruction::AddNumNum)
                && matches!(code.get(index + 1), Some(Instruction::Ret))
            {
                ops.push(H_ADD_NUM_RET);
                args.push(0);
                continue;
            }
            if let Instruction::LoadFastSubImm { slot, imm } = ins {
                if matches!(code.get(index + 1), Some(Instruction::CallSelf { argc: 1 })) {
                    ops.push(H_CALL_SELF_FAST_SUB_IMM);
                    args.push(encode_slot_imm(*slot, *imm));
                    continue;
                }
            }
            if let Instruction::LoadFastLtImm { slot, imm } = ins {
                if let (Some(Instruction::GotoIfNot(target)), Some(Instruction::RetFast(_))) =
                    (code.get(index + 1), code.get(index + 2))
                {
                    if *target == index + 3 {
                        ops.push(H_RET_FAST_IF_LT_IMM);
                        args.push(encode_slot_imm(*slot, *imm));
                        continue;
                    }
                }
                if matches!(code.get(index + 1), Some(Instruction::GotoIfNot(_))) {
                    ops.push(H_GOTO_IF_NOT_FAST_LT_IMM);
                    args.push(encode_slot_imm(*slot, *imm));
                    continue;
                }
            }
            // The preceding fused instruction advances over this source instruction.
            if matches!(ins, Instruction::CallSelf { argc: 1 })
                && matches!(
                    code.get(index.wrapping_sub(1)),
                    Some(Instruction::LoadFastSubImm { .. })
                )
            {
                ops.push(H_COLD);
                args.push(0);
                continue;
            }
            if let Instruction::GotoIfNot(target) = ins {
                if let (
                    Some(Instruction::LoadFastLtImm { .. }),
                    Some(Instruction::RetFast(return_slot)),
                ) = (code.get(index.wrapping_sub(1)), code.get(index + 1))
                {
                    if *target == index + 2 {
                        ops.push(H_COLD);
                        args.push(*return_slot as i64);
                        continue;
                    }
                }
                if matches!(
                    code.get(index.wrapping_sub(1)),
                    Some(Instruction::LoadFastLtImm { .. })
                ) {
                    ops.push(H_COLD);
                    args.push(*target as i64);
                    continue;
                }
            }
            if matches!(ins, Instruction::RetFast(_)) {
                if let (
                    Some(Instruction::LoadFastLtImm { .. }),
                    Some(Instruction::GotoIfNot(target)),
                ) = (
                    code.get(index.wrapping_sub(2)),
                    code.get(index.wrapping_sub(1)),
                ) {
                    if *target == index + 1 {
                        ops.push(H_COLD);
                        args.push(0);
                        continue;
                    }
                }
            }
            let (op, arg) = match ins {
                Instruction::PushSmall(n) => (H_PUSH_SMALL, *n),
                Instruction::LoadFast(s) => (H_LOAD_FAST, *s as i64),
                Instruction::StoreFast(s) => (H_STORE_FAST, *s as i64),
                Instruction::LoadGlobal(s) => (H_LOAD_GLOBAL, *s as i64),
                Instruction::StoreGlobal(s) => (H_STORE_GLOBAL, *s as i64),
                Instruction::LoadFastSubImm { slot, imm } => {
                    (H_LOAD_FAST_SUB_IMM, encode_slot_imm(*slot, *imm))
                }
                Instruction::LoadFastLeImm { slot, imm } => {
                    (H_LOAD_FAST_LE_IMM, encode_slot_imm(*slot, *imm))
                }
                Instruction::Add | Instruction::AddNumNum => (H_ADD_NUM, 0),
                Instruction::Sub | Instruction::SubNumNum => (H_SUB_NUM, 0),
                Instruction::Mul | Instruction::MulNumNum => (H_MUL_NUM, 0),
                Instruction::Div | Instruction::DivNumNum => (H_DIV_NUM, 0),
                Instruction::Mod | Instruction::ModNumNum => (H_MOD_NUM, 0),
                Instruction::Le | Instruction::LeNumNum => (H_LE, 0),
                Instruction::Lt | Instruction::LtNumNum => (H_LT, 0),
                Instruction::Gt | Instruction::GtNumNum => (H_GT, 0),
                Instruction::Ge | Instruction::GeNumNum => (H_GE, 0),
                Instruction::Eq | Instruction::EqNumNum => (H_EQ, 0),
                Instruction::Ne | Instruction::NeNumNum => (H_NE, 0),
                Instruction::Push(Value::Bool(b)) => (H_PUSH_BOOL, i64::from(*b)),
                Instruction::BindFast {
                    slot,
                    is_const: false,
                    ..
                } if !uses_name_map => (H_STORE_FAST, *slot as i64),
                Instruction::LoadFastLtImm { slot, imm } => {
                    (H_LOAD_FAST_LT_IMM, encode_slot_imm(*slot, *imm))
                }
                Instruction::LoadFastGtImm { slot, imm } => {
                    (H_LOAD_FAST_GT_IMM, encode_slot_imm(*slot, *imm))
                }
                Instruction::LoadFastEqImm { slot, imm } => {
                    (H_LOAD_FAST_EQ_IMM, encode_slot_imm(*slot, *imm))
                }
                Instruction::LoadFastAddImmStore { slot, imm } => {
                    (H_LOAD_FAST_ADD_IMM_STORE, encode_slot_imm(*slot, *imm))
                }
                Instruction::LoadFastAddStore { dst, src } => {
                    (H_LOAD_FAST_ADD_STORE, encode_two_slots(*dst, *src))
                }
                Instruction::LoadFastSqrGt { sqr_slot, rhs_slot } => {
                    (H_LOAD_FAST_SQR_GT, encode_two_slots(*sqr_slot, *rhs_slot))
                }
                Instruction::LoadFastModEq0 { lhs_slot, rhs_slot } => {
                    (H_LOAD_FAST_MOD_EQ0, encode_two_slots(*lhs_slot, *rhs_slot))
                }
                Instruction::Goto(t) => (H_GOTO, *t as i64),
                Instruction::GotoIf(t) => (H_GOTO_IF, *t as i64),
                Instruction::GotoIfNot(t) => (H_GOTO_IF_NOT, *t as i64),
                Instruction::LoopCountdown(t) => (H_LOOP_COUNTDOWN, *t as i64),
                Instruction::CallSelf { argc } => (H_CALL_SELF, *argc as i64),
                Instruction::Call { argc } => (H_CALL, *argc as i64),
                Instruction::CallGlobal { global_idx, argc } => {
                    (H_CALL_GLOBAL, encode_slot_imm(*global_idx, *argc as i64))
                }
                Instruction::Ret => (H_RET, 0),
                Instruction::RetLeave => (H_RET_LEAVE, 0),
                Instruction::RetFast(s) => (H_RET_FAST, *s as i64),
                Instruction::Label(_) => (H_LABEL, 0),
                Instruction::AddTextText => (H_ADD_TEXT, 0),
                Instruction::AddListList => (H_ADD_LIST, 0),
                // 兜底：完整 Push(Small) 仍走热路径，避免漏改 codegen 再掉进冷分发。
                Instruction::Push(Value::Num(Num::Small(n))) => (H_PUSH_SMALL, *n),
                _ => (H_COLD, 0),
            };
            ops.push(op);
            args.push(arg);
        }
        fuse_local_integer_ops(code, &mut ops, &mut args);
        Self {
            ops: Arc::from(ops),
            args: Arc::from(args),
        }
    }
}

fn is_integer_arithmetic(op: u8) -> bool {
    matches!(op, H_ADD_NUM | H_SUB_NUM | H_MUL_NUM | H_MOD_NUM)
}

fn packed_slot(arg: i64) -> bool {
    (0..=i64::from(u32::MAX)).contains(&arg)
}

/// Keep every original instruction available for stepping and guarded fallback.
/// Only replace a span's first hot slot. The remaining slots retain their
/// original encodings, including arithmetic kind, constants and destinations.
fn fuse_local_integer_ops(code: &[Instruction], ops: &mut [u8], args: &mut [i64]) {
    let mut entries: Option<Option<Vec<bool>>> = None;
    let mut pc = 0;
    while pc < code.len() {
        let candidate = if pc + 3 < code.len()
            && ops[pc] == H_LOAD_FAST
            && ops[pc + 1] == H_LOAD_FAST
            && packed_slot(args[pc])
            && packed_slot(args[pc + 1])
            && matches!(ops[pc + 2], H_LT | H_LE | H_GT | H_GE | H_EQ | H_NE)
            && matches!(ops[pc + 3], H_GOTO_IF | H_GOTO_IF_NOT)
        {
            Some((
                H_LOCAL_CMP_BRANCH,
                encode_two_slots(args[pc] as usize, args[pc + 1] as usize),
                4,
            ))
        } else if pc + 2 < code.len()
            && ops[pc] == H_LOAD_FAST
            && matches!(ops[pc + 1], H_LOAD_FAST | H_PUSH_SMALL)
            && packed_slot(args[pc])
            && (ops[pc + 1] == H_PUSH_SMALL || packed_slot(args[pc + 1]))
            && is_integer_arithmetic(ops[pc + 2])
        {
            let immediate = ops[pc + 1] == H_PUSH_SMALL;
            let store = ops.get(pc + 3) == Some(&H_STORE_FAST)
                && matches!(code.get(pc + 3), Some(Instruction::StoreFast(_)));
            if !immediate || i32::try_from(args[pc + 1]).is_ok() {
                let op = match (immediate, store) {
                    (false, false) => H_LOCAL_ARITH,
                    (true, false) => H_LOCAL_ARITH_IMM,
                    (false, true) => H_LOCAL_ARITH_STORE,
                    (true, true) => H_LOCAL_ARITH_IMM_STORE,
                };
                Some((
                    op,
                    encode_slot_imm(args[pc] as usize, args[pc + 1]),
                    if store { 4 } else { 3 },
                ))
            } else {
                None
            }
        } else if pc + 1 < code.len()
            && ops[pc] == H_PUSH_SMALL
            && is_integer_arithmetic(ops[pc + 1])
        {
            let store = ops.get(pc + 2) == Some(&H_STORE_FAST)
                && matches!(code.get(pc + 2), Some(Instruction::StoreFast(_)));
            Some((
                if store {
                    H_STACK_ARITH_IMM_STORE
                } else {
                    H_STACK_ARITH_IMM
                },
                args[pc],
                if store { 3 } else { 2 },
            ))
        } else {
            None
        };
        if let Some((op, arg, span)) = candidate {
            // Allocate an entry map only when a candidate actually has a branch
            // target to guard. Straight-line closures also encode during call
            // validation and must not acquire a new allocation here.
            let entries = entries.get_or_insert_with(|| {
                let mut map: Option<Vec<bool>> = None;
                let mut mark = |target: usize| {
                    if target < code.len() {
                        map.get_or_insert_with(|| vec![false; code.len()])[target] = true;
                    }
                };
                for instruction in code {
                    match instruction {
                        Instruction::Goto(target)
                        | Instruction::GotoIf(target)
                        | Instruction::GotoIfNot(target)
                        | Instruction::LoopCountdown(target) => mark(*target),
                        Instruction::EnterTry {
                            catch_label,
                            else_label,
                            end_label,
                        } => {
                            mark(*catch_label);
                            mark(*else_label);
                            mark(*end_label);
                        }
                        _ => {}
                    }
                }
                map
            });
            if entries
                .as_ref()
                .is_none_or(|entries| entries[pc + 1..pc + span].iter().all(|entry| !entry))
            {
                ops[pc] = op;
                args[pc] = arg;
                pc += span;
                continue;
            }
        }
        pc += 1;
    }
}

/// 将 `(slot, imm)` 打包为单个 `i64` 热操作数。slot 占低 32 位，imm 占高 32 位。
/// 调用方需保证 `slot < 2^32` 且 `imm` 落在 `i32` 范围内。
#[inline(always)]
#[must_use]
pub fn encode_slot_imm(slot: usize, imm: i64) -> i64 {
    i64::from(slot as u32) | (i64::from(imm as i32) << 32)
}

/// 解包 `encode_slot_imm` 的结果。
#[inline(always)]
#[must_use]
pub fn decode_slot_imm(arg: i64) -> (usize, i64) {
    let slot = (arg & 0xFFFF_FFFF) as u32 as usize;
    let imm = i64::from((arg >> 32) as i32);
    (slot, imm)
}

/// 打包两个快局部槽（均须 `< 2^32`）。
#[inline(always)]
#[must_use]
pub fn encode_two_slots(a: usize, b: usize) -> i64 {
    encode_slot_imm(a, b as i64)
}

/// 解包 `encode_two_slots`。
#[inline(always)]
#[must_use]
pub fn decode_two_slots(arg: i64) -> (usize, usize) {
    let (a, b) = decode_slot_imm(arg);
    (a, b as u32 as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_fast_stays_cold_when_name_map_is_required() {
        let code = [
            Instruction::BindFast {
                slot: 0,
                name: "x".into(),
                is_const: false,
            },
            Instruction::Load("__make_closure__".into()),
        ];

        let hot = HotCode::encode(&code);
        assert_eq!(hot.ops[0], H_COLD);
    }

    #[test]
    fn bind_fast_remains_hot_without_name_lookup() {
        let code = [Instruction::BindFast {
            slot: 0,
            name: "x".into(),
            is_const: false,
        }];

        let hot = HotCode::encode(&code);
        assert_eq!(hot.ops[0], H_STORE_FAST);
    }

    #[test]
    fn fuses_fast_sub_into_one_argument_self_call() {
        let code = [
            Instruction::LoadFastSubImm { slot: 3, imm: 2 },
            Instruction::CallSelf { argc: 1 },
        ];
        let hot = HotCode::encode(&code);
        assert_eq!(hot.ops.as_ref(), [H_CALL_SELF_FAST_SUB_IMM, H_COLD]);
        assert_eq!(decode_slot_imm(hot.args[0]), (3, 2));
    }

    #[test]
    fn fuses_fast_lt_into_conditional_branch() {
        let code = [
            Instruction::LoadFastLtImm { slot: 1, imm: 7 },
            Instruction::GotoIfNot(9),
        ];
        let hot = HotCode::encode(&code);
        assert_eq!(hot.ops.as_ref(), [H_GOTO_IF_NOT_FAST_LT_IMM, H_COLD]);
        assert_eq!(decode_slot_imm(hot.args[0]), (1, 7));
        assert_eq!(hot.args[1], 9);
    }

    #[test]
    fn fuses_fast_lt_guard_return() {
        let code = [
            Instruction::LoadFastLtImm { slot: 0, imm: 2 },
            Instruction::GotoIfNot(3),
            Instruction::RetFast(0),
            Instruction::PushSmall(9),
        ];
        let hot = HotCode::encode(&code);
        assert_eq!(hot.ops[0], H_RET_FAST_IF_LT_IMM);
        assert_eq!(decode_slot_imm(hot.args[0]), (0, 2));
        assert_eq!(hot.args[1], 0);
        assert_eq!(hot.ops[2], H_COLD);
    }

    #[test]
    fn fuses_numeric_add_then_return() {
        let code = [Instruction::AddNumNum, Instruction::Ret];
        let hot = HotCode::encode(&code);
        assert_eq!(hot.ops.as_ref(), [H_ADD_NUM_RET, H_RET]);
    }

    #[test]
    fn local_branch_keeps_the_original_fallback_slots() {
        for comparison in [
            Instruction::Lt,
            Instruction::Le,
            Instruction::Gt,
            Instruction::Ge,
            Instruction::Eq,
            Instruction::Ne,
        ] {
            for branch in [Instruction::GotoIf(0), Instruction::GotoIfNot(0)] {
                let code = [
                    Instruction::LoadFast(1),
                    Instruction::LoadFast(2),
                    comparison.clone(),
                    branch,
                ];
                let hot = HotCode::encode(&code);
                assert_eq!(hot.ops[0], H_LOCAL_CMP_BRANCH);
                assert_eq!(decode_two_slots(hot.args[0]), (1, 2));
                assert_eq!(hot.ops[1], H_LOAD_FAST);
                assert_eq!(hot.args[1], 2);
                assert_eq!(hot.args[3], 0);
            }
        }
    }

    #[test]
    fn integer_fusions_do_not_cross_control_flow_entries() {
        for target in 1..4 {
            let code = [
                Instruction::LoadFast(1),
                Instruction::LoadFast(2),
                Instruction::Mul,
                Instruction::StoreFast(3),
                Instruction::Goto(target),
            ];
            assert_eq!(HotCode::encode(&code).ops[0], H_LOAD_FAST);
        }
        let code = [
            Instruction::LoadFast(1),
            Instruction::LoadFast(2),
            Instruction::Lt,
            Instruction::GotoIfNot(0),
            Instruction::EnterTry {
                catch_label: 2,
                else_label: 0,
                end_label: 4,
            },
        ];
        assert_eq!(HotCode::encode(&code).ops[0], H_LOAD_FAST);
    }

    #[test]
    fn large_immediates_are_preserved_without_truncation() {
        let code = [
            Instruction::LoadFast(1),
            Instruction::PushSmall(i64::MAX),
            Instruction::Mod,
            Instruction::StoreFast(2),
        ];
        let hot = HotCode::encode(&code);
        assert_eq!(hot.ops[0], H_LOAD_FAST);
        assert_eq!(hot.ops[1], H_STACK_ARITH_IMM_STORE);
        assert_eq!(hot.args[1], i64::MAX);
    }

    #[test]
    fn packed_slots_round_trip_the_full_unsigned_range() {
        assert_eq!(
            decode_two_slots(encode_two_slots(u32::MAX as usize, u32::MAX as usize)),
            (u32::MAX as usize, u32::MAX as usize)
        );
        if usize::BITS > 32 {
            let code = [
                Instruction::LoadFast(u32::MAX as usize + 1),
                Instruction::LoadFast(0),
                Instruction::Mul,
            ];
            assert_eq!(HotCode::encode(&code).ops[0], H_LOAD_FAST);
        }
    }
}
