# 02 · 扩展标准库与全局内建

## 本章目标

以仓库现有的 `std.text`、`src/stdlib/mod.rs`、`src/runtime/builtins.rs`、`src/api_registry.rs` 与 `tests/api_registry.rs` 为参照，走完新增一个**标准库函数**或一个**全局内建**的完整步骤：

1. 在正确的模块里实现函数并注册导出/全局；
2. 在 `api_registry` 中补齐导出名、签名与必要的参数范围；
3. 让 LSP 补全、悬停、签名帮助与 `Optive check` 的静态 arity 检查自动生效；
4. 为有副作用或宿主访问的函数加上能力检查；
5. 重新生成 API 签名表；
6. 用现有测试锁住运行时行为、registry 双向一致性与错误路径。

> **教学示例声明**：本章为了演示“新增”的每一步，使用 `std.text.ascii_upper(s)` 与全局内建 `sum_values(xs)` 两个**当前仓库不存在**的名字。它们只出现在本章的示例代码块中，不是现有 API，也不应被写进提交说明或用户文档。阅读时请对照旁边给出的真实模块代码。

## 前置知识

- 读过 [01 · 代码地图](01-code-tour.md)，知道 `std` 是 VM 启动时由 `module::install_std` 注册的内置模块，导出值是 `Value`（函数通常是 `Value::Builtin`）。
- 会读 `tests/api_registry.rs` 与 `tests/vm_stdlib_coverage.rs` 这类集成测试。
- 了解 Optive 能力模型的基本概念：默认本地脚本能力完整，`--sandbox`/`--no-network` 等会收紧 `Capabilities`。细节见[安全与能力边界](../../user/security.md)。

## 分步操作

### 第 0 步：先认清“三条路”与它们的分工

Optive 的“内建 API”不是只写在 Rust 里就结束了，至少有四个消费者读取同一份元数据：

| 消费者 | 读取什么 | 位置 |
| --- | --- | --- |
| 运行时 | `stdlib::build_std_module()` 返回的模块导出；`builtins::install_globals` 写入的 `vm.globals` | `src/stdlib/`、`src/runtime/builtins.rs` |
| 静态语义 / `Optive check` | `api_registry::BUILTINS`、`STD_MODULES`、`STD_EXPORTS`、`STD_SIGS`、`STD_ARITY`、`BUILTIN_KEYWORDS` | `src/semantic/names.rs`、`src/api_registry.rs` |
| LSP | `BUILTINS`、`STD_MODULES`、`STD_EXPORTS`、`std_export_doc` / `std_export_sig`、`HANDLE_MEMBERS` | `src/lsp/mod.rs`、`src/lsp/symbols.rs` |
| API 签名表生成器 | `reference_markdown()`，即上面的表 | `src/bin/api-reference.rs`、`docs/dev/api-signatures.md` |

`tests/api_registry.rs` 用**双向集合比较**保证运行时与 registry 不漂移：

- `runtime_std_exports_and_registry_are_bidirectionally_equal`：遍历 `stdlib::build_std_module()` 的 `children` 与各模块 `export_names()`，和 `STD_MODULES` / `STD_EXPORTS` 对比；多一个或少一个都会失败。
- `public_runtime_globals_and_registry_are_bidirectionally_equal`：遍历 `Vm::new()` 的公开全局（过滤 `__` 开头、保留 `Builtin`/`Bool`/`None`/`Module` 与 `type`），与 `BUILTINS` 对比。
- `registry_entries_are_visible_to_lsp_completion` 与 `every_registry_export_has_lsp_signature_metadata`：检查补全可见性与签名元数据。
- `structured_signatures_match_runtime_argument_contracts`：只抽样校验了 `sqrt`/`pow`/`clamp` 的静态 arity 与运行时行为；**新函数需要你自己补 arity 测试**。

因此，新增 API 的本质是“同时改运行时与 registry，并让测试与生成器同步”。下面分别走标准库函数和全局内建两条路。

### 第 1 步（路线 A）：在现有标准库模块中新增函数

以教学示例 `std.text.ascii_upper(s)` 为例。先确认名字没有被占用：

```powershell
rg -n '"ascii_upper"' src tests docs
# 如果没有输出，说明仓库当前不存在同名导出/文档引用
```

真实模块 `src/stdlib/text.rs` 的结构是：

```rust
// 真实代码节选：src/stdlib/text.rs
pub(super) fn build_text_module() -> Shared<ModuleObject> {
    let entries: &[(&str, Value)] = &[
        // 类型 / 构造
        ("Text", Value::type_ref("text")),
        ("Bytes", Value::type_ref("bytes")),
        ("Builder", builtin(text_builder_new)),
        // 基础 API（原 std.text）
        ("upper", builtin(text_upper)),
        // ...
    ];
    submodule("text", entries)
}

fn text_upper(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    Ok(Value::Text(expect_text("upper", args, 0)?.to_uppercase()))
}
```

新增纯函数只需要两步：

1. 在 `build_text_module` 的 `entries` 中加入导出条目；
2. 实现同签名的 `fn(&mut Vm, &[Value]) -> Result<Value>`，用 `src/stdlib/mod.rs` 的 `expect_arity` / `expect_text` 做参数校验。

下面的代码是**教学示例**（假设新增 `ascii_upper`，它不是仓库现有 API）：

```rust
// 教学示例：src/stdlib/text.rs 中新增的条目与实现
("ascii_upper", builtin(text_ascii_upper)),

fn text_ascii_upper(_vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("ascii_upper", args, 1)?;
    let s = expect_text("ascii_upper", args, 0)?;
    Ok(Value::Text(s.to_ascii_uppercase()))
}
```

这里的辅助函数都来自 `src/stdlib/mod.rs`：

- `builtin(f)` 生成 `Value::builtin_fn("<anon>", f)`；`exports()` / `submodule()` 在把条目放入模块表时，会用导出键名重新命名 `Builtin`，所以运行期错误/调试里的名字是 `ascii_upper` 而不是 `<anon>`。
- `expect_arity(name, args, n)` 在数量不对时返回 `RuntimeError::type_err("{name} requires {n} argument(s)")`。
- `expect_text(name, args, idx)` / `expect_int` / `expect_num_value` / `expect_bytes` / `expect_dict` 等负责类型校验并返回 `RuntimeError::type_err`；如果参数个数可变，请像 `text_split`、`strip_with` 那样先自行检查范围再取参数。
- 需要闭包状态时（例如 `text_builder_new` 用 `Shared<String>` 保存缓冲），返回 `Value::builtin("append", move |_vm, call_args| { ... })`；闭包必须满足 `Send + Sync + 'static`。

### 第 2 步（路线 A 补充）：新增一个完整的 `std` 子模块

如果函数属于一个全新的子模块（假设叫 `demo`），需要：

1. 新建 `src/stdlib/demo.rs`，提供 `pub(super) fn build_demo_module() -> Shared<ModuleObject>`，内部用 `submodule("demo", entries)`；
2. 在 `src/stdlib/mod.rs` 顶部声明 `mod demo;`；
3. 在 `build_std_module()` 中构造子模块并插入 `std_children`，例如 `std_children.insert("demo".into(), demo::build_demo_module());`；
4. 在 `src/api_registry.rs` 的 `STD_MODULES` 中加入 `"demo"`，在 `STD_EXPORTS` 中加入 `("demo", "ascii_upper")` 等导出，并补 `STD_SIGS`；
5. 运行 `tests/api_registry.rs`，它会检查 `build_std_module()` 的 `children` 与 `STD_MODULES` 是否双向一致。

注意 `src/stdlib/mod.rs` 的 `mod` 声明是私有的，但 `pub mod stdlib` 与 `pub fn build_std_module` 已经由 `src/lib.rs` 暴露；无需为了新增子模块去改 `src/lib.rs` 的导出表。`src/runtime/module.rs::install_std` 只负责把 `build_std_module()` 的结果注册为内置模块 `std` 并插入 `vm.globals`，同时安装内嵌的 `std.macros`。

### 第 3 步：理解分派与注册链路

标准库函数的调用链是：

```text
tive: std.text.upper("x") / import std.text.{ upper }
  → 编译：FindMod(["std","text"]) + GetAttr("upper")，或导入后直接加载绑定
  → VM: module::find_module_segments(self, &["std","text"]) 取到 Value::Module
  → StepAction::Call → Vm::call_value_ex → Value::Builtin(b) → b.call_with_keywords(...)
  → stdlib::text::text_upper(&mut vm, args)
```

相关实现位置：

- `src/stdlib/mod.rs::build_std_module`：创建 `std` 根模块（导出 `concat`）并填充 `children`；各子模块由各自的 `build_*_module` 构造。
- `src/stdlib/mod.rs::submodule(name, entries)` 与 `exports(entries)`：把 `(name, Value)` 列表变成 `ModuleObject.exports`，并在 `Value::Builtin` 为 `<anon>` 时重命名为导出名。
- `src/runtime/module.rs::install_std`：`build_std_module()` → `vm.register_builtin_module("std", ...)` + `vm.globals.insert("std", Value::Module(...))`；随后加载内嵌 `src/stdlib/macros.tive` 挂到 `std.macros`。
- `src/runtime/vm.rs::begin_module_init`：模块初始化时重新安装全局内建，并把所有 `builtin_modules` 根（含 `std`）重新插入新的 `globals` 表，保证模块内部也能使用 `std.text.*`。
- `src/runtime/vm.rs::call_value_ex`：`Value::Builtin` 分支调用 `BuiltinObject::call_with_keywords`；没有关键字处理器的内建在收到关键字参数时会报错。
- 如果函数需要关键字参数，用 `Value::builtin_with_keywords("name", positional_fn, keyword_fn)` 构造（参考 `builtins.rs` 中 `print` 的注册）；纯位置函数用 `builtin(f)` 即可。

### 第 4 步：让 `api_registry`、LSP 与静态检查认识它

`src/api_registry.rs` 是公开 API 元数据的单一来源。对于上面的 `std.text.ascii_upper` 教学示例，需要添加以下条目（**教学示例**，不是仓库现有内容）：

```rust
// 教学示例：src/api_registry.rs
pub const STD_EXPORTS: &[(&str, &str)] = &[
    // ...
    ("text", "ascii_upper"),
];

pub const STD_SIGS: &[(&str, &str, &str)] = &[
    // ...
    ("text", "ascii_upper", "std.text.ascii_upper(s) -> text"),
];
```

各张表的作用与填写规则：

| 表 | 是否必须 | 说明 |
| --- | --- | --- |
| `STD_EXPORTS` | 必须 | `(module, export)` 二元组。`module == ""` 表示 `std` 根导出（例如 `("", "concat")`）。它同时决定 LSP 补全项与运行时双向一致性测试的期望集合。 |
| `STD_SIGS` | 强烈建议 | `(module, export, label)`。`std_signature(module, name)` 先查这里；没有条目时会退化为 `std.<module>.<name>(...)`（`Signature::dynamic = true`，静态 arity 检查被跳过，补全/悬停只显示泛化签名）。仓库中的真实例子：`std.test.assert_eq` 目前只在 `STD_EXPORTS` 中，没有 `STD_SIGS`/`STD_ARITY`，所以静态 arity 不生效，`Optive check` 可通过而运行期由 `test_assert_eq` 的 `expect_arity` 拦截。 |
| `STD_ARITY` | 按需 | 当展示签名无法准确表达位置参数范围时使用，`(module, export, min, max)`，`max = None` 表示无上限。真实例子：`text.split` 的签名是 `std.text.split(s, sep)`，但实际接受 1 到 3 个位置参数，因此 `STD_ARITY` 中有 `("text", "split", 1, Some(3))`。 |
| `BUILTIN_KEYWORDS` | 全局内建按需 | `(builtin, keyword, required_type)`；例如 `("print", "end", "text")`。静态检查会据此校验关键字名与类型。 |
| `HANDLE_MEMBERS` | 仅句柄方法 | 描述 `HttpServer`/`SqliteDb` 等宿主句柄的方法签名；普通 `std.*` 导出不需要。 |

`std_signature` 返回的 `Signature` 会被 `std_arity` 转成 `(min, max)`；`Signature::parse` 把 `*`/`...` 视为可变参数、把 `[x]`、`x?`、`x = 默认值` 视为可选、把 `*` 之后的参数视为 keyword-only。写签名时请使用这套记号，例如：

```text
std.text.split(s, sep)          # 再配 STD_ARITY 表达 1..3
std.math.min(value, *values)    # 真实的 variadic 写法：1 个或多个
print(*values, end: text = "\n")
```

`Signature::parse` 对 `...` 或没有括号的标签会把 `dynamic` 置为 `true`，此时 `arity()` 返回 `None`，静态检查不会报参数个数；所以不要用 `...` 偷懒覆盖一个固定 arity 的函数。

这些元数据会自动流向：

- **LSP 补全**：`src/lsp/mod.rs::completion_in` 在 `std.` 后列出 `STD_MODULES` 与 `STD_EXPORTS` 的根导出，在 `std.<module>.` 后列出对应导出；`tests/api_registry.rs::registry_entries_are_visible_to_lsp_completion` 会逐个检查。
- **LSP 悬停与签名帮助**：`hover_in` 用 `std_export_doc`（内部取 `std_export_sig`），`resolve_signature` 用 `std_export_sig`；没有 `STD_SIGS` 时会显示 `std.<module>.<name>(...)`。
- **静态 arity 检查**：`src/semantic/names.rs::check_call_signature` 通过 `std_arity(m, e)` 取范围并调用 `emit_arity`；`tests/lsp.rs::diagnostics_use_registry_arity` 是参考用例。
- **语义中的名字解析**：`names.rs` 的 `known_std_export` / `known_std_module` / `split_std_spec` 都来自 registry；未登记的导出在 `check`/LSP 中会报 `unknown export`（见 `tests/lsp.rs::diagnostics_unknown_std_export`）。

> 运行时 `help(x)` 在 `src/runtime/builtins.rs::builtin_help` 里只是打印参数值，**不读取** `api_registry`；文档展示由 LSP/`api-signatures.md` 负责。不要以为改了 registry 就会改变 `help()` 的输出。

### 第 5 步：为需要宿主访问的函数加能力检查与阻塞 I/O 包装

纯计算函数（如教学示例 `ascii_upper`）不需要能力检查。若新函数会访问网络、文件、环境变量、子进程或 FFI，必须在真正操作前检查 `vm.caps`，并复用标准库现有的阻塞 I/O 模式。真实代码参考 `src/stdlib/io.rs` 与 `src/stdlib/os.rs`：

```rust
// 真实代码节选：src/stdlib/io.rs
pub(super) fn io_read_file(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    expect_arity("read_file", args, 1)?;
    let path = expect_text("read_file", args, 0)?;
    let caps = vm.caps.clone();
    let Some(content) = vm.run_blocking(move || caps.read_to_string("read_file", path))? else {
        return Ok(Value::None);
    };
    Ok(Value::Text(content))
}
```

```rust
// 真实代码节选：src/stdlib/os.rs
vm.caps.check_env_read("getenv")?;
vm.caps.check_env("setenv")?;
vm.caps.check_env("chdir")?;
vm.caps.resolve_fs_path("chdir", std::path::Path::new(&p), crate::caps::FsAccess::Read)?;
```

能力检查点（均在 `src/runtime/caps.rs`）：

| 操作 | 检查/执行入口 | 典型报错关键字 |
| --- | --- | --- |
| 网络（`std.http` / `std.net`） | `vm.caps.check_network(op)` | `network access disabled` |
| 环境变量读取/修改、`chdir` | `vm.caps.check_env_read(op)` / `check_env(op)` | `environment ... disabled` |
| 子进程 | `vm.caps.check_process(op)` | `process spawn disabled` |
| FFI | `vm.caps.check_ffi(op)` | `native FFI disabled` |
| 文件读取 | `vm.caps.read_to_string(op, path)`、`caps.read(op, path)`、`caps.open_read(...)`、`caps.resolve_fs_path(...)` | `outside sandbox` 等 |
| 文件写入/删除/目录操作 | `vm.caps.write(...)`、`vm.caps.append(...)` 等（以 `caps.rs` 实际方法为准） | 由 `caps.rs` 构造 |

阻塞 I/O 的约定（`src/runtime/vm.rs::run_blocking` 的注释）：

- `run_blocking(job)` 把 `job` 提交到 I/O 线程池，`job` 只能持有原生数据（`String`、`PathBuf`、`Capabilities` 克隆等），**不能捕获 VM 状态或 GC 管理的 `Value`**；
- 返回 `Ok(None)` 表示当前任务已挂起、调用会在恢复后以原参数重试；此时内建必须立即 `return Ok(Value::None)`，不要继续执行后续逻辑；
- 需要 HTTP 专用队列时用 `run_http_blocking`，需要串行队列时用 `run_serial_blocking`（见 `src/stdlib/http_client.rs`、`src/stdlib/sqlite.rs` 等模块）。

新增敏感函数后，在 `tests/vm_sandbox.rs` 或 `tests/blocking_io.rs` 加测试：用 `common::run_with_caps(source, caps)` 在受限能力下断言失败，用 `common::assert_caps_err(source, caps, "关键字")` 锁住报错；阻塞 I/O 不要阻塞其它任务的测试可参考 `tests/blocking_io.rs` 的写法（它使用独立线程和进度信号，而不是把整个测试进程的环境变量改掉）。

### 第 6 步：路线 B —— 新增全局内建

全局内建的注册在 `src/runtime/builtins.rs::install_globals`。真实代码结构如下：

```rust
// 真实代码节选：src/runtime/builtins.rs
pub fn install_globals(vm: &mut Vm) {
    vm.globals.insert("true".into(), Value::Bool(true));
    vm.globals.insert("false".into(), Value::Bool(false));
    vm.globals.insert("none".into(), Value::None);
    type GlobalBuiltin = fn(&mut Vm, &[Value]) -> Result<Value>;
    let builtins: Vec<(&str, GlobalBuiltin)> = vec![
        ("len", builtin_len),
        ("str", builtin_str),
        // ...
    ];
    for (name, f) in builtins {
        vm.globals.insert(name.into(), Value::builtin_fn(name, f));
    }
    vm.globals.insert(
        "print".into(),
        Value::builtin_with_keywords("print", builtin_print, builtin_print_keywords),
    );
}
```

以教学示例 `sum_values(xs)`（返回列表/可迭代对象中数值元素之和，**当前仓库不存在**）为例，步骤是：

1. 在 `builtins` 的 `vec!` 中加入 `("sum_values", builtin_sum_values)`；
2. 实现 `fn builtin_sum_values(vm: &mut Vm, args: &[Value]) -> Result<Value>`，用 `RuntimeError::type_err` / `value_err` 等构造明确错误；需要遍历值时复用 `vm.to_iterator_shared` / `advance_iterator` 或 `std::iter` 相关辅助，而不是自行猜测类型；
3. 在 `src/api_registry.rs::BUILTINS` 中加入 `("sum_values", "sum_values(xs)")`；
4. 如果支持关键字参数，额外在 `BUILTIN_KEYWORDS` 中登记每个关键字与所需类型，并在 `builtins.rs` 用 `Value::builtin_with_keywords` 注册。

为什么第 3 步不能省：`tests/api_registry.rs::public_runtime_globals_and_registry_are_bidirectionally_equal` 会把 `Vm::new().globals` 里所有不以 `__` 开头的 `Builtin`/`Bool`/`None`/`Module` 与 `BUILTINS` 比较。只加运行时会导致 “runtime globals missing from registry”；只加 registry 会导致 “registry globals missing from runtime”。以 `__` 开头的内部辅助内建（如 `__make_closure__`、`__try_failed__`）会被测试过滤掉，**不要**为了绕开测试而给公开内建起 `__` 名字。

安装时机：

- `Vm::new` / `Vm::with_workers*` 在构造时调用 `builtins::install_globals(&mut vm)`；
- `Vm::load_program` 末尾会调用 `type_registry::install_core_types(self)`，但不会重装全局内建（内建在 `Vm::new` 已装入 `vm.globals`）；
- `Vm::begin_module_init` 在初始化用户模块时调用 `builtins::install_globals(self)` 并重挂内置模块根，所以模块内部也能看到新全局内建。

全局内建与标准库导出在静态检查中的区别：`names.rs::global_names()` 直接把 `BUILTINS` 的名字放进初始作用域，因此全局内建的 arity 来自 `builtin_arity(name)`，它解析的是 `BUILTINS` 里的签名字符串；`std.*` 导出则走 `std_arity`。若新全局内建只是类型或常量（如 `type`），它可能属于 `type_registry` 的全局类型而不是 `builtins.rs`，不要混用这两套机制。

### 第 7 步：重新生成 API 签名表

`docs/dev/api-signatures.md` 是生成文件，不要手改。修改 registry 后运行：

```powershell
cargo run --locked --bin api-reference
cargo run --locked --bin api-reference -- --check
```

`src/bin/api-reference.rs` 的 `main` 读取 `optive::api_registry::reference_markdown()`：

- 不带参数：写入默认路径 `docs/dev/api-signatures.md`；
- `--check`：与已提交文件逐字比较，不一致返回错误（CI 的 lint job 会运行它）；
- `--stdout`：打印到标准输出；
- `--output PATH`：写到指定路径。

`reference_markdown()` 收集三类行：`BUILTINS` 中含 `(` 的条目、`STD_EXPORTS` 经 `std_signature` 解析的条目、`HANDLE_MEMBERS` 中的方法；按签名字符串排序后输出 `| Signature | Positional arguments | Return |` 表格。参数范围来自 `Signature::arity()`（会考虑 `STD_ARITY` 覆盖）。因此签名写错不仅影响文档，也会影响静态 arity 与 LSP 显示。

### 第 8 步：测试清单

按改动类型选择并补充测试：

| 目标 | 建议位置 | 断言什么 |
| --- | --- | --- |
| 函数行为 | `tests/vm_stdlib_coverage.rs`（纯 `std.*` 示例）或 `tests/vm_stdlib_deep.rs` / `tests/vm_stdlib_ext.rs` | 用 `common::assert_text` / `assert_num` / `assert_bool` 断言正常结果；覆盖空输入、Unicode、边界值 |
| 错误路径 | 同上，参考 `assert_error_contains` 辅助 | 参数个数错误、类型错误、非法值（例如 `std.text.split("abc", "")` 的 `empty separator`） |
| 静态 arity 与 registry | `tests/api_registry.rs` | `runtime_std_exports_and_registry_are_bidirectionally_equal` 自动覆盖；对可变/固定 arity 再写一条类似 `structured_signatures_match_runtime_argument_contracts` 的断言 |
| LSP 可见性 | `tests/api_registry.rs`、`tests/lsp.rs` | 补全包含新导出/内建；悬停与签名帮助返回预期 label；`diagnostics_use_registry_arity` 风格的静态错误 |
| 能力检查 | `tests/vm_sandbox.rs`、`tests/blocking_io.rs` | `assert_caps_err` 锁住“禁用时在真正操作前失败”；全能力下可成功 |
| 关键字参数（若有） | `tests/vm_call_args.rs` 或新增到对应模块测试 | 正确关键字通过、未知关键字报错、类型不符报错 |

一个最小行为测试的教学写法（`tests/vm_stdlib_coverage.rs` 风格）：

```rust
// 教学示例：假设已新增 std.text.ascii_upper
#[test]
fn text_ascii_upper_basics() {
    assert_text(r#"std.text.ascii_upper("aBc")"#, "ABC");
    assert_error_contains(r#"std.text.ascii_upper(1)"#, "argument must be text");
}
```

（`assert_text` 与 `assert_error_contains` 的导入方式见 `tests/vm_stdlib_coverage.rs` 顶部；该文件已有本地的 `assert_error_contains` 辅助。）

完成后至少运行：

```powershell
cargo test --locked --test api_registry
cargo test --locked --test lsp
cargo test --locked --test vm_stdlib_coverage
cargo test --locked --test vm_sandbox
cargo run --locked --bin api-reference -- --check
```

若你新增了模块或改了 `tests/api_registry.rs` 依赖的运行时导出，`api_registry` 测试会最先告诉你哪里没有对齐。

## 如何验证

把本章改动的验证分成三层：

1. **运行时层**：`cargo test --locked --test vm_stdlib_coverage`（以及你实际添加测试的目标）通过；用 `cargo run --locked --bin Optive -- -c 'std.text.upper("x")'` 这类命令确认 CLI 路径也能调用。
2. **元数据层**：`cargo test --locked --test api_registry` 全绿，且 `cargo run --locked --bin api-reference -- --check` 无输出并成功退出。
3. **静态/LSP 层**：`cargo test --locked --test lsp`；手工可运行 `cargo run --locked --bin Optive -- check <file>`，确认正确调用不报错、错误 arity 在 `check` 阶段就报错。

若改动涉及能力或阻塞 I/O，再运行 `cargo test --locked --test vm_sandbox` 与 `cargo test --locked --test blocking_io`，并最终按[测试指南](../testing.md)与[贡献指南](../contributing.md)跑完整门禁。

## 常见坑

- **只改运行时，忘记 `api_registry`**：`api_registry` 测试会失败，LSP 补全与静态 arity 也不会认识新 API。
- **只加 `STD_EXPORTS`，不加 `STD_SIGS`**：测试仍可能通过（fallback 会生成 `std.x.y(...)`），但静态 arity 被跳过、补全/悬停只显示泛化签名，用户体感很差。
- **签名与运行时 arity 不一致**：`STD_SIGS` 写 `(s, sep)` 但实现允许 1–3 个参数时，要么补 `STD_ARITY`（参考 `text.split`），要么把签名写成能表达范围的记号；否则 `check` 会误报或漏报。
- **把 `std.text` 导出误当成 `text` 值的方法**：`"x".upper()` 这类方法分派走 `src/runtime/type_registry.rs` 的 `get_text_method` / `primitive_methods`，以及 LSP 的 `HANDLE_MEMBERS`，不是 `STD_EXPORTS` 自动带来的。要新增值方法，需要同时改方法分派与 `HANDLE_MEMBERS`，并考虑与 `std.text` 导出的行为一致性。
- **在 `run_blocking` 的闭包里捕获 `Value` 或 `&mut Vm`**：`job` 必须 `Send + 'static` 且只持有原生数据；`run_blocking` 返回 `Ok(None)` 时必须立即返回 `Ok(Value::None)`，让 VM 在恢复后重试调用。
- **错误消息缺少函数名或与静态检查不一致**：`expect_arity`/`expect_text` 的第一个参数是错误消息里的名字；测试常用 `assert_error_contains` 锁住关键字，写测试前先看同模块现有文案风格。
- **给公开内建加 `__` 前缀来绕过 registry 测试**：`__` 开头的是内部辅助；公开 API 应进入 `BUILTINS` 并接受双向一致性测试。
- **修改 `docs/dev/api-signatures.md` 的手写内容**：该文件由 `api-reference` 生成，CI 会用 `--check` 校验；只改 registry 再重新生成。

## 练习

1. 在纸上（不写代码）为 `std.text.ascii_upper(s)` 写出 `STD_EXPORTS`、`STD_SIGS` 与 `STD_ARITY` 条目；说明它是否需要 `STD_ARITY`。
2. 阅读 `src/stdlib/text.rs` 的 `text_split` 与 `src/api_registry.rs` 中 `("text", "split", ...)` 的三处登记，解释为什么 `STD_SIGS` 不能单独表达 `split` 的可变参数范围。
3. 假设要新增全局内建 `sum_values(xs)`，列出 `src/runtime/builtins.rs` 与 `src/api_registry.rs` 必须改动的具体位置，并写出至少三条测试断言（正常、空输入、类型错误）。
4. 找一个有宿主访问的真实标准库函数（例如 `std.os.getenv` 或 `std.net.listen`），指出它调用的 `vm.caps` 检查点与对应的沙箱测试；再说明如果忘记检查会发生什么。
5. 运行 `cargo run --locked --bin api-reference -- --stdout | Select-Object -First 20`（PowerShell），对照 `docs/dev/api-signatures.md` 的表格，找出一个使用 `dynamic` 或 `*` 范围的行，解释它的 `Signature::arity()` 结果。

## 延伸阅读

- [总体架构](../architecture.md)：`stdlib`、`api_registry`、`lsp` 的职责边界与扩展点。
- [测试指南](../testing.md)：API 参考生成、定向测试与完整门禁。
- [贡献指南](../contributing.md)：单一来源、错误与诊断、能力检查的约定。
- [API 签名表](../api-signatures.md)：生成结果与签名记号示例。
- [安全与能力边界](../../user/security.md)：`--sandbox`、依赖授权与能力模型。
- [03 · 调试与回归](03-debug-and-regression.md)：当新 API 的测试失败时如何定位。
- [01 · 代码地图](01-code-tour.md)：回到 `FindMod`/`Call`/`Value::Builtin` 的执行链路。
