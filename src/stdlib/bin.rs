//! `std.bin`：二进制打包与解包（Python struct 风格格式码）。
//!
//! 格式串支持端序前缀 `<`（小端，默认）、`>`/`=`/`!`（大端），
//! 字段码 `x`（填充）、`b/B`（i8/u8）、`h/H`（i16/u16）、`i/I`（i32/u32）、
//! `q/Q`（i64/u64）、`f/d`（f32/f64）、`Ns`（定长字节段）。
//! 数字前缀表示重复次数（对 `s` 表示字节长度），如 `4H`、`<2I`。

use std::sync::Arc;

use num_traits::ToPrimitive;

use crate::error::RuntimeError;
use crate::shared::Shared;
use crate::value::{ModuleObject, Num, Value};
use crate::vm::Vm;
use crate::Result;

use super::{builtin, expect_arity, expect_bytes, expect_text, float_from_f64, submodule};

/// 单个字段超出的大小上限，防止格式串误写导致巨量分配。
const MAX_FIELD_BYTES: usize = 64 * 1024 * 1024;

pub(crate) fn build_bin_module() -> Shared<ModuleObject> {
    submodule(
        "bin",
        &[
            ("pack", builtin(bin_pack)),
            ("unpack", builtin(bin_unpack)),
            ("calcsize", builtin(bin_calcsize)),
        ],
    )
}

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Pad,
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    F32,
    F64,
    Bytes(usize),
}

impl Field {
    fn size(self) -> usize {
        match self {
            Field::Pad => 1,
            Field::U8 | Field::I8 => 1,
            Field::U16 | Field::I16 => 2,
            Field::U32 | Field::I32 | Field::F32 => 4,
            Field::U64 | Field::I64 | Field::F64 => 8,
            Field::Bytes(n) => n,
        }
    }

    fn tag(self) -> &'static str {
        match self {
            Field::Pad => "x",
            Field::U8 => "B",
            Field::I8 => "b",
            Field::U16 => "H",
            Field::I16 => "h",
            Field::U32 => "I",
            Field::I32 => "i",
            Field::U64 => "Q",
            Field::I64 => "q",
            Field::F32 => "f",
            Field::F64 => "d",
            Field::Bytes(_) => "s",
        }
    }
}

struct Spec {
    little_endian: bool,
    fields: Vec<Field>,
}

fn parse_spec(op: &str, fmt: &str) -> Result<Spec> {
    let mut spec = Spec {
        little_endian: true,
        fields: Vec::new(),
    };
    let mut count: usize = 0;
    let mut have_count = false;
    let mut total = 0usize;
    for ch in fmt.chars() {
        match ch {
            '<' => {
                spec.little_endian = true;
                continue;
            }
            '>' | '=' | '!' => {
                spec.little_endian = false;
                continue;
            }
            '0'..='9' => {
                count = count
                    .checked_mul(10)
                    .and_then(|c| c.checked_add(ch as usize - '0' as usize))
                    .ok_or_else(|| overflow(op))?;
                have_count = true;
                continue;
            }
            _ => {}
        }
        let repeat = if have_count { count } else { 1 };
        count = 0;
        have_count = false;
        match ch {
            'x' => {
                total = total.checked_add(repeat).ok_or_else(|| overflow(op))?;
                if total > MAX_FIELD_BYTES {
                    return Err(overflow(op));
                }
                for _ in 0..repeat {
                    spec.fields.push(Field::Pad);
                }
            }
            'b' | 'B' | 'h' | 'H' | 'i' | 'I' | 'q' | 'Q' | 'f' | 'd' => {
                let field = match ch {
                    'b' => Field::I8,
                    'B' => Field::U8,
                    'h' => Field::I16,
                    'H' => Field::U16,
                    'i' => Field::I32,
                    'I' => Field::U32,
                    'q' => Field::I64,
                    'Q' => Field::U64,
                    'f' => Field::F32,
                    _ => Field::F64,
                };
                total = total
                    .checked_add(
                        field
                            .size()
                            .checked_mul(repeat)
                            .ok_or_else(|| overflow(op))?,
                    )
                    .ok_or_else(|| overflow(op))?;
                if total > MAX_FIELD_BYTES {
                    return Err(overflow(op));
                }
                for _ in 0..repeat {
                    spec.fields.push(field);
                }
            }
            's' => {
                total = total.checked_add(repeat).ok_or_else(|| overflow(op))?;
                if total > MAX_FIELD_BYTES {
                    return Err(overflow(op));
                }
                spec.fields.push(Field::Bytes(repeat));
            }
            _ => {
                return Err(RuntimeError::type_err(format!(
                    "bin.{op}: unsupported format character '{ch}'"
                )));
            }
        }
    }
    Ok(spec)
}

fn overflow(op: &str) -> RuntimeError {
    RuntimeError::value_err(format!("bin.{op}: format size too large"))
}

fn spec_size(spec: &Spec) -> usize {
    spec.fields.iter().map(|f| f.size()).sum()
}

/// 读取整数参数；接受整数值，也接受分母为 1 的有理数（与 int() 一致）。
fn int_of(op: &str, field: Field, v: &Value) -> Result<i64> {
    let err = |detail: String| {
        RuntimeError::type_err(format!(
            "bin.{op}: '{}' requires an integer, {}",
            field.tag(),
            detail
        ))
    };
    match v {
        Value::Num(n) => {
            if let Some(i) = n.to_i64() {
                return Ok(i);
            }
            if let Num::Rat(r) = n {
                if r.denom() == &num_traits::One::one() {
                    if let Some(i) = r.numer().to_i64() {
                        return Ok(i);
                    }
                }
            }
            Err(err(format!("got {}", v.print_string())))
        }
        other => Err(err(format!("got {}", other.type_name()))),
    }
}

/// 读取整数参数并校验字段范围（拒绝静默回绕）。
fn int_in_range(op: &str, field: Field, v: &Value, min: i64, max: i64) -> Result<i64> {
    let i = int_of(op, field, v)?;
    if !(min..=max).contains(&i) {
        return Err(RuntimeError::value_err(format!(
            "bin.{op}: value {} out of range for '{}' ({}..={})",
            i,
            field.tag(),
            min,
            max
        )));
    }
    Ok(i)
}

fn float_of(op: &str, field: Field, v: &Value) -> Result<f64> {
    match v {
        Value::Num(n) => n.to_f64_checked().map_err(|_| {
            RuntimeError::type_err(format!("bin.{op}: '{}' requires a finite num", field.tag()))
        }),
        other => Err(RuntimeError::type_err(format!(
            "bin.{op}: '{}' requires a num, got {}",
            field.tag(),
            other.type_name()
        ))),
    }
}

fn bytes_of(op: &str, v: &Value) -> Result<Vec<u8>> {
    match v {
        Value::Bytes(b) => Ok(b.as_ref().clone()),
        Value::Text(t) => Ok(t.as_bytes().to_vec()),
        other => Err(RuntimeError::type_err(format!(
            "bin.{op}: 's' requires bytes or text, got {}",
            other.type_name()
        ))),
    }
}

fn bin_pack(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let _ = vm;
    if args.is_empty() {
        return Err(RuntimeError::type_err(
            "bin.pack requires at least 1 argument",
        ));
    }
    let fmt = expect_text("bin.pack", args, 0)?;
    let op = "pack";
    let spec = parse_spec(op, &fmt)?;
    let mut values = args[1..].iter();
    let mut consumed = 0usize;
    let mut out: Vec<u8> = Vec::with_capacity(spec_size(&spec));

    for field in &spec.fields {
        match field {
            Field::Pad => out.push(0),
            Field::Bytes(n) => {
                let v = values.next().ok_or_else(|| missing(op, consumed))?;
                consumed += 1;
                let mut data = bytes_of(op, v)?;
                data.truncate(*n);
                data.resize(*n, 0);
                out.extend_from_slice(&data);
            }
            field => {
                let v = values.next().ok_or_else(|| missing(op, consumed))?;
                consumed += 1;
                let le = spec.little_endian;
                let bytes: Vec<u8> = match field {
                    Field::U8 => vec![int_in_range(op, *field, v, 0, u8::MAX as i64)? as u8],
                    Field::I8 => vec![
                        int_in_range(op, *field, v, i8::MIN as i64, i8::MAX as i64)? as i8 as u8
                    ],
                    Field::U16 => (int_in_range(op, *field, v, 0, u16::MAX as i64)? as u16)
                        .to_le_bytes()
                        .to_vec(),
                    Field::I16 => (int_in_range(op, *field, v, i16::MIN as i64, i16::MAX as i64)?
                        as i16)
                        .to_le_bytes()
                        .to_vec(),
                    Field::U32 => (int_in_range(op, *field, v, 0, u32::MAX as i64)? as u32)
                        .to_le_bytes()
                        .to_vec(),
                    Field::I32 => (int_in_range(op, *field, v, i32::MIN as i64, i32::MAX as i64)?
                        as i32)
                        .to_le_bytes()
                        .to_vec(),
                    Field::U64 => (int_in_range(op, *field, v, 0, i64::MAX)? as u64)
                        .to_le_bytes()
                        .to_vec(),
                    Field::I64 => int_in_range(op, *field, v, i64::MIN, i64::MAX)?
                        .to_le_bytes()
                        .to_vec(),
                    Field::F32 => (float_of(op, *field, v)? as f32).to_le_bytes().to_vec(),
                    Field::F64 => float_of(op, *field, v)?.to_le_bytes().to_vec(),
                    _ => unreachable!("handled above"),
                };
                if !le {
                    out.extend(bytes.iter().rev());
                } else {
                    out.extend(bytes);
                }
            }
        }
    }
    let extra = args.len() - 1 - consumed;
    if extra > 0 {
        return Err(RuntimeError::type_err(format!(
            "bin.pack: {extra} extra value(s) beyond format '{fmt}'"
        )));
    }
    Ok(Value::Bytes(Arc::new(out)))
}

fn missing(op: &str, idx: usize) -> RuntimeError {
    RuntimeError::type_err(format!(
        "bin.{op}: missing value for format field at index {idx}"
    ))
}

fn bin_unpack(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let _ = vm;
    expect_arity("bin.unpack", args, 2)?;
    let fmt = expect_text("bin.unpack", args, 0)?;
    let op = "unpack";
    let spec = parse_spec(op, &fmt)?;
    let data = expect_bytes("bin.unpack", args, 1)?;
    let size = spec_size(&spec);
    // 允许多余尾部字节（便于从更长的缓冲里解头部）；不足则报错。
    if data.len() < size {
        return Err(RuntimeError::value_err(format!(
            "bin.unpack: format '{fmt}' expects {size} bytes, got {}",
            data.len()
        )));
    }
    let le = spec.little_endian;
    let mut off = 0usize;
    let mut items = Vec::with_capacity(spec.fields.len());
    for field in &spec.fields {
        let mut take = |n: usize| -> Result<&[u8]> {
            let slice = &data[off..off + n];
            off += n;
            Ok(slice)
        };
        let mut word = |n: usize| -> Result<Vec<u8>> {
            let slice = take(n)?;
            let mut out = slice.to_vec();
            if !le {
                out.reverse();
            }
            Ok(out)
        };
        match field {
            Field::Pad => {
                take(1)?;
            }
            Field::Bytes(n) => {
                let slice = take(*n)?;
                items.push(Value::Bytes(Arc::new(slice.to_vec())));
            }
            Field::U8 => items.push(Value::Num(Num::small(i64::from(take(1)?[0])))),
            Field::I8 => {
                let b = take(1)?[0] as i8;
                items.push(Value::Num(Num::small(i64::from(b))));
            }
            Field::U16 => {
                let b = word(2)?;
                items.push(Value::Num(Num::small(i64::from(u16::from_le_bytes([
                    b[0], b[1],
                ])))));
            }
            Field::I16 => {
                let b = word(2)?;
                items.push(Value::Num(Num::small(i64::from(i16::from_le_bytes([
                    b[0], b[1],
                ])))));
            }
            Field::U32 => {
                let b = word(4)?;
                items.push(Value::Num(Num::from_i64(i64::from(u32::from_le_bytes([
                    b[0], b[1], b[2], b[3],
                ])))));
            }
            Field::I32 => {
                let b = word(4)?;
                items.push(Value::Num(Num::from_i64(i64::from(i32::from_le_bytes([
                    b[0], b[1], b[2], b[3],
                ])))));
            }
            Field::U64 | Field::I64 => {
                let b = word(8)?;
                let raw = u64::from_le_bytes(b.as_slice().try_into().expect("8 bytes"));
                let n = match field {
                    Field::I64 => raw as i64,
                    _ => i64::try_from(raw).map_err(|_| {
                        RuntimeError::value_err("bin.unpack: u64 value exceeds i64 range")
                    })?,
                };
                items.push(Value::Num(Num::from_i64(n)));
            }
            Field::F32 => {
                let b = word(4)?;
                let f = f32::from_le_bytes(b.as_slice().try_into().expect("4 bytes")) as f64;
                items.push(Value::Num(float_from_f64(f)?));
            }
            Field::F64 => {
                let b = word(8)?;
                let f = f64::from_le_bytes(b.as_slice().try_into().expect("8 bytes"));
                items.push(Value::Num(float_from_f64(f)?));
            }
        }
    }
    Ok(Value::List(Shared::new(items)))
}

fn bin_calcsize(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    let _ = vm;
    expect_arity("bin.calcsize", args, 1)?;
    let fmt = expect_text("bin.calcsize", args, 0)?;
    let spec = parse_spec("calcsize", &fmt)?;
    Ok(Value::Num(Num::small(spec_size(&spec) as i64)))
}
