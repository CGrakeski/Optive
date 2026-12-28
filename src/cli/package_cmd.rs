//! 包与依赖相关的 CLI 子命令：`update`、`add`、`search`、`remove`、`cache`、`deps`、`change`。
//!
//! 本模块负责解析各子命令自己的参数并输出状态；真正的依赖解析、清单修改和
//! 缓存操作分别在 `cli::commands`、`cli::resolve`、`cli::doctor` 中实现。

use std::process;

use super::color;
use super::commands::{self, AddOptions};
use super::doctor;
use super::error::usage;
use super::manifest;
use super::registry;
use super::resolve;
use super::status::{print_ensure_report, print_project_header};

pub(crate) fn cmd_update(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut dry_run = false;
    let mut verbose = false;
    let mut only: Option<String> = None;
    for a in args {
        match a.as_str() {
            "--dry-run" => dry_run = true,
            "-v" | "--verbose" => verbose = true,
            s if !s.starts_with('-') => {
                if only.is_some() {
                    return Err(usage("usage: Optive update [name] [--dry-run] [-v]"));
                }
                only = Some(s.to_string());
            }
            other => return Err(usage(format!("unknown update flag: {other}"))),
        }
    }
    let project = manifest::find_project(None)?;
    print_project_header(&project);
    if let Some(name) = &only
        && !project.manifest.dependencies.contains_key(name)
    {
        return Err(format!("dependency `{name}` not found in Optive.toml").into());
    }
    if dry_run {
        let lines = resolve::dry_run_summary(&project, verbose)?;
        for line in lines {
            println!("{line}");
        }
        return Ok(());
    }
    let ensured = super::deps::ensure_for_update(
        &project,
        only.as_deref(),
        &optive::caps::Capabilities::full(),
    )?;
    print_ensure_report(&ensured);
    if ensured.wrote_lock {
        color::status_line("Wrote Optive.lock");
    }
    Ok(())
}

pub(crate) fn cmd_add(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut target = None;
    let mut name = None;
    let mut branch = None;
    let mut tag = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--name" => {
                i += 1;
                name = Some(
                    args.get(i)
                        .ok_or_else(|| usage("--name requires a value"))?
                        .clone(),
                );
            }
            "--branch" => {
                i += 1;
                branch = Some(
                    args.get(i)
                        .ok_or_else(|| usage("--branch requires a value"))?
                        .clone(),
                );
            }
            "--tag" => {
                i += 1;
                tag = Some(
                    args.get(i)
                        .ok_or_else(|| usage("--tag requires a value"))?
                        .clone(),
                );
            }
            s if !s.starts_with('-') => {
                if target.is_some() {
                    return Err(usage(
                        "usage: Optive add <git-url|pack[@version]> [--name N] [--branch B|--tag T]",
                    ));
                }
                target = Some(s.to_string());
            }
            other => return Err(usage(format!("unknown add flag: {other}"))),
        }
        i += 1;
    }
    let target = target.ok_or_else(|| {
        usage("usage: Optive add <git-url|pack[@version]> [--name N] [--branch B|--tag T]")
    })?;
    let project = manifest::find_project(None)?;
    let msg = commands::add_dependency(
        &project,
        AddOptions {
            target,
            name,
            branch,
            tag,
        },
    )?;
    color::status_line(&msg);
    Ok(())
}

pub(crate) fn cmd_search(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut query: Option<&str> = None;
    for arg in args {
        if arg.starts_with('-') {
            return Err(usage(format!("unknown search option: {arg}")));
        }
        if query.is_some() {
            return Err(usage("usage: Optive search [query]"));
        }
        query = Some(arg.as_str());
    }
    let hits = registry::search_packs(query)?;
    const SOFT_LIMIT: usize = 200;
    if hits.is_empty() {
        if let Some(q) = query {
            println!("(no packs matching `{q}`)");
        } else {
            println!("(index is empty)");
        }
        return Ok(());
    }
    let show = hits.len().min(SOFT_LIMIT);
    let name_width = hits[..show].iter().map(|(n, _)| n.len()).max().unwrap_or(0);
    for (name, url) in hits.iter().take(show) {
        println!("{name:<name_width$}  {url}");
    }
    if hits.len() > SOFT_LIMIT {
        eprintln!(
            "... {} more; narrow with a query (e.g. Optive search foo)",
            hits.len() - SOFT_LIMIT
        );
    }
    Ok(())
}

pub(crate) fn cmd_remove(name: &str) -> Result<(), Box<dyn std::error::Error>> {
    let project = manifest::find_project(None)?;
    let msg = commands::remove_dependency(&project, name)?;
    color::status_line(&msg);
    Ok(())
}

pub(crate) fn cmd_cache(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    match args.first().map(String::as_str) {
        Some("gc") => {
            let mut dry = false;
            for arg in &args[1..] {
                match arg.as_str() {
                    "--dry-run" => dry = true,
                    other => return Err(usage(format!("unknown cache gc option: {other}"))),
                }
            }
            doctor::cache_gc(dry)?;
            Ok(())
        }
        Some(other) if other.starts_with('-') => {
            Err(usage(format!("unknown cache option: {other}")))
        }
        _ => Err(usage("usage: Optive cache gc [--dry-run]")),
    }
}

fn parse_deps_verbose(args: &[String], command: &str) -> Result<bool, Box<dyn std::error::Error>> {
    let mut verbose = false;
    for arg in args {
        match arg.as_str() {
            "-v" | "--verbose" => verbose = true,
            other => {
                return Err(usage(format!(
                    "unknown option for `Optive {command}`: {other}"
                )));
            }
        }
    }
    Ok(verbose)
}

pub(crate) fn cmd_deps(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    match args.first().map(String::as_str) {
        None => doctor::list_deps(false),
        Some("-v" | "--verbose") => {
            if args.len() != 1 {
                return Err(usage("usage: Optive deps [-v]"));
            }
            doctor::list_deps(true)
        }
        Some("list") => {
            let verbose = parse_deps_verbose(&args[1..], "deps list")?;
            doctor::list_deps(verbose)
        }
        Some("doctor") => {
            let verbose = parse_deps_verbose(&args[1..], "deps doctor")?;
            let code = doctor::doctor(verbose)?;
            if code != 0 {
                process::exit(code);
            }
            Ok(())
        }
        Some(other) if other.starts_with('-') => {
            Err(usage(format!("unknown deps option: {other}")))
        }
        _ => Err(usage(
            "usage: Optive deps [-v] | Optive deps list [-v] | Optive deps doctor [-v]",
        )),
    }
}

pub(crate) fn cmd_change(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut only = None;
    for arg in args {
        if arg.starts_with('-') {
            return Err(usage(format!("unknown change option: {arg}")));
        }
        if only.is_some() {
            return Err(usage("usage: Optive change track_latest=true|false"));
        }
        only = Some(arg.as_str());
    }
    let spec = only.ok_or_else(|| usage("usage: Optive change track_latest=true|false"))?;
    if let Some(rest) = spec.strip_prefix("track_latest=") {
        let value = match rest {
            "true" | "1" | "yes" => true,
            "false" | "0" | "no" => false,
            other => {
                return Err(usage(format!("invalid track_latest value: {other}")));
            }
        };
        let project = manifest::find_project(None)?;
        let msg = commands::set_track_latest(&project, value)?;
        color::status_line(&msg);
        Ok(())
    } else {
        Err(usage("usage: Optive change track_latest=true|false"))
    }
}
