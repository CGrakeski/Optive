#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
mod common;

use std::hash::{DefaultHasher, Hash, Hasher};

use common::{assert_bool, assert_num, assert_text, value};
use optive::run_source;
use optive::value::{Value, ValueKey, hash_value, value_key_to_value};

const RESULT_DEF: &str = r#"
variant Result {
    typed Ok(value: num)
    Err = typed struct { value: text }
}
"#;

const WRAP_DEF: &str = r#"
variant Box2 {
    Wrap = struct { let value }
}
"#;

fn assert_unhashable(source: &str) {
    let err = run_source(source)
        .expect_err("expected unhashable error")
        .to_string();
    assert!(
        err.contains("unhashable"),
        "expected unhashable error, got: {err}\nsource: {source}"
    );
}

fn key_hash(key: &ValueKey) -> u64 {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

#[test]
fn same_variant_definition_case_payload_is_structurally_equal() {
    assert_bool(&format!("{RESULT_DEF}\nResult.Ok(1) == Result.Ok(1)"), true);
    assert_bool(
        &format!("{RESULT_DEF}\nResult.Ok(1) == Result.Ok(2)"),
        false,
    );
    assert_bool(
        &format!("{RESULT_DEF}\nResult.Ok(1) == Result.Err(\"1\")"),
        false,
    );
}

#[test]
fn variant_is_remains_identity_not_structural() {
    assert_bool(
        &format!("{RESULT_DEF}\nResult.Ok(1) is Result.Ok(1)"),
        false,
    );
    assert_bool(&format!("{RESULT_DEF}\nlet v = Result.Ok(1)\nv is v"), true);
}

#[test]
fn different_variant_definitions_are_not_equal() {
    assert_bool(
        r#"
variant A {
    X = struct { let value }
}
variant B {
    X = struct { let value }
}
A.X(1) == B.X(1)
"#,
        false,
    );
    assert_bool(
        r#"
variant V {
    A = struct { let value }
    B = struct { let value }
}
V.A(1) == V.B(1)
"#,
        false,
    );
}

#[test]
fn nested_container_payloads_compare_structurally() {
    assert_bool(
        &format!("{WRAP_DEF}\nBox2.Wrap([1, [2, 3]]) == Box2.Wrap([1, [2, 3]])"),
        true,
    );
    assert_bool(
        &format!("{WRAP_DEF}\nBox2.Wrap([1, [2, 3]]) == Box2.Wrap([1, [2, 4]])"),
        false,
    );
    assert_bool(
        &format!(
            r#"{WRAP_DEF}
Box2.Wrap({{"a": 1, "b": [2]}}) == Box2.Wrap({{"b": [2], "a": 1}})
"#
        ),
        true,
    );
    assert_bool(
        &format!("{WRAP_DEF}\nBox2.Wrap((1, \"a\", true)) == Box2.Wrap((1, \"a\", true))"),
        true,
    );
    assert_bool(
        &format!("{WRAP_DEF}{RESULT_DEF}\nBox2.Wrap(Result.Ok(1)) == Box2.Wrap(Result.Ok(1))"),
        true,
    );
    assert_bool(
        &format!("{WRAP_DEF}{RESULT_DEF}\nBox2.Wrap(Result.Ok(1)) == Box2.Wrap(Result.Ok(2))"),
        false,
    );
    assert_bool(
        &format!("{WRAP_DEF}\nBox2.Wrap({{1, 2}}) == Box2.Wrap({{2, 1}})"),
        true,
    );
}

#[test]
fn struct_payload_keeps_identity_unless_eq_overloaded() {
    assert_bool(
        &format!(
            "{WRAP_DEF}
struct S {{ let x }}
let s = S(1)
S(1) == S(1)
"
        ),
        false,
    );
    assert_bool(
        &format!(
            "{WRAP_DEF}
struct S {{ let x }}
let s = S(1)
let a = Box2.Wrap(s)
let b = Box2.Wrap(s)
a == b
"
        ),
        true,
    );
    assert_bool(
        &format!(
            "{WRAP_DEF}
struct S {{ let x }}
Box2.Wrap(S(1)) == Box2.Wrap(S(1))
"
        ),
        false,
    );
    assert_bool(
        &format!(
            "{WRAP_DEF}
struct N {{
    var v
    func __eq__(self, other) {{ return self.v == other.v }}
}}
N(1) == N(1)
"
        ),
        true,
    );
    assert_bool(
        &format!(
            "{WRAP_DEF}
struct N {{
    var v
    func __eq__(self, other) {{ return self.v == other.v }}
}}
Box2.Wrap(N(1)) == Box2.Wrap(N(1))
"
        ),
        true,
    );
    assert_bool(
        &format!(
            "{WRAP_DEF}
struct N {{
    var v
    func __eq__(self, other) {{ return self.v == other.v }}
}}
Box2.Wrap([N(1)]) == Box2.Wrap([N(1)])
"
        ),
        true,
    );
}

#[test]
fn hashable_variant_payloads_hash_consistently() {
    assert_bool(
        &format!("{RESULT_DEF}\nhash(Result.Ok(1)) == hash(Result.Ok(1))"),
        true,
    );
    assert_bool(
        &format!("{RESULT_DEF}\nhash(Result.Ok(1)) != hash(Result.Ok(2))"),
        true,
    );
    assert_bool(
        &format!("{RESULT_DEF}\nhash(Result.Ok(1)) != hash(Result.Err(\"1\"))"),
        true,
    );
    assert_bool(
        &format!(
            r#"{WRAP_DEF}{RESULT_DEF}
hash(Box2.Wrap((1, 2, "x", b"ab", true, none))) == hash(Box2.Wrap((1, 2, "x", b"ab", true, none)))
"#
        ),
        true,
    );
    assert_bool(
        &format!(
            "{WRAP_DEF}{RESULT_DEF}\nhash(Box2.Wrap(Result.Ok(1))) == hash(Box2.Wrap(Result.Ok(1)))"
        ),
        true,
    );
}

#[test]
fn unhashable_variant_payloads_report_unhashable() {
    assert_unhashable(&format!("{WRAP_DEF}\nhash(Box2.Wrap([1, 2]))"));
    assert_unhashable(&format!("{WRAP_DEF}\nhash(Box2.Wrap({{\"a\": 1}}))"));
    assert_unhashable(&format!(
        "{WRAP_DEF}\nstruct S {{ let x }}\nhash(Box2.Wrap(S(1)))"
    ));
    assert_unhashable(&format!("{WRAP_DEF}\nhash(Box2.Wrap(print))"));
}

#[test]
fn cyclic_payload_equality_and_hash_terminate_safely() {
    assert_bool(
        &format!(
            r#"{WRAP_DEF}
let xs = []
let v = Box2.Wrap(xs)
xs.append(v)
v == v
"#
        ),
        true,
    );
    assert_bool(
        &format!(
            r#"{WRAP_DEF}
let xs = []
let ys = []
let vx = Box2.Wrap(xs)
let vy = Box2.Wrap(ys)
xs.append(vx)
ys.append(vy)
vx == vy
"#
        ),
        false,
    );
    assert_unhashable(&format!(
        r#"{WRAP_DEF}
let xs = []
let v = Box2.Wrap(xs)
xs.append(v)
hash(v)
"#
    ));
}

#[test]
fn variant_is_usable_as_dict_and_set_key() {
    assert_text(
        r#"
variant R {
    Ok = struct { let value }
    Err = struct { let value }
}
let d = {R.Ok(1): "x"}
d[R.Ok(1)]
"#,
        "x",
    );
    assert_num(
        r#"
variant R {
    Ok = struct { let value }
    Err = struct { let value }
}
let d = {R.Ok(1): "x", R.Ok(2): "y", R.Err(1): "z"}
len(d)
"#,
        "3",
    );
    assert_bool(
        r#"
variant R {
    Ok = struct { let value }
    Err = struct { let value }
}
let d = {R.Ok(1): "x", R.Ok(2): "y"}
d[R.Ok(1)] == "x" and d[R.Ok(2)] == "y" and not (R.Err(1) in d)
"#,
        true,
    );
    assert_num(
        r#"
variant R {
    Ok = struct { let value }
    Err = struct { let value }
}
let s = {R.Ok(1), R.Ok(2), R.Ok(1), R.Err(1)}
len(s)
"#,
        "3",
    );
    assert_bool(
        r#"
variant R {
    Ok = struct { let value }
    Err = struct { let value }
}
let s = {R.Ok(1), R.Ok(2)}
R.Ok(1) in s and not (R.Ok(3) in s)
"#,
        true,
    );
    assert_text(
        &format!(
            "{WRAP_DEF}\nlet d = {{Box2.Wrap((1, \"a\", b\"x\", true)): \"ok\"}}\nd[Box2.Wrap((1, \"a\", b\"x\", true))]"
        ),
        "ok",
    );
}

#[test]
fn wrapped_variant_is_structural_hashable_and_still_identity_for_is() {
    assert_bool(
        &format!("{RESULT_DEF}\nResult(Result.Ok(1)) == Result(Result.Ok(1))"),
        true,
    );
    assert_bool(
        &format!("{RESULT_DEF}\nResult(Result.Ok(1)) == Result(Result.Ok(2))"),
        false,
    );
    assert_bool(
        &format!("{RESULT_DEF}\nResult(Result.Ok(1)) is Result(Result.Ok(1))"),
        false,
    );
    assert_bool(
        &format!("{RESULT_DEF}\nhash(Result(Result.Ok(1))) == hash(Result(Result.Ok(1)))"),
        true,
    );
    assert_text(
        &format!("{RESULT_DEF}\nlet d = {{Result(Result.Ok(1)): \"x\"}}\nd[Result(Result.Ok(1))]"),
        "x",
    );
}

#[test]
fn variant_keys_distinguish_definition_case_and_payload() {
    assert_num(
        r#"
variant R {
    Ok = struct { let value }
    Err = struct { let value }
}
let d = {R.Ok(1): "a", R.Ok(1): "b"}
len(d)
"#,
        "1",
    );
    assert_text(
        r#"
variant R {
    Ok = struct { let value }
    Err = struct { let value }
}
let d = {R.Ok(1): "a"}
d[R.Ok(1)] = "b"
d[R.Ok(1)]
"#,
        "b",
    );
    assert_num(
        r#"
variant A {
    X = struct { let value }
}
variant B {
    X = struct { let value }
}
let d = {A.X(1): "a", B.X(1): "b"}
len(d)
"#,
        "2",
    );
    assert_text(
        r#"
variant A {
    X = struct { let value }
}
variant B {
    X = struct { let value }
}
let d = {A.X(1): "a", B.X(1): "b"}
d[B.X(1)]
"#,
        "b",
    );
}

#[test]
fn dict_keys_roundtrip_to_equal_variant_values() {
    let v = value(&format!("{RESULT_DEF}\nResult.Ok(1)"));
    let key = ValueKey::from_value(&v).expect("variant key");
    let back = value_key_to_value(&key);
    assert!(v.eq(&back).expect("eq"), "roundtrip: {back:?}");
    assert!(key == ValueKey::from_value(&back).expect("rekey"));
    assert_eq!(
        key_hash(&key),
        key_hash(&ValueKey::from_value(&back).unwrap())
    );
    assert_eq!(hash_value(&v).unwrap(), hash_value(&back).unwrap());

    let v2 = value(&format!("{RESULT_DEF}\nResult.Ok(2)"));
    let k2 = ValueKey::from_value(&v2).unwrap();
    assert!(key != k2);
    assert_ne!(hash_value(&v).unwrap(), hash_value(&v2).unwrap());

    let v3 = value(&format!("{RESULT_DEF}\nResult.Err(\"1\")"));
    let k3 = ValueKey::from_value(&v3).unwrap();
    assert!(key != k3);

    let d = value(&format!(
        "{RESULT_DEF}\nlet d = {{Result.Ok(1): \"x\"}}\nd.keys()[0]"
    ));
    assert!(
        matches!(d, Value::Struct(_) | Value::Variant(_)),
        "dict key value: {d:?}"
    );
    let dk = ValueKey::from_value(&d).expect("dict key value key");
    assert!(d.eq(&value_key_to_value(&dk)).unwrap());
    assert_bool(
        &format!(
            "{RESULT_DEF}\nlet v = Result.Ok(1)\nlet d = {{v: \"x\"}}\nd.keys()[0] == v and d[v] == \"x\""
        ),
        true,
    );

    let displayed =
        value(&format!("{RESULT_DEF}\nlet d = {{Result.Ok(1): \"x\"}}\nd")).display_string();
    assert!(displayed.contains("Ok"), "display: {displayed}");
    assert_num(
        &format!("{RESULT_DEF}\nhash(Result.Ok(1))"),
        &hash_value(&v).unwrap().to_string(),
    );
}

#[test]
fn json_adapts_variant_dict_and_set_keys() {
    let out = common::text(&format!(
        "{RESULT_DEF}\nstd.json.stringify({{Result.Ok(1): \"x\"}})"
    ));
    assert!(out.contains("Ok"), "json: {out}");
    let out = common::text(&format!(
        "{RESULT_DEF}\nstd.json.stringify({{Result.Ok(1)}})"
    ));
    assert!(out.contains("Ok"), "json set: {out}");
}

#[test]
fn enum_and_struct_equality_are_unchanged() {
    assert_bool(
        r#"
enum Color { Red Green }
Color.Red == Color.Red and Color.Red == 0 and Color.Green == 1
"#,
        true,
    );
    assert_bool(
        r#"
struct S { let x }
let a = S(1)
a == a and not (S(1) == S(1))
"#,
        true,
    );
}

#[test]
fn value_key_layout_and_value_layout_stay_compact() {
    assert!(
        std::mem::size_of::<ValueKey>() <= 64,
        "ValueKey size = {}",
        std::mem::size_of::<ValueKey>()
    );
    assert!(
        std::mem::size_of::<Value>() <= 32,
        "Value size = {}",
        std::mem::size_of::<Value>()
    );
}
