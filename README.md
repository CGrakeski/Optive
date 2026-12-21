# Optive

[![License: MulanPSL-2.0](https://img.shields.io/badge/license-MulanPSL--2.0-blue.svg)](LICENSE)

Optive 是一门动态、表达式优先的脚本语言，使用 `.tive` 作为源文件扩展名，解释器以 Rust 实现。当前版本为 **0.2.0**。

语言提供渐进式类型、精确数值、支持继承的 `struct`、`variant`、宏、模块与 Git 包依赖；并发使用 `go` / `await`，标准库包含 HTTP、网络、SQLite，以及 C FFI 和 Python 双向互操作。`struct` 承担类的角色，函数无需 `async` 声明即可进入任务。

执行层由字节码解释器与 T1 baseline JIT 组成：热函数与顶层简单循环默认在 `feat/jit` 分支按热点编译为 native，遇到无法内联的值或异常路径时回退解释器；`OPTIVE_JIT=off` 可强制解释执行，语义保持一致。

```tive
func total(price, count) { price * count }

print(1 / 3 + 1 / 6)  // 1/2：除法保留精确有理数
let task = go total(12, 3)
print(await task)      // 36
```

## 快速开始

从 Release 获取可执行文件并加入 `PATH`，或者从源码构建：

```powershell
cargo build --locked --release --bin Optive
./target/release/Optive.exe --version
```

运行一段代码、启动 REPL，或创建项目：

```powershell
Optive -c "print(1 + 2)"
Optive
Optive new my_app
cd my_app
Optive run
```

构建项目、生成 Bundle 或平台可执行文件：

```powershell
Optive build
Optive build --bundle
Optive build --exe
```

如果已经位于一个空目录中，运行 `Optive init` 会直接在当前目录初始化，并以目录名作为项目名。

第一次使用请继续阅读[上手教程](docs/user/tutorial.md)；按主题查阅时从[文档中心](docs/README.md)开始。

需要完整项目时，可运行 [example-packs](example-packs/README.md)：其中包含 custom pack、本地 Git 依赖、包索引与同名依赖多版本隔离的离线示例。

## 与 Python 集成

Optive 可以调用 Python 模块，Python 也可以通过 `optive.Engine` 加载 `.tive` 模块：

```tive
use std.language.{ Python }
let math = Python.from("math")
print(math.sqrt(81))
```

默认构建启用 Python 入口，普通脚本无需安装 Python。首次跨界调用才加载 CPython 和匹配的独立后端；只执行 `cargo build` 不会构建后端。源码用户先选定 CPython 3.12–3.15，再用同一个解释器运行：

```powershell
python tools/build-python-backend.py --release
./target/release/Optive.exe --python python -c 'print(std.language.Python.from("math").sqrt(81))'
```

完整配置、Python 宿主示例、对象转换与权限要求见 [Python 双向互操作](docs/user/python.md)；可运行项目见 [Python 销售分析示例](examples/python_sales/README.md)。

## 常用命令

| 场景 | 命令 |
| --- | --- |
| 运行 | `Optive`、`Optive <file.tive>`、`Optive -c <code>` |
| 项目 | `new`、`init`、`run`、`build`、`up`、`test`、`check` |
| 依赖 | `add`、`remove`、`update`、`deps`、`search`、`index` |
| 工具 | `fmt`、`debug`、`lsp`、`dap` |

运行用户代码的命令支持 `--sandbox`、`--no-network`、`--no-ffi`、`--allow-ffi` 和 `--allow-path` 等能力选项。完整参数以 `Optive --help` 为准；集中示例见[命令行手册](docs/user/cli.md)，权限模型见[包与能力](docs/user/packages.md)。

## 文档导航

- [语言用户指南](docs/user/README.md)：教程、语法、模块、包、并发、调试与编辑器集成；
- [标准库手册](docs/user/stdlib.md)：按数据、文件、网络、并发、测试等任务查找 API；
- [外部语言互操作](docs/user/python.md)：Python 环境、双向调用与对象生命周期；本机动态库另见 [C FFI](docs/user/c-ffi.md)；
- [设计沿革](docs/user/design-history.md)：项目起源、命名变化和主要语言取舍；
- [解释器开发手册](docs/dev/architecture.md)：前端、编译器、VM、GC、调度器和扩展流程；
- [JIT 编译层与 AOT 路线](docs/dev/jit.md)：T1 baseline 配置、可编译范围、回退不变量与后续里程碑；
- [安全与故障排查](docs/user/security.md)：运行第三方代码的边界、常见错误与恢复办法；
- [贡献与测试](docs/dev/contributing.md)：开发工作流、测试选择和提交前检查；
- [工具说明](tools/README.md)：仓库内辅助工具。

本地生成文档站点需要 `mdbook` 和 `mdbook-mermaid`：

```powershell
mdbook build docs
```

Optive 仍处于 0.x 阶段。文档与实现冲突时，以当前版本的 `Optive --help`、源码和测试为准。

## 开发

```powershell
cargo test --locked --all-features
cargo test --locked --all-features -- --ignored
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
```

CI 在 Linux 上检查格式化和 Clippy，在 Windows、Linux 和 macOS 上执行测试。Python 互操作另有三平台、四个 CPython 次版本的检查；`v*` 标签触发发布流程，并以互操作和原生性能检查为发布门槛。具体步骤见[贡献与测试](docs/dev/contributing.md)和[版本发布清单](docs/dev/release.md)。

1.x 之前允许破坏性修改；字节码、缓存、Bundle 和 embedding API 的内部版本编号统一固定为 `1`。旧缓存或构建产物需要时直接清理、重新生成，项目发布版本独立管理。

## 许可证

本项目使用 [MulanPSL-2.0](LICENSE)。
