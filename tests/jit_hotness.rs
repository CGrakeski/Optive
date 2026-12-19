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
    use optive::coverage::{attach, CoverageState};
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
