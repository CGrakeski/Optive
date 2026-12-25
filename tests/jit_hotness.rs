#![allow(clippy::unwrap_used, clippy::expect_used)]

use optive::jit::{JitConfig, JitFunctionState, JitMode};
use optive::vm::Vm;

fn config(mode: JitMode) -> JitConfig {
    JitConfig {
        mode,
        tier1_threshold: 8,
        loop_sample_threshold: 4,
        trace: false,
    }
}

const CALL_LOOP: &str = r#"
func add(a, b) { a + b }
var i = 0
while (i < 50) {
    i = add(i, 1)
}
i
"#;

#[test]
fn calls_promote_hot_functions_and_record_stats() {
    let mut vm = Vm::with_workers(1).with_jit_config(config(JitMode::Auto));
    let program = optive::compile(CALL_LOOP).expect("compile");
    let add = program.functions.get("add").expect("add").clone();
    vm.load_program(program).expect("load");
    let value = vm.run().expect("run");
    assert_eq!(value.display_string(), "50");

    let stats = vm.jit_stats();
    assert!(stats.enabled, "{stats:?}");
    assert!(stats.calls >= 50, "{stats:?}");
    assert!(stats.promotions >= 1, "{stats:?}");
    assert!(stats.eligible_hot >= 1, "{stats:?}");
    assert!(stats.compiled >= 1, "{stats:?}");
    assert!(stats.enters >= 1, "{stats:?}");
    assert_eq!(add.jit.state(), JitFunctionState::Compiled);
    assert!(add.jit.compiled().is_some());
    assert!(add.jit.calls() >= 8);
}

#[test]
fn off_mode_counts_and_promotes_nothing() {
    let mut vm = Vm::with_workers(1).with_jit_config(config(JitMode::Off));
    let program = optive::compile(CALL_LOOP).expect("compile");
    let add = program.functions.get("add").expect("add").clone();
    vm.load_program(program).expect("load");
    let value = vm.run().expect("run");
    assert_eq!(value.display_string(), "50");

    let stats = vm.jit_stats();
    assert!(!stats.enabled, "{stats:?}");
    assert_eq!(stats.calls, 0);
    assert_eq!(stats.samples, 0);
    assert_eq!(stats.promotions, 0);
    assert_eq!(add.jit.state(), JitFunctionState::Cold);
    assert_eq!(add.jit.calls(), 0);
}

#[test]
fn loop_sampling_promotes_without_many_calls() {
    let config = JitConfig {
        mode: JitMode::Auto,
        tier1_threshold: u32::MAX,
        loop_sample_threshold: 3,
        trace: false,
    };
    let mut vm = Vm::with_workers(1)
        .with_suspend_budget(256)
        .with_jit_config(config);
    let source = r#"
func spin(n) {
    var i = 0
    while (i < n) {
        i = i + 1
    }
    return i
}
spin(5000) + spin(5000)
"#;
    let program = optive::compile(source).expect("compile");
    let spin = program.functions.get("spin").expect("spin").clone();
    vm.load_program(program).expect("load");
    let value = vm.run().expect("run");
    assert_eq!(value.display_string(), "10000");

    let stats = vm.jit_stats();
    assert!(stats.samples >= 3, "{stats:?}");
    assert!(stats.promotions >= 1, "{stats:?}");
    assert!(spin.jit.calls() >= 1);
    assert!(spin.jit.samples() >= 3);
    // M1 支持循环 lowering：采样编译后再次调用应进入 T1 native 代码。
    assert_eq!(spin.jit.state(), JitFunctionState::Compiled);
    assert!(stats.compiled >= 1, "{stats:?}");
    assert!(stats.enters >= 1, "{stats:?}");
}

#[test]
fn hot_unsupported_function_is_marked_unsupported() {
    let mut vm = Vm::with_workers(1).with_jit_config(config(JitMode::Auto));
    let source = r#"
func safe_div(a, b) {
    try {
        return a / b
    } catch (e) {
        return 0
    }
}
var i = 0
while (i < 40) {
    i = i + safe_div(10, 2)
}
i
"#;
    let program = optive::compile(source).expect("compile");
    let func = program.functions.get("safe_div").expect("safe_div").clone();
    vm.load_program(program).expect("load");
    let value = vm.run().expect("run");
    assert_eq!(value.display_string(), "40");

    let stats = vm.jit_stats();
    assert!(stats.promotions >= 1, "{stats:?}");
    assert!(stats.unsupported_hot >= 1, "{stats:?}");
    assert_eq!(func.jit.state(), JitFunctionState::Unsupported);
}

#[test]
fn coverage_active_disables_native_entry() {
    use optive::coverage::{CoverageState, attach};
    use optive::shared::Shared;
    let mut vm = Vm::with_workers(1).with_jit_config(config(JitMode::Auto));
    attach(&mut vm, Shared::new(CoverageState::default()));
    let program = optive::compile(CALL_LOOP).expect("compile");
    vm.load_program(program).expect("load");
    let value = vm.run().expect("run");
    assert_eq!(value.display_string(), "50");
    let stats = vm.jit_stats();
    assert_eq!(
        stats.enters, 0,
        "coverage must disable JIT entry: {stats:?}"
    );
}

const TOP_LEVEL_LOOP: &str = r#"
var sum = 0
loop (100000) { sum = sum + 1 }
sum
"#;

#[test]
fn script_osr_defers_compilation_to_next_run_entry() {
    // 单次 run：采样变热但编译推迟到入口，本轮不应该编译，也不该进入 native。
    let mut vm = Vm::with_workers(1).with_jit_config(config(JitMode::Auto));
    let program = optive::compile(TOP_LEVEL_LOOP).expect("compile");
    vm.load_program(program).expect("load");
    let value = vm.run().expect("run");
    assert_eq!(value.display_string(), "100000");
    let stats = vm.jit_stats();
    assert!(stats.samples >= 1, "sampling should have fired: {stats:?}");
    assert_eq!(
        stats.compiled, 0,
        "single run must not pay OSR compile cost: {stats:?}"
    );
    assert_eq!(stats.enters, 0, "single run cannot enter native: {stats:?}");

    // VM 复用：第二次 run 从入口兑现编译意图并切入 native。
    vm.reset_execution();
    let value = vm.run().expect("run2");
    assert_eq!(value.display_string(), "100000");
    let stats = vm.jit_stats();
    assert!(
        stats.compiled >= 1,
        "reuse run should compile OSR: {stats:?}"
    );
    assert!(
        stats.enters >= 1,
        "reuse run should enter native: {stats:?}"
    );
}

#[test]
fn consecutive_bails_deoptimize_native_entry() {
    // 热函数每次进入 native 都在内联整数溢出处回退：连续回退达到阈值后
    // 自动停用 native 入口（Compiled → Deoptimized），其余循环交给解释器。
    let source = r#"
func bigadd(a, b) { a + b }
var i = 0
var t = 0
while (i < 40) {
    t = bigadd(4000000000000000000, 4000000000000000000)
    i = i + 1
}
t
"#;
    let mut vm = Vm::with_workers(1).with_jit_config(config(JitMode::Auto));
    let program = optive::compile(source).expect("compile");
    let bigadd = program.functions.get("bigadd").expect("bigadd").clone();
    vm.load_program(program).expect("load");
    let value = vm.run().expect("run");
    assert_eq!(value.display_string(), "8000000000000000000");

    let stats = vm.jit_stats();
    assert!(stats.compiled >= 1, "{stats:?}");
    assert_eq!(stats.deopts, 1, "expected one deopt: {stats:?}");
    assert_eq!(bigadd.jit.state(), JitFunctionState::Deoptimized);
    assert!(
        bigadd.jit.compiled().is_some(),
        "compiled metadata must stay for bail materialization"
    );
    assert!(bigadd.jit.entry_compiled().is_none());
    assert!(!bigadd.jit.enterable());
    assert!(bigadd.jit.bails() >= 8, "{stats:?}");
    assert!(
        stats.top_bail_count >= 8,
        "bail hotspot should be counted: {stats:?}"
    );
    assert_eq!(stats.top_bail_pc as usize, bigadd.jit.last_bail_pc());
    let hotspots = vm.jit_bail_hotspots();
    assert!(
        hotspots
            .iter()
            .any(|(name, _pc, count)| name == "bigadd" && *count >= 8),
        "missing per-function bail hotspot: {hotspots:?}"
    );
    assert_eq!(
        stats.enters, stats.bails,
        "every native entry before deopt bailed: {stats:?}"
    );
    assert_eq!(
        stats.enters, 8,
        "deopt after 8 consecutive bails: {stats:?}"
    );
}

#[test]
fn bail_streak_resets_after_native_success() {
    // 交替溢出 / 正常返回：成功返回会清零连续回退计数，不应触发停用。
    let source = r#"
func maybe(a, b) { return a + b }
var i = 0
var t = 0
while (i < 60) {
    t = maybe(4000000000000000000 * (i % 2), 4000000000000000000)
    i = i + 1
}
t
"#;
    let mut vm = Vm::with_workers(1).with_jit_config(config(JitMode::Auto));
    let program = optive::compile(source).expect("compile");
    let maybe = program.functions.get("maybe").expect("maybe").clone();
    vm.load_program(program).expect("load");
    let value = vm.run().expect("run");
    assert_eq!(value.display_string(), "8000000000000000000");

    let stats = vm.jit_stats();
    assert!(stats.compiled >= 1, "{stats:?}");
    assert!(stats.enters >= 1, "{stats:?}");
    assert!(stats.bails >= 1, "{stats:?}");
    assert_eq!(
        stats.deopts, 0,
        "alternating success resets streak: {stats:?}"
    );
    assert_eq!(maybe.jit.state(), JitFunctionState::Compiled);
    assert!(maybe.jit.compiled().is_some());
}

#[test]
fn load_program_invalidates_script_osr() {
    // 换程序后旧的脚本 OSR 产物必须失效，不能切入上一份字节码。
    let mut vm = Vm::with_workers(1).with_jit_config(config(JitMode::Auto));
    vm.load_program(optive::compile(TOP_LEVEL_LOOP).expect("compile1"))
        .expect("load1");
    vm.run().expect("run1"); // 采样变热，登记意图
    assert!(vm.jit_stats().samples >= 1);

    vm.load_program(optive::compile("var x = 7\nx").expect("compile2"))
        .expect("load2");
    let value = vm.run().expect("run2");
    assert_eq!(value.display_string(), "7");
}
