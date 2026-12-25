//! `std.debug` traceback 与诊断辅助。

use crate::shared::Shared;
use crate::value::{ModuleObject, Value};
use crate::vm::Vm;
use crate::Result;

use super::{builtin, expect_arity, submodule};

pub(super) fn build_debug_module() -> Shared<ModuleObject> {
    submodule(
        "debug",
        &[
            ("traceback", builtin(debug_traceback)),
            ("format_tb", builtin(debug_format_tb)),
            ("print_tb", builtin(debug_print_tb)),
            ("format_exception", builtin(debug_format_exception)),
            ("type_name", builtin(debug_type_name)),
            ("breakpoint", builtin(debug_breakpoint)),
        ],
    )
}

fn debug_traceback(vm: &mut Vm, _args: &[Value]) -> Result<Value> {
    Ok(crate::traceback::capture_traceback(vm))
}

fn debug_format_tb(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("format_tb", args, 1)?;
    Ok(Value::Text(args[0].display_string()))
}

fn debug_print_tb(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("print_tb", args, 1)?;
    println!("{}", args[0].display_string());
    Ok(Value::None)
}

fn debug_format_exception(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("format_exception", args, 1)?;
    let exc = &args[0];
    let ty = exc.type_name_string();
    let msg = match exc {
        Value::Struct(s) => s
            .slots
            .borrow()
            .first()
            .map(crate::runtime::value::Value::print_string)
            .unwrap_or_default(),
        other => other.print_string(),
    };
    let tb = crate::traceback::get_exception_traceback(exc)
        .map(|t| t.display_string())
        .unwrap_or_default();
    Ok(Value::Text(format!("{ty}: {msg}\n{tb}")))
}

fn debug_type_name(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("type_name", args, 1)?;
    Ok(Value::Text(args[0].type_name_string()))
}

fn debug_breakpoint(vm: &mut Vm, _args: &[Value]) -> Result<Value> {
    if let Some(dbg) = &vm.debug {
        dbg.borrow_mut()
            .request_break(crate::debug::StopReason::Explicit);
    }
    Ok(Value::None)
}
