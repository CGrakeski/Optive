# 开发手册概览

本手册面向修改 Optive 解释器、编译器、运行时、标准库与工具链的开发者。用户侧文档见[用户指南](../user/README.md)。

| 页面 | 内容 |
| --- | --- |
| [实战教程系列](tutorials/README.md) | 从一段脚本的完整旅程开始，逐步练习扩展内建、调试回归、产物与 JIT |
| [总体架构](architecture.md) | 目录职责、模块边界、执行流程、产物格式与二进制清单 |
| [JIT 编译层](jit.md) | baseline JIT 配置、热点升级、回退不变量、脚本 OSR 与诊断变量 |
| [测试指南](testing.md) | 测试分层、定向命令、GC/JIT/Python/沙箱/模糊测试检查 |
| [贡献指南](contributing.md) | 开发流程、代码与文档约定、提交前检查、发布相关说明 |
| [API 签名表](api-signatures.md) | 由 `api-reference` 二进制生成的公开内建与 `std` 签名表 |

## 推荐学习顺序

- **第一次贡献**：先读[总体架构](architecture.md)，再按[实战教程](tutorials/README.md)的 01 → 02 → 03 顺序动手；
- **改运行时/构建/JIT**：先读 01 的代码地图，再读 03 的调试与回归、04 的产物与 JIT，并对照[测试指南](testing.md)与[JIT 编译层](jit.md)；
- **提交前**：按[贡献指南](contributing.md)运行门禁，修改 API 后重新生成[API 签名表](api-signatures.md)。

## 快速入口

```powershell
cargo check --locked --all-targets --all-features
cargo test --locked --all-features
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo run --locked --bin api-reference -- --check
```

在当前 Windows 开发环境中，Cargo 的临时目录被 `.cargo/config.toml` 固定到 `target/`，避免系统 `%TEMP%` 或受限目录导致链接器失败；测试临时文件同样落在 `target/` 下，已被 `.gitignore` 忽略。

## 源码之外的材料

- `conformance/`：按语言/运行时主题编号的一致性样例，由 `tests/conformance.rs` 执行；
- `tests/`：集成测试与回归用例（详见测试指南）；
- `benches/`：Criterion 基准与语言对照；
- `examples/`：可运行示例项目；
- `tools/`：Python 后端构建/验证、性能与成本测量、TextMate 语法生成、可选 fuzz 工程；
- `crates/`：Python ABI 与 PyO3 绑定 crate；
- `python/`：Python 包入口 `optive`；
- `docs/`：本手册与用户文档（mdBook 站点）。
