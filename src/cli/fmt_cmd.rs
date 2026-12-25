//! `Optive fmt [path] [--check] [-o|--out]`：文件或整个项目。

use std::fs;
use std::path::{Path, PathBuf};

use optive::diagnostics;
use optive::fmt::format_source;

use super::check;
use super::error::usage;
use super::manifest;

pub fn cmd_fmt(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let mut out_only = false;
    let mut check_only = false;
    let mut path: Option<&str> = None;
    for a in args {
        match a.as_str() {
            "-o" | "--out" => out_only = true,
            "--check" => check_only = true,
            s if s.starts_with('-') => return Err(usage(format!("unknown fmt flag: {s}"))),
            s => {
                if path.is_some() {
                    return Err(usage("usage: Optive fmt [path] [--check] [-o|--out]"));
                }
                path = Some(s);
            }
        }
    }
    if out_only && check_only {
        return Err(usage("--check and --out cannot be combined"));
    }
    let files = collect_fmt_targets(path)?;
    if files.is_empty() {
        return Err("no .tive files to format".into());
    }
    if out_only && files.len() != 1 {
        return Err(usage("--out requires a single file"));
    }
    let mut dirty = 0usize;
    for file in &files {
        let display = file.display().to_string().replace('\\', "/");
        let source = fs::read_to_string(file)?;
        let formatted = format_source(&source)
            .map_err(|e| diagnostics::format_parse_error(&source, &display, &e))?;
        if formatted == source {
            if out_only {
                print!("{formatted}");
            }
            continue;
        }
        dirty += 1;
        if check_only {
            eprintln!("would reformat {display}");
            continue;
        }
        if out_only {
            print!("{formatted}");
        } else {
            fs::write(file, formatted)?;
        }
    }
    if check_only && dirty > 0 {
        return Err(format!("{dirty} file(s) need formatting").into());
    }
    if !out_only && !check_only {
        println!("formatted {} file(s); {dirty} changed", files.len());
    }
    Ok(())
}

fn collect_fmt_targets(path: Option<&str>) -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    match path {
        Some(p) => {
            let p = Path::new(p);
            if p.is_file() {
                Ok(vec![p.to_path_buf()])
            } else if p.is_dir() {
                let project = manifest::find_project(Some(p))?;
                Ok(check::project_tive_files(&project.root))
            } else {
                Err(format!("not a file or directory: {}", p.display()).into())
            }
        }
        None => {
            let project = manifest::find_project(None)?;
            Ok(check::project_tive_files(&project.root))
        }
    }
}
