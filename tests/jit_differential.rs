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
        trace: std::env::var_os("OPTIVE_JIT_TRACE").is_some(),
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

/// 安全点：单线程主纤程没有其它就绪任务时，长 native 循环执行到预算耗尽后
/// 继续留在 native（不无意义地回退解释器）；结果必须与纯解释器一致。
#[test]
fn safepoint_long_native_loop_without_ready_tasks_matches_interpreter() {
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
        assert!(stats.safepoints >= 1, "mode {mode:?}: {stats:?}");
        assert_eq!(stats.bails, 0, "mode {mode:?}: {stats:?}");
    }
}

/// M2：全局读写 helper、重函数入口、`CallGlobal` 调用点 IC、混合帧回退、
/// 冷指令（容器/结构体）回退与 `LoopCountdown` 原生循环，三态结果一致。
#[test]
fn m2_globals_calls_and_cold_fallback_match_modes() {
    let programs = [
        // 全局读写在轻量函数 JIT 内走 helper。
        r#"
var g = 0
func bump(n) { g = g + n
    return g }
var i = 0
var s = 0
while (i < 40) {
    s = bump(1)
    i = i + 1
}
[g, s]
"#,
        // 重函数调用轻量函数：CallGlobal 经 IC 原生调用。
        r#"
func inc(x) { x + 1 }
func twice(x) { inc(x) + inc(x) }
var i = 0
var t = 0
while (i < 40) {
    t = twice(i)
    i = i + 1
}
t
"#,
        // 容器 / 结构体冷指令在 JIT 内回退解释器。
        r#"
struct Pair {
    let a
    let b
}
func mix(a) { var xs = [a, a + 1]
    return xs[0] + xs[1] }
func sum_pair(x) { var p = Pair(x, x + 1)
    return p.a + p.b }
var i = 0
var acc = 0
while (i < 40) {
    acc = acc + mix(i) + sum_pair(i)
    i = i + 1
}
acc
"#,
        // LoopCountdown 原生循环。
        r#"
func countdown(n) {
    var s = 0
    loop (n) {
        s = s + 1
    }
    return s
}
countdown(2000) + countdown(100000)
"#,
    ];
    for program in programs {
        let expected = eval_in_mode(program, JitMode::Off);
        assert!(expected.is_ok(), "off mode failed: {expected:?}");
        for mode in [JitMode::Baseline, JitMode::Auto] {
            let (result, stats) = eval_in_mode_with_stats(program, mode);
            assert_eq!(result, expected, "mode {mode:?} diverged:/n{program}");
            assert!(
                stats.compiled >= 1,
                "mode {mode:?} compiled nothing: {stats:?}"
            );
        }
    }

    // 堆实参 / 字符串格式化函数不进 JIT 时仍由解释器正确执行。
    let heap_args = r#"
func join(a, b) { f"{a}-{b}" }
var i = 0
var last = ""
while (i < 30) {
    last = join(i, "x")
    i = i + 1
}
last
"#;
    let expected_heap = eval_in_mode(heap_args, JitMode::Off);
    assert!(expected_heap.is_ok(), "{expected_heap:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        assert_eq!(
            eval_in_mode(heap_args, mode),
            expected_heap,
            "mode {mode:?} diverged for heap args"
        );
    }

    // 深层 native 混合帧链（重函数递归 + 轻量被调函数）在除零处回退，
    // 错误信息与解释器执行一致。
    let deep_bail = r#"
func hl(x, d) { x / d }
func rec(n, d) {
    if n <= 0 { return hl(1, d) }
    return rec(n - 1, d) + 1
}
var i = 0
var t = 0
while (i < 30) {
    t = rec(4, 1)
    i = i + 1
}
rec(4, 0)
"#;
    let expected_err = eval_in_mode(deep_bail, JitMode::Off);
    assert!(expected_err.is_err(), "{expected_err:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(deep_bail, mode);
        assert_eq!(result, expected_err, "mode {mode:?} diverged error");
        assert!(stats.enters >= 1, "mode {mode:?}: {stats:?}");
        assert!(stats.bails >= 1, "mode {mode:?}: {stats:?}");
    }

    // 重函数应真正进入 native 并持续执行（不是每次都在入口回退）。
    let heavy_entry = r#"
func inc(x) { x + 1 }
func twice(x) { inc(x) + inc(x) }
var i = 0
var t = 0
while (i < 200) {
    t = twice(i)
    i = i + 1
}
t
"#;
    let (result, stats) = eval_in_mode_with_stats(heavy_entry, JitMode::Auto);
    assert!(result.is_ok(), "{result:?}");
    assert!(stats.compiled >= 2, "{stats:?}");
    assert!(
        stats.enters >= 100,
        "heavy function should enter native repeatedly: {stats:?}"
    );
    assert_eq!(
        stats.bails, 0,
        "heavy CallGlobal should stay native via IC: {stats:?}"
    );
}

/// M2：全局函数重绑定后共享纪元推进，已编译调用方的调用点 IC 失效并解析到新目标。
#[test]
fn m2_call_ic_invalidates_on_global_rebind() {
    let source = r#"
func a(x) { x + 1 }
func b(x) { x + 100 }
func apply(x) { return a(x) }
var i = 0
var first = 0
while (i < 60) {
    first = apply(i)
    i = i + 1
}
a = b
var second = apply(1)
[first, second]
"#;
    let expected = eval_in_mode(source, JitMode::Off);
    assert!(expected.is_ok(), "{expected:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(source, mode);
        assert_eq!(result, expected, "mode {mode:?} diverged after rebind");
        assert!(stats.compiled >= 2, "mode {mode:?}: {stats:?}");
        assert!(stats.enters >= 1, "mode {mode:?}: {stats:?}");
    }
}

/// M2：M:N worker 共享 JIT 纪元与已编译函数，并行执行结果与单线程解释器一致。
#[test]
fn m2_parallel_workers_match_interpreted_result() {
    let source = r#"
func sq(x) { return x * x + 1 }
func heavy(x) {
    var s = 0
    var i = 0
    while (i < 40) {
        s = s + sq(i + x)
        i = i + 1
    }
    return s
}
func worker(id, box, wg) {
    var acc = 0
    var k = 0
    while (k < 15) {
        acc = acc + heavy(id + k)
        k = k + 1
    }
    var g = box.lock()
    var rows = g.get()
    rows.append(acc)
    g.set(rows)
    g.unlock()
    wg.done()
}
func start_worker(id, box, wg) {
    go do { worker(id, box, wg) }
}
var box = Mutex([])
var wg = WaitGroup(2)
var wid = 0
loop (2) {
    start_worker(wid, box, wg)
    wid = wid + 1
}
var mainacc = 0
var k = 0
while (k < 15) {
    mainacc = mainacc + heavy(k)
    k = k + 1
}
wg.wait()
var g = box.lock()
var rows = g.get()
g.unlock()
var total = mainacc
var i = 0
while (i < len(rows)) {
    total = total + rows[i]
    i = i + 1
}
total
"#;
    let run = |mode: JitMode| -> (Result<String, String>, JitStats, usize) {
        let config = JitConfig {
            mode,
            tier1_threshold: 8,
            loop_sample_threshold: 4,
            trace: false,
        };
        let mut vm = optive::vm::Vm::with_workers(2).with_jit_config(config);
        let result = match optive::run_source_in_vm(&mut vm, source, "<m2-parallel>") {
            Ok(value) => Ok(value.display_string()),
            Err(error) => Err(error.message().to_string()),
        };
        (result, vm.jit_stats(), vm.helper_runs())
    };
    let (expected, _, _) = run(JitMode::Off);
    assert!(expected.is_ok(), "{expected:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats, helper_runs) = run(mode);
        assert_eq!(result, expected, "mode {mode:?} diverged in M:N");
        assert!(stats.compiled >= 1, "mode {mode:?}: {stats:?}");
        assert!(stats.enters >= 1, "mode {mode:?}: {stats:?}");
        assert!(helper_runs > 0, "mode {mode:?}: workers did not run tasks");
    }
}

/// M2 修复：解释器经融合热超指令 `H_CALL_SELF_FAST_SUB_IMM` 发起的递归边
/// （`fib(n - 1)` 等）在函数编译后必须进入 native，而不是整轮停留在解释器。
#[test]
fn m2_fused_self_call_enters_native_on_fresh_vm() {
    let source = r#"
func fib(n) {
    if n < 2 { return n }
    return fib(n - 1) + fib(n - 2)
}
fib(20)
"#;
    let expected = eval_in_mode(source, JitMode::Off);
    assert!(expected.is_ok(), "{expected:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(source, mode);
        assert_eq!(result, expected, "mode {mode:?} diverged");
        assert!(stats.compiled >= 1, "mode {mode:?}: {stats:?}");
        assert!(
            stats.enters >= 1,
            "fresh recursive fib must enter native after promotion: {stats:?}"
        );
        assert_eq!(stats.bails, 0, "mode {mode:?}: {stats:?}");
    }
}

/// LoadGlobal 内联缓存：稳定期间 native 快路径命中不调用 helper；
/// 任意全局写入推进 `global_epoch` 后缓存失效并在下一次读取重新解析。
#[test]
fn load_global_native_ic_hits_and_invalidates_on_write() {
    let source = r#"
var g = 7
func read_g() { return g }
var i = 0
var sum = 0
while (i < 40) {
    sum = sum + read_g()
    i = i + 1
}
let before = sum
g = 99
var j = 0
var tail = 0
while (j < 10) {
    tail = tail + read_g()
    j = j + 1
}
[before, tail, read_g()]
"#;
    let expected = eval_in_mode(source, JitMode::Off);
    assert_eq!(expected.as_deref(), Ok("[280, 990, 99]"));
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(source, mode);
        assert_eq!(result, expected, "mode {mode:?} diverged for global IC");
        assert!(stats.compiled >= 1, "mode {mode:?}: {stats:?}");
        assert!(stats.enters >= 1, "mode {mode:?}: {stats:?}");
        assert_eq!(
            stats.bails, 0,
            "global IC reads should stay native: {stats:?}"
        );
        assert!(
            stats.global_ic_misses >= 2,
            "expected slow-path fills before/after write: {stats:?}"
        );
    }
}

/// M2 修复：`%` / `/` 的内联整数快路径保持 Python 风格余数、精确整除与
/// 慢路径回退语义（非整商 / 除零 / 非内联输入）三态一致。
#[test]
fn m2_inline_mod_and_div_fast_paths_match_modes() {
    let inline_ints = r#"
func mod_pair(a, b) { return a % b }
func div_pair(a, b) { return a / b }
var i = 0
var acc = 0
while (i < 40) {
    acc = acc + mod_pair(-7, 3) + mod_pair(7, -3)
    acc = acc + mod_pair(-6, 3) + mod_pair(6, -3)
    acc = acc + mod_pair(123456789 + i, 97) + mod_pair(-123456789 - i, 97)
    acc = acc + div_pair(-9, 3) + div_pair(9, -3) + div_pair(100 + i * 4, 4)
    i = i + 1
}
acc
"#;
    let expected = eval_in_mode(inline_ints, JitMode::Off);
    assert!(expected.is_ok(), "{expected:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(inline_ints, mode);
        assert_eq!(result, expected, "mode {mode:?} diverged for mod/div");
        assert!(stats.enters >= 1, "mode {mode:?}: {stats:?}");
        assert_eq!(
            stats.bails, 0,
            "pure inline mod/div should not bail: {stats:?}"
        );
    }

    // 非整商、负数余数、零除与 BigInt 溢出：快路径条件不满足时回落，
    // 结果与错误文本必须与解释器一致。
    let edge_cases = r#"
func divv(a, b) { return a / b }
func modv(a, b) { return a % b }
var i = 0
var acc = 0
while (i < 20) {
    acc = acc + modv(-123456789, 97) + modv(123456789, -97)
    i = i + 1
}
acc
"#;
    let expected_edge = eval_in_mode(edge_cases, JitMode::Off);
    assert!(expected_edge.is_ok(), "{expected_edge:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        assert_eq!(
            eval_in_mode(edge_cases, mode),
            expected_edge,
            "mode {mode:?} diverged for negative mod"
        );
    }

    let inexact_div = r#"
func divv(a, b) { return a / b }
var i = 0
var s = 0
while (i < 20) {
    s = s + 7
    i = i + 1
}
[divv(7, 2), s]
"#;
    let expected_inexact = eval_in_mode(inexact_div, JitMode::Off);
    assert!(expected_inexact.is_ok(), "{expected_inexact:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, _) = eval_in_mode_with_stats(inexact_div, mode);
        assert_eq!(
            result, expected_inexact,
            "mode {mode:?} diverged for inexact div"
        );
    }

    let zero_div = r#"
func divv(a, b) { return a / b }
var i = 0
var s = 0
while (i < 20) {
    s = s + divv(9, 3)
    i = i + 1
}
divv(1, 0)
"#;
    let expected_err = eval_in_mode(zero_div, JitMode::Off);
    assert!(expected_err.is_err(), "{expected_err:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(zero_div, mode);
        assert_eq!(result, expected_err, "mode {mode:?} diverged error");
        assert!(stats.enters >= 1, "mode {mode:?}: {stats:?}");
        assert!(stats.bails >= 1, "mode {mode:?}: {stats:?}");
    }
}

/// 一元运算（取负、按位取反、严格布尔 `!`、真值 `not`）与整数位运算的
/// 内联快路径：纯内联输入不应回退，边界/错误路径仍与解释器一致。
#[test]
fn unary_and_bitwise_fast_paths_match_modes() {
    let source = r#"
func jit_neg(x) { return -x }
func jit_inv(x) { return ~x }
func jit_strict_not(x) { return !x }
func jit_truthy_not(x) { return not x }
var i = 0
var acc = 0
var flag = false
while (i < 64) {
    let n = i - 32
    acc = acc + jit_neg(n) + jit_inv(n)
    flag = jit_strict_not(i % 2 == 0)
    i = i + 1
}
[
    acc,
    flag,
    jit_truthy_not(0),
    jit_truthy_not(5),
    jit_truthy_not(true),
    jit_truthy_not(false),
    jit_truthy_not(none),
]
"#;
    let expected = eval_in_mode(source, JitMode::Off);
    assert!(expected.is_ok(), "{expected:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(source, mode);
        assert_eq!(result, expected, "mode {mode:?} diverged for unary ops");
        assert!(stats.compiled >= 1, "mode {mode:?}: {stats:?}");
        assert!(stats.enters >= 1, "mode {mode:?}: {stats:?}");
        assert_eq!(
            stats.bails, 0,
            "inline unary inputs should not bail: {stats:?}"
        );
    }

    let bitwise = r#"
func bitops(a, b) {
    return (a & b) + (a | b) + (a ^ b) + (a << b) + (a >> b)
}
var i = 0
var acc = 0
while (i < 64) {
    acc = acc + bitops(i, i % 4)
    i = i + 1
}
acc
"#;
    let expected = eval_in_mode(bitwise, JitMode::Off);
    assert!(expected.is_ok(), "{expected:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(bitwise, mode);
        assert_eq!(result, expected, "mode {mode:?} diverged for bitwise ops");
        assert!(stats.compiled >= 1, "mode {mode:?}: {stats:?}");
        assert!(stats.enters >= 1, "mode {mode:?}: {stats:?}");
        assert_eq!(
            stats.bails, 0,
            "small inline bitwise/shift inputs should not bail: {stats:?}"
        );
    }
}

/// 溢出、超大移位与非布尔 `!`：快路径必须退到 helper/解释器并保持结果或错误文本。
#[test]
fn unary_and_bitwise_edge_cases_match_modes() {
    let neg_edge = r#"
func jit_neg(x) { return -x }
var i = 0
var s = 0
while (i < 20) {
    s = s + jit_neg(i)
    i = i + 1
}
[jit_neg(-4611686018427387904), jit_neg(4611686018427387903), s]
"#;
    let expected = eval_in_mode(neg_edge, JitMode::Off);
    assert!(expected.is_ok(), "{expected:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(neg_edge, mode);
        assert_eq!(result, expected, "mode {mode:?} diverged for neg edge");
        assert!(stats.enters >= 1, "mode {mode:?}: {stats:?}");
        assert!(stats.bails >= 1, "mode {mode:?}: {stats:?}");
    }

    let shift_edge = r#"
func jit_shl(a, b) { return a << b }
func jit_shr(a, b) { return a >> b }
var i = 0
var s = 0
while (i < 20) {
    s = s + jit_shl(1, i % 4) + jit_shr(-7, i % 3)
    i = i + 1
}
[
    jit_shl(1, 62),
    jit_shl(1, 63),
    jit_shl(0, 64),
    jit_shl(-1, 2),
    jit_shr(-1, 70),
    jit_shr(7, 90),
    s,
]
"#;
    let expected = eval_in_mode(shift_edge, JitMode::Off);
    assert!(expected.is_ok(), "{expected:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(shift_edge, mode);
        assert_eq!(result, expected, "mode {mode:?} diverged for shift edge");
        assert!(stats.enters >= 1, "mode {mode:?}: {stats:?}");
    }

    let wrong_not = r#"
func jit_strict_not(x) { return !x }
var i = 0
var flag = true
while (i < 20) {
    flag = jit_strict_not(true)
    i = i + 1
}
jit_strict_not(0)
"#;
    let expected = eval_in_mode(wrong_not, JitMode::Off);
    assert!(expected.is_err(), "{expected:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(wrong_not, mode);
        assert_eq!(result, expected, "mode {mode:?} diverged for !int error");
        assert!(stats.enters >= 1, "mode {mode:?}: {stats:?}");
        assert!(stats.bails >= 1, "mode {mode:?}: {stats:?}");
    }

    let negative_shift = r#"
func jit_shl(a, b) { return a << b }
var i = 0
var s = 0
while (i < 20) {
    s = s + jit_shl(1, 3)
    i = i + 1
}
jit_shl(1, -1)
"#;
    let expected = eval_in_mode(negative_shift, JitMode::Off);
    assert!(expected.is_err(), "{expected:?}");
    for mode in [JitMode::Baseline, JitMode::Auto] {
        let (result, stats) = eval_in_mode_with_stats(negative_shift, mode);
        assert_eq!(
            result, expected,
            "mode {mode:?} diverged for negative shift error"
        );
        assert!(stats.enters >= 1, "mode {mode:?}: {stats:?}");
    }
}
