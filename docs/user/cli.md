# 命令行手册

`Optive --help` 是当前二进制的权威参数列表；每个子命令也支持 `Optive <command> --help`（或 `Optive help <command>`），不会触发真实操作。本页按任务整理常用命令与约定；带 `[path]` 的命令通常可省略路径，CLI 会从当前目录向上查找 `Optive.toml`。

## 运行代码

| 命令 | 作用 |
| --- | --- |
| `Optive` | 启动交互式 REPL |
| `Optive repl [path]` | 启动带项目依赖上下文的 REPL |
| `Optive <script.tive>` | 运行脚本文件 |
| `Optive -c <code>` | 运行命令行代码；若结果不为 `none` 则打印结果 |
| `Optive run [path] [-- args...]` | 确保依赖符合 `Optive.lock`，然后运行项目入口或 `.tivb` Bundle |
| `Optive up [path] [-- args...]` | 先更新依赖与锁文件，再运行入口 |

`run` / `up` 的 `--` 之后参数**原样**作为脚本 `argv` 传入，即使它们看起来像 Optive 选项（例如 `Optive run -- --quiet --no-network`）；`--` 之前才是解释器参数与能力标志。脚本入口相对路径由 `[package].entry` 决定，默认依次查找 `src/main.tive` 与 `main.tive`。

## 创建与管理项目

| 命令 | 作用 |
| --- | --- |
| `Optive new <ProjectName>` | 创建新项目目录（`Optive.toml`、`src/main.tive`、`.gitignore`） |
| `Optive init` | 在当前空目录初始化，以目录名作为包名 |
| `Optive fmt [path] [--check] [-o\|--out]` | 格式化单个文件或整个项目；`-o` 输出到 stdout |
| `Optive check [path] [options]` | 项目静态分析（不启动完整执行） |
| `Optive test [path] [options] [-- args...]` | 运行项目测试；支持 `--cover`、`--filter P`、`--jobs N`（或 `--jobs=N`）、`--junit F`、`--lcov F`、`--cobertura F`、`--cover-min N`；`--` 之后的参数传给测试 |
| `Optive build [path] [options]` | 构建项目，详见下文 |
| `Optive debug [file\|path]` | 调试脚本或项目入口 |
| `Optive publish <version>` | 给 HEAD 打 annotated `vX.Y.Z` 标签，可选推送并登记到本地索引 |

`Optive build` 的常用选项：

| 选项 | 作用 |
| --- | --- |
| `--explain` | 输出构建过程说明 |
| `--clean` | 清理后再构建 |
| `--bundle` | 额外产出 `.optive/build/app.tivb` Bundle 容器 |
| `--exe` | 额外产出平台自包含可执行程序（`.optive/build/app` 或 `app.exe`）；单独使用不保留 `app.tivb` |
| `--target TARGET` | 传给 Cargo 的目标三元组或自定义 target JSON |
| `--output PATH` | 指定输出路径 |
| `--all-modules` | 构建所有模块（默认从入口可达模块） |
| `--jobs N` / `--jobs=N` | 并行构建任务数 |
| `--emit bytecode\|interface\|all` | 输出 `.tivc` 字节码或 `.tivi` 模块接口等中间产物 |

`--bundle` 与 `--exe` 互不隐含：单独 `--bundle` 只额外保留 `app.tivb`；单独 `--exe` 只额外产出独立可执行文件，**不保留** `app.tivb`；需要同时得到两者时请同时传 `--bundle --exe`。`--target` 与 `--output` 只能与 `--exe` 同用。

## 依赖与包索引

| 命令 | 作用 |
| --- | --- |
| `Optive add <url\|pack[@ver]>` | 添加 Git 或索引包依赖；默认钉死到当前 tip/解析版本 |
| `Optive search [query]` | 在包索引中搜索名称 |
| `Optive remove <name>` | 移除依赖 |
| `Optive update [name] [--dry-run] [-v]` | 更新依赖解析与 `Optive.lock` |
| `Optive deps [-v]` | 列出项目依赖 |
| `Optive deps doctor [-v]` | 诊断依赖、锁文件与孤儿 pack |
| `Optive cache gc [--dry-run]` | 清理全局 pack 存储中的孤儿项 |
| `Optive index sync` | 拉取 / 同步包索引（默认 GitHub Optindex） |
| `Optive index change <url>` | 修改索引 Git remote 并同步 |
| `Optive change track_latest=...` | 切换是否跟随 tip（会告警） |

`OPTIVE_HOME` 指定全局 `pack/`、`index.db` 与索引配置根目录。`OPTIVE_USE_LOCAL_DEPS=1` 用于调试：依赖安装到项目 `deps/`；未标记目录需 `OPTIVE_ALLOW_UNVERIFIED_FIXTURE=1`。索引相关环境变量：`OPTIVE_INDEX_URL`、`OPTIVE_INDEX_PIN`、`OPTIVE_INDEX_POLICY`（`off` 默认、`signed` 或 `strict`）。

## 运行时能力标志

以下标志作用于 `run` / `up` / `debug` / `test` / 脚本文件 / `-c`：

| 标志 | 作用 |
| --- | --- |
| `--quiet` | 静默 stderr 上的 Project / Running 状态行 |
| `--sandbox[=DIR]` | 无网络、无环境变量、无 FFI；文件系统限制在指定目录（默认当前目录） |
| `--no-network` | 禁用 `std.http` / `std.net` |
| `--no-ffi` | 禁用原生 FFI（`C.*` 内存原语、`C.frompath`、`extern`、回调与 Python；不可与 `--allow-ffi` 同用） |
| `--allow-ffi` | 允许原生 FFI（不改变文件系统沙箱范围） |
| `--allow-path DIR` | 允许访问 DIR 下文件系统，可重复；可与 `--sandbox` 组合 |
| `--trust-deps` | 让依赖继承宿主的全部能力 |
| `--allow-dep-network` / `--allow-dep-env` / `--allow-dep-process` / `--allow-dep-ffi` | 按项放开依赖代码的能力 |

默认情况下本地脚本拥有本机文件系统、进程、网络与模块导入能力；依赖代码则默认受限。运行第三方代码时建议至少使用 `--sandbox`，更多说明见[安全与能力边界](security.md)。

`--sandbox=DIR` 不改变进程工作目录：脚本中的相对路径仍按 cwd 解析，只有位于 `DIR` 内的路径才可访问。例如 `--sandbox=./work` 时，写文件应使用 `work/out.txt`，而不是 `out.txt`。

## 工具与编辑器集成

| 命令 | 作用 |
| --- | --- |
| `Optive lsp` | 语言服务器（stdio JSON-RPC）：诊断、补全、悬停、定义、引用、重命名、语义高亮、code action |
| `Optive dap` | 调试适配器（stdio DAP）：断点、单步、变量、纤程等 |
| `Optive custom ...` | 管理定制包（界面文案、异常 gloss、帮助文本等） |
| `Optive env` | 打印实际生效的 `OPTIVE_HOME`、缓存、索引与工具链环境路径 |
| `--python PATH` / `OPTIVE_PYTHON` | 为 Python 互操作选择 CPython 解释器 |

Python 互操作还需要单独构建的 `optive-python` 后端；它使用 abi3 通用 ABI，一份后端支持 CPython 3.12–3.15。`task build` 会把它构建到 `target/release/python/abi3/`，`task publish` 随发布目录放到 `python/abi3/`；单独的可执行文件首次调用会报 `Python backend is not installed`。构建方式、`OPTIVE_PYTHON_BACKEND` 与排错见[Python 双向互操作](python.md)。

使用 `OPTIVE_CUSTOM=a,b` 可覆盖激活的定制包链。定制包格式见 `examples/custom/zh-CN/Custom.toml`。

## 文件与产物

| 文件 / 目录 | 含义 | 是否提交 |
| --- | --- | --- |
| `Optive.toml` | 项目意图：包名、入口、依赖、Python 路径等 | 是 |
| `Optive.lock` | 可复现的依赖图；`run` 会严格校验它是否与 `Optive.toml` 一致 | 项目应用通常提交；无依赖示例不必保留 |
| `Optive.cache` | 本机 tip / 解析提示缓存 | 否 |
| `.optive/bc/` 等 | 项目的字节码与构建中间产物 | 否 |
| `*.tivc` | 序列化字节码缓存 | 否 |
| `*.tivi` | 规范化的模块接口（JSON 编码与摘要） | 否 |
| `*.tivb` | 二进制 Bundle 容器（`TIVB` 魔数、模块接口、字节码与校验） | 按发布需要 |
| `Custom.toml` | 定制包定义 | 按包用途 |

## 退出码与错误

一般约定：脚本运行错误或命令失败退出码为 `1`，参数用法错误为 `2`。运行期错误会附带异常类型、消息与调用栈；解析与静态诊断带 `file:line:column`、错误码与可选的 `help:` 提示。

## 相关环境变量

| 变量 | 作用 |
| --- | --- |
| `OPTIVE_HOME` | 全局 pack、索引与 REPL 历史根目录 |
| `OPTIVE_HISTORY` | 覆盖 REPL 历史文件路径 |
| `OPTIVE_CUSTOM` | 覆盖激活的定制包链 |
| `OPTIVE_WORKERS` | M:N 调度器 worker 数（默认 1；`0` 表示 CPU 数） |
| `OPTIVE_JIT` | `off` / `baseline` / `auto`（默认 `auto`） |
| `OPTIVE_JIT_THRESHOLD` / `OPTIVE_JIT_SAMPLE_THRESHOLD` | JIT 入口调用阈值 / 循环采样阈值 |
| `OPTIVE_JIT_TRACE` | 输出 JIT 编译、脚本 OSR 与回退事件到 stderr |
| `OPTIVE_METRICS` | 指标开关约定；当前 CLI 不自动挂载，需嵌入/测试调用 `metrics::attach` 后生效 |
| `OPTIVE_GC_MODE` | `concurrent`（默认，M:1/小堆自适应回退 STW）或 `stw`（强制完整 STW） |
| `OPTIVE_GC_THRESHOLD` | 自动 GC 跟踪对象阈值（默认 `8192`） |
| `OPTIVE_PYTHON` / `OPTIVE_PYTHON_BACKEND` | 选择 CPython 与 Python 后端的显式路径 |
| `OPTIVE_REPL_HIGHLIGHT` | 设为 `0` 等关闭值可停用 REPL 语法高亮 |

JIT 细节见[JIT 编译层](../dev/jit.md)；测试相关变量见[测试指南](../dev/testing.md)。
