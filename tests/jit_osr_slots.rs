#![allow(clippy::unwrap_used, clippy::expect_used)]
//! OSR 预填槽位与入口整数守卫回归：堆值局部槽、非内联预填与守卫回退。

use optive::jit::{JitConfig, JitMode};
use optive::vm::Vm;

fn config() -> JitConfig {
    JitConfig {
        mode: JitMode::Auto,
        tier1_threshold: 8,
        loop_sample_threshold: 1,
        trace: false,
    }
}

fn run_mode(source: &str, mode: JitMode) -> (String, optive::jit::JitStats) {
    let mut cfg = config();
    cfg.mode = mode;
    let mut vm = Vm::with_workers(1).with_jit_config(cfg);
    vm.load_program(optive::compile(source).expect("compile"))
        .expect("load");
    let value = vm.run().expect("run");
    (value.display_string(), vm.jit_stats())
}

#[test]
fn function_osr_admits_unreferenced_heap_param() {
    let source = r#"
func spin(n, tag) {
    var i = 0
    var s = 0
    while (i < n) {
        s = s + i
        i = i + 1
    }
    return s
}
spin(200000, "tag")
"#;
    let (value, stats) = run_mode(source, JitMode::Auto);
    assert_eq!(value, "19999900000");
    assert!(stats.enters >= 1, "{stats:?}");
    let (off, _) = run_mode(source, JitMode::Off);
    assert_eq!(value, off);
}

#[test]
fn script_osr_admits_unreferenced_heap_local() {
    let source = r#"
import std.math.{ range }
var label = "hi"
var total = 0
for (k in range(0, 200000)) { total = total + k }
total
"#;
    let (value, stats) = run_mode(source, JitMode::Auto);
    assert_eq!(value, "19999900000");
    assert!(stats.enters >= 1, "{stats:?}");
    let (off, _) = run_mode(source, JitMode::Off);
    assert_eq!(value, off);
}

#[test]
fn script_loop_with_referenced_heap_local_skips_native_safely() {
    let source = r#"
var s = "hi"
var i = 0
var c = 0
while (i < 200000) {
    if (s) { c = c + 1 }
    i = i + 1
}
c
"#;
    let (value, stats) = run_mode(source, JitMode::Auto);
    assert_eq!(value, "200000");
    assert_eq!(stats.bails, 0, "{stats:?}");
    let (off, _) = run_mode(source, JitMode::Off);
    assert_eq!(value, off);
}

#[test]
fn osr_integer_entry_guard_bails_cleanly_for_non_int_seed() {
    let source = r#"
func spin(n, flag) {
    var i = 0
    var c = 0
    while (i < n) {
        if (i == -1) { c = flag + 1 }
        i = i + 1
    }
    return c
}
spin(200000, true)
"#;
    let (value, stats) = run_mode(source, JitMode::Auto);
    assert_eq!(value, "0");
    assert!(stats.bails >= 1, "{stats:?}");
    let (off, _) = run_mode(source, JitMode::Off);
    assert_eq!(value, off);
}
