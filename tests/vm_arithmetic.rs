#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
mod common;

use common::{assert_bool, assert_num, assert_text};

#[test]
fn add_two_ints() {
    assert_num("1 + 2", "3");
}

#[test]
fn sub_two_ints() {
    assert_num("10 - 3", "7");
}

#[test]
fn mul_two_ints() {
    assert_num("6 * 7", "42");
}

#[test]
fn div_ints_to_rational() {
    assert_num("1 / 2", "1/2");
}

#[test]
fn div_even() {
    assert_num("8 / 2", "4");
}

#[test]
fn precedence_mul_before_add() {
    assert_num("1 + 2 * 3", "7");
}

#[test]
fn precedence_left_assoc_sub() {
    assert_num("10 - 3 - 2", "5");
}

#[test]
fn unary_neg() {
    assert_num("-5 + 10", "5");
}

#[test]
fn double_neg() {
    assert_num("--3", "3");
}

#[test]
fn decimal_add() {
    assert_num("3.14 + 3.14", "157/25");
}

#[test]
fn repeating_decimal_literals_are_exact_rationals() {
    assert_num("0.(3)...", "1/3");
    assert_num("0.1(6)...", "1/6");
    assert_num("12.(3)...", "37/3");
    assert_num("1.2(0)...", "6/5");
    assert_num("-12.(3)...", "-37/3");
    assert_num("123.123(1234)...", "1231108111/9999000");
    assert_num("123.1234...", "1108111/9000");
    assert_num("0.(3)... * 3", "1");
    assert_num("0.1(6)... + 1/6", "1/3");
}

#[test]
fn leading_dot_decimal() {
    assert_num(".5 + .5", "1");
}

#[test]
fn scientific_notation() {
    assert_num("1.5e1", "15");
}

#[test]
fn large_integer() {
    assert_num("999999999999999999 + 1", "1000000000000000000");
}

#[test]
fn grouped_expr() {
    assert_num("(1 + 2) * 3", "9");
}

#[test]
fn chained_addition() {
    assert_num("1 + 2 + 3 + 4", "10");
}

#[test]
fn chained_multiplication() {
    assert_num("2 * 3 * 4", "24");
}

#[test]
fn mixed_rational_and_int() {
    assert_num("1 + 1/2", "3/2");
}

#[test]
fn rational_modulo_uses_floor_division() {
    // 有理数不再被「bitwise/modulo require integers」拒绝；余数符号跟随除数。
    assert_num("(1/3) % 1", "1/3");
    assert_num("(-1/3) % 1", "2/3");
    assert_num("(7/2) % 2", "3/2");
    assert_num("7 % 3", "1");
}

#[test]
fn rational_dict_keys_are_normalized() {
    // 1/3 与 2/6、1 与 1/1 必须映射到同一 key。
    assert_text(r#"({1 / 3: "x"})[2 / 6]"#, "x");
    assert_text(r#"({2 / 6: "y"})[1 / 3]"#, "y");
    // 整数与分母为 1 的有理数必须覆盖同一个键。
    assert_text(r#"({1: "a", 1 / 1: "b"})[1]"#, "b");
    assert_bool(r#"len({1: "a", 1 / 1: "b"}) == 1"#, true);
}

#[test]
fn zero_add() {
    assert_num("0 + 0", "0");
}

#[test]
fn multiply_by_zero() {
    assert_num("12345 * 0", "0");
}

#[test]
fn negative_times_negative() {
    assert_num("-3 * -4", "12");
}

#[test]
fn subtract_negative() {
    assert_num("5 - -3", "8");
}

#[test]
fn int_truncates_rationals_toward_zero() {
    // / 永远产生有理数后，int() 必须能一步截断，否则每个采样数都要 int(floor(x))。
    assert_num("int(7 / 2)", "3");
    assert_num("int(-7 / 2)", "-3");
    assert_num("int(1 / 3)", "0");
    assert_num("int(-1 / 3)", "0");
    assert_num("int(9 / 3)", "3");
}

#[test]
fn int_still_accepts_plain_integers_and_text() {
    assert_num("int(42)", "42");
    assert_num("int(-42)", "-42");
    assert_num("int(\"123\")", "123");
}
