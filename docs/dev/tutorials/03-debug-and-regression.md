# 03 · 调试与回归

## 本章目标

面对一个 Optive 缺陷或回归时，能够：

1. 先判断它属于解析/语义、运行时、JIT、GC、并发、能力还是包管理；
2. 选出最接近的现有测试目标，并用正确的环境变量做单因子对照；
3. 读懂词法/语法诊断、静态检查诊断、运行时异常与 traceback；
4. 使用 `OPTIVE_JIT_TRACE`、`OPTIVE_JIT`、`OPTIVE_GC_MODE`、`OPTIVE_WORKERS`、`OPTIVE_HOME` 等变量隔离问题，并了解 `OPTIVE_METRICS` 在当前源码中的真实接入方式；
5. 把一次故障收敛成最小、稳定、能防回归的测试。

## 前置知识

- 读过 [01 · 代码地图](01-code-tour.md)，知道 `Optive check` 走静态语义、直接运行走编译 + VM。
- 能运行单个 Cargo 集成测试，知道 `tests/common/mod.rs` 里 `assert_num`、`assert_text`、`run_with_caps`、`assert_caps_err` 与 `*_w1` 辅助的用途。
- 建议先读[测试指南](../testing.md)的“失败排查顺序”和[JIT 编译层](../jit.md)。

## 分步操作

### 第 1 步：先给故障分层

不要一上来就改代码。按下面的顺序做**只读诊断**，通常能在一两分钟内缩小范围：

| 现象 | 先做什么 | 再看哪里 |
| --- | --- | --- |
| 报错指向源码行列、插入符 `^` | 看是 `LexError`/`ParseError` 还是 `RuntimeError`；运行 `Optive check <file>` | `src/frontend/diagnostics.rs`、`src/cli/check.rs` |
| `Optive check` 报错但直接运行能跑 | 这是静态检查与运行时的差异（例如静态 arity、未定义名、未知 `std` 导出） | `src/semantic/names.rs`、`src/api_registry.rs` |
| 直接运行报错、`check` 通过 | 运行时/编译器问题；先把脚本缩到最小，再用 `-c` 复现 | `tests/vm_*.rs`、`src/compiler/`、`src/runtime/vm.rs` |
| 开 JIT 与 `OPTIVE_JIT=off` 结果不同 | JIT 问题：开 `OPTIVE_JIT_TRACE=1` 看 `jit_event=...` | `src/jit/`、`tests/jit_differential.rs` |
| 单 worker 正常、多 worker 异常（或反之） | 并发/调度/GC 问题；固定 `OPTIVE_WORKERS=1` 与多 worker 对照 | `tests/vm_concurrency.rs`、`tests/vm_mn_parallel.rs`、`tests/vm_gc_mn.rs` |
| 并发 GC 与 `OPTIVE_GC_MODE=stw` 结果不同 | GC 问题；固定 workers 与 GC 模式，检查环对象与 GC 根 | `src/runtime/gc.rs`、`tests/vm_gc_mode_compare.rs` |
| 沙箱/依赖下才失败，或权限与预期不符 | 能力问题；检查 `Capabilities` 与 CLI 标志 | `src/runtime/caps.rs`、`tests/vm_sandbox.rs` |
| 依赖、锁文件、索引、`Optive add`/`run` 失败 | 包管理问题；用独立 `OPTIVE_HOME` 与临时项目复现 | `src/cli/resolve.rs`、`src/cli/store.rs`、`tests/{cli_run,add_pack_search,file_git_dep,index_pack_dep,package_isolation,tag_only_version}.rs` |

几个快速分叉命令（在仓库根目录，`Optive` 换成你的二进制路径或 `cargo run --locked --bin Optive --`）：

```powershell
# 只看静态：不启动 VM
Optive check path/to/file.tive

# 强制解释器执行，作为语义对照
$env:OPTIVE_JIT = "off"
Optive path/to/file.tive
Remove-Item Env:OPTIVE_JIT

# 单 worker + STW，排除并行与并发 GC
$env:OPTIVE_WORKERS = "1"
$env:OPTIVE_GC_MODE = "stw"
Optive path/to/file.tive
Remove-Item Env:OPTIVE_WORKERS, Env:OPTIVE_GC_MODE

# 用独立 home，避免污染本机 pack/索引/REPL 状态
$env:OPTIVE_HOME = (Join-Path $PWD "target/tutorial-home")
Optive env
```

### 第 2 步：读懂四类错误

#### 1）词法与语法错误

- `src/frontend/error.rs` 的 `LexError::Message { line, column, message }` 与 `ParseError::Message { line, column, message }` 是结构化错误；
- `src/frontend/diagnostics.rs` 的 `format_lex_error` / `format_parse_error` 会渲染源码上下文、`file:line:column` 与插入符 `^`；
- 在 Rust 测试里，`common::parse_ok` / `parse_err` / `run_err` 只断言成功或失败；要锁定位与文案时，参考 `tests/diagnostic_loc_consistency.rs`、`tests/fstring_spec.rs`、`tests/string_escapes.rs` 的写法。

#### 2）静态检查诊断（`Optive check` / LSP）

`Optive check [path] [--json] [--deny-warnings]` 由 `src/cli/check.rs::cmd_check_with_options` 实现：

- 它先一次性读入目标集合的源码到 `docs`（URI → 源码），再逐文件调用 `lsp::diagnostics_in`，保证跨文件导入基于同一份项目快照；
- 每条诊断经 `semantic::diagnostic_metadata(message)` 映射为 `Severity`、`code`（如 `E0001`）、`help`，再经 `diagnostics::format_check_diagnostic` 渲染；
- `--json` 输出稳定 JSON 数组，字段为 `file`、`line`、`column`、`severity`、`code`、`message`、`help`；`--deny-warnings` 让警告也返回失败；
- 退出码与统计由 `errors`/`warnings` 决定，`Optive check` 不启动完整 VM。

常见静态诊断来源：`semantic::names::analyze_program`（未定义名、静态 arity、未知 `std` 导出等）、`check_function_descriptors`（`display_as` 必须编译期常量字符串）、`extra_pass` 与 `cross_module_exports`。如果错误来自 registry 的 arity，先检查 `src/api_registry.rs` 的签名是否与运行时一致（见第 02 章）。

#### 3）运行时错误与 traceback

`src/frontend/error.rs` 的 `RuntimeError` 有三个变体：`Host { kind, message }`、`AtLine { kind, message, line }` 与（启用 `python` feature 时的）`Foreign`。**用 `err.kind()` 取 `ExceptionKind`，用 `err.message()` 取正文，不要解析显示文本判断类型**；`err.uncaught_line()` 才负责拼出 `TypeName: 正文`。

当 `run_source_in_vm` 捕获到 `vm.run()` 的错误时：

1. `vm.take_error_stack()` 取出 `Vec<ErrorStackFrame>`（最旧调用在前；每帧含 `func`、`file`、`line`、`column`、可选的 `source`）；
2. `format_runtime_error` 把错误交给 `diagnostics::format_runtime_with_stack`（栈非空）或 `format_runtime_at_line`；
3. 默认布局（`src/custom/pack.rs` 的 `TracebackLayout` 默认值）是：

```text
Traceback (most recent call last):
  File "file.tive", line 6, in <module>
    print(f())
    ^
  File "file.tive", line 2, in f
    return 1 / 0
    ^
ZeroDivisionError: ...
```

其中 `File "{file}", line {line}, in {func}` 是默认帧格式，异常末行是 `{name}: {msg}`；具体文案可能被激活的定制包改写（`OPTIVE_CUSTOM` / `--custom`），所以断言时应优先锁关键片段（如 `in f`、行号、`Traceback`、异常类型），参考 `tests/diagnostics_consistency.rs` 的 `err_of` 辅助：

```rust
// 真实测试辅助节选：tests/diagnostics_consistency.rs
fn err_of(src: &str) -> String {
    let mut vm = Vm::new();
    run_source_in_vm(&mut vm, src, "<repl>")
        .expect_err("expected runtime error")
        .to_string()
}
```

该文件还覆盖了“调用者帧行号指向调用点”“`go` 任务失败保留任务帧”“caret 与源码行对齐”等易回归点。修改行号映射、异常格式化、异步任务错误传递时，优先运行它。

#### 4）Rust 侧 panic / 编译错误

- 测试里出现 Rust panic 时，用 `RUST_BACKTRACE=1 cargo test --locked --test <target> <filter> -- --nocapture` 获取 Rust 回溯；
- `src/lib.rs` 内部允许了部分 clippy lint，但测试文件通常显式 `#![allow(clippy::unwrap_used, ...)]`；新测试照抄目标文件顶部即可；
- 若问题是编译期断言/布局测试失败（例如 `FunctionObject` 大小），先确认是否改动了热点结构体字段顺序或类型，而不是急着更新断言。

### 第 3 步：按领域选测试与诊断工具

#### 解析 / 语义

```powershell
cargo test --locked --test lexer
cargo test --locked --test parser
cargo test --locked --test fmt
cargo test --locked --test fstring_spec --test string_escapes --test syntax_keywords
cargo test --locked --test semantic_differential
cargo test --locked --test diagnostics_consistency --test diagnostic_loc_consistency
cargo test --locked --test lsp
```

- `semantic_differential` 会对比普通执行、字节码缓存往返、`eval(std.ast.parse(...))` 与 AST roundtrip 的结果、输出与错误类型，适合发现“编译/格式化/缓存改变了语义”的问题；
- `tests/lsp.rs` 既测补全/悬停/签名帮助，也测 `diagnostics_*`；修改 `api_registry` 或语义检查后优先跑它；
- `Optive check --json` 适合脚本化比对诊断，`--deny-warnings` 用于把警告纳入门禁。

#### 运行时 / 编译器

```powershell
cargo test --locked --test vm_errors
cargo test --locked --test vm_arithmetic --test vm_collections --test vm_control
cargo test --locked --test vm_functions --test vm_import --test vm_builtins
cargo test --locked --test vm_stdlib_coverage --test vm_stdlib_deep --test vm_stdlib_ext
cargo test --locked --test stack_balance
cargo test --locked --test evaluation_consistency
```

- `stack_balance` 在编译期验证栈平衡，并断言了部分融合/`Suspend` 的指令形状；改 `codegen` 的栈操作后先跑它；
- `evaluation_consistency` 锁住 `eval(std.ast.parse(...))` 与普通求值一致；
- `vm_errors` 主要断言“会报错”，要锁具体类型与文案请用 `err.kind()` / `message()` 或参考 `diagnostics_consistency`。

#### JIT

```powershell
# 解释器 / baseline / auto 结果差分
$env:OPTIVE_JIT = "off"
cargo test --locked --test jit_differential
Remove-Item Env:OPTIVE_JIT
cargo test --locked --test jit_differential

# 热点升级、OSR、回退停用
cargo test --locked --test jit_hotness

# 观察事件（stderr，格式不保证稳定，不要当程序输入）
$env:OPTIVE_JIT_TRACE = "1"
cargo test --locked --test jit_differential jit_enters_native_code_and_bails_equivalently -- --nocapture
Remove-Item Env:OPTIVE_JIT_TRACE
```

（`tests/jit_differential.rs` 的 `eval_in_mode_with_stats` 会在 `OPTIVE_JIT_TRACE` 存在时把 `JitConfig.trace` 置为真；对 CLI 也可以先设置同名变量再运行一个包含热点循环的 `.tive` 文件。）

- 模式由 `JitConfig::from_env()`（`src/jit/mod.rs`）读取：`OPTIVE_JIT` 支持 `off`/`0`/`false`/`no`、`baseline`/`on`/`1`/`true`、`auto`/`tiered`；未知值打印告警并回退 `auto`；默认 `auto`；
- `OPTIVE_JIT_THRESHOLD`（默认 `1024`）是函数入口调用阈值，`OPTIVE_JIT_SAMPLE_THRESHOLD`（默认 `64`）是循环采样阈值；测试里通常通过 `JitConfig { tier1_threshold: 8, loop_sample_threshold: 4, .. }` 与 `Vm::with_jit_config` 加速触发，而不是改进程环境变量；
- `OPTIVE_JIT_TRACE` 识别 `1`/`true`/`on`/`yes`，事件包括 `jit_event=compile`、`script_hot`、`script_osr`（`status=compiled`、`skip` 或 `unsupported reason=...`）、`script_enter`、`script_enter_skip`、`unsupported`、`bail`（脚本 OSR 回退为 `name=<script-osr>`）、`deopt`、`grow_frames`；
- 回退不变量：任何快路径守卫失败都通过 `DeoptPoint` 回到解释器在对应字节码 PC 继续，结果/错误类型/副作用顺序必须与 `OPTIVE_JIT=off` 一致；连续回退达到 `BAIL_DEOPT_STREAK = 8` 后函数转入 `Deoptimized`，不再进入 native（成功原生返回会清零连续计数）；
- 脚本 OSR：首次 `run()` 中脚本采样变热后，在下一个 `H_GOTO` 回跳点（循环头）直接从当前解释器状态编译并进入 native（`tests/jit_hotness.rs::script_osr_compiles_in_single_run_at_loop_header`），支持普通 `while`、`loop(n)`（入口栈深 1）与直接 `range` 循环；不进入循环的短脚本不编译，编译后的脚本在后续 `run()` 从入口 `pc=0` 时可复用已编译入口；循环正常结束后的冷指令回退（如 `NewVar`、`CallGlobal`）允许后续新的顶层热循环再次触发 OSR，循环体内回退保持 `attempted` 不反复编译；`load_program` 会使旧 OSR 失效；单线程且无其它就绪任务时，JIT safepoint 不再因 `should_timeslice_preempt` 直接回退；
- 在 Rust 测试里可直接读 `vm.jit_stats()`（`JitStats`：`calls`、`samples`、`promotions`、`compiled`、`enters`、`bails`、`deopts`、`top_bail_pc`、`top_bail_count` 等）、`vm.jit_bail_hotspots()` 与 `vm.jit_top_bail()`；`FunctionObject.jit` 暴露 `state()`、`calls()`、`bails()`、`last_bail_pc()` 等。参考 `tests/jit_hotness.rs`。

#### GC

```powershell
# 并发模式正确性（默认即 concurrent；显式设置用于 CI 对照）
$env:OPTIVE_GC_MODE = "concurrent"
cargo test --locked --test vm_gc_mn
cargo test --locked --test vm_gc_mode_compare -- --skip compare_stw_vs_concurrent
Remove-Item Env:OPTIVE_GC_MODE

# 强制 STW 做对照
$env:OPTIVE_GC_MODE = "stw"
cargo test --locked --test vm_gc_mn
Remove-Item Env:OPTIVE_GC_MODE

# 独立测量工具
cargo run --locked --release --bin gc-baseline
cargo run --locked --release --bin gc-mode-compare -- --workers 2 --allocs 2000 --spinners 4
```

- `GcMode::from_env_str`（`src/runtime/gc.rs`）只把 `stw`/`stop`/`stop-the-world`/`serial` 识别为 STW，其余（含空值/未设置）都是 `Concurrent`；`GcMode::from_env()` 读取 `OPTIVE_GC_MODE`；M:1 或跟踪对象很少时，concurrent 模式会在收集路径上自适应回退为完整 STW；
- 触发与观察：`gc()` 内建执行一次收集并返回清理的对象数（`builtin_gc` → `vm.gc_collect()`），`tests/vm_gc_mn.rs` 用带自环的 list/dict/struct 断言 `cleared >= 1`；Rust 侧可读 `vm.gc.total_collects`、`total_cleared`、`total_stw_ns`、`stw_fallback_count` 等原子计数；
- 测试/嵌入可用 `Vm::with_workers_gc(workers, GcMode::Stw/Concurrent)`、`with_workers_gc_markers(workers, mode, markers)` 与 `with_gc_threshold(n)` 固定条件，避免依赖进程环境；`OPTIVE_GC_THRESHOLD`（默认 `8192`）控制自动 GC 阈值，`OPTIVE_GC_MARKERS` 控制并行 marker 数（默认 `num_cpus::get().clamp(1, 4)`），`OPTIVE_STW_TIMEOUT_MS`（默认 `2000`）控制等待非协作 FFI 的上限；
- `tests/vm_gc_mode_compare.rs::compare_stw_vs_concurrent` 是 `#[ignore]` 的对照测量，可用 `cargo test --locked --test vm_gc_mode_compare compare_stw_vs_concurrent -- --ignored --nocapture` 或 `gc-mode-compare` 二进制运行；正确性测试是默认运行的 `both_modes_run_alloc_storm`。

#### 并发 / 调度 / 取消 / 阻塞 I/O

```powershell
cargo test --locked --test vm_concurrency
cargo test --locked --test vm_mn_parallel
cargo test --locked --test vm_m1_lock_waitgroup
cargo test --locked --test cancel_flag
cargo test --locked --test blocking_io
cargo test --locked --test timed_waits
cargo test --locked --test http_managed --test sqlite_native_wait
```

- `OPTIVE_WORKERS`（`src/runtime/scheduler.rs::configured_workers`）：未设置或 `1` 保持 M:1 协作语义；`>1` 启动 helper worker 真正并行；`0` 表示 `num_cpus`（至少 1）；无法解析时回退为 `1`。默认 `1`，所以多数测试在 M:1 下运行；
- 顺序敏感的断言应固定 `workers=1`：测试里用 `tests/common/mod.rs` 的 `assert_num_w1` / `value_w1` / `assert_bool_w1` / `assert_text_w1` / `run_err_w1`，或直接 `Vm::with_workers(1)`。**不要**在并行运行的测试里调用 `std::env::set_var("OPTIVE_WORKERS", ...)`，会污染同进程其它测试；
- `OPTIVE_SUSPEND_BUDGET`（默认 `8192`）是协作预算；测试可用 `Vm::with_suspend_budget(n)` 固定更小的切片，或 `with_instruction_budget(n)` 给无限循环设上限；
- `OPTIVE_MAX_CALL_DEPTH`（默认 `10000`）限制解释器调用深度；
- M:1 调度/等待并发缺陷的回归位置是 [`tests/vm_m1_lock_waitgroup.rs`](../../../tests/vm_m1_lock_waitgroup.rs)（可配合阅读 `src/runtime/scheduler.rs` 的就绪队列/等待唤醒逻辑与 `src/runtime/vm.rs` 的 `run_blocking` / 纤程挂起恢复路径）；该文件覆盖了 `m1_parallel_primes_no_deadlock`、`m1_lock_held_across_suspend` 等场景。`tests/blocking_io.rs` 用独立线程/信号观察“阻塞等待时其它任务是否还能推进”，比单纯改 worker 数更稳定。

#### 能力（沙箱 / 权限）

```powershell
# 命令行对照（以实际文件/项目路径为准）
Optive run path/to/project --sandbox
Optive run path/to/project --no-network
Optive run path/to/project --sandbox --allow-path target/some-dir
Optive run path/to/project --trust-deps
cargo test --locked --test vm_sandbox
cargo test --locked --test vm_ffi
cargo test --locked --test blocking_io offloading_does_not_bypass_network_process_or_file_capabilities
```

- 默认本地脚本使用 `Capabilities::full()`；`--sandbox[=DIR]`、`--no-network`、`--no-ffi`、`--allow-ffi`、`--allow-path DIR`、`--trust-deps` 与 `--allow-dep-*` 由 `src/cli/caps.rs` 解析并构造 `Capabilities`（完整列表见[命令行手册](../../user/cli.md)与[安全与能力边界](../../user/security.md)）；
- 运行时检查在 `src/runtime/caps.rs`：网络、环境变量、子进程、FFI 与文件操作分别走对应网关；受限文件访问拒绝 `..`、按路径段拒绝符号链接/reparse point，且不完整的 OS 沙箱语义（如并发 rename）已在源码注释中说明，不要在文档里过度承诺；
- 测试用 `common::run_with_caps(source, caps)` 与 `common::assert_caps_err(source, caps, "关键字")`；`Capabilities::sandbox(vec![root])` 构造受限集合。`tests/blocking_io.rs` 的 `offloading_does_not_bypass_network_process_or_file_capabilities` 专门验证“把工作丢到 I/O 线程池不会绕过能力检查”。

#### 包管理 / CLI

```powershell
# 看当前生效的全局路径与索引配置
Optive env

# 项目依赖与锁文件
Optive deps -v
Optive deps doctor -v
Optive update --dry-run -v
Optive cache gc --dry-run

# 测试
cargo test --locked --test cli_run
cargo test --locked --test add_pack_search --test file_git_dep --test index_pack_dep
cargo test --locked --test package_isolation --test tag_only_version
```

- `OPTIVE_HOME` 决定全局 `pack/`、`custom/`、`Config.toml`、`index.db` 与 REPL 历史的根（`src/cli/home.rs::optive_home`；未设置时按安装布局旁的 `data/` → `$HOME/.optive` / `%USERPROFILE%/.optive` → 系统临时目录 `.optive` 回退）；**所有包/CLI 调试都用独立的临时 `OPTIVE_HOME`**，否则会污染本机缓存与索引；
- 字节码缓存的目录解析稍有不同（`src/compiler/bc_cache.rs::cache_dir`）：`OPTIVE_BC_DIR` 优先；否则若设置了 `OPTIVE_HOME` 用 `$OPTIVE_HOME/bc`；否则用当前目录的 `.optive/bc`。`OPTIVE_BC_CACHE=0|off|false` 关闭缓存写入/读取；
- 锁文件不一致的典型报错在 `src/cli/resolve.rs`：`Optive.lock is out of date with Optive.toml; run Optive update or Optive up`，或某依赖的意图变化；损坏锁文件会提示删除 `Optive.lock` 后重新 `Optive update`。先跑 `Optive deps doctor -v`，再按提示更新，而不是手改锁文件；
- 索引相关变量：`OPTIVE_INDEX` 覆盖本地索引目录（默认可执行文件旁 `index/`）；`OPTIVE_INDEX_URL` 覆盖索引 remote；`OPTIVE_INDEX_POLICY` 为 `off`（默认）/`signed`/`strict`；`OPTIVE_INDEX_PIN` 必须是完整的 40 或 64 位十六进制 Git object id；
- 本地调试依赖：`OPTIVE_USE_LOCAL_DEPS=1` 让依赖物化到项目 `deps/`；未带 `.optive-id` 的本地 fixture 需要 `OPTIVE_ALLOW_UNVERIFIED_FIXTURE=1`（仅测试/调试用途）；不安全的 `http://` Git URL 默认被拒绝，除非显式设置 `OPTIVE_ALLOW_INSECURE_GIT=1`；
- `tests/package_isolation.rs` 覆盖“菱形依赖不同版本隔离”“受信任依赖也不能写自己的源码”“包状态目录按精确 package id 分离”等不变量；`tests/tag_only_version.rs` 覆盖 `new` 不写包版本、`publish` 打 `vX.Y.Z` 标签并拒绝脏工作区/重复标签。包管理与 CLI 的完整命令见[命令行手册](../../user/cli.md)。

### 第 4 步：环境变量速查（含 `OPTIVE_METRICS` 的源码核实）

| 变量 | 取值 / 默认 | 作用与读取位置 |
| --- | --- | --- |
| `OPTIVE_JIT` | `off` / `baseline` / `auto`，默认 `auto` | `src/jit/mod.rs::JitConfig::from_env`；`off` 完全不计热点不编译 |
| `OPTIVE_JIT_THRESHOLD` | 正整数，默认 `1024` | 函数入口调用阈值；`<=0` 或非法值忽略 |
| `OPTIVE_JIT_SAMPLE_THRESHOLD` | 正整数，默认 `64` | 循环采样累计阈值 |
| `OPTIVE_JIT_TRACE` | `1`/`true`/`on`/`yes` | 向 stderr 打印 `jit_event=...` |
| `OPTIVE_GC_MODE` | `stw`（及 `stop`/`stop-the-world`/`serial`）或 `concurrent`（默认，其它值也归入） | `GcMode::from_env_str` |
| `OPTIVE_GC_THRESHOLD` | usize，默认 `8192` | 自动 GC 跟踪对象阈值（`src/runtime/vm.rs`） |
| `OPTIVE_GC_MARKERS` | 正整数，默认 `num_cpus::get().clamp(1, 4)` | 并发 GC 并行 marker 数 |
| `OPTIVE_STW_TIMEOUT_MS` | 正整数，默认 `2000` | STW 等待非协作 FFI 的上限 |
| `OPTIVE_SUSPEND_BUDGET` | usize，默认 `8192` | 协作式时间片预算（解释器 tick / 热循环安全点） |
| `OPTIVE_MAX_CALL_DEPTH` | usize，默认 `10000` | 解释器最大调用深度 |
| `OPTIVE_WORKERS` | `1`（默认）/ `0`（`num_cpus`）/ `N` | M:N OS worker 数；非法值回退 `1` |
| `OPTIVE_HOME` | 路径，默认按 `src/cli/home.rs` 规则 | 全局 pack/索引/REPL 历史根；也影响未设 `OPTIVE_BC_DIR` 时的字节码缓存目录 |
| `OPTIVE_BC_DIR` | 路径 | 字节码缓存目录（优先于 `OPTIVE_HOME/bc`） |
| `OPTIVE_BC_CACHE` | `0`/`off`/`false` 关闭，默认开启 | 是否启用 `.tivc` 磁盘缓存 |
| `OPTIVE_METRICS` | 非空且不是 `0`/`off`/`false` 时 `env_enabled()` 为真 | 见下方“关于 `OPTIVE_METRICS` 的现状” |
| `OPTIVE_PYTHON` / `OPTIVE_PYTHON_BACKEND` | 路径 | 选择 CPython 与 Python 后端；详见[Python 双向互操作](../../user/python.md) |
| `OPTIVE_CUSTOM` | 定制包名链 | 覆盖激活的定制包（CLI/异常文案） |
| `OPTIVE_HISTORY` | 路径 | 覆盖 REPL 历史文件路径 |
| `OPTIVE_REPL_HIGHLIGHT` | `0` 等关闭值 | REPL 语法高亮开关（`src/cli/repl_highlight.rs`） |
| `OPTIVE_INDEX` / `OPTIVE_INDEX_URL` / `OPTIVE_INDEX_POLICY` / `OPTIVE_INDEX_PIN` | 见上文 | 本地索引目录、remote、信任策略、pin |
| `OPTIVE_USE_LOCAL_DEPS` / `OPTIVE_ALLOW_UNVERIFIED_FIXTURE` / `OPTIVE_ALLOW_INSECURE_GIT` | `1` 等 | 本地调试依赖、fixture 豁免、允许 `http://` Git URL |

> 表中未列出的 `OPTIVE_*` 还存在于 FFI、Python、测试辅助等路径（例如 `OPTIVE_FFI_THREADS`、`OPTIVE_FFI_SERIAL`、`OPTIVE_DEBUG_EVAL_BUDGET`）；需要时用 `rg -n 'OPTIVE_[A-Z0-9_]+' src tests` 查当前实现，不要凭记忆使用。

#### 关于 `OPTIVE_METRICS` 的现状（以当前源码为准）

`OPTIVE_METRICS` 本身只是一个开关值：`metrics::env_enabled()` 读取它，但当前实现需要宿主在嵌入或测试中调用 `metrics::attach(&mut vm)` 才会激活采样，CLI 尚未自动挂载。按当前工作树核对源码：

- `src/runtime/metrics.rs` 定义了 `Metrics`（`samples`、`opcodes`、`calls`、`gc_collects`、`gc_cleared`、`gc_stw_ns`）、`Metrics::report()`、`env_enabled()`、`set_enabled()`、`attach(vm)`、`sample(vm)` 与 `take_report(vm)`；
- `Vm::with_workers_gc_shared` 初始化 `metrics: None`、`metrics_active: false`；`metrics_active` 只在 `metrics::attach` 里被置为 `true`；
- 在 `src/` 中搜索 `metrics::attach`、`env_enabled`、`OPTIVE_METRICS`，当前没有 CLI 或 `Vm::new` 自动调用 `attach` 的路径，也没有在 CLI 结束时打印 `take_report` 的代码。因此**单独设置 `OPTIVE_METRICS=1` 不会让 `Optive -c ...` 自动输出报告**；要在 CLI 之外观察采样，请按下面的 Rust 接入方式显式调用 `metrics::attach`。

要真正采集，需要在 Rust 测试/嵌入代码里显式接入（`src/runtime/metrics.rs` 的公开 API）：

```rust
// 教学示例：在集成测试中按 OPTIVE_METRICS 决定是否挂载 metrics
use optive::vm::Vm;

#[test]
fn metrics_smoke() {
    let source = "var s = 0\nloop (20000) { s = s + 1 }\ns\n";
    let mut vm = Vm::with_workers(1).with_suspend_budget(64);
    if optive::metrics::env_enabled() {
        optive::metrics::attach(&mut vm);
    }
    let value = optive::run_source_in_vm(&mut vm, source, "<metrics>").expect("run");
    assert_eq!(value.display_string(), "20000");
    if let Some(report) = optive::metrics::take_report(&vm) {
        eprintln!("{report}");
    }
}
```

运行：`$env:OPTIVE_METRICS = "1"; cargo test --locked --test <your_test> metrics_smoke -- --nocapture`。报告形如 `samples=... gc_collects=... gc_cleared=... stw_ns=... opcodes[...] calls[...]`。采样发生在协作预算耗尽（`tick_budget` 或 `jit_safepoint`）的慢路径上，因此脚本要足够长，或像上面那样用 `with_suspend_budget` 缩小切片；短脚本可能得到 `samples=0`。如果后续维护者把 `attach` 接入 CLI，以当时的源码为准更新本节与相关文档。

### 第 5 步：把故障变成最小回归测试

以一个真实的 JIT 回退场景为例：`bigadd(4000000000000000000, 4000000000000000000)` 超出内联整数范围，JIT 必须在溢出守卫处回退到解释器，结果仍应是精确的大整数。原始现象可能是“开启 JIT 后结果不对/报错/卡住”，按下面流程收敛：

1. **固定环境并记录**：`Optive --version`、操作系统/架构、`OPTIVE_JIT`、`OPTIVE_JIT_TRACE`、`OPTIVE_GC_MODE`、`OPTIVE_WORKERS`、`OPTIVE_HOME`；确认在 `OPTIVE_JIT=off` 下的参考结果。
2. **缩小输入**：把脚本缩成最小可复现（如下），去掉 I/O、模块与无关打印；用 `Optive -c` 或 `cargo test --test jit_differential` 的现有用例对照。
3. **单因子对照**：`OPTIVE_JIT=off` vs `baseline` vs `auto`；`OPTIVE_GC_MODE=stw` vs `concurrent`；`OPTIVE_WORKERS=1` vs 多 worker。一次只改一个变量。
4. **打开诊断**：`OPTIVE_JIT_TRACE=1` 应看到 `jit_event=compile`、`jit_event=bail name=bigadd ...`，连续 8 次回退后看到 `jit_event=deopt`；若结果与解释器不一致，先看 `tests/jit_differential.rs` 的 `assert_modes_agree` 模式与 `eval_in_mode_with_stats`。
5. **先写失败测试，再修复**：在 `tests/jit_differential.rs` 里把最小脚本加入 `programs` 并断言 `Off` 与 `Baseline`/`Auto` 结果一致；若问题涉及停用阈值/计数，在 `tests/jit_hotness.rs` 用 `Vm::with_jit_config` + `program.functions.get("bigadd")` 断言 `state()`、`bails()`、`deopts`、`enters == bails` 等（参考 `consecutive_bails_deoptimize_native_entry`）。

最小复现（来自 `tests/jit_hotness.rs` 的真实测试脚本）：

```tive
func bigadd(a, b) { a + b }
var i = 0
var t = 0
while (i < 40) {
    t = bigadd(4000000000000000000, 4000000000000000000)
    i = i + 1
}
t
```

`tests/jit_hotness.rs::consecutive_bails_deoptimize_native_entry` 用 `JitConfig { tier1_threshold: 8, loop_sample_threshold: 4, .. }` 让它快速变热，并断言：

```rust
// 真实断言节选：tests/jit_hotness.rs
assert_eq!(value.display_string(), "8000000000000000000");
assert_eq!(bigadd.jit.state(), JitFunctionState::Deoptimized);
assert!(bigadd.jit.bails() >= 8);
assert_eq!(stats.enters, 8, "deopt after 8 consecutive bails: {stats:?}");
```

再给两个不同领域的收敛示例：

- **GC/并发环对象**：最小输入是“造一个自环 list/dict/struct → 调 `gc()` → 断言返回清理数 ≥ 1”。固定 `workers` 与 `GcMode`（`Vm::with_workers_gc(2, GcMode::Concurrent)`），放进 `tests/vm_gc_mn.rs` 或 `tests/vm_gc_mode_compare.rs`；避免依赖墙钟与调度顺序。
- **能力绕过**：最小输入是一段在受限 `Capabilities` 下必须失败的源码，用 `common::assert_caps_err(source, caps, "关键字")` 锁住错误，放进 `tests/vm_sandbox.rs`；如果涉及阻塞 I/O 卸荷，放进 `tests/blocking_io.rs` 并参考它的进度信号模式。

**回归测试检查单**：

- [ ] 测试名或注释说明回归的行为（而不是只写 `test_issue_123` 这类无信息名字）；
- [ ] 测试在修复前失败、修复后通过；断言锁住结果、异常 `kind()` 与关键文案，而不只是“不 panic”；
- [ ] 顺序敏感用 `*_w1` / `Vm::with_workers(1)`；GC 测试固定模式与 workers；JIT 测试固定 `JitConfig` 而不是改进程环境变量；
- [ ] 临时目录使用唯一名称（含进程 id/时间戳），成功与失败路径都清理；不要写死系统 `%TEMP%` 或 `.optive-tmp`；
- [ ] 测试结束恢复任何被修改的环境变量（更推荐根本不改进程环境）；
- [ ] 在目标测试文件跑通后，再按[测试指南](../testing.md)运行完整门禁。

### 第 6 步：提交前的验证顺序

1. `cargo fmt --all -- --check`
2. `cargo check --locked --all-targets --all-features`
3. `cargo clippy --locked --all-targets --all-features -- -D warnings`
4. 只跑失败的测试目标（`-- --nocapture`），再用 `OPTIVE_JIT=off` / `OPTIVE_GC_MODE=stw` / `OPTIVE_WORKERS=1` 做对照
5. `cargo test --locked --all-features`
6. `cargo run --locked --bin api-reference -- --check`（改了内建/标准库签名时必跑）
7. 若改动影响产物格式，再按第 04 章跑 `artifact_validation`、`semantic_differential` 与 fuzz 冒烟

## 如何验证

- 你能用 `Optive check`、直接运行与 `OPTIVE_JIT=off` 三个视角复述同一个故障的差异；
- 你能指出所选测试文件、测试名以及为什么它比别的目标更接近问题；
- 你能展示 `OPTIVE_JIT_TRACE=1` 的关键事件（或说明为何该问题不涉及 JIT）；
- 你能在测试中通过 `Vm::with_*` 或 `tests/common/mod.rs` 的 `*_w1` 辅助固定条件，而不是依赖本机环境；
- 你能说明 `OPTIVE_METRICS` 当前需要 `metrics::attach` 才能生效，并写出对应的测试接入代码；
- 回归测试在修复前失败、修复后通过，且清理了临时目录/环境变量。

## 常见坑

- **在并行测试里改进程环境变量**：`std::env::set_var("OPTIVE_WORKERS", ...)`、`OPTIVE_GC_MODE`、`OPTIVE_JIT` 会影响同进程并行运行的其它测试；优先用 `Vm::with_workers` / `with_workers_gc` / `with_jit_config` / `with_suspend_budget` / `with_gc_threshold`。必须测环境变量解析时，单独写单元测试并在结尾恢复。
- **只看错误字符串判断异常类型**：使用 `RuntimeError::kind()` 与 `message()`；错误文本会被定制包改写，且同一正文可能由不同 `ExceptionKind` 产生。
- **把 JIT trace 当稳定协议**：`jit_event=...` 是 stderr 上的诊断日志，格式可变；程序与测试应依赖 `JitStats`、`JitFunctionState` 与差分结果。
- **用绝对耗时判断回归**：不同机器不可横向比较；Criterion 回归应在同一机器做前后配对，并区分 `OPTIVE_JIT=off|baseline|auto`。`tests/bench_regression.rs` 只是宽松的墙钟上限，用来抓灾难性回退。
- **在 M:N 下断言协作顺序**：`*_w1` 辅助只保证 M:1 语义；M:N 下任务真正并行，顺序需用同步原语（Mutex/Channel/WaitGroup）或只断言与顺序无关的不变量。
- **以为 `OPTIVE_METRICS=1` 会自动出报告**：当前源码里没有自动 `metrics::attach` 的 CLI/VM 路径；请按本章的 Rust 接入示例，或先修改接入代码再更新文档。
- **不隔离 `OPTIVE_HOME` 就调试包管理**：会读写你本机的 pack/索引/REPL 历史，测试之间也可能互相污染；总是用临时目录。
- **忘了 `--quiet` 与 `-c` 的输出差异**：`-c` 打印非 `none` 返回值；`run`/脚本只打印 `print`/`io` 输出；CLI 回归测试可参考 `tests/cli_run.rs` 与 `tests/semantic_differential.rs::module_build_and_bundle_preserve_initialization_and_exact_values`（它用 `--quiet` 比较 stdout 恰好一致）。

## 练习

1. 用 `tests/diagnostics_consistency.rs` 的 `err_of` 思路，写一个临时测试验证：`func f() { return 1 / 0 }\nf()` 的 traceback 同时包含 `in f`、调用点行号与 `ZeroDivisionError`。
2. 运行 `tests/jit_differential.rs` 的 `jit_enters_native_code_and_bails_equivalently`，把其中 `overflow_bail` 或 `recursive_bail` 片段单独抽到 `-c` 中，在 `OPTIVE_JIT=off` 与默认模式下比较输出，并打开 `OPTIVE_JIT_TRACE=1` 观察 `compile`/`bail`。
3. 在 `tests/vm_gc_mn.rs` 中找 `gc_concurrent_dict_self_cycle`，解释为什么 `gc()` 的返回值可以断言 `>= 1`，以及 `workers=1` 与 `workers=2` 时路径有何不同（参考 `src/runtime/gc.rs` 头注释）。
4. 用 `common::assert_caps_err` 设计一个“禁止网络”的回归测试，断言错误在真正发起请求之前出现；再说明如果实现忘记调用 `vm.caps.check_network` 会发生什么。
5. 用独立 `OPTIVE_HOME` 运行 `Optive env` 与 `Optive deps doctor -v`（在一个示例项目副本上），观察哪些路径随 `OPTIVE_HOME` 改变、哪些随 `OPTIVE_BC_DIR` 改变。
6. 按本章的 `metrics_smoke` 示例新增一个临时测试，分别用默认预算与 `with_suspend_budget(64)` 运行，比较 `samples` 与 `opcodes[...]` 的差异。

## 延伸阅读

- [测试指南](../testing.md)：测试分层、专项检查与失败排查顺序。
- [JIT 编译层](../jit.md)：状态机、回退不变量、脚本 OSR 与诊断事件。
- [M:1 并发回归测试](../../../tests/vm_m1_lock_waitgroup.rs)：与 `src/runtime/scheduler.rs`、`src/runtime/vm.rs` 对照阅读，理解 WaitGroup/Mutex 挂起与唤醒的回归保护。
- [安全与能力边界](../../user/security.md)：沙箱、依赖授权与能力模型。
- [命令行手册](../../user/cli.md)：`check`/`debug`/`test` 等命令与能力标志。
- [01 · 代码地图](01-code-tour.md) 与 [04 · 产物、Bundle 与 JIT](04-artifacts-and-jit.md)：回到编译/执行链路与 JIT 差分测试。
- [02 · 扩展标准库与全局内建](02-extend-stdlib-and-builtins.md)：当问题来自 registry/签名/能力检查时。
