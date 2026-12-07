//! `std.io`：文件与行 I/O。

use std::sync::Arc;

use crate::shared::Shared;
use crate::value::{ModuleObject, Value};
use crate::vm::Vm;
use crate::Result;

use super::{builtin, expect_text, fs_exists, fs_remove, submodule};

pub(super) fn build_io_module() -> Shared<ModuleObject> {
    submodule(
        "io",
        &[
            ("read_file", builtin(io_read_file)),
            ("write_file", builtin(io_write_file)),
            ("append_file", builtin(io_append_file)),
            ("read_bytes", builtin(io_read_bytes)),
            ("write_bytes", builtin(io_write_bytes)),
            ("write_line", builtin(io_write_line)),
            ("eprint", builtin(io_eprint)),
            ("read_line", builtin(io_read_line)),
            ("exists", builtin(fs_exists)),
            ("remove", builtin(fs_remove)),
        ],
    )
}

pub(super) fn io_read_file(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 1 {
        return Err(crate::error::RuntimeError::type_err(
            "read_file requires 1 argument",
        ));
    }
    let path = expect_text("read_file", args, 0)?;
    let caps = vm.caps.clone();
    let Some(content) = vm.run_blocking(move || caps.read_to_string("read_file", path))? else {
        return Ok(Value::None);
    };
    Ok(Value::Text(content))
}

pub(super) fn io_write_file(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 2 {
        return Err(crate::error::RuntimeError::type_err(
            "write_file requires 2 arguments",
        ));
    }
    let path = expect_text("write_file", args, 0)?;
    let content = args[1].print_string();
    let caps = vm.caps.clone();
    if vm
        .run_blocking(move || caps.write("write_file", path, content))?
        .is_none()
    {
        return Ok(Value::None);
    }
    Ok(Value::None)
}

pub(super) fn io_append_file(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 2 {
        return Err(crate::error::RuntimeError::type_err(
            "append_file requires 2 arguments",
        ));
    }
    let path = expect_text("append_file", args, 0)?;
    let content = args[1].print_string();
    let caps = vm.caps.clone();
    if vm
        .run_blocking(move || caps.append("append_file", path, content.as_bytes()))?
        .is_none()
    {
        return Ok(Value::None);
    }
    Ok(Value::None)
}

pub(super) fn io_read_bytes(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 1 {
        return Err(crate::error::RuntimeError::type_err(
            "read_bytes requires 1 argument",
        ));
    }
    let path = expect_text("read_bytes", args, 0)?;
    let caps = vm.caps.clone();
    let Some(bytes) = vm.run_blocking(move || caps.read("read_bytes", path))? else {
        return Ok(Value::None);
    };
    Ok(Value::Bytes(Arc::new(bytes)))
}

pub(super) fn io_write_bytes(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 2 {
        return Err(crate::error::RuntimeError::type_err(
            "write_bytes requires 2 arguments",
        ));
    }
    let path = expect_text("write_bytes", args, 0)?;
    let bytes = match &args[1] {
        Value::Bytes(b) => b.as_ref().clone(),
        Value::Text(s) => s.as_bytes().to_vec(),
        _ => {
            return Err(crate::error::RuntimeError::type_err(
                "write_bytes: content must be bytes or text",
            ))
        }
    };
    let caps = vm.caps.clone();
    if vm
        .run_blocking(move || caps.write("write_bytes", path, bytes))?
        .is_none()
    {
        return Ok(Value::None);
    }
    Ok(Value::None)
}

pub(super) fn io_write_line(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let out = crate::value::args_join_space_in_vm(vm, args)?;
    vm.write_output(crate::vm::OutputStream::Stdout, &format!("{out}\n"));
    Ok(Value::None)
}

pub(super) fn io_eprint(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let out = crate::value::args_join_space_in_vm(vm, args)?;
    vm.write_output(crate::vm::OutputStream::Stderr, &format!("{out}\n"));
    Ok(Value::None)
}

pub(super) fn io_read_line(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let prompt = if args.is_empty() {
        String::new()
    } else {
        args[0].print_string()
    };
    crate::builtins::read_line_with_prompt(vm, &prompt)
}
