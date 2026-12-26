# 03 项目与工具链：清单、测试、构建与调试

前两章的程序可以直接用 `Optive <file.tive>` 运行。要让程序能被别人复现、检查和交付，需要项目清单、依赖锁定、格式化、静态检查、测试、Bundle 与独立可执行文件。本章从 `Optive new` 开始，把一个项目从创建一路做到构建与调试，并说明哪些文件该提交、哪些该清理。

## 本章目标

- 用 `Optive new` / `Optive init` 创建项目，读懂 `Optive.toml` 的主要字段；
- 知道依赖怎样加入、锁定、更新与诊断，理解 `Optive.lock` 与 `Optive.cache` 的区别；
- 会用 `fmt`、`check`、`test` 并读懂它们的输出与退出码；
- 会用 `build` 生成模块产物、`.tivb` Bundle 与自包含可执行文件；
- 会把 `Optive lsp` / `Optive dap` 接到编辑器，会用 `Optive debug` 的断点、单步、变量与纤程命令；
- 能列出构建产物、清理它们，并写出正确的 `.gitignore`。

## 前置知识

- 完成[第 02 章](02-data-modeling-and-modules.md)，尤其是 `reading_list` 小项目；
- 已构建 CLI：`./target/release/Optive.exe --version` 输出 `Optive 0.2.0`；
- 本章命令默认在**仓库根目录**执行；Windows 可执行文件为 `./target/release/Optive.exe`，Linux / macOS 为 `./target/release/Optive`；
- 后文演示会在仓库根目录创建 `tool_demo/`，完成后可自行删除。

## 分步操作

### 第 1 步：创建项目与 `Optive.toml`

```powershell
./target/release/Optive.exe new tool_demo
./target/release/Optive.exe run tool_demo
```

`Optive new <ProjectName>` 会创建：

```text
tool_demo/
  Optive.toml
  src/main.tive
  .gitignore
```

初始 `src/main.tive` 只有一行问候，因此第二条命令的程序输出是：

```text
Hello from tool_demo!
```

（`Optive run` 默认还会在 stderr 打印 `Project ...`、`Running ...` 等状态行，加 `--quiet` 可静默。）

另一种方式是在**空目录**里执行 `Optive init`：它以目录名作为包名，生成同样的三个文件；目录非空或已有 `Optive.toml` 时会拒绝。项目名必须是单个路径段，只能包含 ASCII 字母、数字、`_`、`-`、`.`，且不能以 `.` 开头。

`new` 生成的 `Optive.toml` 形如：

```toml
[package]
name = "tool_demo"
entry = "src/main.tive"
# Version is defined by git tags (e.g. v0.1.0), not in this file.

[dependencies]
```

清单的主要字段（解析结构见 [`src/cli/manifest.rs`](../../../src/cli/manifest.rs)）：

| 位置 | 字段 | 作用 |
| --- | --- | --- |
| `[package]` | `name` | 包名（必填）；依赖方用这个名字 `import` |
| `[package]` | `entry` | 入口脚本，例如 `src/main.tive`；省略时依次尝试 `src/main.tive`、`main.tive` |
| `[package]` | `description` | 描述文本，可选 |
| `[package]` | `requires_optive` | 最低解释器版本，例如 `">=0.2.0"` |
| `[package]` | `language_version` | 语言语义版本，例如 `"0.2"`，可选 |
| `[package]` | `capabilities` | 声明本包需要的能力；**声明不等于授权**，由 CLI/宿主决定是否放开，见[安全与能力边界](../security.md) |
| `[dependencies]` | `name = ...` | 依赖声明，见第 2 步 |
| `[python]` | `executable`、`paths` | Python 互操作的解释器与模块搜索路径，见[第 05 章](05-python-interop.md) |
| 顶层 | `track_latest` | 是否跟随依赖 tip；可用 `Optive change track_latest=true\|false` 切换 |

关于 `version`：`[package].version` **已废除**——清单里出现这个字段会直接报错 `[package].version is not supported`。`Optive new` 生成的清单没有该字段，版本只由 git tag（如 `v0.1.0`）定义，发布用 `Optive publish <version>` 打 `vX.Y.Z` 标签。仓库里的 `examples/Optive.toml` 是可直接复制的注释模板，同样不包含 `version` 字段。

### 第 2 步：依赖、锁文件与缓存

给项目加依赖：

```powershell
./target/release/Optive.exe add <git-url>
./target/release/Optive.exe add <git-url> --branch main
./target/release/Optive.exe add <git-url> --tag v1.2.0
./target/release/Optive.exe add <git-url> --name helper
./target/release/Optive.exe add <pack-name>
./target/release/Optive.exe add <pack-name>@<version>
```

- `add <git-url>` 默认把依赖**钉死到当前 tip 的 commit**，并把 `git` 与 `rev` 写进 `Optive.toml`；`--branch`/`--tag` 分别写成 `branch`/`tag`；
- `add <pack-name>` 走包索引：不带版本取最新 semver 标签，带 `@version` 时按版本约束解析；索引里的 git URL 由索引提供；
- 手工写 `[dependencies]` 时，一个依赖可以写成 URL 字符串，或 `{ git = "...", rev|branch|tag|version = "..." }` 表；`rev`、`branch`、`tag`、`version` 四者只能写一个，且 `rev`/`branch`/`tag` 需要 `git`。

依赖相关的常用命令：

| 命令 | 作用 |
| --- | --- |
| `Optive deps [-v]` | 列出依赖与解析结果；`-v` 更详细 |
| `Optive deps doctor [-v]` | 诊断依赖、锁文件与孤儿 pack |
| `Optive update [name] [--dry-run] [-v]` | 更新依赖解析并写回 `Optive.lock`；`--dry-run` 只预览 |
| `Optive remove <name>` | 从清单移除依赖并重新解析 |
| `Optive search [query]` | 在包索引中按名称搜索 |
| `Optive cache gc [--dry-run]` | 清理全局 pack 存储中的孤儿项 |
| `Optive index sync` / `Optive index change <url>` | 同步索引 / 修改索引 Git remote 并同步 |
| `Optive change track_latest=true\|false` | 切换是否跟随 tip（会告警） |

**`Optive.lock` 与 `Optive.cache` 的区别**：

- `Optive.toml` 记录“意图”（需要哪些依赖、钉到哪个 rev/tag/版本约束）；
- `Optive.lock` 记录“可复现的解析结果”（完整依赖图）。`Optive run` 会先确保依赖与锁文件一致，再运行入口；锁文件与清单不一致会报错，而不是悄悄改锁文件；
- `Optive.cache` 是本机的 tip / 解析提示缓存，换机器或缓存丢失都不应影响可复现性；
- 应用项目通常提交 `Optive.lock`；无依赖的小示例可以不保留（仓库根 `.gitignore` 就忽略了 `examples/**/Optive.lock`）。

依赖代码默认不能使用宿主的网络、环境变量、进程与 FFI。需要放开时优先逐项授权：

```powershell
./target/release/Optive.exe --allow-dep-network run tool_demo
./target/release/Optive.exe --allow-dep-env --allow-dep-process run tool_demo
./target/release/Optive.exe --trust-deps run tool_demo
```

`--trust-deps` 让依赖继承宿主的全部能力，范围最大；更多能力标志与供应链策略见[安全与能力边界](../security.md)与[命令行手册](../cli.md)。全局 pack 存储、索引与历史位于 `OPTIVE_HOME`；调试时设 `OPTIVE_USE_LOCAL_DEPS=1` 可把依赖装进项目 `deps/`。

### 第 3 步：格式化、静态检查与测试

**格式化**：

```powershell
./target/release/Optive.exe fmt tool_demo            # 写回格式化结果
./target/release/Optive.exe fmt tool_demo --check    # 只检查，不写回
./target/release/Optive.exe fmt tool_demo/src/main.tive -o   # 单个文件输出到 stdout
```

- 不带路径时格式化当前项目的 `src/` 与 `tests/`；带目录时同样处理该项目的 `src/` 与 `tests/`；带文件时只处理该文件；
- 默认写回并打印 `formatted <N> file(s); <M> changed`；
- `--check` 发现需要改动的文件时，对每个文件在 stderr 打印 `would reformat <path>`，并以非零退出；全部已格式化时无输出、退出码 0；
- `-o`/`--out` 只适用于单个文件，打印到 stdout 而不写回，不能与 `--check` 同时使用。

**静态检查**：

```powershell
./target/release/Optive.exe check tool_demo
./target/release/Optive.exe check tool_demo --json
./target/release/Optive.exe check tool_demo --deny-warnings
```

- `check` 只做词法/语法与项目静态语义分析，不启动完整 VM；它一次加载项目源码集，使导入在一致的快照上解析；
- 干净时 stdout 每个文件一行 `ok <path>`，stderr 有汇总 `checked <N> file(s): 0 error(s), 0 warning(s)`；
- `--json` 输出稳定的 JSON 诊断数组（字段 `file`、`line`、`column`、`severity`、`code`、`message`、`help`）；
- `--deny-warnings` 让 warning 也算失败（退出码 1）；
- 它能发现的问题示例：未使用的导入 `W1001`；`match` 未覆盖全部变体分支 `W3001`（消息含 `missing: ...`）；未知循环标签 `E6002`（`unknown loop label ...`）。

**测试**：

```powershell
./target/release/Optive.exe test tool_demo
./target/release/Optive.exe test tool_demo --filter greet --jobs 2
./target/release/Optive.exe test tool_demo --cover --junit tool_demo/junit.xml
```

- 测试发现规则：运行项目 `tests/**/*.tive`，**每个 `.tive` 文件就是一个测试**，文件名排序后执行；
- 测试文件就是普通脚本，用 `import std.test.{ assert_eq, assert_true, ... }` 断言；失败会以非零退出并打印断言信息；
- 每个测试目录最近的 `_setup.tive` 在测试前执行，`_teardown.tive` 在测试后执行（测试体或 setup 失败时也会尽量执行 teardown）；嵌套目录可覆盖上层的 setup/teardown；
- `--filter <子串>` 按测试文件相对路径过滤；`--jobs N` 并行跑多个测试文件，输出按路径排序；
- `--cover` 统计覆盖并在 `.optive/cover.json` 写报告；`--lcov <file>`、`--cobertura <file>`、`--cover-min <百分比>` 都需要与 `--cover` 一起用；`--cover-min` 低于阈值时以失败退出；
- `--junit <file>` 输出 JUnit XML 报告。

表格驱动测试可以用 `std.test.each`：

```tive
import std.test.{ assert_eq, each }

each("add", [[1, 2, 3], [2, 2, 4]], do(row) {
    assert_eq(row[0] + row[1], row[2])
})
```

每个子用例会单独记录通过/失败（失败时能看到 `add[0] FAILED:` 这样的行）。

### 第 4 步：把 `tool_demo` 做成可交付的形态

先给 `tool_demo` 加一个模块与测试，后面构建时用它观察多模块产物。`Optive new` 不会预建 `tests/`，请先创建 `tool_demo/tests/` 目录。

`tool_demo/src/greet.tive`：

```tive
export func greeting(name) {
    return f"Hello, {name}!"
}
```

`tool_demo/src/main.tive`：

```tive
import "greet.tive" as greet

print(greet.greeting("Optive"))
```

`tool_demo/tests/greet_test.tive`：

```tive
import std.test.{ assert_eq }
import "../src/greet.tive" as greet

assert_eq(greet.greeting("Optive"), "Hello, Optive!")
```

先跑一遍质量关卡：

```powershell
./target/release/Optive.exe fmt tool_demo
./target/release/Optive.exe fmt tool_demo --check
./target/release/Optive.exe check tool_demo
./target/release/Optive.exe test tool_demo
./target/release/Optive.exe run tool_demo
```

然后构建不同形态：

```powershell
# 1) 仅模块构建：字节码、模块接口、依赖图与状态清单
./target/release/Optive.exe build tool_demo

# 2) 额外产出 Bundle 容器 app.tivb
./target/release/Optive.exe build tool_demo --bundle

# 3) 额外产出独立可执行文件（先清掉 .optive/build，因此不会保留 app.tivb）
./target/release/Optive.exe build tool_demo --exe --clean

# 4) 需要同时保留 app.tivb 与独立可执行文件时，同时传 --bundle --exe
./target/release/Optive.exe build tool_demo --bundle --exe
```

`build` 的常用选项：

| 选项 | 说明 |
| --- | --- |
| `--explain` | 输出构建过程说明 |
| `--clean` | 先删除 `.optive/build` 再构建 |
| `--bundle` | 额外产出 `.tivb` 容器（位于 `.optive/build/app.tivb`） |
| `--exe` | 额外产出平台自包含可执行程序（Windows 为 `app.exe`，其他平台为 `app`）；单独使用不保留 `app.tivb` |
| `--output PATH` | 把独立可执行文件复制到 PATH（目录或文件名）；只能与 `--exe` 同用 |
| `--target TARGET` | 传给 Cargo 的目标三元组或自定义 target JSON；只能与 `--exe` 同用，目标工具链需已安装 |
| `--all-modules` | 构建所有模块（默认从入口可达的模块） |
| `--jobs N` | 并行构建任务数 |
| `--emit bytecode\|interface\|all` | 只输出字节码/接口或全部；`--bundle`/`--exe` 需要字节码，不能用 `--emit interface` |

`--bundle` 与 `--exe` 互不隐含：单独 `--bundle` 只额外保留 `app.tivb`，单独 `--exe` 只额外产出独立可执行程序，**不保留** `app.tivb`；需要同时得到 `app.tivb` 和独立可执行文件时，请显式同时传 `--bundle --exe`（与 `--clean` 同用时也一样）。上面第 4 步执行后，`.optive/build/` 同时包含两种产物，下面的运行示例都可直接执行。

构建成功后打印形如：

```text
Built <N> module(s), reused <M>; output <项目>/.optive/build
```

`tool_demo` 的 `src/` 有两个模块，首次构建通常是 `Built 2 module(s), reused 0`；再次构建会复用未变化模块（具体数字以实际输出为准）。`.optive/build/` 里的主要产物：

- `modules/` 与 `interfaces/`：模块字节码与规范化接口；
- `graph.json`：模块依赖图与接口摘要；
- `state.json`：本次构建的产物清单；
- `app.tivb`：使用 `--bundle` 时额外生成的 Bundle 容器（单独 `--exe` 不生成）；
- `app.exe`（Windows）/ `app`（Unix）：使用 `--exe` 时额外生成的自包含可执行程序。

运行 Bundle 与独立可执行：

```powershell
# Bundle 由 CLI 加载执行
./target/release/Optive.exe run tool_demo/.optive/build/app.tivb

# 独立可执行不依赖 Optive CLI
./tool_demo/.optive/build/app.exe
```

Linux / macOS 把最后一条换成 `./tool_demo/.optive/build/app`。三者的程序输出都应是 `Hello, Optive!`。

补充说明：

- `Optive run <app.tivb> [-- args...]` 可执行 Bundle；Bundle 里的入口仍通过 `std.os.args()[2:]` 读取脚本参数，`argv[1]` 是 `bundle:<包>:<模块>` 形式的入口标识；
- 独立可执行是把 Bundle 附加到 Runner 可执行文件上（默认用当前 CLI 作为 Runner），因此**不需要目标机器安装 Optive**；它和 `Optive run` 一样解析能力标志：`app.exe --sandbox` 会限制文件/网络/FFI，`app.exe -- --sandbox` 才把 `--sandbox` 作为脚本参数传入；`--quiet`、`--no-network`、`--no-ffi`、`--allow-path` 等同样生效；
- `--output` 只是把生成的可执行文件复制到指定位置，不会改变 `.optive/build/` 里的产物；
- 仓库自带一个最小独立可执行示例：[`examples/standalone_hello/`](../../../examples/standalone_hello/README.md)。在仓库根目录构建并运行：
  ```powershell
  ./target/release/Optive.exe build examples/standalone_hello --exe --clean
  ./examples/standalone_hello/.optive/build/app.exe
  ./examples/standalone_hello/.optive/build/app.exe Alice
  ```
  输出分别是 `Optive standalone demo: hello, world!` 与 `Optive standalone demo: hello, Alice!`。

### 第 5 步：LSP 与编辑器集成

`Optive lsp` 在 stdio 上提供语言服务器（JSON-RPC，`Content-Length` 分帧）。服务器支持：

- 增量文档同步与诊断（`textDocumentSync`、诊断发布）；
- 补全、悬停、跳转定义、查找引用、重命名；
- 文档符号与工作区符号；
- 语义高亮（semantic tokens）；
- code action（包括快速修复类建议）。

把它配置成所用编辑器的 LSP 服务器即可，命令为：

```powershell
./target/release/Optive.exe lsp
```

（编辑器通常需要绝对路径；例如 `D:/MyProjects/TestClone/Optive/target/release/Optive.exe` 的等价绝对路径，按你的实际位置填写。）

仓库**不包含**编辑器扩展源码，但提供了 TextMate 语法 [`tools/syntax/tive.tmLanguage.json`](../../../tools/syntax/tive.tmLanguage.json) 与 VS Code / Cursor 的临时高亮配置说明，见 [`tools/README.md`](../../../tools/README.md) 的“语法高亮”一节。不同编辑器配置 LSP 的字段名不同，按编辑器文档填写“命令 + 参数 `lsp` + stdio 传输 + `.tive` 文件类型”即可。

### 第 6 步：DAP 与 `Optive debug`

**交互式调试器**：

```powershell
./target/release/Optive.exe debug tool_demo
./target/release/Optive.exe debug tool_demo/src/greet.tive
```

无参数或传目录时调试项目入口，传 `.tive` 文件时调试该文件。调试器启动后停在入口（`(stop on entry)`），提示符为 `(dbg)`。输入 `help` 可看全部命令：

| 命令 | 作用 |
| --- | --- |
| `break` / `b [file:]N` | 设置或列出源码行断点；`b 12`、`b src/main.tive:12` |
| `break N if <expr>` | 条件断点：表达式为真时停下 |
| `break N log <expr>` | 日志断点：打印表达式并继续 |
| `break name` | 函数断点（精确名或后缀；`*sub` 为包含匹配） |
| `delete` / `d [file:]N` | 删除行/函数断点；不带参数清空全部 |
| `continue` / `c` | 继续运行 |
| `step` / `s`、`next` / `n` | 单步进入（源码行）、单步跳过 |
| `finish` / `out` | 运行到当前帧返回 |
| `stepi` / `si`、`disasm` | 单步一条字节码指令并显示反汇编 / 显示当前 PC 附近反汇编 |
| `bt` / `backtrace`、`frame [N]` | 调用栈、选择显示帧 |
| `p` / `print` / `eval <expr>` | 在暂停点求值 |
| `locals`、`globals` | 列出局部/全局变量 |
| `set name = expr` | 修改变量（支持 `a.b`、`a[i]` 深路径） |
| `fibers`、`fiber all\|main\|N` | 列出任务纤程并选择断点/单步关注范围（默认关注全部） |
| `list` / `l [N]` | 显示当前源码行附近 N 行（默认 3） |
| `quit` / `q` | 退出调试器 |

一次典型的调试流程（以下为操作示意，具体行号与显示以你的文件为准）：

```text
$ ./target/release/Optive.exe debug tool_demo
Optive debugger — type `help` for commands
(stop on entry)
(dbg) break greeting
Function breakpoint on greeting
(dbg) continue
...
(dbg) locals
(dbg) p name
(dbg) next
(dbg) continue
[program finished] Hello, Optive!
```

调试并发程序时，先 `break` 到可疑函数，运行到断点后用 `fibers` 看有哪些任务、用 `fiber N` 把单步范围切到某个任务，再用 `bt`/`locals` 查看该任务的栈与局部变量。`Optive debug` 同样接受 `--sandbox`、`--no-network` 等能力标志与项目依赖上下文。

**DAP 适配器**（供编辑器图形化调试）：

```powershell
./target/release/Optive.exe dap
```

`Optive dap` 在 stdio 上说 DAP 协议，支持的请求包括 `initialize`、`launch`、`setBreakpoints`（条件断点、函数断点、日志断点）、`setExceptionBreakpoints`、`configurationDone`、`threads`、`stackTrace`、`scopes`、`variables`、`evaluate`、`continue`、`next`、`stepIn`、`stepOut`、`disconnect`/`terminate`。异常断点过滤器有 `uncaught`（默认开启）与 `raised`（默认关闭）。

Optive 侧的 `launch` 参数（见 [`src/dap/mod.rs`](../../../src/dap/mod.rs)）：

| 参数 | 说明 |
| --- | --- |
| `program` | **必填**，要调试的 `.tive` 文件路径（通常是项目入口） |
| `cwd` | 可选，启动前切换的工作目录（通常设为项目根） |
| `evaluateInstructionBudget` | 可选，单次 `evaluate` 的指令预算（正整数） |
| `caps` | 可选，能力标志数组，例如 `["--sandbox"]` |
| `projectRoot` | 可选，显式指定项目根；用于加载依赖与能力注入 |

`launch` 成功后，服务器会发出 `stopped` 事件（`reason` 为 `entry`）先停在入口；若程序已经执行完则直接发 `terminated`。客户端随后通过 `continue`/`next`/`stepIn`/`stepOut` 推进。

编辑器侧如何声明“这是一个 Optive DAP 服务器”由编辑器决定（本仓库不附带编辑器扩展）；把调试适配器命令设为 `Optive dap`（stdio），并在 launch 配置里填上面的字段即可。例如一个启动配置的 Optive 侧字段可以是：

```json
{
  "program": "${workspaceFolder}/tool_demo/src/main.tive",
  "cwd": "${workspaceFolder}/tool_demo"
}
```

### 第 7 步：产物、清理与忽略规则

| 文件 / 目录 | 含义 | 是否提交 |
| --- | --- | --- |
| `Optive.toml` | 项目意图：包名、入口、依赖、Python 路径等 | 是 |
| `Optive.lock` | 可复现的依赖图；`run` 严格校验它与清单一致 | 应用项目通常提交；无依赖示例可不保留 |
| `Optive.cache` | 本机 tip / 解析提示缓存 | 否 |
| `.optive/` | 构建产物（`.optive/build/`）、字节码缓存（`.optive/bc/`）、覆盖率报告（`.optive/cover.json`）等 | 否 |
| `deps/` | 仅在使用本地依赖调试（`OPTIVE_USE_LOCAL_DEPS=1`）时出现 | 否 |
| `*.tivc` | 序列化字节码缓存 | 否 |
| `*.tivi` | 规范化模块接口 | 否 |
| `*.tivb` | Bundle 容器 | 按发布需要（作为发布产物时可上传，不必进源码仓库） |
| 独立可执行 `app` / `app.exe`（`.optive/build/` 内） | 自包含程序 | 按发布需要；`.optive/` 整体默认忽略 |
| `target/`（仓库根） | Cargo 构建目录 | 否 |

`Optive new` 生成的 `.gitignore` 是：

```gitignore
Optive.cache
/deps/
.optive/
```

仓库根的 [`.gitignore`](../../../.gitignore) 另外忽略了 `target/`、`__pycache__/`、`examples/**/Optive.lock` 与 `examples/**/benchmark_results/`。如果你把可执行文件 `--output` 到 `dist/`，是否提交由你决定。

清理方式：

```powershell
# 只清理项目构建产物（保留源码与缓存）
Remove-Item -Recurse -Force tool_demo/.optive

# 连同本机解析缓存一起清理
Remove-Item -Force tool_demo/Optive.cache

# 让 build 自己先清空 .optive/build 再重建
./target/release/Optive.exe build tool_demo --clean

# 清理全局 pack 存储里的孤儿项（先预览）
./target/release/Optive.exe cache gc --dry-run
./target/release/Optive.exe cache gc

# 演示结束后删除整个演示项目
Remove-Item -Recurse -Force tool_demo
```

注意：`Optive build --clean` 只删除 `.optive/build`，不会删除整个 `.optive/`；需要彻底重置时手动删除 `.optive/` 与 `Optive.cache`。旧缓存或旧产物在版本升级后如有异常，直接清掉重新生成即可（0.x 阶段允许破坏性变化，缓存与 Bundle 内部版本固定为 `1`）。

**退出码约定**：命令成功为 `0`；脚本运行错误或命令失败为 `1`；参数用法错误为 `2`。

## 预期输出

按第 4 步依次执行（已先把三个 `.tive` 文件保存好）：

```powershell
./target/release/Optive.exe fmt tool_demo
```

stdout 形如：

```text
formatted 3 file(s); <M> changed
```

随后 `fmt tool_demo --check` 无输出、退出码 0。`check tool_demo` 的 stdout 为每个干净文件打印一行 `ok <文件绝对路径>`，例如：

```text
ok D:/MyProjects/TestClone/Optive/tool_demo/src/greet.tive
ok D:/MyProjects/TestClone/Optive/tool_demo/src/main.tive
ok D:/MyProjects/TestClone/Optive/tool_demo/tests/greet_test.tive
```

stderr 汇总为 `checked 3 file(s): 0 error(s), 0 warning(s)`（干净项目的 `check --json` 输出空数组 `[]`）。`test tool_demo` 的测试结果为：

```text
test tests/greet_test.tive ... ok

test result: ok. 1 passed; 0 failed; 1 total
```

`run tool_demo`、`run tool_demo/.optive/build/app.tivb` 与直接运行独立可执行的程序输出均为：

```text
Hello, Optive!
```

`build tool_demo --exe --clean` 成功时打印（模块数与路径以实际为准）：

```text
Built 2 module(s), reused 0; output <你的绝对路径>/tool_demo/.optive/build
```

并生成 `tool_demo/.optive/build/app.exe`（Linux / macOS 为 `app`）；该命令不会保留 `app.tivb`，需要 Bundle 时另加 `--bundle` 或使用 `--bundle --exe`。

## 常见坑

| 现象 | 原因 | 处理 |
| --- | --- | --- |
| `Optive init` 报目录非空或已初始化 | `init` 只接受没有 `Optive.toml` 的空目录 | 换空目录，或直接手工创建 `Optive.toml` |
| `run` 报 `[package].version is not supported` | 清单里写了已废除的 `[package].version` 字段 | 删除 `version` 行；包版本只由 git tag 定义，发布用 `Optive publish <version>` |
| `Optive run` 报锁文件与清单不一致 | 改了 `Optive.toml` 的依赖但没有更新锁文件 | 运行 `Optive update`，或 `Optive add/remove` 让工具同步锁文件；`Optive up` 会先更新再运行 |
| 新依赖没有生效 | `Optive run` 以 `Optive.lock` 为准，不会静默追新 | 更新锁文件后再运行；复现构建时不要跟随 tip |
| `fmt --check` 失败但没看到原因 | 原因（`would reformat <file>`）在 stderr | 看 stderr，或直接运行 `Optive fmt <path>` 写回 |
| `check` 有警告导致 CI 失败 | 使用了 `--deny-warnings` | 修复警告（如删除未使用导入、补齐 `match` 分支），或去掉该标志 |
| 没写测试文件，`Optive test` 说 `no tests found` | 测试只从 `tests/**/*.tive` 发现 | 把测试放到项目的 `tests/` 下；每个文件是一个测试 |
| 测试里相对路径读文件失败 | `Optive test` 会把工作目录切到项目根 | 按项目根写路径，或用 `std.test.tmp_dir()` / 绝对路径 |
| `--output` 或 `--target` 报错 | 它们只对独立可执行构建有意义 | 与 `--exe` 一起用 |
| `build --exe` 后找不到 `app.tivb` | 单独 `--exe` 只额外产出独立可执行文件，不保留 Bundle | 需要两者时使用 `build --bundle --exe` |
| `--bundle --emit interface` 报错 | Bundle 需要字节码 | 用 `--emit all` 或 `--emit bytecode`，或不指定 `--emit` |
| `build --target` 失败 | 目标工具链/linker 未安装，或跨平台 Runner 构建找不到仓库清单 | 先安装目标工具链；必要时设置 `OPTIVE_RUNNER_MANIFEST_DIR` 指向 Optive 源码根 |
| `build` 报 `uncacheable program shape: generic functions are not supported` | 当前 0.2.0 的字节码构建器不支持包含泛型函数的模块（`src/compiler/bc_cache.rs`） | 练习构建时使用不含泛型的项目（如本章的 `tool_demo`），或先把泛型函数改写成普通函数；`run`/`check`/`test` 不受此限制 |
| 独立可执行的脚本收不到 `--sandbox` 等参数 | 这些是解释器能力标志；传给脚本需要 `--` | 写 `app.exe -- --sandbox`；想启用沙箱则写 `app.exe --sandbox` |
| 删除 `.optive/` 后仍占空间 | 还有 `Optive.cache`、全局 `OPTIVE_HOME` 的 pack 存储与 `deps/` | 分别清理；全局孤儿用 `Optive cache gc` |
| 调试器里 `p` 找不到变量 | 当前帧或当前关注纤程不对 | 用 `bt`/`frame` 选帧，`fibers`/`fiber N` 切换任务，`locals` 确认变量名 |

## 检查点或练习

1. **从零走一遍**：删除 `tool_demo` 后重新执行 `Optive new tool_demo`，把 `src/main.tive` 改成第 4 步的版本，再依次运行 `fmt`、`check`、`test`、`build --bundle`、`build --exe --clean`、`build --bundle --exe`，确认每一关的输出与“预期输出”一致，并确认最后一步同时保留 `app.tivb` 与独立可执行文件。
2. **触发并修复一个检查警告**：在 `tool_demo/src/main.tive` 顶部临时加一行 `import std.math.{ sin }`（不使用 `sin`），运行 `Optive check tool_demo --deny-warnings`，观察 `W1001` 与退出码 1；删除该行后恢复为 0。
3. **使用 `--filter` 与 `--jobs`**：再添加一个 `tool_demo/tests/extra_test.tive`，分别运行 `Optive test tool_demo --filter greet` 与 `Optive test tool_demo --jobs 2`，比较测试数量。
4. **用调试器查看参数**：对 `tool_demo/src/greet.tive` 设置 `break greeting`，用 `continue` 停在函数入口，执行 `p name`，确认输出 `Optive`。
5. **输出到 `dist/`**：执行 `./target/release/Optive.exe build tool_demo --exe --output dist/tool_demo.exe`（Linux / macOS 用 `dist/tool_demo`），直接运行 `./dist/tool_demo.exe`，验证它不依赖 `.optive/build/` 也能打印 `Hello, Optive!`。
6. **清理演练**：删除 `tool_demo/.optive` 与 `tool_demo/Optive.cache` 后重新 `Optive run tool_demo`，确认项目能重新生成产物并正常运行。

## 延伸阅读

- [命令行手册](../cli.md)：全部子命令、能力标志、环境变量与产物说明；
- [安全与能力边界](../security.md)：沙箱、依赖权限、索引信任策略与不可信代码注意事项；
- [上手教程](../tutorial.md)：更短的命令流程；
- [独立可执行示例说明](../../../examples/standalone_hello/README.md) 与 [示例源码](../../../examples/standalone_hello/src/main.tive)；
- [工具说明](../../../tools/README.md)：语法高亮与维护者工具；
- 源码与测试：[new_project.rs](../../../src/cli/new_project.rs)、[manifest.rs](../../../src/cli/manifest.rs)、[build_cmd.rs](../../../src/cli/build_cmd.rs)、[test_cmd.rs](../../../src/cli/test_cmd.rs)、[check.rs](../../../src/cli/check.rs)、[fmt_cmd.rs](../../../src/cli/fmt_cmd.rs)、[debug_cmd.rs](../../../src/cli/debug_cmd.rs)、[dap/mod.rs](../../../src/dap/mod.rs)、[lsp/mod.rs](../../../src/lsp/mod.rs)、[cli_run.rs](../../../tests/cli_run.rs)；
- [测试指南](../../dev/testing.md)：更多测试环境变量与回归组；
- 下一章：[04 并发](04-concurrency.md)；需要 Python 互操作时看 [05 Python 互操作](05-python-interop.md)。
