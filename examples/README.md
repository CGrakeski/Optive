# Optive 示例

所有示例都可以从仓库根目录使用已构建的 CLI 运行。下面用 `Optive` 代表已加入 `PATH` 的可执行文件；本地源码构建时也可写成 `cargo run --bin Optive --`（已构建后直接运行 `target/<profile>/Optive` 更快）。

## 独立项目

| 目录 | 说明 | 快速运行 |
| --- | --- | --- |
| [`dupscan/`](dupscan/src/main.tive) | 按内容指纹查找重复文件；演示 `struct`、`enum`、模块导入、`std.hash` / `std.encoding` / `std.fs` / `std.async` 与宏 | `Optive run examples/dupscan -- testdata` |
| [`polyrhythm_lab/`](polyrhythm_lab/README.md) | 精确有理数复节奏网格、重合分析、欧几里得节奏与 WAV 点击轨导出 | `Optive run examples/polyrhythm_lab -- 3:4:5` |
| [`standalone_hello/`](standalone_hello/README.md) | 将项目构建为自包含平台可执行程序，演示 `build --exe` | `Optive build examples/standalone_hello --exe --clean` |
| [`python_sales/`](python_sales/README.md) | Optive 与 Python 双向调用：CSV/折扣策略、并行计算与统计基准脚本 | 见项目 README |
| [`custom/zh-CN/`](custom/README.md) | 定制包示例：简体中文 CLI/REPL 文案、异常 gloss 与布局 | 见 `custom/README.md` |

`dupscan` 的选项：`--json` 输出机器可读报告，`--fail` 在发现重复组时以 1 退出，`--min-bytes N` 忽略过小文件。`polyrhythm_lab` 支持 `demo`、`a:b[:c...]` 与 `euclid <hits> <steps>` 模式，详见其 README。

`polyrhythm_lab` 与 `python_sales` 自带测试；在对应目录可运行 `Optive test` 与 `Optive check`（Python 示例需先按 README 安装匹配的 Python 包/后端）。

## 单文件脚本

| 文件 | 说明 |
| --- | --- |
| [`token-macros.tive`](token-macros.tive) | 运行期宏、编译期宏、卫生名、`.bind` 求值一次、原始界定符与 `std.tokens` |
| [`cancel-flag.tive`](cancel-flag.tive) | 取消检查与协作任务 |
| [`const_eval.tive`](const_eval.tive) | 编译期常量求值与相关能力 |
| [`prime-spinner.tive`](prime-spinner.tive) | 并发素数计算与取消检查 |

直接运行：

```powershell
Optive examples/token-macros.tive
Optive examples/const_eval.tive
```

## 嵌入式 Rust 示例

[`embed.rs`](embed.rs) 展示如何把 Optive 作为 Rust 库嵌入：使用 `optive::embed::EngineBuilder` 构建引擎、设置能力/worker、运行源码并捕获输出。运行：

```powershell
cargo run --locked --example embed
```

## 自定义项目清单

[`Optive.toml`](Optive.toml) 是项目清单字段的注释模板，展示 `[package]` 与 `[dependencies]` 的基本写法；实际示例项目各自带有自己的 `Optive.toml`。

## 运行注意事项

- 示例项目无外部依赖，运行后会生成 `Optive.lock` 与 `Optive.cache`；它们属于本机/可再生产物，已在仓库根 `.gitignore` 中忽略；
- `Optive run` 会把工作目录切到项目根，因此相对路径参数（例如 `--wav groove.wav`）相对于示例项目目录；
- Python 示例需要先准备匹配的 CPython 与后端，详见 [`python_sales/README.md`](python_sales/README.md)。
