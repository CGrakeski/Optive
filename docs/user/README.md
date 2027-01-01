# 用户指南概览

本指南面向使用 Optive 编写、运行和发布 `.tive` 程序的读者。解释器内部实现见[开发手册](../dev/README.md)。

| 页面 | 内容 |
| --- | --- |
| [上手教程](tutorial.md) | 构建 CLI、运行脚本与 REPL、创建项目、格式化、检查和构建 |
| [实战教程系列](tutorials/README.md) | 从语言基础到项目、并发与 Python 互操作的逐步练习，含预期输出、常见坑与检查点 |
| [语言速览](syntax.md) | 值、变量、函数、类型、模块、异常、并发与常用标准库入口 |
| [容器类型对照表](containers.md) | list/set/dict/deque/heap 语义、方法、相等、`T.(x)` 转换与 JSON/Python 互操作边界 |
| [并发模式与超时选型](concurrency-patterns.md) | Channel/select/Mutex/taskgroup 选型、超时写法选型表、`TimeoutError` 与 `Cancelled` 分工 |
| [命令行手册](cli.md) | 常用命令、能力标志、环境变量与产物文件 |
| [Python 双向互操作](python.md) | CPython 选择、后端构建、`Engine`、`Python.from` 与限制 |
| [安全与能力边界](security.md) | 沙箱、网络/FFI/文件系统能力、依赖权限与第三方代码 |
| [宏与高级特性](macros.md) | 装饰器、运行期宏、`const macro`、`quote`/`.bind` 与泛型 |

## 推荐学习顺序

- **先跑起来**：[上手教程](tutorial.md) 用最短路径完成构建与第一次运行；
- **系统练习**：[实战教程系列](tutorials/README.md) 的 01 → 02 → 03 覆盖语言基础、数据建模、模块、项目与工具链；
- **进阶主题**：需要并发时读[04 并发](tutorials/04-concurrency.md)，需要与 Python 互相调用时读[05 Python 互操作](tutorials/05-python-interop.md)；
- **速查**：写代码时按需回到[语言速览](syntax.md)、[命令行手册](cli.md)、[安全与能力边界](security.md)和[宏与高级特性](macros.md)。

## 可运行示例

仓库的 `examples/` 提供从单文件脚本到完整项目的示例，索引见 `examples/README.md`：

- `examples/token-macros.tive`：运行期宏、编译期宏与卫生名；
- `examples/dupscan/`：使用 `struct`、`enum`、模块与标准库的查重工具；
- `examples/polyrhythm_lab/`：精确有理数、生成器、并发与 WAV 输出；
- `examples/standalone_hello/`：构建单文件可执行程序；
- `examples/python_sales/`：Optive 与 Python 双向调用及基准脚本。

## 版本与兼容性

当前版本为 `0.2.0`。1.x 之前允许破坏性修改；字节码、缓存、Bundle 和 embedding API 的内部格式版本固定为 `1`，旧产物需要时直接清理并重新生成。发布版本由 `Cargo.toml` 独立管理。

## 遇到问题时

1. 用 `Optive check <path>` 做静态检查，用 `Optive fmt --check <path>` 排除格式问题；
2. 运行相关示例或最小复现，并对照 `Optive --help` 确认参数；
3. 涉及并发、GC、JIT 或 FFI 的问题，查看[测试指南](../dev/testing.md)中对应的环境变量与回归测试组。
