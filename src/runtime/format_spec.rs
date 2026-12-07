//! f-string 格式说明符引擎：`{expr:spec}`。
//!
//! 支持的 spec 语法（Python format spec 子集）：
//! `[[fill]align][sign][0][,][width][.precision][type]`
//! - align：`<` `>` `^`；fill 为任意字符（含 `0`）
//! - sign：`+`（正数显式加号）
//! - `,`：千位分组（整数）
//! - type：`d`（十进制整数）、`f`（定点）、`e`（科学计数）、`g`（通用）、
//!   `x/X/o/b`（进制）、`s`（文本）；缺省时数值/文本按 `str()` 行为输出。

use num_bigint::BigInt;

use crate::error::RuntimeError;
use crate::value::{Num, Value};
use crate::vm::Vm;
use crate::Result;

#[derive(Clone, Copy, PartialEq)]
enum Align {
    Left,
    Right,
    Center,
}

struct Spec {
    fill: char,
    align: Align,
    plus_sign: bool,
    zero_pad: bool,
    group: bool,
    width: Option<usize>,
    precision: Option<usize>,
    ty: Option<char>,
}

fn spec_err(spec: &str, detail: &str) -> RuntimeError {
    RuntimeError::value_err(format!("invalid format spec '{spec}': {detail}"))
}

/// 模板片段：普通文本（无转义时借用原串），或 `{...}` 占位符。
pub(crate) enum TemplatePiece<'a> {
    Text(std::borrow::Cow<'a, str>),
    Field(&'a str),
}

/// 扫描 `{}` 模板：处理 `{{`/`}}` 转义、引号与嵌套花括号，返回文本/占位符序列。
///
/// `stdlib.format` 与 f-string 属于同一类「花括号模板」文本；把扫描集中在这里，
/// 调用方只需解释占位符 body（字段名、索引、`:spec`），不再各自维护状态机。
/// 无转义的文本段直接借用输入，避免为每段分配 `String`。
pub(crate) fn scan_template(src: &str) -> Result<Vec<TemplatePiece<'_>>> {
    let mut pieces = Vec::new();
    let mut text_start = 0usize;
    let mut text_buf: Option<String> = None;
    let len = src.len();
    let mut i = 0usize;
    while i < len {
        let ch = src[i..].chars().next().expect("index at char boundary");
        match ch {
            '{' => {
                if src[i + 1..].starts_with('{') {
                    if text_buf.is_none() {
                        text_buf = Some(src[text_start..i].to_string());
                    } else if let Some(buf) = text_buf.as_mut() {
                        buf.push_str(&src[text_start..i]);
                    }
                    if let Some(buf) = text_buf.as_mut() {
                        buf.push('{');
                    }
                    i += 2;
                    text_start = i;
                    continue;
                }
                let body_start = i + 1;
                let mut j = body_start;
                let mut depth = 0usize;
                let mut quote: Option<char> = None;
                let mut escaped = false;
                let mut close = None;
                while j < len {
                    let inner = src[j..].chars().next().expect("index at char boundary");
                    if let Some(q) = quote {
                        if escaped {
                            escaped = false;
                        } else if inner == '\\' {
                            escaped = true;
                        } else if inner == q {
                            quote = None;
                        }
                        j += inner.len_utf8();
                        continue;
                    }
                    match inner {
                        '"' | '\'' => quote = Some(inner),
                        '{' => depth += 1,
                        '}' => {
                            if depth == 0 {
                                close = Some(j);
                                break;
                            }
                            depth -= 1;
                        }
                        _ => {}
                    }
                    j += inner.len_utf8();
                }
                let Some(close) = close else {
                    return Err(RuntimeError::value_err("unmatched '{'"));
                };
                if let Some(mut buf) = text_buf.take() {
                    buf.push_str(&src[text_start..i]);
                    pieces.push(TemplatePiece::Text(std::borrow::Cow::Owned(buf)));
                } else if i > text_start {
                    pieces.push(TemplatePiece::Text(std::borrow::Cow::Borrowed(
                        &src[text_start..i],
                    )));
                }
                pieces.push(TemplatePiece::Field(&src[body_start..close]));
                i = close + 1;
                text_start = i;
            }
            '}' => {
                if src[i + 1..].starts_with('}') {
                    if text_buf.is_none() {
                        text_buf = Some(src[text_start..i].to_string());
                    } else if let Some(buf) = text_buf.as_mut() {
                        buf.push_str(&src[text_start..i]);
                    }
                    if let Some(buf) = text_buf.as_mut() {
                        buf.push('}');
                    }
                    i += 2;
                    text_start = i;
                } else {
                    return Err(RuntimeError::value_err("unmatched '}'"));
                }
            }
            _ => {
                i += ch.len_utf8();
            }
        }
    }
    if let Some(mut buf) = text_buf.take() {
        buf.push_str(&src[text_start..]);
        pieces.push(TemplatePiece::Text(std::borrow::Cow::Owned(buf)));
    } else if text_start < len {
        pieces.push(TemplatePiece::Text(std::borrow::Cow::Borrowed(
            &src[text_start..],
        )));
    }
    Ok(pieces)
}

fn parse_spec(spec: &str) -> Result<Spec> {
    let mut s = Spec {
        fill: ' ',
        align: Align::Right,
        plus_sign: false,
        zero_pad: false,
        group: false,
        width: None,
        precision: None,
        ty: None,
    };
    let chars: Vec<char> = spec.chars().collect();
    let mut i = 0usize;
    let n = chars.len();

    // fill + align：第二个字符是对齐符时，第一个字符是填充符。
    if n >= 2 && matches!(chars[1], '<' | '>' | '^') {
        s.fill = chars[0];
        s.align = match chars[1] {
            '<' => Align::Left,
            '>' => Align::Right,
            _ => Align::Center,
        };
        i = 2;
    } else if n >= 1 && matches!(chars[0], '<' | '>' | '^') {
        s.align = match chars[0] {
            '<' => Align::Left,
            '>' => Align::Right,
            _ => Align::Center,
        };
        i = 1;
    }
    // sign
    if i < n && matches!(chars[i], '+' | '-' | ' ') {
        s.plus_sign = chars[i] == '+';
        i += 1;
    }
    // zero pad（仅在显式对齐之外出现时视为 0 填充）
    if i < n && chars[i] == '0' {
        s.zero_pad = true;
        s.fill = '0';
        i += 1;
    }
    // grouping
    if i < n && chars[i] == ',' {
        s.group = true;
        i += 1;
    }
    // width
    let start = i;
    while i < n && chars[i].is_ascii_digit() {
        i += 1;
    }
    if i > start {
        s.width = chars[start..i]
            .iter()
            .collect::<String>()
            .parse::<usize>()
            .ok();
    }
    // precision
    if i < n && chars[i] == '.' {
        i += 1;
        let start = i;
        while i < n && chars[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return Err(spec_err(spec, "'.' must be followed by digits"));
        }
        s.precision = chars[start..i]
            .iter()
            .collect::<String>()
            .parse::<usize>()
            .ok();
    }
    // type
    if i < n {
        if i + 1 != n {
            return Err(spec_err(spec, "trailing characters after type"));
        }
        let t = chars[i];
        if !matches!(t, 'd' | 'f' | 'e' | 'g' | 'x' | 'X' | 'o' | 'b' | 's') {
            return Err(spec_err(spec, &format!("unknown format type '{t}'")));
        }
        s.ty = Some(t);
    }
    Ok(s)
}

/// 取整数值（Small/Int/分母为 1 的有理数），否则 None。
fn as_integer(n: &Num) -> Option<BigInt> {
    if let Some(i) = n.to_i64() {
        return Some(BigInt::from(i));
    }
    if let Num::Int(i) = n {
        return Some(i.as_ref().clone());
    }
    if let Num::Rat(r) = n {
        if r.denom() == &num_traits::One::one() {
            return Some(r.numer().clone());
        }
    }
    None
}

fn group_thousands(digits: &str) -> String {
    let (sign, rest) = if let Some(stripped) = digits.strip_prefix('-') {
        ("-", stripped)
    } else {
        ("", digits)
    };
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    out.push_str(sign);
    let len = rest.len();
    for (idx, ch) in rest.chars().enumerate() {
        if idx > 0 && (len - idx) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// 科学计数法输出成 Python 风格（指数至少两位、带显式符号）。
fn sci_string(x: f64, precision: usize) -> String {
    let raw = format!("{:.*e}", precision, x);
    match raw.split_once('e') {
        Some((mantissa, exp)) => {
            let e: i32 = exp.parse().unwrap_or(0);
            format!("{mantissa}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
        }
        None => raw,
    }
}

fn float_core(x: f64, spec: &Spec, spec_text: &str) -> Result<String> {
    if !x.is_finite() {
        return Err(spec_err(spec_text, "value is not finite"));
    }
    let core = match spec.ty {
        Some('f') => {
            let p = spec.precision.unwrap_or(6);
            format!("{:.*}", p, x)
        }
        Some('e') => sci_string(x, spec.precision.unwrap_or(6)),
        Some('g') => {
            let p = spec.precision.unwrap_or(6).max(1);
            if x == 0.0 {
                "0".to_string()
            } else {
                let exp = x.abs().log10().floor() as i32;
                if (-4..p as i32).contains(&exp) {
                    let decimals = (p as i32 - 1 - exp).max(0) as usize;
                    format!("{:.*}", decimals, x)
                } else {
                    sci_string(x, p - 1)
                }
            }
        }
        _ => unreachable!("float_core called with non-float type"),
    };
    let sign = if x < 0.0 || core.starts_with('-') {
        ""
    } else if spec.plus_sign {
        "+"
    } else {
        ""
    };
    Ok(format!("{sign}{core}"))
}

fn int_core(n: &BigInt, spec: &Spec) -> String {
    let ty = spec.ty.unwrap_or('d');
    match ty {
        'x' => n.to_str_radix(16),
        'X' => n.to_str_radix(16).to_uppercase(),
        'o' => n.to_str_radix(8),
        'b' => n.to_str_radix(2),
        _ => n.to_str_radix(10),
    }
}

pub(crate) fn format_value_with_spec(v: &Value, spec_text: &str) -> Result<String> {
    let spec = parse_spec(spec_text)?;

    // 分类：数值（可加号、可 0 填充、右对齐默认）与其他（左对齐默认）。
    let (core, numeric) = match v {
        Value::Num(n) => {
            let body = match spec.ty {
                Some('d') => {
                    let i = as_integer(n).ok_or_else(|| {
                        spec_err(
                            spec_text,
                            &format!("type 'd' requires an integer, got {}", v.print_string()),
                        )
                    })?;
                    let s = int_core(&i, &spec);
                    if spec.group {
                        group_thousands(&s)
                    } else {
                        s
                    }
                }
                Some(t @ ('x' | 'X' | 'o' | 'b')) => {
                    let i = as_integer(n).ok_or_else(|| {
                        spec_err(
                            spec_text,
                            &format!("type '{t}' requires an integer, got {}", v.print_string()),
                        )
                    })?;
                    int_core(&i, &spec)
                }
                Some('f' | 'e' | 'g') => {
                    let x = n
                        .to_f64_checked()
                        .map_err(|_| spec_err(spec_text, "value out of float range"))?;
                    float_core(x, &spec, spec_text)?
                }
                Some('s') => {
                    return Err(spec_err(
                        spec_text,
                        &format!("type 's' requires text, got num {}", v.print_string()),
                    ));
                }
                Some(other) => unreachable!("validated numeric type '{other}'"),
                // `,` 单独使用时等价于 `,d`（Python 语义），仅对整数生效。
                None if spec.group && as_integer(n).is_some() => {
                    group_thousands(&int_core(&as_integer(n).unwrap(), &spec))
                }
                None => v.print_string(),
            };
            (body, true)
        }
        Value::Text(t) => match spec.ty {
            None | Some('s') => (t.clone(), false),
            Some(other) => {
                return Err(spec_err(
                    spec_text,
                    &format!("type '{other}' not supported for text"),
                ));
            }
        },
        other => match spec.ty {
            None => (other.print_string(), false),
            Some(t) => {
                return Err(spec_err(
                    spec_text,
                    &format!("type '{t}' not supported for {}", other.type_name()),
                ));
            }
        },
    };

    // 符号前缀（仅数值）。
    let (sign, magnitude) = if numeric && spec.plus_sign && !core.starts_with('-') {
        ("+", core.as_str())
    } else if let Some(stripped) = core.strip_prefix('-') {
        ("-", stripped)
    } else {
        ("", core.as_str())
    };

    // 按宽度对齐。
    let Some(width) = spec.width else {
        return Ok(format!("{sign}{magnitude}"));
    };
    let w = sign.chars().count() + magnitude.chars().count();
    if w >= width {
        return Ok(format!("{sign}{magnitude}"));
    }
    let pad = width - w;
    let fill = spec.fill;
    let padded = match (spec.align, numeric && spec.zero_pad && fill == '0') {
        (Align::Left, _) => format!("{sign}{magnitude}{}", fill.to_string().repeat(pad)),
        (Align::Right, false) => format!("{}{sign}{magnitude}", fill.to_string().repeat(pad)),
        (Align::Right, true) => format!("{sign}{}{magnitude}", "0".repeat(pad)),
        (Align::Center, _) => {
            let left = pad / 2;
            let right = pad - left;
            format!(
                "{}{sign}{magnitude}{}",
                fill.to_string().repeat(left),
                fill.to_string().repeat(right)
            )
        }
    };
    Ok(padded)
}

pub(crate) fn builtin_format_spec(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    if args.len() != 2 {
        return Err(RuntimeError::type_err(
            "__format_spec__ requires 2 arguments",
        ));
    }
    let spec = match &args[1] {
        Value::Text(s) => s.clone(),
        other => {
            return Err(RuntimeError::type_err(format!(
                "__format_spec__: spec must be text, got {}",
                other.type_name()
            )));
        }
    };
    Ok(Value::Text(format_value_with_spec(&args[0], &spec)?))
}
