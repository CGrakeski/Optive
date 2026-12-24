# Optive 实战教程系列

这套教程面向第一次使用 Optive 的开发者，目标不是罗列全部语法，而是带你写出**能运行、能检查、能测试、能交付**的 `.tive` 程序。每章都按“本章目标 → 前置知识 → 分步操作 → 预期输出 → 常见坑 → 检查点或练习 → 延伸阅读”组织，示例尽量取自仓库里已经验证过的 `examples/`、`conformance/` 与 `tests/`；为了教学而组合的示例会单独说明。

> 版本基准：Optive **0.2.0**。Optive 仍处于 0.x 阶段，语言与工具链可能变化；当本教程与当前二进制不一致时，以 `Optive --help`、源码与测试为准。本教程中的命令都在**仓库根目录**下执行。

## 先决条件：准备 CLI

所有章节都假设你已经从源码构建了 CLI：

```powershell
cargo build --locked --release --bin Optive
./target/release/Optive.exe --version
```

预期输出：

```text
Optive 0.2.0
```

Linux / macOS 把 `./target/release/Optive.exe` 换成 `./target/release/Optive`，其余命令相同。后文用 `./target/release/Optive.exe` 指代这个可执行文件；如果你已经把它加入 `PATH`，也可以直接写 `Optive`。

## 学习路径

```text
01 语言基础 ──► 02 数据建模与模块 ──► 03 项目与工具链
                                        │
                                        ├─► 04 并发（需要 01、02）
                                        └─► 05 Python 互操作（需要 03；Python 侧需要 01、02）
```

| 章节 | 你会学到 | 前置知识 | 建议用时 |
| --- | --- | --- | --- |
| [01 语言基础](01-language-basics.md) | 值、精确数值、变量、函数、字符串与 f-string、集合、控制流、异常处理 | 会用终端和一个文本编辑器 | 60–90 分钟 |
| [02 数据建模与模块](02-data-modeling-and-modules.md) | `struct`、`enum`、`variant`、模式匹配、泛型与协议、模块可见性，并完成一个小项目 | 第 01 章 | 90–120 分钟 |
| [03 项目与工具链](03-projects-and-tooling.md) | `Optive.toml`、依赖与锁文件、`fmt`/`check`/`test`/`build`、Bundle 与独立可执行、LSP/DAP、调试与产物清理 | 第 02 章 | 60–90 分钟 |
| [04 并发](04-concurrency.md) | `go`/`await`、`Channel`、`Mutex`、`WaitGroup`、取消、M:1 与 M:N、死锁与竞态排查 | 第 01、02 章 | 90–120 分钟 |
| [05 Python 互操作](05-python-interop.md) | 构建 Python 后端、Optive 调 Python、Python `Engine` 调 Optive、配置、权限与排错 | 第 03 章；Python 侧需第 01、02 章 | 60–90 分钟 |

只想先跑通一条链路，可以按“01 → 02 → 03”的顺序；需要 CPU 并行时再读 04，需要复用 Python 生态或从 Python 调用 Optive 时再读 05。

## 每章怎么用

1. **先读“本章目标”和“前置知识”**，确认手头有已构建的 CLI。
2. **跟着“分步操作”敲代码**。示例默认保存到仓库根目录下的 `scratch/`（自己新建即可，不属于仓库内容），例如 `scratch/ch01_hello.tive`，然后运行：
   ```powershell
   ./target/release/Optive.exe scratch/ch01_hello.tive
   ```
3. **对照“预期输出”**。`-c` 会打印最后一个非 `none` 的表达式结果；脚本文件和 `run` 只输出程序显式 `print` 的内容。`Optive run` 的状态行（如 `Project ...`、`Running ...`）走 stderr，程序输出走 stdout；不想看状态行可加 `--quiet`。
4. **踩坑时先看“常见坑”**，再做“检查点或练习”。每章末尾的检查点都给出可自检的预期输出。

## 示例与验证来源

本教程不是另一份独立规格，而是现有材料的“可运行导读”：

- 语言速览与规则边界：[语言速览](../syntax.md)、[宏与高级特性](../macros.md)；
- 命令与产物：[命令行手册](../cli.md)、[安全与能力边界](../security.md)、[Python 双向互操作](../python.md)；
- 可运行项目：[示例索引](../../../examples/README.md)；
- 已验证行为：[一致性样例](../../../conformance/README.md) 与 `tests/` 集成测试（各章“延伸阅读”给出具体文件）；
- 内建函数与标准库签名：[API 签名表](../../dev/api-signatures.md)。

阅读时如果发现教程示例与实现不一致，优先检查当前 `Optive --help` 与对应测试；测试中的断言就是该行为在 0.2.0 上的可执行证据。

## 延伸阅读

- [上手教程](../tutorial.md)：更短的“构建 → 运行 → REPL → 建项目 → 构建产物”流程；
- [用户指南概览](../README.md)：全部用户文档的入口；
- [开发手册](../../dev/README.md)：想修改解释器、JIT 或工具链时从这里开始；
- [测试指南](../../dev/testing.md)：并发、GC、JIT、FFI 等回归测试与环境变量。
