#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::dbg_macro
)]
use std::sync::Arc;
use std::time::Duration;

use criterion::{BenchmarkId, Criterion, SamplingMode, black_box, criterion_group, criterion_main};
use optive::run_source;
use optive::run_source_in_vm;
use optive::vm::Vm;

const FIB: &str = r"
func fib(n) {
    if (n <= 1) { return n }
    return fib(n - 1) + fib(n - 2)
}
fib(35)
";

const FIB_30: &str = r"
func fib(n) {
    if (n <= 1) { return n }
    return fib(n - 1) + fib(n - 2)
}
fib(30)
";

const EMPTY_LOOP: &str = r"
loop (1000000) { }
42
";

const ARITH_LOOP: &str = r"
var sum = 0
loop (100000) { sum = sum + 1 }
sum
";

const CALL_LOOP: &str = r"
func id(x) { return x }
var n = 0
loop (50000) {
    n = id(n + 1)
}
n
";

const CHANNEL_PING: &str = r"
const N = 20000
let a = Channel(1)
let b = Channel(1)
go do {
  var i = 0
  loop (N) {
    a.send(i)
    let _ = b.recv()
    i = i + 1
  }
}
var i = 0
loop (N) {
  let x = a.recv()
  b.send(x)
  i = i + 1
}
N
";

const IS_PRIME: &str = r"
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
";

const COMPILE_RUN_SIMPLE: &str = "func f(x) { return x + 1 }\nf(41)\n";

const NESTED_LOOP_VM_ONLY: &str = r"
loop (100) {
    {
        loop (100) {
            {
                loop (100) {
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

const MACRO_CALL: &str = r#"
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

const CONST_MACRO_COMPILE: &str = r#"
const macro mk(tokens) {
    let n = std.tokens.parse(tokens)
    quote with(v) { v * 2 }.bind(v = n)
}
let a = mk{1} + mk{2} + mk{3} + mk{4} + mk{5}
let b = mk{6} + mk{7} + mk{8} + mk{9} + mk{10}
let c = mk{11} + mk{12} + mk{13} + mk{14} + mk{15}
a + b + c
"#;

const QUOTE_BIND: &str = r#"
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

/// π(100001) = 9592（100001 非素数）。串行与并行必须同值。
const PRIMES_TO: u32 = 100_001;
const PRIMES_EXPECT: &str = "9592";

/// 较小区间 + 固定 8 个 `go` 切块。测启动税，不测加速比。
fn parallel_primes_chunked_src(to: u32) -> String {
    format!(
        r"
const FROM = 2
const TO = {to}
const WORKERS = 8
{IS_PRIME}
func worker(id, lo, hi, box, wg) {{
  var n = lo
  var local = 0
  loop {{
    if (n > hi) {{ break }}
    if (is_prime(n)) {{ local = local + 1 }}
    n = n + 1
  }}
  let g = box.lock()
  var rows = g.get()
  rows.append(local)
  g.set(rows)
  g.unlock()
  wg.done()
}}

func start_worker(id, lo, hi, box, wg) {{
  go do {{ worker(id, lo, hi, box, wg) }}
}}

let box = Mutex([])
let wg = WaitGroup(WORKERS)
let span = TO - FROM + 1
let chunk = span / WORKERS
var wid = 0
loop (WORKERS) {{
  let lo = FROM + wid * chunk
  let hi = lo + chunk - 1
  start_worker(wid, lo, hi, box, wg)
  wid = wid + 1
}}
wg.wait()
let g = box.lock()
let rows = g.get()
g.unlock()
var total = 0
var i = 0
loop {{
  if (i >= len(rows)) {{ break }}
  total = total + rows[i]
  i = i + 1
}}
total
"
    )
}

/// 无 `go` 的单循环。加速比的分子。
///
/// 只扫奇数（2 单独计入）：与并行相同的试除量。若串行仍走 `n+=1`，
/// 偶数 worker 在 `n=2+id; n+=N`（N 为偶数）下几乎不做试除，加速比会被钉死。
fn sequential_primes_src(to: u32) -> String {
    format!(
        r"
const TO = {to}
{IS_PRIME}
func count_primes() {{
  var total = 1
  var n = 3
  loop {{
    if (n > TO) {{ break }}
    if (is_prime(n)) {{ total = total + 1 }}
    n = n + 2
  }}
  return total
}}
count_primes()
"
    )
}

/// `tasks` 个 `go`，在奇数上轮转：`n = 3+2*id; n += 2*tasks`。任务数 = OS worker。
fn cyclic_primes_src(to: u32, tasks: usize) -> String {
    format!(
        r"
const TO = {to}
const STEP = {tasks}
const ODD_STEP = STEP + STEP
{IS_PRIME}
func worker(id, box, wg) {{
  var n = 3 + id * 2
  var local = 0
  if (id == 0) {{ local = 1 }}
  loop {{
    if (n > TO) {{ break }}
    if (is_prime(n)) {{ local = local + 1 }}
    n = n + ODD_STEP
  }}
  let g = box.lock()
  var rows = g.get()
  rows.append(local)
  g.set(rows)
  g.unlock()
  wg.done()
}}

func start_worker(id, box, wg) {{
  go do {{ worker(id, box, wg) }}
}}

let box = Mutex([])
let wg = WaitGroup(STEP)
var wid = 0
loop (STEP) {{
  start_worker(wid, box, wg)
  wid = wid + 1
}}
wg.wait()
let g = box.lock()
let rows = g.get()
g.unlock()
var total = 0
var i = 0
loop {{
  if (i >= len(rows)) {{ break }}
  total = total + rows[i]
  i = i + 1
}}
total
"
    )
}

fn run_primes(workers: usize, src: &str) {
    let mut vm = Vm::with_workers(workers);
    let v = run_source_in_vm(&mut vm, src, "<bench>").unwrap();
    black_box(v);
}

fn bench_reused_vm(bencher: &mut criterion::Bencher<'_>, os_workers: usize, src: &str) {
    let compiled = optive::compile(src).expect("compile primes");
    let mut vm = Vm::with_workers(os_workers);
    vm.source_file = "<bench>".into();
    vm.current_source = Some(Arc::from(src));
    vm.load_program(compiled).expect("load primes");
    let warm = vm.run().expect("primes warmup");
    assert_eq!(
        warm.display_string(),
        PRIMES_EXPECT,
        "prime count must match sequential and parallel"
    );
    black_box(warm);
    bencher.iter(|| {
        vm.reset_script_bindings();
        let v = vm.run().unwrap();
        black_box(v);
    });
}

fn bench_run_source(c: &mut Criterion, name: &str, src: &'static str) {
    c.bench_function(name, |b| {
        b.iter(|| {
            let v = run_source(src).unwrap();
            black_box(v);
        });
    });
}

fn bench_fib(c: &mut Criterion) {
    bench_run_source(c, "fib(35)", FIB);
}

fn bench_empty_loop(c: &mut Criterion) {
    bench_run_source(c, "empty_loop(1_000_000)", EMPTY_LOOP);
}

fn bench_arith_loop(c: &mut Criterion) {
    bench_run_source(c, "arith_loop(100_000)", ARITH_LOOP);
}

fn bench_function_call(c: &mut Criterion) {
    c.bench_function("function_call_loop(50_000)", |b| {
        b.iter(|| {
            let v = run_source(CALL_LOOP).unwrap();
            assert_eq!(v.display_string(), "50000");
            black_box(v);
        });
    });
}

/// P0 护栏：首次编译 + 运行（默认 JIT 阈值下最容易暴露编译延迟）。
fn bench_cold_start(c: &mut Criterion) {
    c.bench_function("cold_start(compile+run,fib(30))", |b| {
        b.iter(|| {
            let v = run_source(FIB_30).expect("fib30");
            assert_eq!(v.display_string(), "832040");
            black_box(v);
        });
    });
}

/// P0 护栏：浅函数调用循环（T1 入口开销最容易抵消收益的场景）。
fn bench_shallow_call(c: &mut Criterion) {
    c.bench_function("shallow_call_loop(50_000)", |b| {
        b.iter(|| {
            let v = run_source(CALL_LOOP).expect("call loop");
            assert_eq!(v.display_string(), "50000");
            black_box(v);
        });
    });
}

/// P0 护栏：顶层脚本循环（M5 OSR 之前的基线，当前仍在解释器执行）。
fn bench_top_level_loop(c: &mut Criterion) {
    c.bench_function("top_level_loop(1_000_000)", |b| {
        b.iter(|| {
            let v = run_source(EMPTY_LOOP).expect("empty loop");
            assert_eq!(v.display_string(), "42");
            black_box(v);
        });
    });
    c.bench_function("top_level_arith_loop(100_000)", |b| {
        b.iter(|| {
            let v = run_source(ARITH_LOOP).expect("arith loop");
            assert_eq!(v.display_string(), "100000");
            black_box(v);
        });
    });
}

fn bench_fib_vm_only(c: &mut Criterion) {
    let program = optive::compile(FIB_30).expect("compile fib");
    let mut vm = Vm::new();
    vm.source_file = "<bench-fib-vm-only>".into();
    vm.current_source = Some(Arc::from(FIB_30));
    vm.load_program(program).expect("load fib");
    let warm = vm.run().expect("fib warmup");
    assert_eq!(warm.display_string(), "832040");
    black_box(warm);

    let mut group = c.benchmark_group("fib(30)_vm_only");
    group.sample_size(10);
    group.sampling_mode(SamplingMode::Flat);
    group.bench_function("reused_vm", |b| {
        b.iter(|| {
            vm.reset_execution();
            let v = vm.run().expect("fib");
            assert_eq!(v.display_string(), "832040");
            black_box(v);
        });
    });
    group.finish();
}

fn bench_parse_only(c: &mut Criterion) {
    c.bench_function("parse(1+2*3)_x1000", |b| {
        b.iter(|| {
            for _ in 0..1000 {
                black_box(optive::parse_program("1 + 2 * 3\n").expect("parse"));
            }
        });
    });
}

fn bench_compile_run_simple(c: &mut Criterion) {
    c.bench_function("compile+run(simple)", |b| {
        b.iter(|| {
            let v = run_source(black_box(COMPILE_RUN_SIMPLE)).expect("run");
            assert_eq!(v.display_string(), "42");
            black_box(v);
        });
    });
}

fn bench_nested_loop_vm_only(c: &mut Criterion) {
    let program = optive::compile(NESTED_LOOP_VM_ONLY).expect("compile nested loop");
    let mut vm = Vm::new();
    vm.source_file = "<bench-nested-vm-only>".into();
    vm.current_source = Some(Arc::from(NESTED_LOOP_VM_ONLY));
    vm.load_program(program).expect("load nested loop");
    let warm = vm.run().expect("nested loop warmup");
    assert_eq!(warm.display_string(), "42");
    black_box(warm);

    let mut group = c.benchmark_group("nested_loop(100x100x100)_vm_only");
    group.sample_size(10);
    group.sampling_mode(SamplingMode::Flat);
    group.bench_function("reused_vm", |b| {
        b.iter(|| {
            vm.reset_execution();
            let v = vm.run().expect("nested loop");
            assert_eq!(v.display_string(), "42");
            black_box(v);
        });
    });
    group.finish();
}

fn bench_primes_seq(c: &mut Criterion) {
    let mut group = c.benchmark_group("primes_seq(2..50001)");
    group.sample_size(10);
    group.sampling_mode(SamplingMode::Flat);

    group.bench_function("fresh_vm", |b| {
        b.iter(|| {
            let v = run_source(PRIMES_SEQ_SRC).expect("primes");
            assert_eq!(v.display_string(), "5133");
            black_box(v);
        });
    });

    let program = optive::compile(PRIMES_SEQ_SRC).expect("compile primes");
    let mut vm = Vm::new();
    vm.source_file = "<bench-primes-seq>".into();
    vm.current_source = Some(Arc::from(PRIMES_SEQ_SRC));
    vm.load_program(program).expect("load primes");
    let warm = vm.run().expect("primes warmup");
    assert_eq!(warm.display_string(), "5133");
    black_box(warm);
    group.bench_function("reused_vm", |b| {
        b.iter(|| {
            vm.reset_execution();
            let v = vm.run().expect("primes");
            assert_eq!(v.display_string(), "5133");
            black_box(v);
        });
    });

    group.finish();
}

fn bench_token_macros(c: &mut Criterion) {
    let mut group = c.benchmark_group("token_macros");
    group.sample_size(10);
    group.sampling_mode(SamplingMode::Flat);

    group.bench_function("macro_call(1000 calls)", |b| {
        b.iter(|| {
            let v = run_source(MACRO_CALL).expect("macro call");
            assert_eq!(v.display_string(), "42000");
            black_box(v);
        });
    });

    group.bench_function("const_macro compile (15 expansions)", |b| {
        b.iter(|| {
            let v = run_source(CONST_MACRO_COMPILE).expect("const macro");
            assert_eq!(v.display_string(), "240");
            black_box(v);
        });
    });

    group.bench_function("quote+bind (3 expansions)", |b| {
        b.iter(|| {
            black_box(run_source(QUOTE_BIND).expect("quote bind"));
        });
    });

    group.finish();
}

fn bench_channel_ping(c: &mut Criterion) {
    let mut group = c.benchmark_group("channel_ping_20000");
    group.sampling_mode(SamplingMode::Flat);
    // 乒乓是单临界路径（调度税），每次 ~60–110ms：用 Flat 采样 + 20 样本收敛置信区间。
    group.sample_size(20);
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(8));
    for w in [1usize, 4] {
        group.bench_with_input(
            BenchmarkId::from_parameter(format!("workers={w}")),
            &w,
            |b, &workers| {
                b.iter(|| {
                    let mut vm = Vm::with_workers(workers);
                    let v = run_source_in_vm(&mut vm, CHANNEL_PING, "<bench-ping>").unwrap();
                    assert_eq!(v.display_string(), "20000");
                    black_box(v);
                });
            },
        );
    }
    group.finish();
}

/// `[2, 50001]` 固定 8 个 `go` 切块。每次迭代新建 VM / 线程池。
/// 测启动税 + 加 OS worker；不要当公平加速比。8 worker 可以慢于 4。
fn bench_parallel_primes_50001(c: &mut Criterion) {
    let src = parallel_primes_chunked_src(50_001);
    let warm = {
        let mut vm = Vm::with_workers(1);
        run_source_in_vm(&mut vm, &src, "<bench>").unwrap()
    };
    assert_eq!(warm.display_string(), "5133");
    black_box(warm);

    let mut group = c.benchmark_group("parallel_primes_to_50001");
    group.sample_size(10);
    group.sampling_mode(SamplingMode::Flat);
    group.warm_up_time(Duration::from_secs(2));
    group.measurement_time(Duration::from_secs(8));
    for w in [1usize, 2, 4, 8] {
        group.bench_with_input(
            BenchmarkId::from_parameter(format!("workers={w}")),
            &w,
            |b, &workers| {
                b.iter(|| run_primes(workers, &src));
            },
        );
    }
    group.finish();
}

fn bench_parallel_primes(c: &mut Criterion) {
    let src = parallel_primes_chunked_src(10_001);
    let mut group = c.benchmark_group("parallel_primes_to_10001");
    group.sample_size(10);
    group.sampling_mode(SamplingMode::Flat);
    group.bench_function("workers=1", |b| b.iter(|| run_primes(1, &src)));
    group.bench_function("workers=4", |b| b.iter(|| run_primes(4, &src)));
    group.finish();
}

/// 加速比 = sequential / par/N。串行无 `go`；并行 `go` 个数 = OS worker，奇数轮转划分。
fn bench_primes_speedup(c: &mut Criterion) {
    let mut group = c.benchmark_group("primes_to_100001");
    group.sample_size(10);
    group.sampling_mode(SamplingMode::Flat);
    group.warm_up_time(Duration::from_secs(2));
    group.measurement_time(Duration::from_secs(12));

    let seq = sequential_primes_src(PRIMES_TO);
    group.bench_function("sequential", |b| bench_reused_vm(b, 1, &seq));

    for n in [2usize, 4, 8] {
        let src = cyclic_primes_src(PRIMES_TO, n);
        group.bench_with_input(BenchmarkId::new("par", n), &n, |b, &w| {
            bench_reused_vm(b, w, &src);
        });
    }
    group.finish();
}

fn bench_containers(c: &mut Criterion) {
    let mut group = c.benchmark_group("containers");
    group.sampling_mode(SamplingMode::Flat);
    group.sample_size(20);
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(3));
    let decks = [
        (
            "deque(20k append/appendleft/pop/popleft)",
            r#"
let d = deque()
for (i in std.math.range(20000)) {
    d.append(i)
}
var s = 0
for (i in std.math.range(20000)) {
    d.appendleft(i)
    s = s + d.pop()
}
while (len(d) > 0) {
    s = s + d.popleft()
}
s
"#,
        ),
        (
            "heap(20k push/pop)",
            r#"
let h = heap()
for (i in std.math.range(20000)) {
    h.push((i * 7919) % 20001)
}
var s = 0
while (len(h) > 0) {
    s = s + h.pop()
}
s
"#,
        ),
        (
            "set(20k add/contains/union)",
            r#"
let a = set()
for (i in std.math.range(20000)) {
    a.add((i * 7919) % 20001)
}
let b = set()
for (i in std.math.range(10000)) {
    b.add(i)
}
let c = a.union(b)
var s = 0
for (x in a) {
    if (x in b) { s = s + 1 }
}
s + len(c)
"#,
        ),
    ];
    for (name, src) in decks {
        let compiled = optive::compile(src).expect("compile container bench");
        let mut vm = Vm::with_workers(1);
        vm.source_file = "<bench>".into();
        vm.current_source = Some(Arc::from(src));
        vm.load_program(compiled).expect("load container bench");
        let warm = vm.run().expect("container bench warmup");
        black_box(warm);
        group.bench_function(name, |b| {
            b.iter(|| {
                vm.reset_script_bindings();
                let v = vm.run().unwrap();
                black_box(v);
            });
        });
    }
    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .sample_size(20)
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(5));
    targets =
    bench_fib,
    bench_fib_vm_only,
    bench_empty_loop,
    bench_arith_loop,
    bench_function_call,
    bench_cold_start,
    bench_shallow_call,
    bench_top_level_loop,
    bench_parse_only,
    bench_compile_run_simple,
    bench_nested_loop_vm_only,
    bench_primes_seq,
    bench_token_macros,
    bench_channel_ping,
    bench_parallel_primes,
    bench_parallel_primes_50001,
    bench_primes_speedup,
    bench_containers
}
criterion_main!(benches);
