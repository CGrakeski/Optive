//! `std.format`：字符串格式化。

use crate::shared::Shared;
use crate::value::{ModuleObject, Value};
use crate::vm::Vm;
use crate::Result;

use super::{
    builtin, expect_int, expect_num_f64, expect_text, submodule, value_to_list,
    DEFAULT_NUM_PRECISION,
};

pub(super) fn build_format_module() -> Shared<ModuleObject> {
    submodule(
        "format",
        &[
            ("format", builtin(format_format)),
            ("join", builtin(format_join)),
            ("format_num", builtin(format_format_num)),
            ("pad", builtin(format_pad)),
            ("indent", builtin(format_indent)),
        ],
    )
}

pub(super) fn format_format(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.is_empty() {
        return Err(crate::error::RuntimeError::type_err(
            "format requires at least 1 argument",
        ));
    }
    let tmpl = expect_text("format", args, 0)?;
    let values = &args[1..];
    // 模板扫描与 `{…:spec}` 渲染复用 runtime 的实现，避免在 stdlib 里再维护一套花括号状态机。
    let pieces = crate::runtime::format_spec::scan_template(&tmpl)
        .map_err(|e| crate::error::RuntimeError::value_err(format!("format: {}", e.message())))?;
    let mut result = String::new();
    let mut auto_idx = 0usize;
    for piece in pieces {
        match piece {
            crate::runtime::format_spec::TemplatePiece::Text(text) => result.push_str(&text),
            crate::runtime::format_spec::TemplatePiece::Field(body) => {
                let (field, spec) = match crate::frontend::string_literals::split_format_spec(body)
                {
                    // Reuse the f-string field/spec splitter so nested quotes and
                    // brackets behave the same in both formatting paths.
                    Some((field, spec)) => (field, Some(spec.trim())),
                    None => (body, None),
                };
                let idx = if field.is_empty() {
                    let n = auto_idx;
                    auto_idx += 1;
                    n
                } else {
                    field.parse::<usize>().map_err(|_| {
                        crate::error::RuntimeError::value_err(format!(
                            "format: invalid field {{{field}}}"
                        ))
                    })?
                };
                let v = values.get(idx).ok_or_else(|| {
                    crate::error::RuntimeError::value_err(format!(
                        "format: missing argument {{{idx}}}"
                    ))
                })?;
                match spec {
                    Some(spec) => result.push_str(
                        &crate::runtime::format_spec::format_value_with_spec(v, spec)?,
                    ),
                    None => result.push_str(&v.print_string()),
                }
            }
        }
    }
    Ok(Value::Text(result))
}

pub(super) fn format_join(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    super::expect_arity("join", args, 2)?;
    let sep = expect_text("join", args, 0)?;
    if let Value::List(items) = &args[1] {
        let items = items.borrow();
        let estimated = items
            .iter()
            .map(|item| match item {
                Value::Text(text) => text.len(),
                _ => 0,
            })
            .sum::<usize>()
            .saturating_add(sep.len().saturating_mul(items.len().saturating_sub(1)));
        let mut output = String::with_capacity(estimated);
        for (index, item) in items.iter().enumerate() {
            if index != 0 {
                output.push_str(&sep);
            }
            match item {
                Value::Text(text) => output.push_str(text),
                other => output.push_str(&other.print_string()),
            }
        }
        return Ok(Value::Text(output));
    }
    let items = value_to_list(&args[1])?;
    let mut output = String::new();
    for (index, item) in items.iter().enumerate() {
        if index != 0 {
            output.push_str(&sep);
        }
        output.push_str(&item.print_string());
    }
    Ok(Value::Text(output))
}

pub(super) fn format_format_num(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.is_empty() || args.len() > 2 {
        return Err(crate::error::RuntimeError::type_err(
            "format_num requires 1 or 2 arguments (n[, prec])",
        ));
    }
    let x = expect_num_f64("format_num", args, 0)?;
    let prec = if args.len() == 2 {
        expect_int("format_num", args, 1)?.max(0) as usize
    } else {
        DEFAULT_NUM_PRECISION
    };
    Ok(Value::Text(format!("{x:.prec$}")))
}

pub(super) fn format_pad(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() < 2 || args.len() > 3 {
        return Err(crate::error::RuntimeError::type_err(
            "pad requires 2 or 3 arguments (s, width[, fill])",
        ));
    }
    let s = expect_text("pad", args, 0)?;
    let width = expect_int("pad", args, 1)?.max(0) as usize;
    let fill = if args.len() == 3 {
        let f = expect_text("pad", args, 2)?;
        f.chars().next().unwrap_or(' ')
    } else {
        ' '
    };
    if s.chars().count() >= width {
        return Ok(Value::Text(s));
    }
    let pad_len = width - s.chars().count();
    let mut out = String::with_capacity(width);
    for _ in 0..pad_len {
        out.push(fill);
    }
    out.push_str(&s);
    Ok(Value::Text(out))
}

pub(super) fn format_indent(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 2 {
        return Err(crate::error::RuntimeError::type_err(
            "indent requires 2 arguments (text, n)",
        ));
    }
    let text = expect_text("indent", args, 0)?;
    let n = expect_int("indent", args, 1)?.max(0) as usize;
    let pad = " ".repeat(n);
    let trailing_nl = text.ends_with('\n');
    let out: Vec<String> = text
        .lines()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("{pad}{line}")
            }
        })
        .collect();
    let mut joined = out.join("\n");
    if trailing_nl {
        joined.push('\n');
    }
    Ok(Value::Text(joined))
}
