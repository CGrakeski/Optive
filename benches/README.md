# Benchmarks

Criterion harness: `cargo bench --bench optive`.

慢用例（`channel_ping_20000`、`parallel_primes_*`、`primes_to_100001`、`token_macros` 等）
显式使用 `SamplingMode::Flat`，其余默认组为 20 样本 / 5s；`benches/language_compare.rs`
统一 20 样本 / 6s / Flat。这样长耗时用例不会触发 Criterion 的
“Unable to complete N samples” 警告，置信区间也更稳定。

Tracked kernels: `fib(30)` / `fib(35)`, empty loop, arithmetic loop, function-call loop,
parse-only, compile+run simple, nested loop (vm-only), sequential primes,
token macros, channel ping-pong, parallel primes.

原 `tests/benchmarks.rs` 的测试基准已全部并入 Criterion，不再保留独立的 ignored 基准测试目标。重复项（`fib(30)` 的 `run_source` 变体由 `fib(35)` 覆盖，`empty_loop` / `arith_loop` 已存在）不重复建项：

- `fib(30)_vm_only/reused_vm`：编译并加载一次，每次迭代 `reset_execution()`，测复用 VM 的稳态递归。
- `parse(1+2*3)_x1000`：纯解析（每次迭代 1000 次）。
- `compile+run(simple)`：极小脚本的 compile + load + run。
- `nested_loop(100x100x100)_vm_only`：原 1000³ 单次基准在 Criterion 下缩为 100³，避免单样本耗时过长。
- `primes_seq(2..50001)`：`fresh_vm` / `reused_vm`，扫描全部整数 2..50001。
- `token_macros` 组：`macro_call(1000 calls)`、`const_macro compile (15 expansions)`、`quote+bind (3 expansions)`。

- `function_call_loop(50_000)`：`id(n+1)` 浅调用。
- `channel_ping_20000`：`workers=1` / `workers=4`，容量 1 的 Channel 乒乓（调度税，不是算术）。乒乓是单临界路径延迟基准，M:N 下已通过「同步挂起表 + 通知者本地认领宽限期」消除跨线程空转与任务在多 helper 间随机迁移；当前 release 参考值 `workers=1` ≈ 67 ms、`workers=4` ≈ 74 ms（约 1.1×，不再是 1.5×）。
- `parallel_primes_to_10001`：小核，固定 8 个 `go` 切块，每次迭代新建 VM。测启动税，**不要**用来谈加速比。
- `parallel_primes_to_50001`：与文档第 2.1–2.3 节同核（`[2, 50001]`、固定 8 个 `go`，OS worker = 1/2/4/8）。每次迭代新建 VM / 线程池，测启动税；8 worker 可以慢于 4。
- `primes_to_100001`：公平加速比。
  - `sequential`：无 `go`，只扫奇数（2 单独计入），`workers=1`
  - `par/2` `par/4` `par/8`：`go` 个数 = OS worker，奇数轮转 `n = 3+2*id; n += 2N`
  - 不要用 `n = 2+id; n += N`（N 为偶数时一半 worker 只碰到偶数，试除几乎全在奇数任务上，`par/2` 上限约 1×）
  - 采样前编译并建 VM；每次迭代 `reset_script_bindings` + `run`
  - 加速比 = \(T_{\text{sequential}} / T_{\text{par/N}}\)。`N` 不要超过物理核。

M:N 与这组核相关的运行时：独占 CPU `go` 不再每 8192 tick 切纤程；新任务进全局 injector；helper 在任务开始时拷贝脚本全局槽并本地化函数热码，避免热路径抢 `SharedMap` / 跨核 `Arc`；STW 只在预算耗尽时 poll，热回跳不再每条读 `stw_requested`。

本机全量 `cargo bench --bench optive`（JIT 引入前的解释器基线；2026-08-26 稍后，release，i7-11700K 8 物理核；Criterion 点估计）：

公平核 `primes_to_100001`（复用 VM）：

| 配置       | 时间    | 加速比    |
|------------|---------|-----------|
| sequential | 34.8 ms | 1.00×     |
| par/2      | 17.6 ms | **1.98×** |
| par/4      | 10.9 ms | **3.20×** |
| par/8      | 7.08 ms | **4.91×** |

切块 `parallel_primes_to_50001`（每次新建线程池；相对 1 worker）：21.7 / 14.1 / 10.6 / 29.5 ms → 1.00× / 1.53× / **2.04×** / 0.73×。

```bash
cargo bench --bench optive -- primes_to_100001
python tools/python-language-compare.py
```

Python 对照：`tools/python-language-compare.py`（`timeit`，同一奇数轮转，π=9592）；整进程启动对照用 `tools/startup-language-compare.py`。

## Regression

`tests/bench_regression.rs` runs small kernels under a generous wall-clock ceiling so CI catches catastrophic slowdowns, not micro-jitter.

当前主分支默认 `OPTIVE_JIT=auto`，上述 Criterion 基准默认在 JIT 下运行：热函数达到阈值后进入 T1 native；顶层简单脚本在循环采样变热后，于下一次 `run()` 入口通过脚本 OSR 进入 native。做解释器/JIT 对照时显式关闭或固定模式：

```bash
OPTIVE_JIT=off cargo bench --bench optive -- <filter>
OPTIVE_JIT=baseline cargo bench --bench optive -- <filter>
OPTIVE_JIT=auto cargo bench --bench optive -- <filter>
```

排查热点升级与编译/回退时可加 `OPTIVE_JIT_TRACE=1` 查看 stderr 上的 `jit_event=...` 日志（如 `jit_event=compile`、`jit_event=script_osr`）。完整机制见 [`docs/dev/jit.md`](../docs/dev/jit.md)。

指标采样 API 在 `src/runtime/metrics.rs`；当前 CLI 不会自动挂载 metrics，需要在嵌入或测试中调用 `metrics::attach` / `metrics::take_report`。
# Language comparison

`cargo bench --bench language_compare` measures precompiled Optive programs on a
reused single-worker VM. Run `python tools/python-language-compare.py` for the
matching precompiled CPython workloads. Compare medians from the same machine;
these are implementation benchmarks, not claims about every program.

The suite covers arithmetic and nested loops, calls, recursive `fib(25)` and
`fib(30)`, comprehensions/list construction, dictionary update and lookup,
string conversion/join, JSON round-trips, and exception handling. The
`lifecycle/*` Criterion group separately measures compilation and a fresh VM
compile/load/run cycle.

Real process startup is intentionally outside Criterion:

```powershell
cargo build --release --bin Optive
python .\tools\startup-language-compare.py
```

You can pass a non-default executable as the first argument. Startup figures
include OS process creation, CLI initialization, compilation, and execution;
antivirus and filesystem cache can materially affect them.
