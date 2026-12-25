# `tools/`

本目录存放**不属于解释器本体**、但服务于开发、验证与发布流程的辅助工具。根目录 `src/bin/` 下的维护者二进制（`api-reference`、`fuzz-corpus`、`benchmark-analysis`、`gc-baseline`、`gc-mode-compare`）也在下文列出。

## 构建与验证

| 路径 | 作用 |
| --- | --- |
| [`build-python-backend.py`](build-python-backend.py) | 使用任意受支持的 CPython（3.12–3.15，常规 GIL 构建）构建 abi3 通用后端，安装到 `target/<profile>/python/abi3/`；一份后端支持 CPython 3.12–3.15 |
| [`validate-python-bridge.py`](validate-python-bridge.py) | 验证双方宿主、实际 Python 库与权限拒绝路径；支持 `--profile debug` 或 `release` |
| [`build-android.ps1`](build-android.ps1) | 交叉编译 `aarch64-linux-android`；需要 Android NDK、cargo-ndk 与对应 rustup target（该目标不链接 `libffi`） |
| [`gen-tm-keywords.py`](gen-tm-keywords.py) | 从 `src/frontend/token.rs` 的 `KEYWORDS` 重写 TextMate 关键字 |
| [`fuzz/`](fuzz/README.md) | 可选 `cargo-fuzz` 工程（不进默认 workspace）；CI 冒烟是根目录 `tests/fuzz_frontend.rs` |

## 性能与成本测量

| 路径 | 作用 |
| --- | --- |
| [`bench-compare.sh`](bench-compare.sh) | 用临时 detached worktree 在 base 提交与当前工作树上各跑一次 Criterion 基准并对比；不 stash、不修改当前工作树 |
| [`benchmark-python-bridge.py`](benchmark-python-bridge.py) | 单独测量跨语言调用、回调与容器访问成本 |
| [`native-bridge-audit.rs`](native-bridge-audit.rs) | 独立分配/布局探针，对实现前后 release rlib 核对布局与原生分配 |
| [`check-native-python-cost.py`](check-native-python-cost.py) | 对实现前后原生 CLI 负载进行随机配对测量，可选回归门槛 |
| [`build-native-python-cost.py`](build-native-python-cost.py) | 为原生成本检查准备关闭 Python 与默认配置的 CLI、基准产物 |
| [`python-language-compare.py`](python-language-compare.py) | `benches/language_compare.rs` 的 CPython 对照实现 |
| [`startup-language-compare.py`](startup-language-compare.py) | 比较 Optive 与 CPython 的冷进程启动延迟 |
| [`runtime-cost-report.py`](runtime-cost-report.py) | 使用 release 可执行文件报告启动/退出延迟、吞吐与峰值子进程 RSS；默认查找尊重 `CARGO_TARGET_DIR` 的 release 二进制，原始采样保存在 `target/runtime-cost.json`，支持 `--binary` 与 `--samples`，不设跨机器耗时门槛 |

## 维护者二进制

| 命令 | 作用 |
| --- | --- |
| `cargo run --locked --bin api-reference` | 更新 [`docs/dev/api-signatures.md`](../docs/dev/api-signatures.md)；追加 `-- --check` 仅检查是否过期，`-- --stdout` 输出到 stdout，`-- --output PATH` 写入指定文件 |
| `cargo run --locked --bin fuzz-corpus -- [目录]` | 为 `.tivc`、`.tivi`、`.tivb` 生成合法 fuzz 种子（默认 `tools/fuzz/corpus`）；目标与运行命令见 [fuzz 说明](fuzz/README.md) |
| `cargo run --release --bin benchmark-analysis -- --list` | 列出 CPU 分析负载；配合 samply / ETW 等外部采样器使用 |
| `cargo run --release --bin gc-baseline` | 运行 GC 基线负载；`OPTIVE_GC_MODE=stw` 或 `concurrent` 可对照 |
| `cargo run --release --bin gc-mode-compare` | 对比 STW 与 concurrent GC 的结果和性能数据 |

## 语法高亮

[`syntax/tive.tmLanguage.json`](syntax/tive.tmLanguage.json) 是 `.tive` 的 TextMate 语法，关键字由 `gen-tm-keywords.py` 从 lexer 的 `KEYWORDS` 生成。它与旁路编辑器扩展（如 VS Code / Cursor 的 Optive 扩展）共享同一语法定义；本仓库不包含编辑器扩展源码，也不依赖本机固定路径。

### VS Code / Cursor 临时配置（无需扩展）

1. `Ctrl/Cmd+Shift+P` → `Preferences: Open Settings (JSON)`，加入：

   ```json
   {
     "files.associations": { "*.tive": "optive" }
   }
   ```

2. 安装支持 TextMate 语法加载的扩展（如 *TextMate Languages*），将 `tive.tmLanguage.json` 注册为 `source.tive`。

### Shiki（文档站 / 网页高亮）

```js
import { loadLanguages } from "shiki";
const tm = require("./tools/syntax/tive.tmLanguage.json");
// 注册为 shiki 语言后即可在 markdown 代码块用 ```tive
```

> **与 REPL 的区别**：交互式 REPL 的输入着色在解释器内（`src/cli/repl_highlight.rs`，Lexer + ANSI），不读本目录 TextMate。关闭 REPL 高亮可设置 `OPTIVE_REPL_HIGHLIGHT=0`。

## 相关文档

- Python 双向互操作的配置与语义见 [Python 用户指南](../docs/user/python.md)，Python 包的构建与最小调用见 [python/README.md](../python/README.md)；
- 完整 API 签名表见 [`docs/dev/api-signatures.md`](../docs/dev/api-signatures.md)；
- 性能基线与测量口径见 [`benches/README.md`](../benches/README.md)；
- `.github/workflows/runtime-hardening.yml` 提供 feature/GC/release 回归，以及 Linux 定时 fuzz 和 ASan 专项。

> 原则：`tools/` 只放有人使用、可维护的工具；不预先创建占位脚本或空目录，需要时再补。
