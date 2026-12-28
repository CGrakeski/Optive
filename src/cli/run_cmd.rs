//! 项目/脚本执行入口：`run`、`up`、项目 REPL、脚本与 `-c` 代码执行、Bundle 运行。
//!
//! 这里负责执行前的能力配置与 VM 启动；入口路径与 `--` 参数拆分留在 `main.rs`
//! 的命令行解析层，依赖与包管理留在 `cli::commands`。

use std::env;
use std::path::Path;
use std::process;

use optive::caps::Capabilities;
use optive::run_source_in_vm;
use optive::vm::Vm;

use super::color;
use super::debug_cmd::inject_dep_map;
use super::deps;
use super::manifest;
use super::repl::repl_with_project;
use super::resolve::EnsureResult;
use super::status::{print_ensure_report, print_project_header};

pub(crate) fn cmd_run(
    path: Option<&Path>,
    caps: Capabilities,
    script_args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(bundle_path) = path.filter(|candidate| optive::bundle::is_bundle_path(candidate)) {
        return cmd_run_bundle(bundle_path, caps, script_args);
    }
    let project = manifest::find_project(path)?;
    print_project_header(&project);
    let ensured = deps::ensure_for_run(&project, &caps)?;
    print_ensure_report(&ensured);
    run_project_entry(&project, &ensured, caps, script_args)
}

pub(crate) fn cmd_repl_project(
    path: Option<&Path>,
    mut caps: Capabilities,
) -> Result<(), Box<dyn std::error::Error>> {
    let project = manifest::find_project(path)?;
    print_project_header(&project);
    let ensured = deps::ensure_for_run(&project, &caps)?;
    print_ensure_report(&ensured);
    enter_project(&project, &ensured, &mut caps)?;
    color::status_line("Starting project REPL");
    repl_with_project(caps, Some((project.root, ensured)));
    Ok(())
}

fn cmd_run_bundle(
    path: &Path,
    caps: Capabilities,
    script_args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    let size = std::fs::metadata(path)?.len();
    if size > optive::bundle::MAX_BUNDLE_FILE as u64 {
        return Err(format!(
            "bundle exceeds maximum size ({} bytes)",
            optive::bundle::MAX_BUNDLE_FILE
        )
        .into());
    }
    let bytes =
        std::fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    cmd_run_bundle_bytes(&bytes, caps, script_args)
}

pub(crate) fn cmd_run_bundle_bytes(
    bytes: &[u8],
    caps: Capabilities,
    script_args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    let image = optive::bundle::BundleImage::decode(bytes)?;
    image.validate()?;
    let entry = image
        .get(&image.entry_package, &image.entry_module)
        .ok_or_else(|| {
            format!(
                "bundle entry {}:{} is missing",
                image.entry_package, image.entry_module
            )
        })?;
    let compiled = optive::bc_cache::decode_program(&entry.bytecode)
        .map_err(|error| format!("bundle entry bytecode is unreadable: {error}"))?;
    let entry_display = format!("bundle:{}:{}", image.entry_package, image.entry_module);
    color::status_line(&format!("Running {entry_display}"));
    let mut vm = Vm::new();
    vm.install_caps(caps);
    vm.argv_override = Some(build_script_argv(&entry_display, script_args));
    vm.current_package_id = image.entry_package.clone();
    vm.source_file = entry_display.clone();
    vm.bundle = Some(std::sync::Arc::new(image));
    vm.load_program(compiled)?;
    vm.run().map_err(|error| error.to_string())?;
    Ok(())
}

pub(crate) fn cmd_up(
    path: Option<&Path>,
    caps: Capabilities,
    script_args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    let project = manifest::find_project(path)?;
    print_project_header(&project);
    color::status_line("Updating dependencies…");
    let ensured = deps::ensure_for_update(&project, None, &caps)?;
    print_ensure_report(&ensured);
    run_project_entry(&project, &ensured, caps, script_args)
}

/// 进入项目根、配置依赖文件访问范围、解析入口并执行。
fn run_project_entry(
    project: &manifest::Project,
    ensured: &EnsureResult,
    mut caps: Capabilities,
    script_args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    enter_project(project, ensured, &mut caps)?;
    let entry = project.entry_path_with_caps(&caps)?;
    let entry_display = entry
        .strip_prefix(&project.root)
        .unwrap_or(&entry)
        .display()
        .to_string();
    color::status_line(&format!("Running {entry_display}"));
    run_script_path_with_deps(
        &entry,
        &project.root,
        ensured,
        caps,
        Some(build_script_argv(&entry_display, script_args)),
    )?;
    Ok(())
}

/// 切换到项目根并允许访问项目目录及其依赖包。
fn enter_project(
    project: &manifest::Project,
    ensured: &EnsureResult,
    caps: &mut Capabilities,
) -> Result<(), Box<dyn std::error::Error>> {
    env::set_current_dir(&project.root)?;
    caps.configure_project_fs(
        &project.root,
        ensured.dep_map.values().map(|binding| binding.path.clone()),
    );
    Ok(())
}

fn build_script_argv(entry_display: &str, script_args: &[String]) -> Vec<String> {
    let exe = env::args().next().unwrap_or_else(|| "Optive".to_string());
    let mut argv = Vec::with_capacity(2 + script_args.len());
    argv.push(exe);
    argv.push(entry_display.to_string());
    argv.extend(script_args.iter().cloned());
    argv
}

fn run_script_path_with_deps(
    path: &Path,
    project_root: &Path,
    ensured: &EnsureResult,
    mut caps: Capabilities,
    argv_override: Option<Vec<String>>,
) -> Result<(), Box<dyn std::error::Error>> {
    caps.configure_project_fs(
        project_root,
        ensured.dep_map.values().map(|binding| binding.path.clone()),
    );
    let source = caps
        .read_to_string("script entry", path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let file = path.to_string_lossy().to_string();
    run_in_vm(&source, &file, caps, argv_override, false, |vm| {
        inject_dep_map(vm, ensured, project_root);
    })
}

pub(crate) fn run_script_file(path: &str, caps: Capabilities, script_args: &[String]) {
    if let Err(e) = run_script_path(Path::new(path), caps, script_args) {
        color::eprint_error(e.to_string());
        process::exit(1);
    }
}

fn run_script_path(
    path: &Path,
    caps: Capabilities,
    script_args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    let source = caps
        .read_to_string("script entry", path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let file = path.to_string_lossy().to_string();
    run_in_vm(
        &source,
        &file,
        caps,
        Some(build_script_argv(&file, script_args)),
        false,
        |_| {},
    )
}

pub(crate) fn run_inline_source(
    source: &str,
    caps: Capabilities,
    script_args: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    run_in_vm(
        source,
        "<string>",
        caps,
        Some(build_script_argv("<string>", script_args)),
        true,
        |_| {},
    )
}

/// 公共 VM 执行入口：创建 VM、设置能力、运行源码。
/// `print_result` 仅给 `-c`：脚本 / `run` 的 stdout 只应由 `print()` 写入。
fn run_in_vm(
    source: &str,
    file: &str,
    caps: Capabilities,
    argv_override: Option<Vec<String>>,
    print_result: bool,
    setup: impl FnOnce(&mut Vm),
) -> Result<(), Box<dyn std::error::Error>> {
    let mut vm = Vm::new();
    vm.install_caps(caps);
    vm.argv_override = argv_override;
    setup(&mut vm);
    match run_source_in_vm(&mut vm, source, file) {
        Ok(v) => {
            if print_result && !matches!(v, optive::value::Value::None) {
                println!("{}", v.display_string());
            }
            Ok(())
        }
        Err(e) => Err(e.to_string().into()),
    }
}
