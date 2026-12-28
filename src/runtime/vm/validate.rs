//! 装载前的程序与热字节码静态校验。

use super::*;

/// 加载期一次性校验热字节码结构。畸形字节码在此干净报错，
/// 让主循环的安全索引（`ops[pc]` 等）有了显式边界保证。
/// Validate untrusted compiled code without installing or executing it.
pub fn validate_program(program: &CompiledProgram) -> Result<()> {
    // 先做一次性结构校验：畸形字节码在进入主循环前就干净报错，
    // 让热路径的安全索引有了显式保证（纵深防御）。
    if program.script_frame_slots > MAX_BYTECODE_OPERAND {
        return Err(RuntimeError::msg(format!(
            "invalid bytecode: script frame size {} exceeds resource limit",
            program.script_frame_slots
        )));
    }
    for &(local, global) in &program.script_local_to_global {
        if local >= program.script_frame_slots || global >= program.global_names.len() {
            return Err(RuntimeError::msg(format!(
                "invalid bytecode: script local/global mapping ({local}, {global}) is out of range"
            )));
        }
    }
    validate_code_block(
        "program",
        &program.code,
        &program.hot,
        program.script_frame_slots,
        program.global_names.len(),
    )?;
    for f in program.functions.values() {
        validate_function_hot(f, program.global_names.len())?;
    }
    for overloads in program.overload_tables.values() {
        for f in overloads {
            validate_function_hot(f, program.global_names.len())?;
        }
    }
    for mac in program.macros.values() {
        validate_function_hot(&mac.function, program.global_names.len())?;
    }
    for def in program.struct_defs.values() {
        for func in def.field_defaults.iter().flatten() {
            validate_function_hot(func, program.global_names.len())?;
        }
        for func in def.methods.values() {
            validate_function_hot(func, program.global_names.len())?;
        }
        for overloads in def.overloads.values() {
            for func in overloads {
                validate_function_hot(func, program.global_names.len())?;
            }
        }
    }
    for def in program.enum_defs.values() {
        for func in def.methods.values() {
            validate_function_hot(func, program.global_names.len())?;
        }
    }
    Ok(())
}

pub(super) fn validate_function_hot(
    func: &crate::opcode::FunctionObject,
    fallback_global_count: usize,
) -> Result<()> {
    let _depth = VerifierDepth::enter()?;
    if func.frame_slots > MAX_BYTECODE_OPERAND
        || func.fast_locals > MAX_BYTECODE_OPERAND
        || func.params.len() > MAX_BYTECODE_OPERAND
    {
        return Err(RuntimeError::msg(format!(
            "invalid bytecode: function `{}` metadata exceeds resource limit",
            func.name
        )));
    }
    if func.entry_pc > func.body.len() {
        return Err(RuntimeError::msg(format!(
            "invalid bytecode: function `{}` entry pc {} exceeds code length {}",
            func.name,
            func.entry_pc,
            func.body.len()
        )));
    }
    if func.fast_locals > func.frame_slots {
        return Err(RuntimeError::msg(format!(
            "invalid bytecode: function `{}` has {} fast locals but only {} frame slots",
            func.name, func.fast_locals, func.frame_slots
        )));
    }
    if func.defaults.len() > func.params.len() {
        return Err(RuntimeError::msg(format!(
            "invalid bytecode: function `{}` has {} default values for {} parameters",
            func.name,
            func.defaults.len(),
            func.params.len()
        )));
    }
    if let Some(index) = func.variadic_param_index
        && (!func
            .params
            .get(index)
            .is_some_and(|param| param.is_variadic))
    {
        return Err(RuntimeError::msg(format!(
            "invalid bytecode: function `{}` variadic parameter index {index} does not identify a variadic parameter (params={})",
            func.name,
            func.params.len()
        )));
    }
    if let Some(index) = func.kwvariadic_param_index
        && (!func
            .params
            .get(index)
            .is_some_and(|param| param.is_kwvariadic))
    {
        return Err(RuntimeError::msg(format!(
            "invalid bytecode: function `{}` keyword variadic parameter index {index} does not identify a keyword variadic parameter (params={})",
            func.name,
            func.params.len()
        )));
    }
    let global_count = func
        .module_env
        .as_ref()
        .map_or(fallback_global_count, |env| env.global_names.len());
    validate_code_block(
        &format!("function `{}`", func.name),
        &func.body,
        &func.hot,
        func.frame_slots,
        global_count,
    )?;
    let expected_hot_call_argc = crate::opcode::FunctionObject::compute_hot_call_argc(
        func.lightweight(),
        func.is_generator(),
        func.needs_arg_checks(),
        func.params.len(),
        func.captured.is_some(),
        func.variadic_param_index.is_some(),
        func.kwvariadic_param_index.is_some(),
        func.defaults.iter().any(Option::is_some),
    );
    if func.hot_call_argc != expected_hot_call_argc {
        return Err(RuntimeError::msg(format!(
            "invalid bytecode: function `{}` hot call argc {} is inconsistent with its signature (expected {expected_hot_call_argc})",
            func.name, func.hot_call_argc
        )));
    }
    for default in func.defaults.iter().flatten() {
        validate_embedded_constant(default, global_count)?;
    }
    Ok(())
}

thread_local! { static VERIFY_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
struct VerifierDepth;
impl VerifierDepth {
    fn enter() -> Result<Self> {
        VERIFY_DEPTH.with(|depth| {
            if depth.get() >= 32 {
                return Err(RuntimeError::msg(
                    "invalid bytecode: nested constant depth exceeded",
                ));
            }
            depth.set(depth.get() + 1);
            Ok(Self)
        })
    }
}
impl Drop for VerifierDepth {
    fn drop(&mut self) {
        VERIFY_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

fn validate_embedded_constant(value: &Value, global_count: usize) -> Result<()> {
    let _depth = VerifierDepth::enter()?;
    match value {
        Value::Function(function) => validate_function_hot(function, global_count)?,
        Value::Macro(mac) => validate_function_hot(&mac.function, global_count)?,
        Value::Tuple(values) => {
            for value in values.iter() {
                validate_embedded_constant(value, global_count)?;
            }
        }
        Value::Frozen(values) => match values.as_ref() {
            FrozenValue::List(values) => {
                for value in values.iter() {
                    validate_embedded_constant(value, global_count)?;
                }
            }
            FrozenValue::Dict(values) => {
                for (_, value) in values.iter() {
                    validate_embedded_constant(value, global_count)?;
                }
            }
            FrozenValue::Set(_) => {}
        },
        _ => {}
    }
    Ok(())
}

fn validate_code_block(
    what: &str,
    code: &[Instruction],
    hot: &crate::hot_code::HotCode,
    frame_slots: usize,
    global_count: usize,
) -> Result<()> {
    if code.len() != hot.ops.len() {
        return Err(RuntimeError::msg(format!(
            "invalid bytecode: {what} code/hot length mismatch ({} != {})",
            code.len(),
            hot.ops.len()
        )));
    }
    validate_hot_bytecode(hot)?;

    // Hot code is serialized for startup speed, but may come from a bundle or
    // a tampered cache. It must be the exact deterministic encoding of the
    // cold instructions before the interpreter uses unchecked hot-path reads.
    let expected = crate::hot_code::HotCode::encode(code);
    if expected.ops.as_ref() != hot.ops.as_ref() || expected.args.as_ref() != hot.args.as_ref() {
        let first_mismatch = expected
            .ops
            .iter()
            .zip(hot.ops.iter())
            .position(|(expected, actual)| expected != actual)
            .or_else(|| {
                expected
                    .args
                    .iter()
                    .zip(hot.args.iter())
                    .position(|(expected, actual)| expected != actual)
            })
            .unwrap_or_else(|| expected.ops.len().min(hot.ops.len()));
        return Err(RuntimeError::msg(format!(
            "invalid bytecode: {what} hot encoding does not match instructions at pc={first_mismatch} (expected op/arg {:?}/{:?}, got {:?}/{:?})",
            expected.ops.get(first_mismatch),
            expected.args.get(first_mismatch),
            hot.ops.get(first_mismatch),
            hot.args.get(first_mismatch)
        )));
    }

    for (pc, instruction) in code.iter().enumerate() {
        if let Instruction::Push(value) = instruction {
            validate_embedded_constant(value, global_count)?;
        }
        validate_instruction_operands(
            what,
            pc,
            instruction,
            code.len(),
            frame_slots,
            global_count,
        )?;
    }
    crate::stack_effect::verify_compiled(what, code)
}

fn validate_instruction_operands(
    what: &str,
    pc: usize,
    instruction: &Instruction,
    code_len: usize,
    frame_slots: usize,
    global_count: usize,
) -> Result<()> {
    use Instruction::{
        BindFast, Call, CallGlobal, CallSelf, DictNew, EnterTry, GoCall, Goto, GotoIf, GotoIfNot,
        LoadFast, LoadFastAddImmStore, LoadFastAddStore, LoadFastEqImm, LoadFastGtImm,
        LoadFastLeImm, LoadFastLtImm, LoadFastModEq0, LoadFastSqrGt, LoadFastSubImm, LoadGlobal,
        LoopCountdown, MacroCall, RetFast, SelectBegin, SelectIdle, SetNew, StoreFast, StoreGlobal,
        StructNew, TupleNew, UnpackExact, UnpackRest, VecNew,
    };

    let too_large = |value: usize, field: &str| {
        (value > MAX_BYTECODE_OPERAND).then(|| {
            RuntimeError::msg(format!(
                "invalid bytecode: {what} {field}={value} exceeds resource limit at pc={pc}"
            ))
        })
    };
    let bad_jump = |target: usize, field: &str| {
        (target > code_len).then(|| {
            RuntimeError::msg(format!(
                "invalid bytecode: {what} {field}={target} exceeds code length {code_len} at pc={pc}"
            ))
        })
    };
    let bad_slot = |slot: usize, field: &str| {
        (slot >= frame_slots).then(|| {
            RuntimeError::msg(format!(
                "invalid bytecode: {what} {field}={slot} exceeds frame size {frame_slots} at pc={pc}"
            ))
        })
    };
    let bad_global = |index: usize, field: &str| {
        (index >= global_count).then(|| {
            RuntimeError::msg(format!(
                "invalid bytecode: {what} {field}={index} exceeds global table size {global_count} at pc={pc}"
            ))
        })
    };

    let resource_error = match instruction {
        LoadFast(slot)
        | StoreFast(slot)
        | RetFast(slot)
        | LoadFastSubImm { slot, .. }
        | LoadFastLeImm { slot, .. }
        | LoadFastLtImm { slot, .. }
        | LoadFastGtImm { slot, .. }
        | LoadFastEqImm { slot, .. }
        | LoadFastAddImmStore { slot, .. }
        | BindFast { slot, .. } => too_large(*slot, "slot"),
        LoadFastAddStore { dst, src } => {
            too_large(*dst, "destination slot").or_else(|| too_large(*src, "source slot"))
        }
        LoadFastSqrGt { sqr_slot, rhs_slot } => {
            too_large(*sqr_slot, "square slot").or_else(|| too_large(*rhs_slot, "right slot"))
        }
        LoadFastModEq0 { lhs_slot, rhs_slot } => {
            too_large(*lhs_slot, "left slot").or_else(|| too_large(*rhs_slot, "right slot"))
        }
        Call { argc }
        | CallSelf { argc }
        | MacroCall { argc }
        | GoCall(argc)
        | VecNew(argc)
        | DictNew(argc)
        | SetNew(argc)
        | TupleNew(argc)
        | UnpackExact(argc)
        | SelectIdle(argc)
        | SelectBegin(argc)
        | StructNew { argc, .. } => too_large(*argc, "count"),
        CallGlobal { global_idx, argc } => {
            too_large(*global_idx, "global index").or_else(|| too_large(*argc, "argument count"))
        }
        UnpackRest { before, after } => {
            too_large(*before, "leading count").or_else(|| too_large(*after, "trailing count"))
        }
        _ => None,
    };
    if let Some(error) = resource_error {
        return Err(error);
    }

    let slot_error = match instruction {
        LoadFast(slot)
        | StoreFast(slot)
        | RetFast(slot)
        | LoadFastSubImm { slot, .. }
        | LoadFastLeImm { slot, .. }
        | LoadFastLtImm { slot, .. }
        | LoadFastGtImm { slot, .. }
        | LoadFastEqImm { slot, .. }
        | LoadFastAddImmStore { slot, .. }
        | BindFast { slot, .. } => bad_slot(*slot, "slot"),
        LoadFastAddStore { dst, src } => {
            bad_slot(*dst, "destination slot").or_else(|| bad_slot(*src, "source slot"))
        }
        LoadFastSqrGt { sqr_slot, rhs_slot } => {
            bad_slot(*sqr_slot, "square slot").or_else(|| bad_slot(*rhs_slot, "right slot"))
        }
        LoadFastModEq0 { lhs_slot, rhs_slot } => {
            bad_slot(*lhs_slot, "left slot").or_else(|| bad_slot(*rhs_slot, "right slot"))
        }
        _ => None,
    };
    if let Some(error) = slot_error {
        return Err(error);
    }

    let global_error = match instruction {
        LoadGlobal(index) | StoreGlobal(index) => bad_global(*index, "global index"),
        CallGlobal { global_idx, .. } => bad_global(*global_idx, "global index"),
        _ => None,
    };
    if let Some(error) = global_error {
        return Err(error);
    }

    let jump_error = match instruction {
        Goto(target) | GotoIf(target) | GotoIfNot(target) | LoopCountdown(target) => {
            bad_jump(*target, "jump target")
        }
        EnterTry {
            catch_label,
            else_label,
            end_label,
        } => bad_jump(*catch_label, "catch target")
            .or_else(|| {
                (*else_label != 0)
                    .then_some(*else_label)
                    .and_then(|v| bad_jump(v, "else target"))
            })
            .or_else(|| bad_jump(*end_label, "end target")),
        _ => None,
    };
    if let Some(error) = jump_error {
        return Err(error);
    }
    Ok(())
}

fn validate_hot_bytecode(hot: &crate::hot_code::HotCode) -> Result<()> {
    use crate::hot_code::{
        H_CALL, H_CALL_GLOBAL, H_CALL_SELF, H_GOTO, H_GOTO_IF, H_GOTO_IF_NOT,
        H_GOTO_IF_NOT_FAST_LT_IMM, H_LOAD_FAST, H_LOAD_FAST_LE_IMM, H_LOAD_FAST_SUB_IMM,
        H_LOAD_GLOBAL, H_LOOP_COUNTDOWN, H_RET_FAST, H_STORE_FAST, H_STORE_GLOBAL,
    };
    let n = hot.ops.len();
    if hot.args.len() != n {
        return Err(RuntimeError::msg(format!(
            "internal: hot bytecode ops/args length mismatch ({} != {})",
            n,
            hot.args.len()
        )));
    }
    for pc in 0..n {
        let op = hot.ops[pc];
        let arg = hot.args[pc];
        // 跳转类指令的目标必须落在 [0, n)。
        let is_jump = matches!(op, H_GOTO | H_GOTO_IF | H_GOTO_IF_NOT | H_LOOP_COUNTDOWN);
        if is_jump {
            let target = arg;
            if target < 0 || (target as usize) >= n {
                return Err(RuntimeError::msg(format!(
                    "internal: hot bytecode jump at pc={pc} targets out-of-range {target} (len={n})"
                )));
            }
        }
        if op == H_GOTO_IF_NOT_FAST_LT_IMM {
            let Some(&target) = hot.args.get(pc + 1) else {
                return Err(RuntimeError::msg(format!(
                    "internal: fused branch at pc={pc} has no target slot"
                )));
            };
            if target < 0 || (target as usize) >= n {
                return Err(RuntimeError::msg(format!(
                    "internal: fused branch at pc={pc} targets out-of-range {target} (len={n})"
                )));
            }
        }
        // 槽位 / 参数计数字段不得为负（否则 as usize 会变成巨大偏移）。
        let is_slot_or_argc = matches!(
            op,
            H_LOAD_FAST
                | H_STORE_FAST
                | H_RET_FAST
                | H_CALL_SELF
                | H_LOAD_FAST_SUB_IMM
                | H_LOAD_FAST_LE_IMM
                | H_LOAD_GLOBAL
                | H_STORE_GLOBAL
                | H_CALL
                | H_CALL_GLOBAL
        );
        if is_slot_or_argc && arg < 0 {
            return Err(RuntimeError::msg(format!(
                "internal: hot bytecode op at pc={pc} has negative arg {arg}"
            )));
        }
    }
    Ok(())
}
