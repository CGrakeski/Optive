# Bug 报告：M:1 下 `WaitGroup` + `Mutex` 并行脚本死锁

- **状态**：**已修复**（2026-12-08，根因已证实并落地，见第 13 节）
- **记录时间**：2026-12-08
- **是否本次改动引入**：**否**（在 `117ebdd` 上同样复现，见"回归验证"）
- **发现途径**：`cargo bench --bench optive` 首次成功运行后，`parallel_primes_to_10001` / `parallel_primes_to_50001` 在 `workers=1` 之外的参数下崩溃

---

## 1. 现象

在 M:1（`Vm::with_workers(1)`，即可执行解释器的 `mn_parallel = false` 协作调度）下运行「多个 `go` 任务 + `Mutex` 共享累加 + `WaitGroup` 汇合」的脚本，
当任务总量超过某个规模时，主纤程在 `wg.wait()` 挂起后永远无法被唤醒，最终抛出：

```
DeadlockError: WaitGroup.wait blocked
```

调用点：

```
Traceback (most recent call last):
  File "<probe>", line 46, in <module>
    wg.wait()
    ^
DeadlockError: WaitGroup.wait blocked
```

## 2. 最小复现脚本

```tive
const FROM = 2
const TO = 10001       // 关键：>= 8001 触发
const WORKERS = 8      // 关键：> 1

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

func worker(id, lo, hi, box, wg) {
  var n = lo
  var local = 0
  loop {
    if (n > hi) { break }
    if (is_prime(n)) { local = local + 1 }
    n = n + 1
  }
  let g = box.lock()          // 共享 Mutex
  var rows = g.get()
  rows.append(local)
  g.set(rows)
  g.unlock()
  wg.done()
}

func start_worker(id, lo, hi, box, wg) {
  go do { worker(id, lo, hi, box, wg) }
}

let box = Mutex([])
let wg = WaitGroup(WORKERS)
let span = TO - FROM + 1
let chunk = span / WORKERS
var wid = 0
loop (WORKERS) {
  let lo = FROM + wid * chunk
  let hi = lo + chunk - 1
  start_worker(wid, lo, hi, box, wg)
  wid = wid + 1
}
wg.wait()
"ok"
```

运行（工作区内的诊断测试）：

```powershell
cargo test -j 1 --test m1_repeat_probe -- --nocapture
```

## 3. 触发条件矩阵（本机实测）

| `TO` | `WORKERS` | 结果 |
|---|---|---|
| 10001 | 8 | **死锁** |
| 10001 | 4 | **死锁** |
| 10001 | 2 | **死锁** |
| 10001 | 1 | 正常 |
| 8001 | 8 | **死锁** |
| 7001 | 8 | 正常 |
| 6001 | 8 | 正常 |
| 5001 | 8 | 正常 |

规律：

1. **单任务（`WORKERS=1`）永远正常** —— 不存在锁竞争。
2. **并发任务 + 足够大的工作量**（`TO >= 8001`，即每个 worker 处理约 1000 个数的试除）才死锁；小工作量正常。
3. 与 OS worker 数无关：矩阵全部在 `Vm::with_workers(1)`（M:1）下。

## 4. 回归验证（非本次改动引入）

在父提交 `117ebdd`（本次性能优化之前）上，用同一诊断测试跑出了**完全相同**的矩阵：

```
TO=10001 W=8 => ERR DeadlockError: WaitGroup.wait blocked
TO=10001 W=4 => ERR DeadlockError: WaitGroup.wait blocked
TO=10001 W=2 => ERR DeadlockError: WaitGroup.wait blocked
TO=10001 W=1 => ok ("ok")
TO=8001  W=8 => ERR DeadlockError: WaitGroup.wait blocked
TO=7001  W=8 => ok ("ok")
TO=6001  W=8 => ok ("ok")
TO=5001  W=8 => ok ("ok")
```

复现方式（临时 worktree）：

```powershell
git worktree add --detach D:/Optive/target-fix/old 117ebdd
copy tests\m1_repeat_probe.rs D:\Optive\target-fix\old\tests\
cd D:\Optive\target-fix\old
cargo test -j 1 --test m1_repeat_probe -- --nocapture
```

> 注意：更早的 `8ef03ca` 无法用同样方式构建（其 `Cargo.toml` 与父目录 `[workspace]` 冲突，需要先隔离 workspace），因此"最早存在版本"未进一步追溯。

## 5. 影响范围

- **基准**：`benches/optive.rs` 的
  - `parallel_primes_to_10001/workers=4`、
  - `parallel_primes_to_50001/workers={2,4,8}`（以及其中 `workers=1` 的 warm-up 之后的参数化项）
  在修复前无法完成，导致 `cargo bench --bench optive` 整体失败。
- **用户代码**：任何"`go` 多任务 + `Mutex` 临界区 + `WaitGroup` 汇合"的脚本，在单 worker（CI、默认 CLI 若为 M:1）下只要工作量够大就可能死锁。这是很常见的并行累加模式。
- **测试**：现有 `tests/vm_concurrency.rs`、`tests/vm_mn_parallel.rs` 未覆盖"锁内工作量足够大 + WaitGroup 汇合"的组合，所以长期未被 CI 发现。

## 6. 排查过程（已做）

1. 基准失败 → 定位到 `wg.wait()` 抛 `DeadlockError`。
2. 用 CLI 内联脚本跑同结构（`WORKERS=2, TO=5001`）**正常** → 排除语法/基本语义问题。
3. 参数化扫描 `TO ∈ {5001,6001,7001,8001,10001}` × `WORKERS ∈ {1,2,4,8}` → 得到第 3 节矩阵。
4. 在父提交 `117ebdd` 上复现 → 排除本次优化引入。
5. 排除 `go do { ... }` / `WaitGroup` 基本用法：`WORKERS=2` 的最小脚本在新旧二进制上均正常。

## 7. 根因假设（尚未证实，按可能性排序）

**假设 A（最可能）：M:1 协作调度下，持锁任务在临界区内被挂起，形成等待环。**

- `Mutex.lock()` 会让纤程挂起等待；`wg.wait()` 也会挂起主纤程。
- M:1 只有一个执行线程，调度器只能在"可运行"的纤程间切换。
- 若某个 worker 在**持有 Mutex 时**触发协作挂起点（tick 预算耗尽、GC safepoint、`lock` 竞争等），它被置为挂起；其余 worker 在 `lock()` 上等待；主纤程在 `wg.wait()` 等待 → 没有任何可运行纤程。
- 死锁检测器此时判定 `WaitGroup.wait blocked` 并报错。
- 这与"`TO` 越大越容易触发"一致：工作量越大，越可能在临界区附近命中 tick 预算/safepoint。

**假设 B：`WaitGroup.wait` 的 M:1 挂起路径没有把控制权交给 `go` 任务。**

- 但 `WORKERS=1` 与 `TO=5001` 都正常，说明基本交接可用；更可能是 A。

**假设 C：`Mutex` 的 guard 生命周期/`g.set(rows)` 与 `unlock` 顺序在 M:1 下未及时释放。**

- `rows.append(local)` 修改的是 `g.get()` 返回的共享列表；`g.set(rows)` 再写回。若实现里 `set` 触发挂起点，锁仍被持有。

## 8. 建议的下一步（修复方向）

1. **加日志确认假设 A**：在 `Mutex.lock/unlock`、`WaitGroup.wait/done`、调度器的挂起点（`tick_budget`、GC safepoint）打印纤程 id 与锁持有者，看挂起瞬间谁持锁。
2. **修复选项**：
   - 让 `Mutex` 临界区内的执行**不可挂起**（禁止 safepoint/预算切换，或把锁区视为调度器临界区）；或
   - 在 `Mutex.lock` 等待时显式检测"锁持有者不可运行"，报更明确的错误；或
   - 在 M:1 下让 `WaitGroup.wait` 主动推进 `go` 任务（类似 `await` 的驱动逻辑），避免"仅等待"。
3. **补回归测试**：把 `tests/m1_repeat_probe.rs` 改为正式用例（如 `tests/vm_m1_lock_waitgroup.rs`），覆盖 `TO=10001, WORKERS=8`，并保留多组小规模通过用例。
4. **验证基准**：修复后 `cargo bench --bench optive` 应能跑完 `parallel_primes_to_10001` 与 `parallel_primes_to_50001` 的全部 `workers` 项。

## 9. 临时规避

- 并行累加时**避免在锁内做长计算**：先在锁外算 `local`，只在锁内 `append`（本脚本已如此，仍触发）；更稳妥的是 **`WORKERS=1`** 或改用 `Channel`/原子操作累加。
- 基准侧：暂时只跑 `workers=1` 或 `TO <= 7001`；或给 `parallel_primes_*` 的 `workers>1` 项目前加 `#[ignore]`/跳过。

## 10. 相关文件

| 文件 | 说明 |
|---|---|
| `tests/m1_repeat_probe.rs` | 本次新增的**诊断测试**（可转正式回归用例）；当前未提交 |
| `benches/optive.rs` | 基准；本轮已修复两处 `let` 被赋值导致基准无法运行的缺陷（`ARITH_LOOP`、`CALL_LOOP` 的 `let` → `var`） |
| `src/runtime/concurrency.rs` | `Mutex`/`WaitGroup` 方法实现 |
| `src/runtime/scheduler.rs` | M:1 / M:N 调度、挂起与唤醒 |
| `src/runtime/vm.rs` | `wg.wait`/`lock` 的挂起路径、死锁检测 |
| `src/runtime/value.rs` | `MutexInner`/`SyncInner` 等同步对象 |

## 11. 附带发现（已修，供交接记录）

`benches/optive.rs` 中两段基准脚本把不可变绑定当计数器：

```tive
let sum = 0
loop (100000) { sum = sum + 1 }   // RuntimeError: cannot assign to const binding: sum
```

已改为 `var sum` / `var n`。该问题导致 `arith_loop`、`function_call_loop` 基准长期无法运行（旧二进制同样报错，非本次引入）。

## 12. 本次基准已获得的其余数据（供参考）

| 基准 | 结果（100×0.5s 采样，两次运行） |
|---|---|
| `fib(35)` | 1.076 s / 0.876 s |
| `empty_loop(1_000_000)` | 10.20 ms / 10.78 ms |
| `arith_loop(100_000)` | 3.00 ms / 3.18 ms |
| `function_call_loop(50_000)` | 8.6 ms |
| `channel_ping`（workers=1/4） | 101 ms / 176 ms |
| `parallel_primes_to_10001/workers=1` | **失败（本 bug）** |

---

## 13. 根因（已证实）与修复（2026-12-08）

**根因不在锁或调度器，而是纤程快照漏掉了 `active_lightweight_func`。**

排查结论（带日志实证）：

1. 死锁瞬间 `ready=0 fibers=0`、从未发生锁阻塞——8 个任务全部以异常失败（`no attribute get` / `comparison requires num`），`wg.done()` 未执行，`wg.wait()` 才报死锁。报告第 7 节假设 A/B/C 均不成立。
2. 失败任务在挂起前**已经跑错指令流**：任务在轻量函数 `is_prime` 内时间片挂起时，`self.pc` 是 **is_prime 的 hot ops 流索引**，而 `capture_fiber` 只保存了 `code/hot_ops/hot_args`，没保存 `active_lightweight_func`（hot 循环用它选择 `ops` 来源）。
3. `WORKERS=1` 时挂起→恢复之间无人改写该字段，残留值恰好正确 → 侥幸通过；`WORKERS>1` 时其它任务的运行把它改成自己的函数（或 None），恢复的 `pc=18` 被套到**别的函数的指令流**上 → 伪错误 → 任务死亡 → 死锁。
4. 这解释了触发矩阵：需要"工作量足够大（能在轻量函数内挂起）+ 多任务（挂起与恢复之间有其它任务运行）"。

**修复（`src/runtime/vm.rs`）**：

- `TaskFiber` 新增 `active_lightweight_func` 字段；`capture_fiber` 保存。
- `install_fiber` 恢复该字段（多任务/跨 worker 迁移下恢复的 `pc` 与指令流重新对齐）。
- `TaskRunCtx` 新增 `host_lightweight_func`；`capture_fiber` 把宿主的该字段归还为切入前快照值（任务运行期间它被任务的 setup/轻量调用改写，宿主继续执行模块 hot 流需要自己的值）。
- `install_fiber` 迁移改写底帧时同步改写 `saved_lightweight_func`（与 `saved_code` 等同一套"底帧 saved_* 属于当前宿主"语义，覆盖 M:N 跨 worker 场景）。

**验证**：

- 原 8 组触发矩阵（含 `TO=50001`）在 M:1 下全部 `ok`，且多 worker 与 `WORKERS=1` 结果一致。
- `tests/m1_repeat_probe.rs` 已转为正式回归用例 `tests/vm_m1_lock_waitgroup.rs`（3 个用例：死锁矩阵、小工作量组合、锁内跨挂起），临时诊断测试已删除。
- `cargo bench --bench optive` 的 `parallel_primes_to_10001` workers={1,4} 实测可完成（workers=4 修复前必死锁）。
- 相关回归批次全部通过：`vm_concurrency` / `vm_mn_parallel` / `vm_gc_mn` / `go_calls` / `vm_generators` / `stack_balance` / `timed_waits` / `cancel_flag` / `blocking_io` / `vm_ffi_parallel` 等。
