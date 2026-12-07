//! 回归测试：M:1（`Vm::with_workers(1)`，协作调度）下
//! 「多个 `go` 任务 + `Mutex` 共享累加 + `WaitGroup` 汇合」的并行脚本。
//!
//! 历史缺陷：任务在轻量函数（如 `is_prime`）内时间片挂起后，
//! `active_lightweight_func` 未随纤程保存/恢复；多任务交错运行时
//! 恢复的 `pc` 被套用到其它函数的 hot ops 流上，任务以
//! "no attribute get" / "comparison requires num" 等伪错误失败，
//! `wg.done()` 不再执行，`wg.wait()` 永远等不到 → DeadlockError。
//!
//! 触发条件：任务工作量足够大（`TO >= 8001`，单次时间片预算耗尽）
//! 且 `WORKERS > 1`（挂起与恢复之间有其它任务运行、改写宿主状态）。

use optive::run_source_in_vm;
use optive::vm::Vm;

fn src(to: u32, workers: u32) -> String {
    format!(
        r#"
const FROM = 2
const TO = {to}
const WORKERS = {workers}
func is_prime(n) {{
  if (n < 2) {{ return false }}
  if (n == 2) {{ return true }}
  if (n % 2 == 0) {{ return false }}
  var d = 3
  loop {{
    if (d * d > n) {{ break }}
    if (n % d == 0) {{ return false }}
    d = d + 2
  }}
  return true
}}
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
loop (len(rows)) {{
  total = total + rows[i]
  i = i + 1
}}
total
"#
    )
}

fn run(to: u32, workers: u32) -> i64 {
    let code = src(to, workers);
    let mut vm = Vm::with_workers(1);
    let result = run_source_in_vm(&mut vm, &code, "<m1_lock_waitgroup>")
        .unwrap_or_else(|e| panic!("TO={to} WORKERS={workers} failed: {}", e.message()));
    let v = result.display_string();
    v.parse::<i64>()
        .unwrap_or_else(|_| panic!("unexpected result {v:?} for TO={to} WORKERS={workers}"))
}

/// 修复前死锁的原始触发矩阵（`TO >= 8001` 且 `WORKERS > 1`）。
#[test]
fn m1_parallel_primes_no_deadlock() {
    for (to, workers) in [
        (10001u32, 8u32),
        (10001, 4),
        (10001, 2),
        (8001, 8),
        (50001, 8),
    ] {
        let count = run(to, workers);
        // 与单任务基准结果对齐（π(n) − 1，FROM=2 排除 1 的歧义由区间覆盖决定）；
        // 这里只做一致性断言：WORKERS=1 与多 worker 结果必须相同。
        let serial = run(to, 1);
        assert_eq!(
            count, serial,
            "parallel result mismatch for TO={to} (parallel={count}, serial={serial})"
        );
    }
}

/// 小工作量、多 worker 组合（修复前已通过，防止回归）。
#[test]
fn m1_parallel_primes_small_workloads() {
    for (to, workers) in [(5001u32, 8u32), (6001, 8), (7001, 8), (10001, 1)] {
        let count = run(to, workers);
        let serial = run(to, 1);
        assert_eq!(count, serial, "mismatch for TO={to} WORKERS={workers}");
    }
}

/// 临界区内持锁挂起 + 锁竞争的基本组合（原先由 vm_concurrency 覆盖，此处
/// 补充"锁内工作量较大 + WaitGroup 汇合"的显式用例）。
#[test]
fn m1_lock_held_across_suspend() {
    // 每个 worker 在锁内做一段足够触发时间片挂起的计算。
    let code = r#"
const WORKERS = 4
func busy(id, box, wg) {
  let g = box.lock()
  var n = 0
  loop (20000) { n = n + id }
  var rows = g.get()
  rows.append(n)
  g.set(rows)
  g.unlock()
  wg.done()
}
func start(id, box, wg) { go do { busy(id, box, wg) } }
let box = Mutex([])
let wg = WaitGroup(WORKERS)
var id = 0
loop (WORKERS) {
  start(id, box, wg)
  id = id + 1
}
wg.wait()
let g2 = box.lock()
let rows = g2.get()
len(rows)
"#;
    let mut vm = Vm::with_workers(1);
    let result = run_source_in_vm(&mut vm, code, "<m1_lock_held>")
        .unwrap_or_else(|e| panic!("lock-held-across-suspend failed: {}", e.message()));
    assert_eq!(result.display_string(), "4");
}
