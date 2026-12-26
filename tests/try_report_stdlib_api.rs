#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
//! OPT-04 / OPT-06 回归测试：
//! - `std.re.match` 与 `Pattern.match` 统一改名为 `search`，旧名字不再存在；
//! - `std.iter.map/filter/fold` 统一“数据在前、回调在后”，旧顺序报 TypeError 并提示顺序；
//! - registry 中对应签名可读、参数名与顺序明确。

use optive::api_registry::{STD_EXPORTS, STD_SIGS, std_signature};
use optive::value::Value;
use optive::{ExceptionKind, run_source};

fn eval_text(source: &str) -> String {
    match run_source(source) {
        Ok(Value::Text(text)) => text,
        Ok(other) => panic!(
            "expected text, got {}; source: {source}",
            other.display_string()
        ),
        Err(error) => panic!("run failed: {error}; source: {source}"),
    }
}

fn assert_type_error_with(source: &str, needles: &[&str]) {
    let error = run_source(source).expect_err("expected TypeError");
    assert_eq!(
        error.kind(),
        ExceptionKind::TypeError,
        "expected TypeError, got {error}; source: {source}"
    );
    let message = error.message();
    for needle in needles {
        assert!(
            message.contains(needle),
            "expected error containing {needle:?}, got {message:?}; source: {source}"
        );
    }
}

#[test]
fn iter_map_filter_fold_take_data_first_and_stay_lazy() {
    let out = eval_text(
        r#"
import std.iter.{ map, filter, fold, take, to_list, next }
let mapped = to_list(map([1, 2, 3, 4, 5, 6], do(x) { return x * 10 }))
let evens = to_list(filter([1, 2, 3, 4, 5], do(x) { return x % 2 == 0 }))
let total = fold([1, 2, 3, 4], 10, do(acc, x) { return acc + x })
let lazy = map([1, 2, 3], do(x) { return x * 2 })
let first = next(lazy)
let composed = to_list(take(filter(map([1, 2, 3, 4], do(x) { return x * 2 }), do(x) { return x > 4 }), 2))
str(mapped) + "|" + str(evens) + "|" + str(total) + "|" + str(first) + "|" + str(composed)
"#,
    );
    assert_eq!(out, "[10, 20, 30, 40, 50, 60]|[2, 4]|20|2|[6, 8]");
}

#[test]
fn iter_old_callable_first_order_is_rejected_with_order_hint() {
    assert_type_error_with(
        "std.iter.map(do(x) { return x * 2 }, [1, 2, 3])",
        &[
            "map argument order",
            "map(iterable, callable)",
            "data first",
            "callable last",
        ],
    );
    assert_type_error_with(
        "std.iter.filter(do(x) { return x > 1 }, [1, 2, 3])",
        &[
            "filter argument order",
            "filter(iterable, callable)",
            "data first",
            "callable last",
        ],
    );
    assert_type_error_with(
        "std.iter.fold(do(a, b) { return a + b }, 0, [1, 2, 3])",
        &[
            "fold argument order",
            "fold(iterable, initial, callable)",
            "data first",
            "callable last",
        ],
    );
}

#[test]
fn iter_registry_signatures_are_readable_and_data_first() {
    let map = std_signature("iter", "map").expect("iter.map signature");
    assert_eq!(map.label, "std.iter.map(iterable, callable) -> Iterator");
    assert_eq!(map.returns.as_deref(), Some("Iterator"));
    let names: Vec<&str> = map.parameters.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["iterable", "callable"]);
    assert!(!map.dynamic);

    let filter = std_signature("iter", "filter").expect("iter.filter signature");
    assert_eq!(
        filter.label,
        "std.iter.filter(iterable, callable) -> Iterator"
    );
    assert_eq!(filter.returns.as_deref(), Some("Iterator"));
    let names: Vec<&str> = filter.parameters.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["iterable", "callable"]);
    assert!(!filter.dynamic);

    let fold = std_signature("iter", "fold").expect("iter.fold signature");
    assert_eq!(
        fold.label,
        "std.iter.fold(iterable, initial, callable) -> any"
    );
    let names: Vec<&str> = fold.parameters.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["iterable", "initial", "callable"]);
    assert!(!fold.dynamic);

    for (module, export) in STD_EXPORTS.iter().filter(|(module, _)| *module == "iter") {
        let signature = std_signature(module, export).expect("iter export signature");
        assert!(
            !signature.dynamic,
            "std.{module}.{export} still falls back to a dynamic signature: {}",
            signature.label
        );
    }
}

#[test]
fn regex_search_returns_first_match_or_none() {
    let out = eval_text(
        r#"
import std.re.{ search, compile }
let first = search("\\d+", "abc123def456")
let missing = search("zzz", "abc")
let pattern = compile("[a-z]+")
let named = pattern.search("__hello__")
let replaced = pattern.sub("X", "__hello__")
str(first["0"]) + "|" + str(first["start"]) + "|" + str(first["end"]) + "|" + str(missing == none) + "|" + str(named["0"]) + "|" + str(named["start"]) + "|" + str(named["end"]) + "|" + replaced
"#,
    );
    assert_eq!(out, "123|3|6|true|hello|2|7|__X__");
}

#[test]
fn regex_registry_and_runtime_expose_search_not_match() {
    assert!(!STD_EXPORTS.iter().any(|(m, e)| *m == "re" && *e == "match"));
    assert!(STD_EXPORTS.contains(&("re", "search")));
    assert!(!STD_SIGS.iter().any(|(m, n, _)| *m == "re" && *n == "match"));
    let signature = std_signature("re", "search").expect("re.search signature");
    assert_eq!(signature.label, "std.re.search(pattern, text)");

    let std = optive::std_modules::build_std_module();
    let std = std.borrow();
    let re = std.children.get("re").expect("re module").borrow();
    assert!(re.exports.contains_key("search"));
    assert!(!re.exports.contains_key("match"));

    let pattern = optive::run_source(r#"std.re.compile("a")"#).expect("compile");
    match pattern {
        Value::Module(module) => {
            let module = module.borrow();
            assert!(module.exports.contains_key("search"));
            assert!(!module.exports.contains_key("match"));
        }
        other => panic!("expected Pattern module, got {}", other.display_string()),
    }

    assert!(
        run_source(r#"std.re.match("a", "a")"#).is_err(),
        "old std.re.match must not resolve"
    );
    assert!(
        run_source(r#"std.re.compile("a").match("a")"#).is_err(),
        "old Pattern.match must not resolve"
    );
}

#[test]
fn async_par_map_remains_iterable_first_callable_last() {
    let out = eval_text(
        r#"
func double(x) { return x * 2 }
let ys = std.async.par_map([1, 2, 3], double)
str(ys[0] + ys[1] + ys[2])
"#,
    );
    assert_eq!(out, "12");
    assert_eq!(
        std_signature("async", "par_map").unwrap().label,
        "std.async.par_map(iterable, callable)"
    );
}
