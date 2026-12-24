# Optive 文档中心

Optive 是一门动态、表达式优先的脚本语言，源文件使用 `.tive` 扩展名；解释器与工具链使用 Rust 实现。当前版本为 **0.2.0**。

本目录只保留与当前实现一致、可以随仓库构建的文档。若文档与实现冲突，以当前版本的 `Optive --help`、源码和测试为准。

## 按目标查找

| 目标 | 从哪里开始 |
| --- | --- |
| 第一次运行 Optive | [上手教程](user/tutorial.md) |
| 查语法、数值、函数、类型与并发 | [语言速览](user/syntax.md) |
| 查命令与能力参数 | [命令行手册](user/cli.md) |
| 在 Optive 与 Python 间互操作 | [Python 双向互操作](user/python.md) |
| 运行不受信任的脚本或依赖 | [安全与能力边界](user/security.md) |
| 写宏、装饰器与 `quote` | [宏与高级特性](user/macros.md) |
| 修改解释器、编译器或运行时 | [开发手册](dev/README.md) |
| 了解目录职责与执行流程 | [总体架构](dev/architecture.md) |
| 了解 JIT 与回退不变量 | [JIT 编译层](dev/jit.md) |
| 选择测试、运行检查 | [测试指南](dev/testing.md) |
| 提交改动前自查 | [贡献指南](dev/contributing.md) |
| 查公开内建与标准库签名 | [API 签名表](dev/api-signatures.md) |
| 了解 token 宏的设计契约 | [Token 宏设计参考](design-token-macros.md) |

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
