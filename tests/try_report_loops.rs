#![allow(clippy::unwrap_used, clippy::expect_used)]
//! OPT-11 / OPT-12 回归：一次性脚本循环头 OSR 与整数 range 直接循环。
mod common;

use common::value;
use optive::jit::{JitConfig, JitMode};
use optive::vm::Vm;

#[test]
fn range_direct_loop_semantics() {
    let v = value(
        r"
import std.math.{ range }
var out = []
for (x in range(3)) { out = out + [x] }
for (x in range(5, 0, -2)) { out = out + [x] }
for (x in range(0, 5, 2)) { out = out + [x] }
out
",
    );
    assert_eq!(v.display_string(), "[0, 1, 2, 5, 3, 1, 0, 2, 4]");
}

#[test]
fn range_direct_loop_inside_function_and_loop_var_mutation() {
    let v = value(
        r"
import std.math.{ range }
func run(n) {
    var out = []
    for (x in range(0, n)) {
        out = out + [x]
        x = 99
    }
    return out
}
run(5)
",
    );
    assert_eq!(v.display_string(), "[0, 1, 2, 3, 4]");
}

#[test]
fn range_direct_loop_break_and_continue() {
    let v = value(
        r"
import std.math.{ range }
var out = []
for (x in range(0, 10)) {
    if (x == 2) { continue }
    if (x == 5) { break }
    out = out + [x]
}
out
",
    );
    assert_eq!(v.display_string(), "[0, 1, 3, 4]");
}

#[test]
fn range_direct_loop_respects_user_shadowing() {
    let v = value(
        r"
import std.math.{ range }
func range(a, b) { return [7, 8] }
var out = []
for (x in range(0, 3)) { out = out + [x] }
out
",
    );
    assert_eq!(v.display_string(), "[7, 8]");
}

#[test]
fn script_osr_enters_native_for_direct_range_in_single_run() {
    let source = r"
import std.math.{ range }
var total = 0
for (k in range(0, 200000)) { total = total + k }
total
";
    let mut vm = Vm::with_workers(1).with_jit_config(JitConfig {
        mode: JitMode::Auto,
        entry_threshold: 8,
        loop_sample_threshold: 4,
        trace: false,
    });
    vm.load_program(optive::compile(source).expect("compile"))
        .expect("load");
    let v = vm.run().expect("run");
    assert_eq!(v.display_string(), "19999900000");
    let stats = vm.jit_stats();
    assert!(stats.samples >= 1, "{stats:?}");
    assert!(stats.compiled >= 1, "{stats:?}");
    assert!(stats.enters >= 1, "{stats:?}");
}
