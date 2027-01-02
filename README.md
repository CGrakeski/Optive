# Optive

[![License: MulanPSL-2.0](https://img.shields.io/badge/license-MulanPSL--2.0-blue.svg)](LICENSE)

Optive 是一门动态、表达式优先的脚本语言，使用 `.tive` 作为源文件扩展名，解释器与工具链以 Rust 实现。当前版本为 **0.2.0**。

语言提供渐进式类型、精确数值（整数任意精度、除法保留有理数）、支持继承的 `struct`、`enum` / `variant`、宏、模块与 Git/索引包依赖；并发使用 `go` / `await`，标准库覆盖文本、文件、网络、HTTP、SQLite，以及 C FFI 和 Python 双向互操作（Python 需单独构建后端，见下文）。`struct` 承担类的角色，函数无需 `async` 声明即可进入任务。

> **单独的 `Optive.exe` 不内嵌 Python 后端。** `optive-python` 是独立的 Rust 动态库，使用 abi3 通用 ABI，**一份后端即可用于 CPython 3.12–3.15**。`task build` 会把后端构建到 `target/release/python/abi3/`，`task publish` 随发布目录把它放到 `python/abi3/`；普通单文件可执行文件首次调用 `Python.from(...)` 会明确报错（如 `Python backend is not installed`），也可从源码运行 `python tools/build-python-backend.py --release` 生成后端；详见[Python 双向互操作](docs/user/python.md)。

执行层由字节码解释器与 **baseline JIT**（Cranelift）组成：`main` 默认 `OPTIVE_JIT=auto`，热函数与顶层简单循环在达到阈值后编译为 native，遇到未覆盖或无法内联的路径时回退解释器；`OPTIVE_JIT=off` 可强制纯解释执行，语义保持一致。

```tive
func total(price, count) { price * count }

print(1 / 3 + 1 / 6)  // 1/2：除法保留精确有理数
let task = go total(12, 3)
print(await task)      // 36
```

## 快速开始

需要 Rust 稳定工具链（2024 edition，Rust 1.95+）与 Git；Windows 还需 MSVC 链接器。从源码构建 release CLI：

```powershell
cargo build --locked --release --bin Optive
./target/release/Optive.exe --version
```

Windows 也可直接运行 `build.bat` 完成 release 构建与版本冒烟检查。Linux / macOS 将路径中的 `Optive.exe` 换成 `Optive`。

运行代码、启动 REPL 或创建项目：

```powershell
Optive -c "print(1 + 2)"
Optive
Optive new my_app
cd my_app
Optive run
```

如果当前已经位于空目录中，`Optive init` 会直接在当前目录初始化，并以目录名作为项目名。首次使用建议阅读[上手教程](docs/user/tutorial.md)。

格式化、静态检查与测试：

```powershell
Optive fmt [path] --check
Optive check [path]
Optive test [path]
```

构建 Bundle 或平台可执行文件（`--bundle` 额外保留 `.optive/build/app.tivb`，`--exe` 额外产出独立可执行文件；需要两者时同时传 `--bundle --exe`，单独 `--exe` 不保留 `app.tivb`）：

```powershell
Optive build
Optive build --bundle
Optive build --exe
Optive build --bundle --exe
```

运行用户代码的命令支持 `--sandbox`、`--no-network`、`--no-ffi`、`--allow-ffi`、`--allow-path` 等能力选项；依赖默认受限，可通过 `--allow-dep-*` 或 `--trust-deps` 放开。完整参数以 `Optive --help` 为准，集中说明见[命令行手册](docs/user/cli.md)与[安全与能力边界](docs/user/security.md)。

## 示例

`examples/` 提供可独立运行的项目与脚本，索引见 [`examples/README.md`](examples/README.md)：

| 示例 | 内容 |
| --- | --- |
| [`examples/token-macros.tive`](examples/token-macros.tive) | 运行期宏、`const macro`、卫生名、`.bind` 与原始界定符 |
| [`examples/dupscan/`](examples/dupscan/src/main.tive) | 按内容指纹查找重复文件，使用 `struct`、`enum`、模块与标准库 |
| [`examples/polyrhythm_lab/`](examples/polyrhythm_lab/README.md) | 精确有理数复节奏分析、ASCII 网格、生成器、并发与 WAV 导出 |
| [`examples/standalone_hello/`](examples/standalone_hello/README.md) | 构建自包含的单文件可执行程序 |
| [`examples/python_sales/`](examples/python_sales/README.md) | Optive + Python 双向调用、共享对象与基准脚本 |
| [`examples/custom/`](examples/custom/README.md) | 定制包示例（简体中文文案与异常 gloss） |

其他单文件示例：`examples/cancel-flag.tive`、`examples/const_eval.tive`、`examples/prime-spinner.tive`。嵌入式 Rust 示例见 [`examples/embed.rs`](examples/embed.rs)。

## 与 Python 集成

Optive 的 Python 互操作依赖单独构建的 `optive-python` 后端：**单独的可执行文件不内嵌该后端，开箱调用 Python 会得到明确错误；`task publish` 生成的发布目录会附带 `python/abi3/` 通用后端。** Optive 可以调用 Python 模块，Python 也可以通过 `optive.Engine` 加载 `.tive` 模块：

```tive
import std.language.{ Python }
let math = Python.from("math")
print(math.sqrt(81))
```

默认构建启用 `python` feature，但普通脚本无需安装 Python；首次跨界调用才加载 CPython 与独立后端。只执行 `cargo build` 不会构建后端；`task build` / `task publish` 会自动构建通用 abi3 后端（构建目录 `target/release/python/abi3/`，发布目录中为 `python/abi3/`），一份动态库支持 CPython 3.12–3.15。也可以手动用任意常规、带共享库的 CPython 3.12–3.15 运行 `tools/build-python-backend.py --release`；或用 `OPTIVE_PYTHON_BACKEND` 指向已构建的后端库：

```powershell
python tools/build-python-backend.py --release
./target/release/Optive.exe --python python -c 'print(std.language.Python.from("math").sqrt(81))'
```

CI 的 **Generic Platform Release** 工作流为 x86-64 的 Windows、macOS、Linux 生成三份分发目录 artifact（`optive-x86_64-generic-windows`、`optive-x86_64-generic-macos`、`optive-x86_64-generic-linux`）；GitHub 下载时会自动压成同名 `.zip`，解压后包内 `Optive`（或 `Optive.exe`）与 `python/abi3/` 后端处于同一级目录，CLI 可直接自动发现后端。GitHub artifact 不保留 Unix 可执行位，Linux/macOS 解压后若无法直接运行，执行 `chmod +x Optive`。

完整配置、宿主示例、对象转换、权限与限制见 [Python 双向互操作](docs/user/python.md)；Python 包构建与最小调用见 [`python/README.md`](python/README.md)；可运行项目见 [`examples/python_sales/README.md`](examples/python_sales/README.md)。

## 常用命令

| 场景 | 命令 |
| --- | --- |
| 运行 | `Optive`、`Optive repl`、`Optive <file.tive>`、`Optive -c <code>` |
| 项目 | `new`、`init`、`run`、`up`、`build`、`test`、`check`、`fmt` |
| 依赖 | `add`、`remove`、`update`、`deps`、`search`、`publish`、`cache`、`index` |
| 工具 | `debug`、`lsp`、`dap`、`custom`、`env`、`change` |

详细参数、构建选项与产物文件说明见[命令行手册](docs/user/cli.md)。

## 项目结构

```text
.
├─ src/
│  ├─ frontend/     词法、解析、AST、诊断与格式化
│  ├─ semantic/     名称解析与静态检查
│  ├─ compiler/     字节码生成、常量/宏、接口、缓存、Bundle、独立封装
│  ├─ runtime/      VM、值/类型、GC、调度器、模块、能力、FFI、Python
│  ├─ stdlib/       标准库实现与内嵌 .tive 模块
│  ├─ jit/          baseline JIT（IR、lowering、Cranelift 后端）
│  ├─ lsp/ dap/     语言服务器与调试适配器
│  ├─ embed/        Rust embedding facade
│  ├─ cli/          CLI 子命令与 REPL
│  ├─ custom/       定制包
│  ├─ api_registry.rs  内建与 std API 元数据单一来源
│  └─ bin/          维护者工具（API 参考、fuzz 种子、GC/性能分析）
├─ crates/          python-abi 与 PyO3 Python 绑定
├─ python/          Python 包入口 optive
├─ tests/           集成测试与回归用例
├─ conformance/     编号语言/运行时一致性样例
├─ examples/        可运行示例
├─ benches/         Criterion 基准与语言对照
├─ tools/           构建、验证、性能测量、语法高亮与可选 fuzz
└─ docs/            用户文档与开发手册（mdBook 站点源）
```

模块职责、执行流程与扩展点见[总体架构](docs/dev/architecture.md)。

## 文档导航

- [文档中心](docs/README.md)：按目标查找全部文档；
- [用户指南](docs/user/README.md)：[上手教程](docs/user/tutorial.md)、[实战教程系列](docs/user/tutorials/README.md)、[语言速览](docs/user/syntax.md)、[容器类型对照表](docs/user/containers.md)、[并发模式与超时选型](docs/user/concurrency-patterns.md)、[命令行](docs/user/cli.md)、[Python 互操作](docs/user/python.md)、[安全边界](docs/user/security.md)、[宏与高级特性](docs/user/macros.md)；
- [解释器开发手册](docs/dev/README.md)：[开发者实战教程系列](docs/dev/tutorials/README.md)、[总体架构](docs/dev/architecture.md)、[JIT 编译层](docs/dev/jit.md)、[测试指南](docs/dev/testing.md)、[贡献指南](docs/dev/contributing.md)、[API 签名表](docs/dev/api-signatures.md)；
- [基准说明](benches/README.md)、[工具说明](tools/README.md)、[Python 包说明](python/README.md)。

本地构建文档站点需要 [mdBook](https://rust-lang.github.io/mdBook/)：

```powershell
mdbook build docs
```

构建产物位于 `target/book/`。当前版本为 0.2.0；文档与实现冲突时，以当前版本的 `Optive --help`、源码和测试为准。

## 开发

```powershell
cargo fmt --all -- --check
cargo check --locked --all-targets --all-features
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-features
cargo test --locked --all-features -- --ignored
cargo run --locked --bin api-reference -- --check
```

CI 在 Linux 上检查格式化、Clippy 与 API 参考是否最新，在 Windows、Linux 和 macOS 上执行测试，并检查 GC 并发模式与 CLI 自检夹具；Docs 工作流构建并发布 mdBook 文档站点；Python 互操作另有三平台、四个 CPython 次版本的检查。`v*` 标签触发 Release 工作流构建五平台独立可执行文件并发布 GitHub Release，同时触发 Generic Platform Release 生成三平台 x86-64 的 CLI + Python 后端压缩包。具体步骤见[测试指南](docs/dev/testing.md)、[贡献指南](docs/dev/contributing.md)与 `.github/workflows/`。

当前版本为 0.2.0；字节码、缓存、Bundle 和 embedding API 的内部版本编号统一固定为 `1`。缓存或构建产物异常时直接清理并重新生成，项目发布版本由 `Cargo.toml` 独立管理。

## 许可证

本项目使用 [MulanPSL-2.0](LICENSE)。
