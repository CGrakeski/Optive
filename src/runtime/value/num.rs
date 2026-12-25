//! Number semantics: `Num` arithmetic/comparison, literals and parsing.

use num_bigint::BigInt;
use num_rational::BigRational;
use num_traits::{One, Signed, ToPrimitive, Zero};
use std::fmt;

use crate::error::RuntimeError;
use crate::Result;

use super::*;

/// `Num::{floor,ceil,trunc,round}_num`：整数原样，有理数走 `BigRational` 对应方法。
macro_rules! num_rat_round {
    ($($name:ident => $rat_method:ident),+ $(,)?) => {
        $(
            pub fn $name(&self) -> Num {
                match self {
                    Num::Small(n) => Num::Small(*n),
                    Num::Int(n) => Num::Int(n.clone()),
                    Num::Rat(r) => Num::from_bigint(r.$rat_method().to_integer()),
                }
            }
        )+
    };
}

/// Shared numeric-literal semantics for runtime and compile-time codegen.
pub fn number_literal(source: &str) -> Result<Value> {
    if let Ok(value) = crate::sized::SizedNum::from_literal(source) {
        Ok(Value::Sized(value))
    } else {
        Num::from_literal(source).map(Value::Num)
    }
}

/// Runtime and compile-time `int(value)` conversion.
///
/// Text is parsed as a decimal integer only (matching `int("1.5")` failing at
/// runtime); rationals truncate toward zero.
pub(crate) fn int_value(value: &Value) -> Result<Value> {
    match value {
        Value::Num(num) => Ok(Value::Num(num.trunc_num())),
        Value::Bool(value) => Ok(Value::Num(Num::Small(i64::from(*value)))),
        Value::Text(text) => {
            let trimmed = text.trim();
            let number: BigInt = trimmed.parse().map_err(|_| {
                RuntimeError::value_err(format!("int: invalid number text: {trimmed}"))
            })?;
            Ok(Value::Num(Num::from_bigint(number)))
        }
        other => Err(RuntimeError::type_err(format!(
            "int not supported for {}",
            other.type_name()
        ))),
    }
}

impl Num {
    #[must_use]
    pub const fn small(n: i64) -> Self {
        Self::Small(n)
    }

    #[must_use]
    pub const fn from_i64(n: i64) -> Self {
        Self::small(n)
    }

    #[inline]
    #[must_use]
    pub fn from_bigint(n: BigInt) -> Self {
        match n.to_i64() {
            Some(i) => Self::Small(i),
            None => Self::Int(Arc::new(n)),
        }
    }

    #[inline]
    #[must_use]
    pub fn from_rational(r: BigRational) -> Self {
        if r.denom() == &One::one() {
            return Self::from_bigint(r.numer().clone());
        }
        Self::Rat(Arc::new(r))
    }

    pub fn from_literal(text: &str) -> Result<Self> {
        let t = text.trim();
        if let Some((numer_text, denom_text)) = t.split_once('/') {
            let numer: BigInt = numer_text.trim().parse().map_err(|_| {
                RuntimeError::value_err(format!("invalid rational numerator: {text}"))
            })?;
            let denom: BigInt = denom_text.trim().parse().map_err(|_| {
                RuntimeError::value_err(format!("invalid rational denominator: {text}"))
            })?;
            if denom.is_zero() {
                return Err(RuntimeError::value_err(format!(
                    "invalid rational literal: {text}"
                )));
            }
            return Ok(Self::from_rational(BigRational::new(numer, denom)));
        }
        if t.contains(['.', 'e', 'E']) {
            let rat = parse_decimal_literal(t)
                .map_err(|_| RuntimeError::value_err(format!("invalid number literal: {text}")))?;
            return Ok(Self::from_rational(rat));
        }
        if let Ok(n) = t.parse::<i64>() {
            return Ok(Self::Small(n));
        }
        let n: BigInt = t
            .parse()
            .map_err(|_| RuntimeError::value_err(format!("invalid integer literal: {text}")))?;
        Ok(Self::from_bigint(n))
    }

    /// 反序列化外部产物中的规范数字文本：只接受有界长度的十进制整数或 `n/d`。
    ///
    /// 编解码层共用这一处，避免“编码校验一套、解码解析另一套”。
    pub(crate) fn check_serialized_text(text: &str) -> std::result::Result<(), String> {
        if text.len() > MAX_SERIALIZED_NUMBER_LEN {
            return Err("serialized number exceeds digit limit".into());
        }
        let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
        let mut parts = unsigned.split('/');
        let numerator = parts.next().unwrap_or("");
        let denominator = parts.next();
        if numerator.is_empty()
            || !numerator.bytes().all(|c| c.is_ascii_digit())
            || denominator
                .is_some_and(|part| part.is_empty() || !part.bytes().all(|c| c.is_ascii_digit()))
            || parts.next().is_some()
        {
            return Err("invalid serialized number representation".into());
        }
        Ok(())
    }

    pub(crate) fn from_serialized_text(text: &str) -> std::result::Result<Self, String> {
        Self::check_serialized_text(text)?;
        Self::from_literal(text).map_err(|error| error.to_string())
    }

    #[must_use]
    pub fn is_zero(&self) -> bool {
        match self {
            Self::Small(n) => *n == 0,
            Self::Int(n) => n.is_zero(),
            Self::Rat(r) => r.is_zero(),
        }
    }

    #[must_use]
    pub fn to_rational(&self) -> BigRational {
        match self {
            Self::Small(n) => BigRational::from((BigInt::from(*n), One::one())),
            Self::Int(n) => BigRational::from((n.as_ref().clone(), One::one())),
            Self::Rat(r) => r.as_ref().clone(),
        }
    }

    #[must_use]
    pub fn to_i64(&self) -> Option<i64> {
        match self {
            Self::Small(n) => Some(*n),
            Self::Int(n) => n.to_i64(),
            Self::Rat(r) if r.denom() == &One::one() => r.numer().to_i64(),
            _ => None,
        }
    }

    /// 转为整数 `BigInt`；有理数报错（按位运算仅支持整数，取模另有有理数路径）。
    pub fn to_bigint(&self) -> Result<BigInt> {
        match self {
            Self::Small(n) => Ok(BigInt::from(*n)),
            Self::Int(n) => Ok(n.as_ref().clone()),
            Self::Rat(_) => Err(RuntimeError::type_err(
                "bitwise operators require integers, got rational",
            )),
        }
    }

    /// 值为整数时取 `BigInt`（含分母为 1 的有理数），否则 `None`。
    #[must_use]
    pub fn to_integer_bigint(&self) -> Option<BigInt> {
        match self {
            Self::Small(n) => Some(BigInt::from(*n)),
            Self::Int(n) => Some(n.as_ref().clone()),
            Self::Rat(r) if r.denom() == &One::one() => Some(r.numer().clone()),
            _ => None,
        }
    }

    #[must_use]
    pub fn abs_num(&self) -> Self {
        match self {
            Self::Small(n) => n
                .checked_abs()
                .map_or_else(|| Self::from_bigint(BigInt::from(*n).abs()), Self::Small),
            Self::Int(i) => Self::from_bigint(i.abs()),
            Self::Rat(r) => Self::from_rational(r.abs()),
        }
    }

    // Small/Int 原样；有理数走 BigRational 的 floor/ceil/trunc/round。
    num_rat_round! {
        floor_num => floor,
        ceil_num => ceil,
        trunc_num => trunc,
        round_num => round,
    }

    pub fn to_f64_checked(&self) -> crate::Result<f64> {
        let r = self.to_rational();
        r.to_f64().ok_or_else(|| {
            crate::error::RuntimeError::value_err("number too large for floating-point conversion")
        })
    }

    #[must_use]
    pub fn eq_num(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Small(a), Self::Small(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a.as_ref() == b.as_ref(),
            (Self::Rat(a), Self::Rat(b)) => a.as_ref() == b.as_ref(),
            (Self::Small(a), Self::Int(b)) => match b.to_i64() {
                Some(bi) => a == &bi,
                None => self.to_rational() == other.to_rational(),
            },
            (Self::Int(a), Self::Small(b)) => match a.to_i64() {
                Some(ai) => ai == *b,
                None => self.to_rational() == other.to_rational(),
            },
            (Self::Small(a), Self::Rat(b)) if b.denom() == &One::one() => b
                .numer()
                .to_i64()
                .map_or_else(|| self.to_rational() == **b, |bi| a == &bi),
            (Self::Rat(a), Self::Small(b)) if a.denom() == &One::one() => a
                .numer()
                .to_i64()
                .map_or_else(|| **a == other.to_rational(), |ai| ai == *b),
            _ => self.to_rational() == other.to_rational(),
        }
    }

    #[must_use]
    pub fn cmp_num(&self, other: &Self) -> std::cmp::Ordering {
        match (self, other) {
            (Self::Small(a), Self::Small(b)) => a.cmp(b),
            (Self::Int(a), Self::Int(b)) => a.as_ref().cmp(b.as_ref()),
            (Self::Rat(a), Self::Rat(b)) => a.as_ref().cmp(b.as_ref()),
            (Self::Small(a), Self::Int(b)) => match b.to_i64() {
                Some(bi) => a.cmp(&bi),
                None => self.to_rational().cmp(&other.to_rational()),
            },
            (Self::Int(a), Self::Small(b)) => match a.to_i64() {
                Some(ai) => ai.cmp(b),
                None => self.to_rational().cmp(&other.to_rational()),
            },
            (Self::Small(a), Self::Rat(b)) if b.denom() == &One::one() => {
                if let Some(bi) = b.numer().to_i64() {
                    a.cmp(&bi)
                } else {
                    self.to_rational().cmp(b.as_ref())
                }
            }
            (Self::Rat(a), Self::Small(b)) if a.denom() == &One::one() => {
                if let Some(ai) = a.numer().to_i64() {
                    ai.cmp(b)
                } else {
                    a.as_ref().cmp(&other.to_rational())
                }
            }
            _ => self.to_rational().cmp(&other.to_rational()),
        }
    }
}

impl fmt::Display for Num {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Small(n) => write!(f, "{n}"),
            Self::Int(n) => write!(f, "{n}"),
            Self::Rat(r) => {
                if r.denom() == &One::one() {
                    write!(f, "{}", r.numer())
                } else {
                    write!(f, "{r}")
                }
            }
        }
    }
}

pub(super) fn add_num(a: &Num, b: &Num) -> Num {
    match (a, b) {
        (Num::Small(x), Num::Small(y)) => x.checked_add(*y).map_or_else(
            || Num::from_bigint(BigInt::from(*x) + BigInt::from(*y)),
            Num::Small,
        ),
        (Num::Int(x), Num::Int(y)) => Num::from_bigint(x.as_ref() + y.as_ref()),
        (Num::Small(x), Num::Int(y)) => match y.to_i64() {
            Some(yi) => add_num(&Num::Small(*x), &Num::Small(yi)),
            None => Num::from_bigint(BigInt::from(*x) + y.as_ref()),
        },
        (Num::Int(x), Num::Small(y)) => match x.to_i64() {
            Some(xi) => add_num(&Num::Small(xi), &Num::Small(*y)),
            None => Num::from_bigint(x.as_ref() + BigInt::from(*y)),
        },
        _ => {
            let sum = a.to_rational() + b.to_rational();
            Num::from_rational(sum)
        }
    }
}

pub(super) fn sub_num(a: &Num, b: &Num) -> Num {
    match (a, b) {
        (Num::Small(x), Num::Small(y)) => x.checked_sub(*y).map_or_else(
            || Num::from_bigint(BigInt::from(*x) - BigInt::from(*y)),
            Num::Small,
        ),
        (Num::Int(x), Num::Int(y)) => Num::from_bigint(x.as_ref() - y.as_ref()),
        (Num::Small(x), Num::Int(y)) => match y.to_i64() {
            Some(yi) => sub_num(&Num::Small(*x), &Num::Small(yi)),
            None => Num::from_bigint(BigInt::from(*x) - y.as_ref()),
        },
        (Num::Int(x), Num::Small(y)) => match x.to_i64() {
            Some(xi) => sub_num(&Num::Small(xi), &Num::Small(*y)),
            None => Num::from_bigint(x.as_ref() - BigInt::from(*y)),
        },
        _ => {
            let diff = a.to_rational() - b.to_rational();
            Num::from_rational(diff)
        }
    }
}

pub(super) fn mul_num(a: &Num, b: &Num) -> Num {
    match (a, b) {
        (Num::Small(x), Num::Small(y)) => x.checked_mul(*y).map_or_else(
            || Num::from_bigint(BigInt::from(*x) * BigInt::from(*y)),
            Num::Small,
        ),
        (Num::Int(x), Num::Int(y)) => Num::from_bigint(x.as_ref() * y.as_ref()),
        (Num::Small(x), Num::Int(y)) => match y.to_i64() {
            Some(yi) => mul_num(&Num::Small(*x), &Num::Small(yi)),
            None => Num::from_bigint(BigInt::from(*x) * y.as_ref()),
        },
        (Num::Int(x), Num::Small(y)) => match x.to_i64() {
            Some(xi) => mul_num(&Num::Small(xi), &Num::Small(*y)),
            None => Num::from_bigint(x.as_ref() * BigInt::from(*y)),
        },
        _ => Num::from_rational(a.to_rational() * b.to_rational()),
    }
}

pub(super) fn pow_num(base: &Num, exp: &Num) -> Result<Num> {
    use num_traits::Pow;
    let exp_r = exp.to_rational();
    if exp_r.denom() == &One::one() {
        let e = exp_r.numer();
        if e.is_negative() {
            let pos = Num::from_bigint(-e);
            let powered = pow_num(base, &pos)?;
            if powered.is_zero() {
                return Err(RuntimeError::zero_div(
                    "0.0 cannot be raised to a negative power",
                ));
            }
            return Ok(Num::from_rational(
                BigRational::from_integer(One::one()) / powered.to_rational(),
            ));
        }
        if let Some(e_u32) = e.to_u32() {
            let base_r = base.to_rational();
            if base_r.denom() == &One::one() {
                return Ok(Num::from_bigint(base_r.numer().clone().pow(e_u32)));
            }
            let numer = base_r.numer().clone().pow(e_u32);
            let denom = base_r.denom().clone().pow(e_u32);
            return Ok(Num::from_rational(BigRational::new(numer, denom)));
        }
    }
    let a = base.to_f64_checked()?;
    let b = exp.to_f64_checked()?;
    let f = a.powf(b);
    BigRational::from_float(f)
        .map(Num::from_rational)
        .ok_or_else(|| RuntimeError::value_err("non-finite floating-point result"))
}

pub(crate) fn neg_num(n: &Num) -> Num {
    match n {
        Num::Small(i) => i
            .checked_neg()
            .map_or_else(|| Num::from_bigint(-BigInt::from(*i)), Num::Small),
        Num::Int(i) => Num::from_bigint(-i.as_ref()),
        Num::Rat(r) => Num::from_rational(-r.as_ref()),
    }
}

pub(super) fn rem_num(a: &Num, b: &Num) -> Result<Num> {
    // 整数走原有的 Python 风格余数（符号跟随除数），避免影响既有热路径。
    if let (Ok(ai), Ok(bi)) = (a.to_bigint(), b.to_bigint()) {
        if bi.is_zero() {
            return Err(RuntimeError::zero_div_diag());
        }
        let mut r = &ai % &bi;
        if (r.is_negative() && bi.is_positive()) || (r.is_positive() && bi.is_negative()) {
            r += &bi;
        }
        return Ok(Num::from_bigint(r));
    }
    // 有理数：`r = a - floor(a / b) * b`，与整数路径同一定义，
    // 例如 `1/3 % 1 == 1/3`、`-1/3 % 1 == 2/3`。
    let ar = a.to_rational();
    let br = b.to_rational();
    if br.is_zero() {
        return Err(RuntimeError::zero_div_diag());
    }
    let q = (&ar / &br).floor();
    Ok(Num::from_rational(&ar - q * &br))
}

pub(super) fn bitand_num(a: &Num, b: &Num) -> Result<Num> {
    Ok(Num::from_bigint(a.to_bigint()? & b.to_bigint()?))
}

pub(super) fn bitor_num(a: &Num, b: &Num) -> Result<Num> {
    Ok(Num::from_bigint(a.to_bigint()? | b.to_bigint()?))
}

pub(super) fn bitxor_num(a: &Num, b: &Num) -> Result<Num> {
    Ok(Num::from_bigint(a.to_bigint()? ^ b.to_bigint()?))
}

fn shift_amount(n: &Num) -> Result<u32> {
    let bi = n.to_bigint()?;
    if bi.is_negative() {
        return Err(RuntimeError::value_err("negative shift count"));
    }
    bi.to_u32()
        .ok_or_else(|| RuntimeError::value_err("shift count too large"))
}

pub(super) fn lshift_num(a: &Num, b: &Num) -> Result<Num> {
    let amount = shift_amount(b)?;
    Ok(Num::from_bigint(a.to_bigint()? << amount))
}

pub(super) fn rshift_num(a: &Num, b: &Num) -> Result<Num> {
    let amount = shift_amount(b)?;
    Ok(Num::from_bigint(a.to_bigint()? >> amount))
}

pub(super) fn invert_num(n: &Num) -> Result<Num> {
    Ok(Num::from_bigint(!n.to_bigint()?))
}

/// 序列化数字文本长度上限（用于反序列化时限制受控输入放大的内存占用）。
const MAX_SERIALIZED_NUMBER_LEN: usize = 65_536;

/// 十进制指数的绝对值上限，避免 `1e2147483647` 之类字面量构造巨型大整数。
const MAX_DECIMAL_EXPONENT: i64 = 1_000_000;

/// 数字字面量主体可用字符（定宽后缀之前的十进制字面量语法）。
#[must_use]
pub(crate) fn valid_number_body(text: &str) -> bool {
    if text.contains("..") {
        return false;
    }
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_digit() || matches!(first, '-' | '+' | '.'))
        && chars.all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))
}

fn split_decimal_sign(text: &str) -> (bool, &str) {
    match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    }
}

fn parse_decimal_literal(text: &str) -> Result<BigRational> {
    if let Some(body) = text.strip_suffix("...") {
        return parse_repeating_decimal(body);
    }
    let (mantissa, exponent) = match text.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => {
            let exp: i64 = exponent
                .parse()
                .map_err(|_| RuntimeError::value_err("invalid scientific exponent"))?;
            if exp.unsigned_abs() > MAX_DECIMAL_EXPONENT as u64 {
                return Err(RuntimeError::value_err("scientific exponent out of range"));
            }
            (mantissa, exp)
        }
        None => (text, 0),
    };
    let mant = parse_decimal_plain(mantissa)?;
    if exponent == 0 {
        return Ok(mant);
    }
    let ten = BigRational::from((BigInt::from(10), One::one()));
    let scale = ten.pow(exponent.unsigned_abs() as i32);
    Ok(if exponent > 0 {
        mant * scale
    } else {
        mant / scale
    })
}

/// 无限循环小数：`123.12(34)...` 精确等于 `123.12 + 0.0034 34…`，
/// 裸 `...`（`123.1234...`）表示末位数字循环。
fn parse_repeating_decimal(body: &str) -> Result<BigRational> {
    let invalid = || RuntimeError::value_err("invalid repeating decimal literal");
    let (negative, unsigned) = split_decimal_sign(body);
    let (int_part, frac_spec) = unsigned.split_once('.').ok_or_else(invalid)?;
    if !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let (non_repeat, repeat) = match frac_spec.split_once('(') {
        Some((non_repeat, group)) => {
            let repeat = group.strip_suffix(')').ok_or_else(invalid)?;
            if repeat.is_empty() || !repeat.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            (non_repeat, repeat)
        }
        None => {
            if frac_spec.is_empty() || !frac_spec.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            let split = frac_spec.len() - 1;
            (&frac_spec[..split], &frac_spec[split..])
        }
    };
    if !non_repeat.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let frac_scale = BigInt::from(10).pow(
        u32::try_from(non_repeat.len())
            .map_err(|_| RuntimeError::value_err("decimal literal too long"))?,
    );
    let period_scale = BigInt::from(10).pow(
        u32::try_from(repeat.len())
            .map_err(|_| RuntimeError::value_err("decimal literal too long"))?,
    ) - BigInt::from(1);
    let parse_part = |part: &str| -> Result<BigInt> {
        if part.is_empty() {
            Ok(BigInt::from(0))
        } else {
            part.parse().map_err(|_| invalid())
        }
    };
    let int_value = parse_part(int_part)?;
    let frac_value = parse_part(non_repeat)?;
    let repeat_value: BigInt = repeat.parse().map_err(|_| invalid())?;
    let mut numer =
        int_value * &frac_scale * &period_scale + frac_value * &period_scale + repeat_value;
    if negative {
        numer = -numer;
    }
    Ok(BigRational::new(numer, frac_scale * period_scale))
}

fn parse_decimal_plain(text: &str) -> Result<BigRational> {
    let t = text.trim();
    let (negative, unsigned) = split_decimal_sign(t);
    let (int_part, frac_part) = match unsigned.split_once('.') {
        Some((int_part, frac_part)) => (int_part, frac_part),
        None => (unsigned, ""),
    };
    if (int_part.is_empty() && frac_part.is_empty())
        || !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(RuntimeError::value_err("invalid decimal literal"));
    }
    let mut digits = String::with_capacity(1 + int_part.len() + frac_part.len());
    if negative {
        digits.push('-');
    }
    if int_part.is_empty() {
        digits.push('0');
    } else {
        digits.push_str(int_part);
    }
    digits.push_str(frac_part);
    let numer: BigInt = digits
        .parse()
        .map_err(|_| RuntimeError::value_err("invalid decimal literal"))?;
    let frac_len = u32::try_from(frac_part.len())
        .map_err(|_| RuntimeError::value_err("decimal literal too long"))?;
    let denom = BigInt::from(10).pow(frac_len);
    Ok(BigRational::new(numer, denom))
}
