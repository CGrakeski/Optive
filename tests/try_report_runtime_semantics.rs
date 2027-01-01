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
use optive::{ExceptionKind, run_source};

#[test]
fn eq_is_total_across_unrelated_types() {
    assert_bool(r#"1 == "1""#, false);
    assert_bool(r#"1 != "1""#, true);
    assert_bool(r#""1" == 1"#, false);
    assert_bool(r#""1" != 1"#, true);
    assert_bool("1 == true", false);
    assert_bool("1 != true", true);
    assert_bool("true == 1", false);
    assert_bool("false == 0", false);
    assert_bool(r#"true == "true""#, false);
    assert_bool("1 == none", false);
    assert_bool("1 != none", true);
    assert_bool("none == 1", false);
    assert_bool("none == none", true);
}

#[test]
fn numeric_equality_stays_exact_across_num_representations() {
    assert_bool("1 == 1/1", true);
    assert_bool("1 == 1/2", false);
    assert_bool("1 != 1/2", true);
    assert_bool("1/2 == 2/4", true);
    assert_bool("0x10u64 == 16u64", true);
}

#[test]
fn fused_local_equality_with_small_int_is_total() {
    // 编译器会把 `slot == imm` 融合成 LoadFastEqImm；非 num 值也必须返回 false。
    assert_bool(
        r#"
func eq1(x) { return x == 1 }
eq1("1") == false and eq1(true) == false and eq1(none) == false and eq1(1) == true
"#,
        true,
    );
    assert_bool(
        r#"
func eq1(x) { return x == 1 }
eq1("1")
"#,
        false,
    );
}

#[test]
fn container_membership_handles_heterogeneous_values() {
    assert_bool(r#""a" in [1, "a"]"#, true);
    assert_bool(r#"1 in [true, "1"]"#, false);
    assert_bool(r#""1" in [true, "1"]"#, true);
    assert_bool(r#"true in [true, "1"]"#, true);
    assert_bool(r#"1 in [1, "1"]"#, true);
    assert_bool(r#""a" in (1, "a")"#, true);
    assert_bool(r#"1 in (true, "1")"#, false);
    assert_bool(r#"true in (1, "1")"#, false);
    assert_bool(r#"1 in {true: "x", "1": "y"}"#, false);
    assert_bool(r#""1" in {true: "x", "1": "y"}"#, true);
    assert_bool(r#"1 in {true, "1"}"#, false);
    assert_bool(r#""1" in {true, "1"}"#, true);
    assert_bool(r#"1 in {1, "1"}"#, true);
}

#[test]
fn dedup_and_set_keys_keep_type_distinctions() {
    assert_num(
        r#"
import std.collections.{ unique }
len(unique([1, "1", true, 1, "1", true, none, none]))
"#,
        "4",
    );
    assert_bool(
        r#"
import std.collections.{ unique }
let u = unique([1, "1", true, 1, "1", true, none, none])
u[0] == 1 and u[1] == "1" and u[2] == true and u[3] == none
"#,
        true,
    );
    assert_bool(r#"len({1, "1", true}) == 3"#, true);
    assert_bool(r#"{1, "1", true} == {true, "1", 1}"#, true);
}

#[test]
fn const_folding_matches_runtime_total_equality() {
    assert_bool("const a = 1 == \"1\"\na", false);
    assert_bool("const b = 1 != \"1\"\nb", true);
    assert_bool("const c = \"a\" in [1, \"a\"]\nc", true);
    assert_bool("const d = 1 in [true, \"1\"]\nd", false);
}

#[test]
fn user_eq_magic_errors_propagate_and_priority_is_preserved() {
    assert_text(
        r#"
struct Boom {
    var v
    func __eq__(self, other) { throw ValueError("eq boom") }
}
try {
    Boom(1) == "1"
} catch (e: ValueError) {
    return "eq:" + e.message
}
"#,
        "eq:eq boom",
    );
    assert_text(
        r#"
struct Boom {
    var v
    func __eq__(self, other) { throw ValueError("eq boom") }
}
try {
    Boom(1) != Boom(1)
} catch (e: ValueError) {
    return "ne:" + e.message
}
"#,
        "ne:eq boom",
    );
    assert_bool(
        r#"
struct Eq {
    var v
    func __eq__(self, other) { return type(other) == Eq and self.v == other.v }
}
Eq(1) == Eq(1) and (not (Eq(1) == 1)) and Eq(1) != Eq(2)
"#,
        true,
    );
}

#[test]
fn struct_without_eq_keeps_identity_semantics() {
    assert_bool(
        r#"
struct S { var v }
let a = S(1)
let b = S(1)
a == a and (not (a == b)) and a != b
"#,
        true,
    );
}

#[test]
fn ordering_across_types_remains_type_error() {
    for source in [
        r#"1 < "1""#,
        "1 <= true",
        r#""a" > 1"#,
        "none < 1",
        "1 >= none",
        "true > false",
    ] {
        let err = run_source(source).expect_err("ordering across types must fail");
        assert_eq!(
            err.kind(),
            ExceptionKind::TypeError,
            "source: {source}, error: {err}"
        );
    }
}

#[test]
fn identity_comparison_is_still_identity() {
    assert_bool(r#"1 is "1""#, false);
    assert_bool(
        r#"
let a = [1]
let b = [1]
(not (a is b)) and (a is a)
"#,
        true,
    );
    assert_bool(
        r#"
let a = [1]
let b = a
b is a
"#,
        true,
    );
    assert_bool("let x = none\nx is none", true);
    assert_bool("1 is none", false);
}

#[test]
fn cancelled_is_base_exception_not_exception_in_hierarchy() {
    assert_bool(
        r#"
import std.exceptions.{ bases, chain }
bases("Cancelled") == "BaseException" and chain("Cancelled") == ["Cancelled", "BaseException"]
"#,
        true,
    );
    assert_bool(
        r#"
let e = Cancelled("x")
type(e) == Cancelled and isinstance(e, BaseException) and (not isinstance(e, Exception))
"#,
        true,
    );
}

#[test]
fn direct_cancelled_throw_skips_exception_catch_but_hits_cancelled_and_wildcard() {
    assert_text(
        r#"
try {
    throw Cancelled("manual")
} catch (e: Exception) {
    return "wrong"
} catch (e: Cancelled) {
    return e.message
}
"#,
        "manual",
    );
    assert_text(
        r#"
try {
    throw Cancelled("manual")
} catch (e: BaseException) {
    return e.message
}
"#,
        "manual",
    );
    assert_bool(
        r#"
var caught = false
try {
    throw Cancelled("manual")
} catch (e) {
    caught = e.message == "manual"
}
caught
"#,
        true,
    );
}

#[test]
fn catch_exception_does_not_swallow_cancelled_task() {
    assert_bool(
        r#"
let t = go do {
    suspend
    return 42
}
t.cancel()
var by_exception = false
var by_wildcard = false
try {
    try { await t } catch (e: Exception) { by_exception = true }
} catch (e) { by_wildcard = true }
(not by_exception) and by_wildcard
"#,
        true,
    );
}

#[test]
fn catch_cancelled_catches_cancelled_task() {
    assert_bool(
        r#"
let t = go do {
    suspend
    return 42
}
t.cancel()
var caught = false
try {
    await t
} catch (e: Cancelled) {
    caught = isinstance(e, Cancelled) and e.message == "task cancelled"
}
caught
"#,
        true,
    );
}

#[test]
fn timeout_error_catchable_but_persists_inside_scope() {
    assert_bool(
        r#"
var by_exception = false
var second = false
var exit_threw = false
try {
    with (std.async.with_timeout(0.05)) {
        try {
            std.time.sleep(5.0)
        } catch (e: Exception) {
            by_exception = isinstance(e, TimeoutError) and e.message == "timeout"
        }
        // 块内 catch 后仍在超时作用域内：后续阻塞点立即再抛 TimeoutError
        try {
            std.time.sleep(1.0)
        } catch (e: TimeoutError) {
            second = true
        }
    }
} catch (e: TimeoutError) {
    exit_threw = true
}
// 离开作用域后恢复：普通等待不再受已结束作用域影响
std.time.sleep(0.01)
by_exception and second and exit_threw
"#,
        true,
    );
}
