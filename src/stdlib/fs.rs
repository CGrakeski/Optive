//! `std.fs` 文件操作与项目包目录 helper。

use crate::Result;
use crate::shared::Shared;
use crate::value::{ModuleObject, Value};
use crate::vm::Vm;

use super::io::{io_read_bytes, io_read_file, io_write_bytes, io_write_file};
use super::{builtin, expect_arity, expect_text, submodule};

pub(super) fn build_package_module() -> Shared<ModuleObject> {
    submodule(
        "package",
        &[
            ("id", builtin(package_id)),
            ("data_dir", builtin(package_data_dir)),
            ("cache_dir", builtin(package_cache_dir)),
            ("temp_dir", builtin(package_temp_dir)),
        ],
    )
}

fn package_id(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("package.id", args, 0)?;
    Ok(Value::Text(vm.active_package_id().to_string()))
}

fn package_dir(vm: &mut Vm, args: &[Value], kind: &str) -> Result<Value> {
    expect_arity(&format!("package.{kind}_dir"), args, 0)?;
    let path = crate::caps::package_state_dir(vm.active_package_id(), kind);
    std::fs::create_dir_all(&path).map_err(|e| {
        crate::error::RuntimeError::io_err(format!(
            "cannot create package {kind} directory {}: {e}",
            path.display()
        ))
    })?;
    Ok(Value::Text(path.to_string_lossy().into_owned()))
}

fn package_data_dir(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    package_dir(vm, args, "data")
}

fn package_cache_dir(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    package_dir(vm, args, "cache")
}

fn package_temp_dir(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    package_dir(vm, args, "temp")
}

pub(super) fn build_fs_module() -> Shared<ModuleObject> {
    submodule(
        "fs",
        &[
            ("exists", builtin(fs_exists)),
            ("is_file", builtin(fs_is_file)),
            ("is_dir", builtin(fs_is_dir)),
            ("list_dir", builtin(fs_list_dir)),
            ("mkdir", builtin(fs_mkdir)),
            ("mkdir_all", builtin(fs_mkdir_all)),
            ("remove", builtin(fs_remove)),
            ("remove_dir", builtin(fs_remove_dir)),
            ("rename", builtin(fs_rename)),
            ("copy", builtin(fs_copy)),
            ("read_text", builtin(io_read_file)),
            ("write_text", builtin(io_write_file)),
            ("read_bytes", builtin(io_read_bytes)),
            ("write_bytes", builtin(io_write_bytes)),
        ],
    )
}

pub(super) fn fs_exists(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let p = expect_text("exists", args, 0)?;
    Ok(Value::Bool(vm.caps.exists("exists", &p)?))
}

fn fs_is_file(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let p = expect_text("is_file", args, 0)?;
    Ok(Value::Bool(vm.caps.is_file("is_file", &p)?))
}

fn fs_is_dir(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let p = expect_text("is_dir", args, 0)?;
    Ok(Value::Bool(vm.caps.is_dir("is_dir", &p)?))
}

fn fs_list_dir(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let p = expect_text("list_dir", args, 0)?;
    let mut names: Vec<Value> = vm
        .caps
        .read_dir_names("list_dir", &p)?
        .into_iter()
        .map(|name| Value::Text(name.to_string_lossy().into_owned()))
        .collect();
    names.sort_by_key(crate::runtime::value::Value::print_string);
    vm.request_cooperative_yield();
    Ok(Value::List(Shared::new(names)))
}

fn fs_mkdir(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let p = expect_text("mkdir", args, 0)?;
    vm.caps.create_dir("mkdir", &p, false)?;
    Ok(Value::None)
}

fn fs_mkdir_all(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let p = expect_text("mkdir_all", args, 0)?;
    vm.caps.create_dir("mkdir_all", &p, true)?;
    Ok(Value::None)
}

pub(super) fn fs_remove(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let p = expect_text("remove", args, 0)?;
    vm.caps.remove_file("remove", &p)?;
    Ok(Value::None)
}

fn fs_remove_dir(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let p = expect_text("remove_dir", args, 0)?;
    vm.caps.remove_dir_all("remove_dir", &p)?;
    Ok(Value::None)
}

fn fs_rename(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("rename", args, 2)?;
    let from = expect_text("rename", args, 0)?;
    let to = expect_text("rename", args, 1)?;
    vm.caps.rename("rename", &from, &to)?;
    Ok(Value::None)
}

fn fs_copy(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("copy", args, 2)?;
    let from = expect_text("copy", args, 0)?;
    let to = expect_text("copy", args, 1)?;
    vm.caps.copy("copy", &from, &to)?;
    Ok(Value::None)
}
