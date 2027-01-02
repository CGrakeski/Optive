# 测试指南

Optive 的测试以 Cargo 集成测试为主，辅以一致性样例、CLI 自检、Python 互操作验证、fuzz 冒烟与基准回归。先选择与改动最接近的测试组，再运行完整门禁。

## 基础门禁

```powershell
cargo fmt --all -- --check
cargo check --locked --all-targets --all-features
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-features
cargo run --locked --bin api-reference -- --check
```

`cargo test` 默认会构建 `Optive` 二进制；依赖它的 CLI 集成测试会启动子进程。慢测试用 `#[ignore]` 标记，CI 在 Ubuntu 上额外运行一次作为冒烟：

```powershell
cargo test --locked --all-features -- --ignored
```

定向运行单个集成测试：

```powershell
cargo test --locked --test vm_arithmetic
cargo test --locked --test cli_run -- --nocapture
cargo test --locked --test token_macro
```

## 测试分层

| 范围 | 位置 | 说明 |
| --- | --- | --- |
| 库单元测试 | `src/**` 内 `#[cfg(test)]` | 解析、语义、编译器、运行时、CLI 模块的局部行为；随 `cargo test --lib` / `--bin Optive` 执行 |
| 前端与语义 | `tests/{lexer,parser,fmt,fstring_spec,string_escapes,syntax_keywords,semantic_differential,diagnostics_consistency,...}.rs` | 词法/语法/格式化/诊断定位与语义差分 |
| 运行时与 VM | `tests/vm_*.rs`、`tests/{go_calls,stack_balance,orthogonality,evaluation_consistency,...}.rs` | 算术、集合、控制流、结构体/变体、异常、生成器、并发、GC、FFI、沙箱、标准库等 |
| 编译器与产物 | `tests/{const_eval,artifact_validation,protocol_stdio,fuzz_frontend,...}.rs` | 常量求值、字节码/接口/Bundle 校验、协议与模糊输入冒烟 |
| JIT | `tests/jit_hotness.rs`、`tests/jit_differential.rs` | 热点升级、OSR 时机、回退计数、与解释器的结果差分 |
| 并发/GC 专项 | `tests/{vm_concurrency,vm_mn_parallel,vm_gc_mn,vm_gc_mode_compare,vm_m1_lock_waitgroup,cancel_flag,blocking_io,http_managed,sqlite_native_wait,timed_waits}.rs` | M:1 / M:N 调度、锁与 WaitGroup、取消、阻塞 I/O、GC 模式 |
| CLI 与包管理 | `tests/{cli_run,custom,add_pack_search,file_git_dep,index_pack_dep,package_isolation,tag_only_version,...}.rs` | CLI 子进程、项目模板、依赖/锁/索引、隔离、定制包 |
| 语言一致性 | `conformance/*.tive` + `tests/conformance.rs` | 编号样例覆盖算术、函数、异常、断言、作用域、类型、宏、并发、词法、模块 |
| 基准与回归 | `benches/`、`tests/bench_regression.rs` | Criterion 性能测量与宽松墙钟回归门槛 |
| Python 互操作 | `tests/vm_python.rs`、`tests/python/`、`tools/validate-python-bridge.py` | 需要匹配的 CPython 与后端，详见下文 |
| Fuzz | `tests/fuzz_frontend.rs`、`tests/artifact_validation.rs`、`tools/fuzz/` | 固定种子冒烟 + 可选 nightly `cargo-fuzz` |

测试公共辅助在 `tests/common/mod.rs`（`assert_num`、`assert_text`、固定 `workers=1` 的 `*_w1` 版本、能力断言等）。需要启动 CLI 子进程或搭建临时 Git 仓库时，使用 `tests/common/cli.rs` 的 `optive_bin()`（优先 Cargo 注入的 `CARGO_BIN_EXE_Optive`）、`run_optive*`、`git()`、`path_to_file_url()` 与 `scratch()`，不要在各测试文件中重复手写 `target/debug/Optive` 路径。新增测试优先复用这些辅助，并在测试名或注释中说明回归的行为。

## 专项检查

### GC 模式

默认 `OPTIVE_GC_MODE=concurrent`，M:1 或小堆会自适应回退 STW。CI 额外在 Linux 上强制并发模式验证正确性：

```powershell
$env:OPTIVE_GC_MODE = "concurrent"
cargo test --locked --test vm_gc_mn
cargo test --locked --test vm_gc_mode_compare -- --skip compare_stw_vs_concurrent
Remove-Item Env:OPTIVE_GC_MODE
```

`tests/vm_gc_mode_compare.rs` 的 `compare_stw_vs_concurrent` 对比两种模式的性能/数据；`src/bin/gc-baseline.rs` 与 `src/bin/gc-mode-compare.rs` 可用于独立测量。

### JIT

```powershell
$env:OPTIVE_JIT = "off"       # 或 baseline / auto
cargo test --locked --test jit_differential
Remove-Item Env:OPTIVE_JIT

$env:OPTIVE_JIT_TRACE = "1"   # 观察 jit_event=...
cargo test --locked --test jit_hotness -- --nocapture
```

JIT 机制与阈值见 [JIT 编译层](jit.md)。

### CLI 自检夹具

CI 在 Ubuntu 上复制 `.github/fixtures/optive-self-check` 到临时目录并运行 `check`、`test` 与 `fmt` 幂等检查：

```powershell
$fixture = "target/optive-self-check"
Copy-Item -Recurse -Force ".github/fixtures/optive-self-check" $fixture
$optive = "target/debug/Optive.exe"   # Linux/macOS 为 target/debug/Optive
& $optive check $fixture
& $optive test $fixture
& $optive fmt $fixture
& $optive fmt "$fixture/src/main.tive" --out > "target/self-check.second.tive"
& $optive fmt --check $fixture
```

### Python 互操作

需要常规、带共享库的 CPython 3.12–3.15（任一受支持版本即可构建 abi3 通用后端）：

```powershell
python tools/build-python-backend.py
cargo build --locked --bin Optive
python tools/validate-python-bridge.py
```

release 配置使用 `python tools/build-python-backend.py --release` 与 `python tools/validate-python-bridge.py --profile release`。可选 NumPy 用例需当前环境安装 `numpy`。完整 CI 矩阵见 `.github/workflows/python.yml`。细节见[Python 双向互操作](../user/python.md)。

### Fuzz 冒烟与完整 fuzz

```powershell
cargo test --locked --test fuzz_frontend
cargo run --locked --bin fuzz-corpus -- target/fuzz-corpus

# 完整 cargo-fuzz（Linux / nightly，可选；从仓库根运行）
cargo +nightly fuzz run --fuzz-dir tools/fuzz bytecode -- -max_total_time=600 -timeout=5 -rss_limit_mb=2048
```

默认 workspace 不包含 `tools/fuzz`。`runtime-hardening.yml` 定时运行六个目标和 ASan 生命周期专项。

### API 参考

修改内建、标准库导出或签名后，重新生成并提交 `docs/dev/api-signatures.md`：

```powershell
cargo run --locked --bin api-reference
cargo run --locked --bin api-reference -- --check
```

CI 的 lint job 会运行 `--check`；签名表与 `src/api_registry.rs` 不一致时失败。

## 特性矩阵

`runtime-hardening.yml` 会检查不同 feature 组合，避免默认 feature 掩盖条件编译问题：

```powershell
cargo check --locked --all-targets --no-default-features
cargo check --locked --all-targets --no-default-features --features mn
```

默认 feature 为 `mn` 与 `python`；关闭 `python` 时 Python 互操作代码不编译，关闭 `mn` 时仍保持协作式任务语义。

## 临时目录与隔离

`.cargo/config.toml` 将 `TMPDIR` / `TMP` / `TEMP` 固定为工作区 `target/`（`force = true`），因此 Cargo、链接器和测试进程的临时文件都在已忽略的 `target/` 下。测试用例如需清理自己创建的临时目录，应使用唯一名称（包含进程 ID / 非随机后缀），并在成功或失败路径都清理。不要把 `.optive-tmp/` 或系统 `%TEMP%` 路径写进测试假设。

## 失败排查顺序

1. 确认 `cargo fmt --check`、`cargo check` 与 `api-reference --check` 通过；
2. 只跑失败的测试目标，加 `-- --nocapture` 查看输出；
3. 并发/GC 问题固定 `OPTIVE_WORKERS=1` 与多 worker 对照，并尝试 `OPTIVE_GC_MODE=stw` 排除并发 GC；
4. JIT 问题用 `OPTIVE_JIT=off` 对照，并开启 `OPTIVE_JIT_TRACE=1` 定位回退点；
5. 包/CLI 问题设置独立的 `OPTIVE_HOME` 与临时项目目录，避免污染用户全局状态；
6. 需要完整诊断栈时，用 `cargo test` 的 `RUST_BACKTRACE=1` 或调试器复现。
