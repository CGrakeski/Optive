# 01 · 代码地图：一段脚本的完整旅程

## 本章目标

拿一段仓库里真实存在、又能覆盖“导入 + 函数声明 + 函数调用 + 内建调用”的脚本，从源码一路追到 VM 执行，建立一张可复用的代码地图。读完后你应能回答：

- 一个 `.tive` 文件在哪些文件、哪些结构体/函数里依次被处理？
- `Optive check` 与 `Optive run` 走的静态分析是不是同一件事？
- 编译产物 `CompiledProgram` 里有什么，VM 装载时做了哪些校验与重置？
- 想验证 Lexer、Parser、语义、编译、VM 的某一步时，该跑哪个现有测试？

## 前置知识

- 会用 `cargo test --test <name>` 运行单个集成测试，知道 `-- --nocapture` 的用途。
- 知道 Rust 的模块路径与 `pub`/`pub(crate)` 可见性；读过一点 AST、字节码或栈式 VM 的概念即可，不要求事先了解 Optive 语法。
- 建议先浏览[总体架构](../architecture.md)和[测试指南](../testing.md)。

## 分步操作

### 第 0 步：准备被追踪的真实脚本

本教程使用 [`conformance/02-functions.tive`](../../../conformance/02-functions.tive)。它的完整内容是：

```tive
import std.test.{ assert_eq }
func add(a, b) { a + b }
assert_eq(add(2, 3), 5)
```

它很小，但已经包含五类值得观察的东西：`import` 成员导入标准库导出、`func` 声明、隐式返回最后一个表达式、函数调用、内建函数调用（`assert_eq` 最终是 `Value::Builtin`）。

先确认当前工具链能看到它。以下命令在仓库根目录执行（Windows 下把 `Optive` 换成 `target\debug\Optive.exe` 或加 `cargo run --locked --bin Optive --`）：

```powershell
# 静态检查：只解析 + 语义分析，不启动 VM 执行
cargo run --locked --bin Optive -- check conformance/02-functions.tive

# 直接运行：成功时没有输出（脚本返回值不打印），退出码为 0
cargo run --locked --bin Optive -- conformance/02-functions.tive

# 整组一致性样例（这个脚本也在其中）
cargo test --locked --test conformance conformance_fixtures_run
```

`Optive -c "<code>"` 会打印非 `none` 的返回值；普通脚本文件不会。这与后面的 `run_in_vm` 参数 `print_result` 对应（见 `src/cli/run_cmd.rs`）。

### 第 1 步：Lexer —— 源码变成带位置的 Token 流

入口在 `src/lib.rs`：

```rust
pub fn tokenize(source: &str) -> std::result::Result<Vec<Token>, LexError> {
    lexer::Lexer::new(source).tokenize()
}
```

核心实现在 `src/frontend/lexer.rs`：

- `Lexer::new` / `Lexer::new_at(source, line, column)` 构造词法器；`new_at` 用于 f-string 插值等片段，让行列从一开始就是绝对坐标。
- `Lexer::tokenize` 跳过空白与注释，循环调用内部 `next_token`，遇到无法识别的字符会返回 `LexError::Message { line, column, message }`，最后追加 `TokenKind::End`。
- 每个 token 的结构是 `src/frontend/token.rs` 里的 `Token { kind, value, line, column, fstring_interp_locs }`；关键字表 `KEYWORDS` 由词法器和编辑器服务共用。
- REPL 与语法高亮使用另一条不失败的路径 `tokenize_spans`，它返回 `(byte_start, byte_end, TokenKind)`，遇到错误截断。

对示例脚本，开头的 `import`、`func` 分别产生 `TokenKind::KwImport`、`TokenKind::KwFunc`，`std.test` 中的点号是 `TokenKind::Dot`，花括号是 `LBrace`/`RBrace`，标识符和数字是 `Identifier`/`NumLiteral`，语句之间是 `Newline`，注释是 `LineComment`/`BlockComment`。可以对照 `tests/lexer.rs` 的断言方式理解：

```rust
// 真实测试节选：tests/lexer.rs
assert_kinds!("func f()", KwFunc, Identifier, LParen, RParen);
```

其中 `common::kinds`（`tests/common/mod.rs`）会过滤掉 `End`、`Newline` 和注释，只保留有语义的 token 种类。

### 第 2 步：Parser → AST —— Token 流变成结构化语法树

入口同样在 `src/lib.rs`：

```rust
pub fn parse_program(source: &str) -> std::result::Result<ast::Program, ParseError> {
    parser::Parser::parse(source)
}
```

`src/frontend/parser.rs` 保留 `Parser` 与公共入口，声明/语句/表达式/模式解析分别在同名目录的 `declarations.rs`、`statements.rs`、`expressions.rs`、`patterns.rs` 中：

- `Parser::parse` 先调用 `Parser::lex`（内部使用 `Lexer::new_at`，把词法错误包装成 `ParseError`），再循环 `parse_stmt`，直到 `TokenKind::End`。语句之间必须由换行分隔，否则报 “unexpected token; statements must be separated by a newline”。
- 另有 `Parser::parse_tokens`（供 `std.tokens.parse` 与 bind 的 token 路径使用）、`Parser::parse_expr_from_source` / `parse_expr_at_source`（解析单个表达式，后者传入绝对起点以正确报告 f-string 内位置）。
- `parse_stmt` 给每条语句记录 `LocatedStmt { line, column, stmt }`，`parse_stmt_body` 按 `let`/`var`/`const`/`func`/`import` 等分派到各自的解析函数（例如 `parse_func_decl`、`parse_import`）；`parse_import` 同时解析模块导入（`import std.math`、`import std.math as m`、`import "file.tive"`）与 `.{ ... }` 成员导入（`import std.math.{ abs, range as r }`、`import "file.tive".{ double }`）。AST 中模块导入是 `Stmt::Import`，成员导入是 `Stmt::Use { module, items }`。

AST 定义在 `src/frontend/ast.rs`：

```rust
pub struct Program { pub stmts: Block }
pub struct LocatedStmt { pub line: usize, pub column: usize, pub stmt: Stmt }
```

示例脚本对应的 AST 形状（教学简化，省略了 `LocatedStmt` 的行列、`FuncDecl` 的可见性/描述符/泛型参数等字段）：

```text
Program
└── stmts
    ├── Stmt::Use {  // 成员导入
    │       module: ModuleRef::Qualified(["std", "test"]),
    │       items: [UseItem { name: "assert_eq", alias: None }],
    │   }
    ├── Stmt::FuncDecl {
    │       name: "add",
    │       params: [FuncParam { name: "a", .. }, FuncParam { name: "b", .. }],
    │       body: [LocatedStmt { stmt: Stmt::Expr(Expr {
    │           kind: ExprKind::Binary { op: BinaryOp::Add, left: Var("a"), right: Var("b") },
    │           ..
    │       }) }],
    │       ..
    │   }
    └── Stmt::Expr(Expr {
            kind: ExprKind::Call {
                callee: ExprKind::Var("assert_eq"),
                args: [
                    CallArg { value: ExprKind::Call { callee: Var("add"), args: [2, 3] }, .. },
                    CallArg { value: ExprKind::Number("5"), .. },
                ],
            },
            ..
        })
```

要点：`add` 函数体最后一行是表达式而不是 `return`；Optive 会把函数体末尾表达式的值作为隐式返回值（`tests/vm_functions.rs` 的 `function_implicit_last_expr_return` 覆盖了这一点）。`assert_eq` 在语法树里只是一个普通 `Var` 被调用，导入绑定发生在后面。

### 第 3 步：语义分析 —— 静态检查与 LSP 共用的那一步

这里有一个容易误解的地方：**`run_source` / `compile` 并不调用 `semantic::analyze`**。当前树里，语义分析是 `Optive check` 与 LSP 的共享路径；编译器 `Generator` 在代码生成阶段另做协议、常量与栈效应等检查。

入口在 `src/semantic/mod.rs`：

- `analyze_source(source)`：解析后调用 `analyze`；语法错误会变成一条诊断 `(line, column, message)`。
- `analyze(program)`：以空文件名、空 `docs` 调用 `analyze_in`。
- `analyze_in(program, file, docs)`：先经 `function_descriptors::lower_program` 处理函数描述符，再调用 `names::analyze_program`，随后做描述符检查（`check_function_descriptors`，例如 `display_as` 必须是编译期字符串）、`extra_pass`，以及文件非空时的 `cross_module_exports`。

`src/semantic/names.rs` 负责名字解析与静态 arity 检查：

- `global_names()` 从 `api_registry::BUILTINS`、`PREDEFINED_GLOBALS` 与 `type_registry::global_type_names()` 构造初始作用域；所以**内建必须进入 `api_registry`，`check` 才能识别**。
- `check_call_signature` 对用户函数、`std.*` 调用、全局内建分别取签名/参数范围；`std.*` 与全局内建的 arity 来自 `api_registry::std_arity` / `builtin_arity`（第 02 章详述）。

CLI 路径在 `src/cli/check.rs`：`cmd_check_with_options` 收集目标文件、读入源码、构造 `docs: HashMap<file_uri, source>`，再对每个文件调用 `lsp::diagnostics_in`。`lsp::diagnostics_in` 解析成功后调用 `crate::semantic::analyze_in`；`Report` 使用 `semantic::diagnostic_metadata(message)` 得到 `severity`、`code`、`help`，最后按文件/行/列排序去重。`--json` 输出稳定 JSON 数组，`--deny-warnings` 让警告也导致失败。

对示例脚本运行 `Optive check conformance/02-functions.tive` 应该得到 `ok ...` 和 0 error/0 warning：`assert_eq` 已登记在 `STD_EXPORTS` 中，所以 `import std.test.{ assert_eq }` 的名字能解析，`add(2, 3)` 由用户签名校验。这里有一个值得记住的真实边界：`assert_eq` 目前**只有** `STD_EXPORTS` 条目，没有 `STD_SIGS`/`STD_ARITY` 条目，因此 `std_signature("test", "assert_eq")` 会退化为 `std.test.assert_eq(...)`（`dynamic = true`），静态 arity 检查被跳过。把调用改成只传一个参数 `assert_eq(add(2, 3))` 时，`Optive check` 仍可能通过；直接运行脚本时，错误来自 `std.test.assert_eq` 运行时的 `expect_arity`。这正是“静态诊断”和“运行时错误”两条路径的区别，也是第 02 章建议为新导出补齐签名与 arity 的原因。

### 第 4 步：编译 —— AST 变成 `CompiledProgram`

真正的运行入口是 `src/lib.rs::run_source_in_vm`：

```rust
vm.source_file = file.to_string();
vm.current_source = Some(std::sync::Arc::from(source));
// 设置 import_base 等上下文……
let compiled = compile_with_context(vm, source, file)?;
vm.load_program(compiled)?;
vm.run()
```

`compile_with_context`（`src/lib.rs`）是运行路径上的编译编排器：

1. `Parser::parse(source)` 得到 AST；
2. `compiler::const_macro::expand_const_macros(&mut program, file)` 展开 `const macro`；
3. `const_imports::collect(&program, &VmConstSource(vm), ...)` 收集跨模块编译期常量；
4. 若 `bc_cache::should_use(file)` 且 `!vm.caps.fs_restricted()`，按 `bytecode_cache_version()`、文件名、源码、依赖 id 与 const imports 指纹计算 key，尝试读 `<cache_dir>/<key>.tivc`；命中则直接用缓存，否则调用 `Generator::new().compile_with_const_imports(&program, imports)` 并尝试写缓存（第 04 章展开）；
5. `diagnostics::attach_function_sources` 给每个函数挂上源码与文件名，`coverage::note_compiled` 更新覆盖率。

核心代码生成器在 `src/compiler/codegen.rs`（`statements`、`expressions`、`functions`、`match_patterns`、`concurrency` 子模块分别处理对应语法）：

- `Generator` 持有 `codegen: Codegen`、`program: CompiledProgram`、局部槽映射 `local_slots`、`captured_names`、当前函数名、常量上下文等状态。
- `compile_with_const_imports`：展开宏 → `function_descriptors::lower_program_with_imports` → `ConstContext::build_with_imports` → `compile_prepared`。
- `compile_prepared` 先对脚本顶层未逃逸的 `let`/`var` 分配快局部槽（`free_vars::unescaped_script_var_names`），然后对每条语句调用 `gen_stmt`。`Stmt::FuncDecl` 进入 `compile_function` 生成 `FunctionObject` 并插入 `program.functions`，再发射一个函数值供绑定；模块导入 `Stmt::Import` 与成员导入 `Stmt::Use` 的 lowering 都在 `gen_stmt` 中（见下）。
- 收尾阶段依次做 `specialize_instructions`、`compact_bytecode`、`peephole_fuse`、`stack_effect::verify_compiled("script", ...)`，然后保存 `code`、`line_map`、`column_map`，生成紧凑热码 `HotCode::encode`，最后 `attach_compile_global_envs` 把全局名表挂到每个函数上（让 `LoadGlobal` 在 REPL 多次装载后仍有效）。

对示例脚本，关键 lowering 可以这样对照（以下指令序列是**教学示意**，经过特化、紧化与窥孔融合后，实际 `Instruction` 的顺序和名称可能不同；以调试打印或测试断言为准）：

```text
# 示意记法：StoreTemp/LoadTemp/BindName 不是 Instruction 变体，
# 分别由 emit_store_temp / emit_load_temp / emit_bind_name 展开为
# StoreFast/Store（或 NewVar+StoreGlobal）等真实指令。
# 成员导入 Stmt::Use { module: std.test, items: [assert_eq] }
FindMod(["std", "test"])        # 解析标准库子模块
StoreTemp(__use_mod)            # 保存模块对象
LoadTemp(__use_mod)
GetAttr("assert_eq")            # 取出导出值（Value::Builtin）
BindName("assert_eq")           # 顶层绑定

# Stmt::FuncDecl add
#   函数体编译为 FunctionObject，进入 CompiledProgram.functions["add"]
Push(Function(add))
BindName("add")

# assert_eq(add(2, 3), 5)
PushSmall(2)
PushSmall(3)
Load("add")                     # 或经过特化后的全局/快速加载
Call { argc: 2 }
PushSmall(5)
Load("assert_eq")
Call { argc: 2 }
Pop                             # 脚本末尾丢弃表达式语句的值
Ret
```

`gen_expr` 的 `ExprKind::Binary` 会先递归生成左右表达式，再发射 `Add`/`Sub`/`Mul`/...；`ExprKind::Call` 在普通位置先逐个生成实参，再生成 callee，最后发射 `Call { argc }`（命名参数走 `CallEx`，展开参数走 `CallList`）。成员导入 `Stmt::Use` 在 `gen_stmt` 中通过 `emit_load_module_ref`（`ModuleRef::Qualified` → `FindMod`，`ModuleRef::FilePath` → `FindModFile`）、`GetAttr` 和 `emit_bind_name` 完成绑定；模块导入 `Stmt::Import` 通过 `FindMod` / `FindModFile` 取到模块对象后绑定到 `as` 别名或默认模块名（限定路径取最后一段，文件路径取文件名）。顶层名字若在未逃逸快槽里会走 `StoreFast`，否则用 `NewVar { name, is_const }` 加 `StoreGlobal`/`Store`。

`CompiledProgram` 定义在 `src/compiler/opcode.rs`，主要字段包括：

| 字段 | 作用 |
| --- | --- |
| `code: Vec<Instruction>`、`hot: HotCode` | 脚本顶层字节码与供热路径使用的紧凑编码 |
| `line_map` / `column_map` | 指令到源码行列的映射，供 traceback 与调试 |
| `functions: HashMap<String, Arc<FunctionObject>>` | 用户函数对象；`FunctionObject` 内有 `body`、`params`、`entry_pc`、`frame_slots`、`module_env`、`jit: Arc<JitFunction>` 等 |
| `macros`、`struct_defs`、`enum_defs`、`variant_defs`、`protocols`、`generic_functions`、`overload_tables` | 宏、类型与协议定义 |
| `global_names`、`script_frame_slots`、`script_local_to_global` | 脚本全局名表与顶层快局部槽的恢复信息 |
| `const_macro_names` | 编译期展开后已移除的 const macro 名，运行期误调用时给出专用错误 |

### 第 5 步：VM —— 装载、校验与执行

VM 核心类型与入口在 `src/runtime/vm.rs`，执行循环、热点快路径、调用、并发和 JIT 集成分别在 `src/runtime/vm/{execute,hot,calls,concurrency,jit,...}.rs`。`Vm` 是一个很大的结构体，核心执行相关字段有 `code: Arc<Vec<Instruction>>`、`hot_ops`/`hot_args`、`pc`、`stack`/`stack_sp`、`globals`、`func_stack`、`func_frames`、`functions`、`script_global_names`/`script_globals`、`jit: JitVmState`、`gc: SharedGc`、`caps: Capabilities`、`metrics` 等（源码注释明确说明 `Vm` 是**非稳定实现细节**，嵌入宿主应使用 `crate::embed`）。

**装载** `Vm::load_program(&mut self, program)`：

1. `self.gc.bump_jit_epoch()`，然后 `validate_program(&program)?` 校验字节码/热码与内嵌常量（详见第 04 章）；
2. 清空操作数栈、调用帧、`locals_stack`、`try_stack`、活动异常、轻量帧状态与错误栈；
3. 安装 `code`、`hot_ops`/`hot_args`、行列表、函数/宏/类型/协议/重载表；
4. 重置脚本 OSR 状态（`script_jit`、`script_jit_attempted`、`script_jit_hot`），设置 `pc = 0`；
5. 恢复脚本全局表与快局部帧（`init_script_globals`、`prepare_script_fast_frame`），并 `type_registry::install_core_types(self)`。

VM 的构造在 `Vm::new` / `with_workers` / `with_workers_gc`：`builtins::install_globals` 安装全局内建，`type_registry::install_core_types` 安装核心类型，`enum_variant::install_standard_variants` 安装标准变体，`module::install_std` 构建并注册 `std` 模块（把 `std` 插入 `vm.globals`）。`module::install_std` 内部调用 `stdlib::build_std_module()`。

**执行** `Vm::run`：

1. `fail_if_host_cancelled()`；
2. 脚本入口 OSR：如果 `script_jit_hot` 为真、`pc == 0` 且尚未编译，调用 `maybe_compile_script()`（详见第 04 章）；
3. 若入口匹配且已编译，`try_jit_script_call()` 尝试从 `pc=0` 进入 native；
4. 否则 `run_interpreter(None)` 进入解释循环；顶层循环采样变热后，`H_GOTO` 回跳点（循环头）返回 `HotFlow::ScriptOsr`，由 `try_script_osr_at_loop_header()` 以当前循环头 PC 和操作数栈深调用 `maybe_compile_script_at()` 编译 `<script-osr>`，再用 `try_jit_script_call_at()` 直接从当前解释器状态进入 native（首次 `run()` 内即可完成编译并进入）；
5. 解释循环中 `step` 取当前指令、`pc += 1`，`decode_step_action` 把 `Instruction` 转成 `StepAction`，再由 `run_step_action` 执行；
6. 脚本结束得到 `InterpreterResult::Value(Some(v))`，`run` 返回该值；`None` 时取栈顶。

示例中几个关键 `StepAction`：

- `StepAction::FindMod(parts)` 调用 `module::find_module_segments(self, &parts)` 得到模块对象并压栈；`GetAttr` 从模块对象取导出；
- `StepAction::Load(name)` 按名字查当前帧/全局；
- `StepAction::Call { argc }` 从栈上弹出 callee 和实参，调用 `self.call_value(callee, args)`。`call_value_ex` 按 `Value` 变体分派：`Value::Builtin` 走 `b.call_with_keywords(...)`；`Value::Function` 在非调试、无关键字参数时先尝试 `try_jit_heavy_call`，否则建立用户调用帧；`Value::Struct`/`TypeRef` 等也各有分支。
- `assert_eq` 在 `std.test` 里是 `builtin(test_assert_eq)` 导出的 `Value::Builtin`，最终执行 `src/stdlib/test.rs::test_assert_eq`，内部用 `expect_arity("assert_eq", args, 2)` 校验数量，失败时抛 `AssertionError`。
- `add(2, 3)` 的 `Add` 在 `run_step_action` 里对 `(Value::Num(Num::Small(x)), Value::Num(Num::Small(y)))` 走内联整数快路径；溢出时提升为 BigInt。`add` 是用户函数，具体是走轻量调用还是 JIT 入口取决于函数标志、调试/覆盖率状态与热点计数，但语义由解释器定义。

**错误格式化**：`run_source_in_vm` 在 `vm.run()` 失败时调用 `vm.take_error_stack()`，再经 `src/lib.rs::format_runtime_error` → `diagnostics::format_runtime_with_stack`（或 `format_runtime_at_line`）把异常类型、消息与各帧源码上下文拼成最终错误。`RuntimeError` 的 `kind()` / `message()` 是结构化访问入口（`src/frontend/error.rs`），不要靠解析错误字符串判断异常种类。

### 一张表串起来

| 阶段 | 入口（库） | 关键类型/函数 | 主要文件 | 最接近的现有测试 |
| --- | --- | --- | --- | --- |
| Lexer | `optive::tokenize` | `Lexer::tokenize`、`Token`、`TokenKind` | `src/frontend/lexer.rs`、`token.rs` | `tests/lexer.rs` |
| Parser/AST | `optive::parse_program` | `Parser::parse`、`Program`、`Stmt`、`ExprKind` | `src/frontend/parser.rs`、`ast.rs` | `tests/parser.rs` |
| 静态语义 | `semantic::analyze_source` / `analyze_in`、`lsp::diagnostics_in` | `names::analyze_program`、`diagnostic_metadata` | `src/semantic/`、`src/lsp/mod.rs`、`src/cli/check.rs` | `tests/semantic_differential.rs`、`tests/lsp.rs`、`tests/diagnostics_consistency.rs` |
| 编译 | `optive::compile`、`compile_with_context` | `Generator::compile*`、`CompiledProgram`、`FunctionObject` | `src/compiler/codegen.rs`、`opcode.rs`、`src/lib.rs` | `tests/stack_balance.rs`、`tests/const_eval.rs`、`tests/evaluation_consistency.rs` |
| VM | `optive::run_source` / `run_source_in_vm` | `Vm::load_program`、`Vm::run`、`call_value_ex`、`run_step_action` | `src/runtime/vm.rs`、`src/runtime/module.rs` | `tests/vm_functions.rs`、`tests/vm_import.rs`、`tests/conformance.rs` |

## 如何验证

按链路从前往后各跑一个最小目标（在仓库根目录）：

```powershell
# 1) Lexer：关键字与标识符分类
cargo test --locked --test lexer lex_let_var_assign

# 2) Parser：函数声明与表达式优先级
cargo test --locked --test parser parse_func_decl
cargo test --locked --test parser parse_precedence

# 3) 静态语义 / LSP：registry arity 诊断、用户函数与 std 导入
cargo test --locked --test lsp diagnostics_use_registry_arity
cargo test --locked --test semantic_differential execution_paths_preserve_types_errors_and_ordered_effects

# 4) 编译：栈平衡验证、常量折叠与字节码往返
cargo test --locked --test stack_balance module_top_level_passes_stack_verify
cargo test --locked --test const_eval const_func_call_is_replaced_by_a_value

# 5) 端到端：示例脚本与所有 conformance 样例
cargo test --locked --test conformance conformance_fixtures_run

# 6) VM：用户函数调用与 std 导入
cargo test --locked --test vm_functions function_two_params
cargo test --locked --test vm_import use_std_math_range
```

再手工走一遍 CLI：

```powershell
cargo run --locked --bin Optive -- check conformance/02-functions.tive
cargo run --locked --bin Optive -- conformance/02-functions.tive
cargo run --locked --bin Optive -- -c "std.test.assert_eq(1 + 2 * 3, 7)"
```

最后一条 `-c` 成功时不会打印结果（`assert_eq` 返回 `none`）；把它改成 `-c "1 + 2 * 3"` 会打印 `7`。想看错误格式，可运行 `cargo run --locked --bin Optive -- -c "std.test.assert_eq(1)"`，观察静态/运行时错误文本（当前 `assert_eq` 没有 `STD_SIGS`，所以 `-c` 直接运行时会走到运行时的 `expect_arity` 错误）；第 03 章会解释如何阅读。

## 常见坑

- **把 `semantic::analyze` 当成 `compile` 的必经步骤**：运行脚本不会走 `semantic::analyze`；`Optive check`/LSP 才走。所以“`check` 通过”不代表运行期不会出错，反之某些运行期才暴露的问题也不会被静态分析拦住。
- **把 `common::kinds` 的过滤结果当成完整 token 流**：它过滤了 `End`、`Newline` 与注释；调试词法时请直接调用 `optive::tokenize`。
- **以为 `import` 是编译期导入**：模块导入 `Stmt::Import` 与成员导入 `Stmt::Use` 都在运行期通过 `FindMod`/`FindModFile`（成员导入再配合 `GetAttr`）取值并绑定；`std.test` 是 VM 启动时由 `module::install_std` 注册的内置模块，不是磁盘模块。
- **忽略 `line_map` / `column_map`**：traceback 与调试器依赖它们；改代码生成时如果忘记同步行列映射，`diagnostics_consistency` 等测试会失败。
- **把 `Vm` 字段当作稳定 API**：`Vm` 是 `pub` 的，但源码注释说明它是非稳定实现细节；宿主集成应使用 `optive::embed`（`EngineBuilder` / `Engine`），测试与维护者工具才直接操作 `Vm`。
- **以为 `-c` 和脚本文件输出一致**：`-c` 会打印非 `none` 的结果，脚本文件不会；写 CLI 回归测试时要注意这个差异。

## 练习

1. 用 `optive::tokenize` 打印示例脚本的 token 种类与 `value`，找出 `import`、`func`、`.`、`{`、`}` 分别对应哪些 `TokenKind`。
2. 在 `tests/parser.rs` 之外写一个临时示例（不提交）或直接阅读 `parse_func_decl`：给 `add` 加上 `-> num` 返回注解，观察 AST 的 `FuncDecl.return_type` 与 `return_strong` 分别是什么。
3. 给示例脚本加入一个未定义名字（例如 `assert_eq(add(2, 3), missing_name)`）：分别运行 `Optive check` 与直接运行，比较静态诊断和运行时错误的位置、文案与退出码。
4. 把 `func add(a, b) { a + b }` 改成显式 `return a + b`，运行 `cargo test --locked --test conformance conformance_fixtures_run`；再想想 `tests/vm_functions.rs` 里哪两个测试分别锁住了“隐式返回”和“显式返回”。
5. 在 `src/compiler/codegen/` 搜索 `Stmt::Use` / `Stmt::Import` 与 `ExprKind::Call`，对照本章的示意字节码，说明为什么实际指令顺序可能不同（提示：`specialize_instructions`、`peephole_fuse`、`attach_compile_global_envs`）。

## 延伸阅读

- [总体架构](../architecture.md)：模块职责、执行流程、产物与扩展点。
- [测试指南](../testing.md)：测试分层、定向命令与失败排查顺序。
- [API 签名表](../api-signatures.md)：`std.test.assert_eq` 等公开签名。
- [02 · 扩展标准库与全局内建](02-extend-stdlib-and-builtins.md)：接着看 `api_registry` 如何同时驱动 LSP、静态 arity 与运行时测试。
- [03 · 调试与回归](03-debug-and-regression.md)：读错误、选测试、把故障收敛成回归。
- [04 · 产物、Bundle 与 JIT](04-artifacts-and-jit.md)：深入 `CompiledProgram` 的落盘、校验与 JIT 入口。
- [用户指南 · 语言速览](../../user/syntax.md)：补足语法背景。
