# Optive 开发者实战教程

本系列面向**已经会 Rust、但刚接触 Optive 内部实现**的贡献者。它不重复[总体架构](../architecture.md)的目录表，而是把“读源码”变成可执行的路线：拿一段真实脚本走完编译与执行链路，再逐步练习扩展标准库、定位故障、校验产物与 JIT。

开发手册中的页面是速查与契约，本系列是配套的动手教程。两者冲突时，以当前源码、测试和 `Optive --help` 为准。

## 章节导览

| 章节 | 你会完成什么 | 主要入口 |
| --- | --- | --- |
| [01 · 代码地图：一段脚本的完整旅程](01-code-tour.md) | 用 `conformance/02-functions.tive` 追踪 Lexer → Parser/AST → 静态语义 → 编译 → VM，并知道每一步该跑哪组测试 | `src/frontend/`、`src/semantic/`、`src/compiler/`、`src/runtime/vm.rs` |
| [02 · 扩展标准库与全局内建](02-extend-stdlib-and-builtins.md) | 按真实模块的结构，走完“实现 → 分派/注册 → `api_registry` → 签名表 → LSP/语义 → 能力检查 → 测试”的全链路 | `src/stdlib/`、`src/runtime/builtins.rs`、`src/api_registry.rs`、`tests/api_registry.rs` |
| [03 · 调试与回归](03-debug-and-regression.md) | 面对解析、语义、运行时、JIT、GC、并发、能力或包管理问题时，选对测试、读对错误、用对诊断变量，并把故障收敛成最小回归测试 | `tests/`、`src/frontend/error.rs`、`src/runtime/gc.rs`、`src/cli/` |
| [04 · 产物、Bundle 与 JIT](04-artifacts-and-jit.md) | 理解并校验 `.tivc` / `.tivi` / `.tivb` / 独立可执行文件的生成链路、缓存失效、版本常量，以及 JIT 热点、OSR、回退与基准方法 | `src/compiler/`、`src/jit/`、`src/runtime/vm.rs`、`benches/` |

## 推荐阅读顺序

1. **第一次给 Optive 提 PR**：按 01 → 02 → 03 顺序读。读完 01 你应能独立找到“某个语法/指令在哪里编译、在哪里执行”；读完 02 你应能新增一个不触碰能力的纯函数内建；读完 03 你应能把一个失败用例放进正确的测试文件。
2. **只改运行时、JIT 或 GC**：先读 01 的“编译到 VM”和“如何验证每一步”，再读 03 的“JIT / GC / 并发”小节，最后读 04 的“JIT 不变量与差分测试”。同时把[测试指南](../testing.md)和[JIT 编译层](../jit.md)放在手边。
3. **只改构建、产物或包管理**：读 01 的“编译产物”小结，再读 04 的产物与 `build` 路径，最后用 03 的“能力与包管理排查”验证隔离环境。

## 阅读前准备

- 一个可构建的 Rust 工具链，以及仓库根目录下的终端。命令以仓库根目录为工作目录；Windows 下 `Optive` 二进制通常是 `target\debug\Optive.exe`，Linux/macOS 是 `target/debug/Optive`。
- 文档里的 PowerShell 示例在 bash/zsh 中可用 `OPTIVE_JIT=off cargo ...` 这种前缀形式替代。环境变量只对当前进程及其子进程生效。
- 首次构建与常用门禁见[贡献指南](../contributing.md)和[测试指南](../testing.md)。本系列的定向命令都假设依赖已经拉取；如果环境里还没有构建产物，先按测试指南运行一次 `cargo test --locked --all-features` 或至少构建 `Optive` 二进制。
- 不需要预先安装 Python 或额外组件；Python 互操作测试只在对应章节按需提及，完整步骤见[Python 双向互操作](../../user/python.md)。

## 本系列的约定

- **真实引用与教学示例分开标注**：引用仓库现有代码时会给出文件路径和符号名；为了讲清“新增一个函数”的步骤，02 使用 `std.text.ascii_upper` 与 `sum_values` 这类**当前仓库不存在**的教学名称，并明确标注为教学示例。
- **以源码为准，不承诺未实现的能力**：遇到文档与实现不一致时，以源码和可执行测试为准。03 核实了当前实现的边界：`OPTIVE_METRICS` 只由 `metrics::env_enabled()` 读取，`metrics::attach` 当前未被 CLI 自动调用，需在嵌入或测试中显式挂载。
- **不手改生成物**：`docs/dev/api-signatures.md` 由 `api-reference` 生成；`.tivc` / `.tivi` / `.tivb` 通过 `Optive build` 生成。具体校验方式见 02 和 04。
- **只在正确的位置加测试**：优先复用 `tests/common/mod.rs` 的辅助函数，选择与改动最接近的测试目标，再按测试指南跑完整门禁。

## 快速自检

读完本系列后，下面这些定向命令应能通过（它们覆盖了教程中最常引用的路径）：

```powershell
cargo test --locked --test lexer lex_let_var_assign
cargo test --locked --test parser parse_func_decl
cargo test --locked --test conformance conformance_fixtures_run
cargo test --locked --test api_registry
cargo test --locked --test jit_hotness
cargo test --locked --test artifact_validation
cargo run --locked --bin api-reference -- --check
```

更完整的测试分层、GC/JIT/Python/沙箱/fuzz 检查与提交前门禁，请继续阅读[测试指南](../testing.md)与[贡献指南](../contributing.md)。

## 延伸阅读

- [开发手册概览](../README.md)：目录职责、执行流程、产物与二进制清单。
- [总体架构](../architecture.md)：模块边界与扩展点。
- [JIT 编译层](../jit.md)：baseline JIT、热点升级、回退不变量与脚本 OSR。
- [测试指南](../testing.md)：定向测试、专项检查与失败排查顺序。
- [贡献指南](../contributing.md)：提交前检查、代码/文档约定与仓库卫生。
- [API 签名表](../api-signatures.md)：公开内建与 `std` 签名的生成结果。
- [用户指南](../../user/README.md)：语言语法、命令行、能力边界与示例入口。
- [M:1 并发回归测试](../../../tests/vm_m1_lock_waitgroup.rs)：结合 `src/runtime/scheduler.rs` 与 `src/runtime/vm.rs` 的调度/等待逻辑，看真实并发缺陷如何由回归测试锁住。
