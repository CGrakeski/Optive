//! `Optive build` 的参数解析与构建配置。
//!
//! 将命令行语法（选项名、`--jobs` 校验、目标规格）与构建图/产物写入逻辑分开，
//! 便于单独测试，也让 `build_cmd` 专注模块图、缓存与输出。

use std::path::PathBuf;
use std::thread;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Emit {
    #[default]
    All,
    Bytecode,
    Interface,
}

impl Emit {
    pub(super) fn parse(value: &str) -> Result<Self, String> {
        match value {
            "all" => Ok(Self::All),
            "bytecode" => Ok(Self::Bytecode),
            "interface" => Ok(Self::Interface),
            _ => Err("--emit must be `bytecode`, `interface`, or `all`".into()),
        }
    }

    pub(super) fn write_bytecode(self) -> bool {
        matches!(self, Self::All | Self::Bytecode)
    }

    pub(super) fn write_interface(self) -> bool {
        matches!(self, Self::All | Self::Interface)
    }
}

pub(super) struct BuildOptions {
    pub(super) explain: bool,
    pub(super) clean: bool,
    pub(super) bundle: bool,
    pub(super) all_modules: bool,
    pub(super) emit: Emit,
    pub(super) jobs: usize,
    pub(super) executable: bool,
    pub(super) target: Option<TargetSpec>,
    pub(super) output: Option<PathBuf>,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            explain: false,
            clean: false,
            bundle: false,
            all_modules: false,
            emit: Emit::default(),
            jobs: default_jobs(),
            executable: false,
            target: None,
            output: None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum TargetSpec {
    Triple {
        raw: String,
        components: Vec<String>,
    },
    Json(PathBuf),
}

impl TargetSpec {
    pub(super) fn parse(value: &str) -> Result<Self, String> {
        let value = value.trim();
        if value.is_empty() {
            return Err("--target cannot be empty".into());
        }
        let path = PathBuf::from(value);
        if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
        {
            return Ok(Self::Json(path));
        }
        let components: Vec<_> = value.split('-').map(str::to_string).collect();
        if components.len() < 2 || components.iter().any(String::is_empty) {
            return Err(
                "--target must be a hyphen-separated target or a .json target specification".into(),
            );
        }
        Ok(Self::Triple {
            raw: value.to_string(),
            components,
        })
    }

    pub(super) fn cargo_arg(&self) -> String {
        match self {
            Self::Triple { raw, .. } => raw.clone(),
            Self::Json(path) => path.to_string_lossy().into_owned(),
        }
    }
}

pub(super) fn parse_options(args: &[String]) -> Result<(BuildOptions, Option<PathBuf>), String> {
    let mut opts = BuildOptions::default();
    let mut path = None;
    let mut i = 0;
    while i < args.len() {
        if let Some((name, inline)) = super::caps::split_long_option(args[i].as_str()) {
            if name == "--jobs" {
                let (value, next) = super::caps::take_long_option_value(args, i, inline, "--jobs")?;
                opts.jobs = super::caps::parse_positive_usize("--jobs", value)?;
                i = next;
                continue;
            }
        }
        match args[i].as_str() {
            "--explain" => opts.explain = true,
            "--clean" => opts.clean = true,
            "--bundle" => opts.bundle = true,
            "--exe" => opts.executable = true,
            "--all-modules" => opts.all_modules = true,
            "--emit" => {
                i += 1;
                opts.emit = Emit::parse(args.get(i).ok_or("--emit requires a value")?)?;
            }
            "--target" => {
                i += 1;
                opts.target = Some(TargetSpec::parse(
                    args.get(i).ok_or("--target requires a value")?,
                )?);
            }
            "--output" => {
                i += 1;
                opts.output = Some(PathBuf::from(
                    args.get(i).ok_or("--output requires a value")?,
                ));
            }
            value if value.starts_with("--emit=") => {
                opts.emit = Emit::parse(value.trim_start_matches("--emit="))?;
            }
            value if value.starts_with("--target=") => {
                opts.target = Some(TargetSpec::parse(value.trim_start_matches("--target="))?);
            }
            value if value.starts_with("--output=") => {
                opts.output = Some(PathBuf::from(value.trim_start_matches("--output=")));
            }
            value if value.starts_with('-') => {
                return Err(format!("unknown build option: {value}"))
            }
            value if path.is_none() => path = Some(PathBuf::from(value)),
            _ => return Err("build accepts at most one project path".into()),
        }
        i += 1;
    }
    Ok((opts, path))
}

fn default_jobs() -> usize {
    thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
}

#[cfg(test)]
mod target_tests {
    use super::*;

    #[test]
    fn triple_keeps_every_hyphen_component() {
        let target = TargetSpec::parse("armv7-unknown-linux-gnueabihf").unwrap();
        assert_eq!(
            target,
            TargetSpec::Triple {
                raw: "armv7-unknown-linux-gnueabihf".into(),
                components: ["armv7", "unknown", "linux", "gnueabihf"]
                    .map(str::to_string)
                    .to_vec(),
            }
        );
        assert_eq!(target.cargo_arg(), "armv7-unknown-linux-gnueabihf");
    }

    #[test]
    fn target_accepts_variable_component_count_and_json() {
        assert!(matches!(
            TargetSpec::parse("wasm32-wasip1").unwrap(),
            TargetSpec::Triple { components, .. } if components.len() == 2
        ));
        assert!(matches!(
            TargetSpec::parse("targets/custom-platform.json").unwrap(),
            TargetSpec::Json(_)
        ));
        assert!(TargetSpec::parse("not-a--target").is_err());
    }
}

#[cfg(test)]
mod jobs_tests {
    use super::*;

    #[test]
    fn jobs_accepts_space_and_equals_forms() {
        for args in [
            vec!["--jobs".to_string(), "4".to_string()],
            vec!["--jobs=4".to_string()],
        ] {
            let (opts, path) = parse_options(&args).unwrap();
            assert_eq!(opts.jobs, 4, "args={args:?}");
            assert!(path.is_none());
        }
    }

    #[test]
    fn jobs_errors_are_uniform() {
        fn jobs_err(args: &[String]) -> String {
            match parse_options(args) {
                Ok(_) => panic!("expected jobs error for {args:?}"),
                Err(err) => err,
            }
        }
        assert_eq!(jobs_err(&["--jobs".into()]), "--jobs requires a value");
        assert_eq!(
            jobs_err(&["--jobs".into(), "--clean".into()]),
            "--jobs requires a value"
        );
        assert_eq!(jobs_err(&["--jobs=0".into()]), "--jobs must be at least 1");
        assert_eq!(
            jobs_err(&["--jobs".into(), "0".into()]),
            "--jobs must be at least 1"
        );
        assert_eq!(
            jobs_err(&["--jobs=abc".into()]),
            "--jobs must be a positive integer"
        );
        assert_eq!(
            jobs_err(&["--jobs".into(), "abc".into()]),
            "--jobs must be a positive integer"
        );
    }
}
