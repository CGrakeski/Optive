//! 三态差分 harness（M0）：
//! 当前阶段 `Baseline` / `Auto` 与 `Off` 都走解释器，因此结果必须逐字一致；
//! M1 接入 T1 后，同一组断言直接成为 JIT 与解释器的语义差分测试。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use optive::jit::{JitConfig, JitMode, JitStats};

fn eval_in_mode_with_stats(source: &str, mode: JitMode) -> (Result<String, String>, JitStats) {
    let config = JitConfig {
        mode,
        tier1_threshold: 8,
        loop_sample_threshold: 4,
        trace: false,
    };
    let mut vm = optive::vm::Vm::new().with_jit_config(config);
    let result = match optive::run_source_in_vm(&mut vm, source, "<differential>") {
        Ok(value) => Ok(value.display_string()),
        Err(error) => Err(error.message().to_string()),
    };
    (result, vm.jit_stats())
}

fn eval_in_mode(source: &str, mode: JitMode) -> Result<String, String> {
    eval_in_mode_with_stats(source, mode).0
}

fn assert_modes_agree(source: &str) {
    let expected = eval_in_mode(source, JitMode::Off);
    assert!(
        expected.is_ok(),
        "off mode failed for source://n{source}//n{:?}",
        expected.err()
    );
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let actual = eval_in_mode(source, mode);
        assert_eq!(
            actual, expected,
            "mode {mode:?} diverged from off for source:\n{source}"
        );
    }
}

#[test]
fn hot_and_cold_programs_match_across_modes() {
    let programs = [
        // 数值 / 循环 / 调用
        r#"
func add(a, b) { a + b }
var total = 0
var i = 0
while (i < 100) {
    total = add(total, i)
    i = i + 1
}
total
"#,
        r#"
func fib(n) {
    if n < 2 { return n }
    return fib(n - 1) + fib(n - 2)
}
fib(12)
"#,
        // 精确数值：大整数与有理数不应因快路径改变语义
        r#"
let big = 9223372036854775807
[big + 1, 1 / 3 + 1 / 6, (2 ** 10) / 4, -7 % 3]
"#,
        // 异常 / try（当前不支持 JIT）
        r#"
func safe_div(a, b) {
    try {
        return a / b
    } catch (e) {
        return 0
    }
}
[safe_div(9, 3), safe_div(1, 0)]
"#,
        // 字符串 / 容器 / 闭包 / 生成器
        r#"
func make_adder(k) { return do (x) { x + k } }
let add5 = make_adder(5)
let xs = [add5(i) for (i in [1, 2, 3])]
[f"<{x}>" for (x in xs)]
"#,
        r#"
let g = (x * 2 for (x in [1, 2, 3]))
[item * 2 for (item in g)]
"#,
        // 结构体 / 方法
        r#"
struct Point {
    let x
    let y
    func len2(self) { return self.x * self.x + self.y * self.y }
}
Point(3, 4).len2()
"#,
    ];
    for program in programs {
        assert_modes_agree(program);
    }
}

#[test]
fn runtime_errors_match_across_modes() {
    let programs = [
        "throw ValueError(\"boom\")",
        "func f(a) { return a + 1 }\nf(\"not a number\")",
        "func f() { throw ValueError(\"inner\") }\nf()",
        "let xs = [1, 2]\nxs[5]",
    ];
    for program in programs {
        let expected = eval_in_mode(program, JitMode::Off);
        assert!(expected.is_err(), "expected error for: {program}");
        for mode in [JitMode::Baseline, JitMode::Auto] {
            assert_eq!(
                eval_in_mode(program, mode),
                expected,
                "mode {mode:?} diverged error for: {program}"
            );
        }
    }
}

fn fixtures() -> Vec<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("conformance");
    let mut files: Vec<_> = fs::read_dir(root)
        .expect("conformance/")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "tive"))
        .collect();
    files.sort();
    files
}

#[test]
fn conformance_fixtures_match_between_off_and_auto() {
    let files = fixtures();
    assert!(!files.is_empty(), "expected versioned conformance fixtures");
    for path in files {
        let source = fs::read_to_string(&path).expect("read fixture");
        let off = eval_in_mode(&source, JitMode::Off);
        let auto = eval_in_mode(&source, JitMode::Auto);
        assert_eq!(auto, off, "fixture {} diverged under auto", path.display());
    }
}

/// M1：确认三态差分确实走了 JIT 路径（进入 native 代码、发生回退），
/// 而不只是两边都留在解释器里碰巧一致。
#[test]
fn jit_enters_native_code_and_bails_equivalently() {
    // 纯内联整数循环 + 轻量调用：应只进入 JIT，不发生回退。
    let inline_only = r#"
func add(a, b) { a + b }
var total = 0
var i = 0
while (i < 200) {
    total = add(total, i)
    i = i + 1
}
total
"#;
    let (off, off_stats) = eval_in_mode_with_stats(inline_only, JitMode::Off);
    assert_eq!(off_stats.enters, 0);
    assert_eq!(off_stats.bails, 0);
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(inline_only, mode);
        assert_eq!(result, off, "mode {mode:?} diverged");
        assert!(stats.compiled >= 1, "mode {mode:?}: {stats:?}");
        assert!(stats.enters >= 1, "mode {mode:?}: {stats:?}");
    }

    // 溢出守卫回退：4000000000000000000 + 4000000000000000000 超出内联整数范围，
    // JIT 必须回退到解释器并从 add 的 PC 重新执行，得到相同的精确大整数结果。
    let overflow_bail = r#"
func bigadd(a, b) { a + b }
var i = 0
var t = 0
while (i < 30) {
    t = bigadd(4000000000000000000, 4000000000000000000)
    i = i + 1
}
t
"#;
    let (off, _) = eval_in_mode_with_stats(overflow_bail, JitMode::Off);
    assert!(off.is_ok(), "{off:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(overflow_bail, mode);
        assert_eq!(result, off, "mode {mode:?} diverged");
        assert!(stats.enters >= 1, "mode {mode:?}: {stats:?}");
        assert!(stats.bails >= 1, "mode {mode:?}: {stats:?}");
    }

    // 自递归帧链回退：热递归函数在深层除法出错时整条 native 帧链回退为
    // 解释器轻量帧链（含父帧栈前缀 `1 + ...`），最终错误信息与解释器一致。
    let recursive_bail = r#"
func rec(n, d) {
    if n <= 0 { return 1 / d }
    return 1 + rec(n - 1, d)
}
var i = 0
var t = 0
while (i < 20) {
    t = rec(5, 1)
    i = i + 1
}
rec(5, 0)
"#;
    let (off, _) = eval_in_mode_with_stats(recursive_bail, JitMode::Off);
    assert!(off.is_err(), "expected division error, got {off:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(recursive_bail, mode);
        assert_eq!(result, off, "mode {mode:?} diverged");
        assert!(stats.enters >= 1, "mode {mode:?}: {stats:?}");
        assert!(stats.bails >= 1, "mode {mode:?}: {stats:?}");
    }

    // 控制流合并（循环条件块 / 分支）在循环内反复执行，确认多块布局与
    // 溢出槽往返在热路径上同样保持一致。
    let loops_and_branches = r#"
func max(a, b) { if a > b { return a } return b }
func sum_to(n) {
    var i = 0
    var s = 0
    while (i < n) {
        s = s + max(i, 2)
        i = i + 1
    }
    return s
}
var k = 0
var acc = 0
while (k < 20) {
    acc = acc + sum_to(50)
    k = k + 1
}
acc
"#;
    let (off, _) = eval_in_mode_with_stats(loops_and_branches, JitMode::Off);
    assert!(off.is_ok(), "{off:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(loops_and_branches, mode);
        assert_eq!(result, off, "mode {mode:?} diverged");
        assert!(stats.enters >= 1, "mode {mode:?}: {stats:?}");
    }
}

/// 安全点回退：长循环在 JIT 内执行到预算耗尽时从循环头回退解释器，
/// 由解释器继续完成剩余迭代；结果必须与纯解释器一致，且确实发生过回退。
#[test]
fn safepoint_bail_from_long_native_loop_matches_interpreter() {
    let source = r#"
func sum_loop(n) {
    var i = 0
    var s = 0
    while (i < n) {
        s = s + i
        i = i + 1
    }
    return s
}
sum_loop(100000) + sum_loop(100000)
"#;
    let (off, _) = eval_in_mode_with_stats(source, JitMode::Off);
    assert!(off.is_ok(), "{off:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(source, mode);
        assert_eq!(result, off, "mode {mode:?} diverged");
        assert!(stats.compiled >= 1, "mode {mode:?}: {stats:?}");
        assert!(stats.bails >= 1, "mode {mode:?}: {stats:?}");
    }
}
