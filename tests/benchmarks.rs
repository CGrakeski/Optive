#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
//! 剩余 in-VM 微基准（fib / 空循环 / 算术 / 素数串行 / 解析）。
//! 调用循环、Channel 乒乓、`2..50001` 切块并行已迁到 `cargo bench --bench optive`。
//! Run with: cargo test --test benchmarks -- --ignored --nocapture

mod common;

use std::time::Instant;

use optive::run_source;

pub struct BenchStats {
    pub name: String,
    pub runs: usize,
    pub samples_ms: Vec<f64>,
}

impl BenchStats {
    pub fn run<F: FnMut()>(name: impl Into<String>, runs: usize, mut f: F) -> Self {
        let name = name.into();
        let mut samples_ms = Vec::with_capacity(runs);
        for _ in 0..runs {
            let start = Instant::now();
            f();
            samples_ms.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        Self {
            name,
            runs,
            samples_ms,
        }
    }

    #[must_use]
    pub fn avg_ms(&self) -> f64 {
        self.samples_ms.iter().sum::<f64>() / self.runs as f64
    }

    pub fn min_ms(&self) -> f64 {
        self.samples_ms
            .iter()
            .copied()
            .fold(f64::INFINITY, f64::min)
    }

    pub fn max_ms(&self) -> f64 {
        self.samples_ms
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max)
    }

    #[must_use]
    pub fn variance_ms(&self) -> f64 {
        let avg = self.avg_ms();
        self.samples_ms
            .iter()
            .map(|x| {
                let d = x - avg;
                d * d
            })
            .sum::<f64>()
            / self.runs as f64
    }

    #[must_use]
    pub fn stddev_ms(&self) -> f64 {
        self.variance_ms().sqrt()
    }

    pub fn report(&self) {
        println!(
            "{}: runs={}, avg={:.3}ms, min={:.3}ms, max={:.3}ms, stddev={:.3}ms, variance={:.3}ms²",
            self.name,
            self.runs,
            self.avg_ms(),
            self.min_ms(),
            self.max_ms(),
            self.stddev_ms(),
            self.variance_ms()
        );
    }
}

const FIB_SRC: &str = r"
func fib(n) {
    if (n <= 1) { return n }
    return fib(n - 1) + fib(n - 2)
}
fib(30)
";

const EMPTY_LOOP_SRC: &str = r"
loop (1000000) { }
42
";

const ARITH_LOOP_SRC: &str = r"
var sum = 0
loop (100000) {
    sum = sum + 1
}
sum
";

const NESTED_LOOP_1B_SRC: &str = r"
loop (1000) {
    {
        loop (1000) {
            {
                loop (1000) {
                }
            }
        }
    }
}
42
";

const PRIMES_SEQ_SRC: &str = r"
func is_prime(n) {
  if (n < 2) { return false }
  if (n == 2) { return true }
  if (n % 2 == 0) { return false }
  var d = 3
  loop {
    if (d * d > n) { break }
    if (n % d == 0) { return false }
    d = d + 2
  }
  return true
}

func count_primes() {
  var total = 0
  var n = 2
  loop {
    if (n > 50001) { break }
    if (is_prime(n)) { total = total + 1 }
    n = n + 1
  }
  return total
}

count_primes()
";

/// Run ignored benchmarks: `cargo test --test benchmarks -- --ignored --nocapture`
fn run_assert_bench(name: &str, runs: usize, src: &str, expect: &str) {
    let stats = BenchStats::run(name, runs, || {
        let v = run_source(src).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(v.display_string(), expect, "{name}");
    });
    stats.report();
}

#[test]
#[ignore = "slow benchmark; run with --ignored"]
fn bench_fib_30() {
    run_assert_bench("fib(30)", 20, FIB_SRC, "832040");
}

#[test]
#[ignore = "slow benchmark; run with --ignored"]
fn bench_fib_30_vm_only() {
    let program = optive::compile(FIB_SRC).expect("compile");
    let mut vm = optive::vm::Vm::new();
    vm.load_program(program).expect("load_program");
    let stats = BenchStats::run("fib(30) vm-only", 20, || {
        vm.reset_execution();
        let v = vm.run().expect("fib");
        assert_eq!(v.display_string(), "832040");
    });
    stats.report();
}

#[test]
#[ignore = "slow benchmark; run with --ignored"]
fn bench_empty_loop_1m() {
    run_assert_bench("empty_loop(1_000_000)", 10, EMPTY_LOOP_SRC, "42");
}

#[test]
#[ignore = "slow benchmark; run with --ignored"]
fn bench_arith_loop_100k() {
    run_assert_bench("arith_loop(100_000)", 15, ARITH_LOOP_SRC, "100000");
}

#[test]
#[ignore = "slow benchmark; run with --ignored"]
fn bench_parse_only_1k() {
    let src = "1 + 2 * 3\n";
    let stats = BenchStats::run("parse(1+2*3) x1000", 20, || {
        for _ in 0..1000 {
            optive::parse_program(src).expect("parse");
        }
    });
    stats.report();
}

#[test]
#[ignore = "slow benchmark; run with --ignored"]
fn bench_compile_run_simple() {
    let src = "func f(x) { return x + 1 }\nf(41)\n";
    let stats = BenchStats::run("compile+run(simple)", 30, || {
        let v = run_source(src).expect("run");
        assert_eq!(v.display_string(), "42");
    });
    stats.report();
}

#[test]
#[ignore = "slow benchmark; run with --ignored"]
fn bench_nested_loop_1b_vm_only() {
    let program = optive::compile(NESTED_LOOP_1B_SRC).expect("compile");
    let mut vm = optive::vm::Vm::new();
    vm.load_program(program).expect("load_program");

    let start = Instant::now();
    vm.reset_execution();
    let v = vm.run().expect("nested loop");
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;

    assert_eq!(v.display_string(), "42");
    println!(
        "nested_loop(1000x1000x1000) vm-only: 1 run, {:.3}ms ({:.3}s)",
        elapsed_ms,
        elapsed_ms / 1000.0
    );
}

#[test]
#[ignore = "slow benchmark; run with --ignored"]
fn bench_primes_seq() {
    run_assert_bench("primes_seq(2..50001)", 4, PRIMES_SEQ_SRC, "5133");
}

#[test]
#[ignore = "slow benchmark; run with --ignored"]
fn bench_primes_seq_vm_only() {
    let program = optive::compile(PRIMES_SEQ_SRC).expect("compile");
    let mut vm = optive::vm::Vm::new();
    vm.load_program(program).expect("load_program");
    let stats = BenchStats::run("primes_seq(2..50001) vm-only", 4, || {
        vm.reset_execution();
        let v = vm.run().expect("primes");
        assert_eq!(v.display_string(), "5133");
    });
    stats.report();
}

// ---------------------------------------------------------------------------
// token 宏基准（docs/design-token-macros.md §16）
// ---------------------------------------------------------------------------

const MACRO_CALL_SRC: &str = r#"
macro double(tokens) {
    let e = std.tokens.parse(tokens)
    quote with(v) {
        {
            let t = v
            t + t
        }
    }.bind(v = e)
}
var s = 0
loop (1000) {
    s = s + double{21}
}
s
"#;

/// 运行期宏调用：每次执行走 parse(quote/bind 构造) → eval 全链路。
/// Run with: cargo test --test benchmarks bench_macro_call_runtime -- --ignored --nocapture
#[test]
#[ignore = "slow benchmark; run with --ignored"]
fn bench_macro_call_runtime() {
    run_assert_bench("macro_call(1000 calls)", 10, MACRO_CALL_SRC, "42000");
}

const CONST_MACRO_COMPILE_SRC: &str = r#"
const macro mk(tokens) {
    let n = std.tokens.parse(tokens)
    quote with(v) { v * 2 }.bind(v = n)
}
let a = mk{1} + mk{2} + mk{3} + mk{4} + mk{5}
let b = mk{6} + mk{7} + mk{8} + mk{9} + mk{10}
let c = mk{11} + mk{12} + mk{13} + mk{14} + mk{15}
a + b + c
"#;

/// const macro 编译期展开成本：只测 compile（展开发生在编译期）。
/// Run with: cargo test --test benchmarks bench_const_macro_expand_compile -- --ignored --nocapture
#[test]
#[ignore = "slow benchmark; run with --ignored"]
fn bench_const_macro_expand_compile() {
    let stats = BenchStats::run("const_macro compile (15 expansions)", 30, || {
        let v = run_source(CONST_MACRO_COMPILE_SRC).expect("run");
        assert_eq!(v.display_string(), "240", "const macro result");
    });
    stats.report();
}

const QUOTE_BIND_SRC: &str = r#"
macro wrap(tokens) {
    let body = std.tokens.parse(tokens)
    quote(f) with(b) {
        func f(x) { return b }
    }.bind(b = body)
}
wrap{x + 1}
wrap{x + 2}
wrap{x + 3}
"#;

/// quote + 卫生重命名 + bind 的构造成本（3 次展开，单次 run_source 含编译）。
/// Run with: cargo test --test benchmarks bench_quote_bind_runtime -- --ignored --nocapture
#[test]
#[ignore = "slow benchmark; run with --ignored"]
fn bench_quote_bind_runtime() {
    let stats = BenchStats::run("quote+bind (3 expansions)", 30, || {
        run_source(QUOTE_BIND_SRC).expect("run");
    });
    stats.report();
}
