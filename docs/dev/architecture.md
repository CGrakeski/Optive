# 总体架构

Optive 是单仓库 Rust 工程：根包 `optive` 提供解释器库与 CLI，`crates/python-abi` 定义宿主/后端共享的稳定 ABI，`crates/python` 实现 CPython 扩展后端。Python 互操作通过动态加载独立后端完成，主解释器不链接 `libpython`。

## 目录与模块职责

| 路径 | 职责 |
| --- | --- |
| `src/frontend/` | 词法分析、解析器、AST、诊断错误、格式化、字符串字面量、访问器与函数描述符 |
| `src/semantic/` | 名称解析、静态检查与诊断元数据（`names.rs` 与 `mod.rs`） |
| `src/compiler/` | 字节码生成与指令定义；常量求值/导入/宏展开；自由变量、栈效应、单态化、协议、热代码识别；字节码缓存 `.tivc`、模块接口 `.tivi`、Bundle `.tivb` 与独立可执行封装 |
| `src/runtime/` | 虚拟机与运行时：`vm.rs`、值系统、类型注册表、GC、调度器与并发、模块加载、能力控制、异常/traceback、FFI、Python、覆盖率、指标与调试辅助 |
| `src/stdlib/` | 标准库原生实现与内嵌 `.tive` 模块源码（`macros.tive`、`http_service.tive`） |
| `src/jit/` | JIT 配置与热点状态机、IR、lowering、Cranelift 后端、运行时入口与值表示 |
| `src/api_registry.rs` | 公开运行时 API 元数据（内建、`std` 导出、签名、文档、补全片段）；LSP、语义检查与 API 参考生成共用 |
| `src/lsp/` | 语言服务器：诊断、补全、悬停、定义、引用、重命名、语义高亮与 code action |
| `src/dap/` | DAP 调试适配器 |
| `src/embed/` | 稳定窄范围 Rust embedding facade（`EngineBuilder` / `Engine`） |
| `src/cli/` | CLI 子命令与辅助：`run_cmd`（run/up/脚本/Bundle 执行）、`package_cmd`（update/add/search/remove/cache/deps/change）、`build_cmd` 与 `build_options`（构建图与参数解析）、`status`（共享状态输出）、依赖/锁/索引、格式化、测试、调试、缓存、定制包与 REPL |
| `src/custom/` | 定制包（`Custom.toml`）：消息键、布局、异常 gloss 与激活链 |
| `src/rpc.rs`、`src/paths.rs`、`src/semver.rs`、`src/versions.rs` | JSON-RPC 读写、包/模块路径工具、版本约束解析、内部格式版本常量 |
| `src/bin/` | 维护者工具二进制：API 参考生成、fuzz 种子生成、GC 基准/模式对照与性能分析负载 |
| `src/main.rs` | CLI 入口、参数/能力解析、命令分发；交互式 REPL 在 `src/cli/repl.rs` |

## 执行流程

```text
源码 .tive
  │
  ├─ Lexer / Token                  src/frontend
  ├─ Parser → AST                   src/frontend
  ├─ 常量宏展开 / 常量求值与导入       src/compiler
  ├─ Codegen → CompiledProgram      src/compiler/codegen.rs + opcode.rs
  │    ├─ 泛型模板、特化、协议检查      src/compiler/{monomorph,specialize,protocol}.rs
  │    └─ 字节码缓存（可选）            src/compiler/bc_cache.rs
  ├─ VM 装载与执行                   src/runtime/vm.rs
  │    ├─ 值/类型/GC/异常              src/runtime
  │    ├─ 调度器与 go/await            src/runtime/{scheduler,concurrency}.rs
  │    ├─ 模块运行时与导入              src/runtime/module.rs
  │    └─ 标准库 / FFI / Python         src/stdlib, src/runtime/{ffi*,python}.rs
  └─ JIT 热路径（可选）               src/jit
```

- **字节码解释器是参考语义**：JIT 是热点函数的加速层，遇到无法内联的值、异常路径或代码形状时按 `DeoptPoint` 回退解释器；
- **CLI 双入口**：`Optive` 二进制既可直接运行源码/项目，也可识别 `.tivb` Bundle 或独立可执行程序内嵌的 Bundle；
- **能力控制**：`Capabilities` 在 VM 入口安装，标准库与运行时在敏感操作前检查；依赖代码默认受限，详见[安全与能力边界](../user/security.md)。

## 产物与内部格式

| 扩展/文件 | 生成者 | 说明 |
| --- | --- | --- |
| `.tivc` | `bc_cache` / `build --emit bytecode` | 序列化 `CompiledProgram`，按源码/依赖哈希落盘；加载时运行 `validate_program` |
| `.tivi` | `module_interface` / `build --emit interface` | 规范化模块接口（JSON），带导出摘要；增量构建与 Bundle 复用 |
| `.tivb` | `compiler/bundle.rs` / `build --bundle` | `TIVB` 二进制容器：入口、包绑定、接口、字节码与校验和 |
| 独立可执行 | `compiler/standalone.rs` + `build --exe` | 在平台 runner 中封装 Bundle 与 Cargo 目标构建 |
| `Optive.lock` | `cli/{resolve,lock,git_ops}.rs` | 可复现依赖图与完整性校验 |
| `Optive.cache` | `cli/cache.rs` | 本机 tip/id 提示缓存，不进入版本库 |

1.x 之前字节码、缓存、Bundle 与 embedding API 的内部版本常量统一为 `1`（`src/versions.rs`）；包版本由 Cargo 元数据独立管理。

## 二进制清单

`Cargo.toml` 设置 `autobins = false` 并显式声明全部二进制；`default-run = "Optive"` 使 `cargo run` 默认启动 CLI，其他工具需带 `--bin`：

| 二进制 | 路径 | 用途 |
| --- | --- | --- |
| `Optive` | `src/main.rs` | 解释器 CLI、REPL、构建、包管理、LSP/DAP 入口 |
| `api-reference` | `src/bin/api-reference.rs` | 生成 / 检查 `docs/dev/api-signatures.md` |
| `fuzz-corpus` | `src/bin/fuzz-corpus.rs` | 生成合法 `.tivc` / `.tivi` / `.tivb` fuzz 种子 |
| `benchmark-analysis` | `src/bin/benchmark-analysis.rs` | CPU 分析负载入口，配合外部采样器 |
| `gc-baseline` | `src/bin/gc-baseline.rs` | GC 基线负载与模式对照 |
| `gc-mode-compare` | `src/bin/gc-mode-compare.rs` | STW 与 concurrent GC 的正确性/数据对照 |

## 架构边界与约定

- **API 元数据单一来源**：`api_registry.rs` 是内建与 `std` 签名的唯一来源，由运行时同步测试约束覆盖完整且无幽灵条目；
- **semver 单一实现**：版本约束只在 `src/semver.rs`，CLI 与库都直接引用 `crate::semver`，不保留兼容壳模块；
- **CLI 与库边界**：`src/lib.rs` 暴露解释器库供 embedding、Python crate 与集成测试使用；`src/cli/` 属于二进制侧，不进入 lib API；
- **能力标志解析**集中在 `cli/caps.rs`（共享长选项取值、正整数解析与策略根规范化），运行时检查集中在 `runtime/caps.rs`；Windows verbatim 前缀处理集中在 `paths.rs`；
- **解析路径单一来源**：f-string 插值与 `input_status` 复用真实 `Lexer`；常量折叠与运行时共用 `value.rs` 的数值/比较/包含 helper；模块字符串导入、包入口校验与提交 ID 规范化分别集中在 `compiler/module_resolve.rs`、`cli/manifest.rs` 与 `cli/store.rs`；
- **命令分发与执行分离**：`main.rs` 只负责入口、全局参数/能力解析、子命令分发与帮助；项目执行在 `cli/run_cmd.rs`，包命令在 `cli/package_cmd.rs`，构建参数在 `cli/build_options.rs`，共享状态输出在 `cli/status.rs`，交互循环在 `cli/repl.rs`。

## 扩展点

| 任务 | 入口 |
| --- | --- |
| 增加标准库函数 | `src/stdlib/` 原生实现 + `src/api_registry.rs` 元数据 + `stdlib/mod.rs` 分派 + 测试 |
| 增加内建全局函数 | `src/runtime/builtins.rs` + `src/api_registry.rs` + `tests/api_registry.rs` 同步 |
| 增加字节码指令 | `src/compiler/opcode.rs`、`codegen.rs`、`runtime/vm.rs`、JIT lowering（如需可编译）+ 栈平衡/差分测试 |
| 增加 LSP 能力 | `src/lsp/mod.rs` 与 `symbols.rs`/`workspace.rs`，复用 `api_registry` 与语义层 |
| 增加 CLI 子命令 | `src/main.rs` 分发 + `src/cli/<module>.rs` + 帮助文案（`src/cli/help.rs`；`src/custom/keys.rs` 仅保留定制消息 ID） |
| 修改 JIT | `src/jit/{mod,ir,lower,codegen,runtime,values}.rs`，保持差分测试与 `OPTIVE_JIT=off` 语义一致 |
| 修改 GC/调度器 | `src/runtime/{gc,scheduler,vm}.rs` 与对应回归测试组 |

提交前检查见[贡献指南](contributing.md)，测试选择见[测试指南](testing.md)。
