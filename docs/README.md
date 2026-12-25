# Optive 文档中心

Optive 是一门动态、表达式优先的脚本语言，源文件使用 `.tive` 扩展名；解释器与工具链使用 Rust 实现。当前版本为 **0.2.0**。

本目录只保留与当前实现一致、可以随仓库构建的文档。若文档与实现冲突，以当前版本的 `Optive --help`、源码和测试为准。

## 按目标查找

| 目标 | 从哪里开始 |
| --- | --- |
| 第一次运行 Optive | [上手教程](user/tutorial.md) |
| 跟着练习，从零写出可测试的小项目 | [用户实战教程系列](user/tutorials/README.md) |
| 查语法、数值、函数、类型与并发 | [语言速览](user/syntax.md) |
| 查命令与能力参数 | [命令行手册](user/cli.md) |
| 在 Optive 与 Python 间互操作 | [Python 双向互操作](user/python.md) |
| 运行不受信任的脚本或依赖 | [安全与能力边界](user/security.md) |
| 写宏、装饰器与 `quote` | [宏与高级特性](user/macros.md) |
| 第一次给 Optive 提 PR / 动手扩展功能 | [开发者实战教程系列](dev/tutorials/README.md) |
| 修改解释器、编译器或运行时（速查） | [开发手册](dev/README.md) |
| 了解目录职责与执行流程 | [总体架构](dev/architecture.md) |
| 了解 JIT 与回退不变量 | [JIT 编译层](dev/jit.md) |
| 选择测试、运行检查 | [测试指南](dev/testing.md) |
| 提交改动前自查 | [贡献指南](dev/contributing.md) |
| 查公开内建与标准库签名 | [API 签名表](dev/api-signatures.md) |
| 了解 token 宏的设计契约 | [Token 宏设计参考](design-token-macros.md) |
| 参与语言与 CLI 的下一轮设计决策 | [语言与 CLI 设计提案（评审稿）](design/language-cli-proposals.md) |

## 推荐阅读路径

**使用者路线**

1. [上手教程](user/tutorial.md)：先跑通构建、脚本、REPL、项目和构建产物；
2. [用户实战教程系列](user/tutorials/README.md)：按 01 语言基础 → 02 数据建模与模块 → 03 项目与工具链的顺序练习；之后按需进入 04 并发、05 Python 互操作；
3. 需要查细节时回到[语言速览](user/syntax.md)、[命令行手册](user/cli.md)、[Python 双向互操作](user/python.md)与[安全与能力边界](user/security.md)；
4. 阅读并运行 `examples/` 中的完整项目（索引见仓库 `examples/README.md`）。

**贡献者路线**

1. [总体架构](dev/architecture.md)：先建立目录、执行链路与产物格式的地图；
2. [开发者实战教程系列](dev/tutorials/README.md)：跟随一段脚本走完前端 → 编译 → VM，再动手练习扩展内建、定位故障、校验产物与 JIT；
3. [测试指南](dev/testing.md)与[贡献指南](dev/contributing.md)：掌握定向测试、专项环境变量、提交前门禁与仓库卫生；
4. 修改内建或标准库时同步查阅[API 签名表](dev/api-signatures.md)与 `src/api_registry.rs`。

## 构建文档站点

仓库根目录的 [README](../README.md) 是入口；`docs/` 使用 mdBook 组织。安装 mdBook 后运行：

```powershell
mdbook build docs
```

构建产物写入 `target/book/`。CI 的 Docs 工作流会在 `docs/book.toml` 存在时自动构建并发布文档站点。

## 文档维护约定

- 新增或重命名页面时同步更新 [SUMMARY](SUMMARY.md) 与本页索引；
- 命令、环境变量和路径必须能在当前仓库中找到对应实现或脚本；
- 生成内容（例如 API 签名表）只通过生成器更新，不手工修改；
- 临时缺陷报告、复盘草稿与个人笔记不提交到仓库，可留在本地并通过 `.git/info/exclude` 排除；需要长期保留的结论提炼进测试或设计文档；
- 本目录不保留指向不存在页面的占位链接。
