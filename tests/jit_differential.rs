//! 三态差分 harness（M0）：
//! 当前阶段 `Baseline` / `Auto` 与 `Off` 都走解释器，因此结果必须逐字一致；
//! M1 接入 T1 后，同一组断言直接成为 JIT 与解释器的语义差分测试。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use optive::jit::{JitConfig, JitMode};

fn eval_in_mode(source: &str, mode: JitMode) -> Result<String, String> {
    let config = JitConfig {
        mode,
        tier1_threshold: 8,
        loop_sample_threshold: 4,
        trace: false,
    };
    let mut vm = optive::vm::Vm::new().with_jit_config(config);
    match optive::run_source_in_vm(&mut vm, source, "<differential>") {
        Ok(value) => Ok(value.display_string()),
        Err(error) => Err(error.message().to_string()),
    }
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
