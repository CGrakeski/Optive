# 04 · 产物、Bundle 与 JIT

## 本章目标

1. 说清 `.tivc`、`.tivi`、`.tivb` 与独立可执行文件分别由谁生成、包含什么、加载时如何校验；
2. 跟踪 `Optive build` 的完整路径：选项校验、模块图与构建波次、增量缓存命中、staging 目录与最终产物；
3. 掌握缓存失效与版本常量（`src/versions.rs`）的关系，知道改格式时该同步哪些编码器/解码器/校验器/测试；
4. 理解 T1 baseline JIT 的热点升级、脚本 OSR、回退与停用不变量，并能用差分测试、基准和 `OPTIVE_JIT_TRACE` 验证改动；
5. 知道哪些基准命令可用、如何在同一机器上做解释器/JIT 对照，以及哪些数字不能直接横向比较。

## 前置知识

- 读过 [01 · 代码地图](01-code-tour.md)（尤其编译到 VM 的部分）和 [03 · 调试与回归](03-debug-and-regression.md)（JIT/GC/环境变量基础）。
- 了解 SHA-256、JSON 与简单的二进制容器概念；不需要事先了解 Cranelift 细节。
- 建议先读[JIT 编译层](../jit.md)、[总体架构](../architecture.md)与[贡献指南](../contributing.md)的“版本与兼容性”。

## 分步操作

### 第 1 步：先看全链路与产物清单

```text
源码 .tive
  │  Parser → AST → const macro / const import / const eval
  ├─ 模块接口 .tivi ── module_interface::exports_of + interface_digest_of
  ├─ 字节码 .tivc ─── bc_cache::encode_program(CompiledProgram)
  │      ├─ build：.optive/build/modules/<object_id>.tivc
  │      └─ 运行期缓存：<cache_dir>/<key>.tivc
  ├─ Bundle .tivb ─── BundleImage { 接口 + 字节码 + 绑定 + 入口 } → encode()
  └─ 独立可执行 ───── standalone::attach(runner_bytes, bundle_bytes)
         └─ main() 启动时先 standalone::read(current_exe)，有内嵌 Bundle 就直接运行
```

| 产物 | 生成入口 | 校验入口 | 说明 |
| --- | --- | --- | --- |
| `.tivc` | `src/compiler/bc_cache.rs::encode_program` / `build --emit bytecode` | `decode_program`、`Vm::load_program` 内的 `validate_program` | 序列化 `CompiledProgram`，带 `TIVC` 魔数与格式号；加载时校验行列映射、指令操作数与内嵌常量等 |
| `.tivi` | `src/compiler/module_interface.rs`（`ModuleInterface`、`exports_of`、`interface_digest_of`）/ `build --emit interface` | `decode_interface` | JSON 模块接口，带导出摘要与来源/构建摘要 |
| `.tivb` | `src/compiler/bundle.rs::BundleImage::encode` / `build --bundle` | `BundleImage::decode` + `BundleImage::validate` | `TIVB` 二进制容器：入口、包绑定、各模块接口、字节码、依赖与末尾 SHA-256 |
| 独立可执行 | `src/compiler/standalone.rs::attach` / `build --exe` | `standalone::read` | runner 可执行文件 + Bundle + 60 字节尾部（`OPTIVEXE`、版本、偏移、长度、Bundle 摘要） |
| `Optive.lock` | `src/cli/lock.rs` / `Optive add`、`update`、`up` | `src/cli/resolve.rs` 的 `ensure_for_run` | 依赖图与完整性校验；与构建产物分开 |

内部格式版本常量集中在 `src/versions.rs`（见第 6 步）。

### 第 2 步：`.tivc` —— 字节码缓存与运行时装载

**编码与限制**（`src/compiler/bc_cache.rs`）：

- 魔数 `TIVC`，格式号来自 `versions::BYTECODE_FORMAT_VERSION`；解码器限制单文件 `32 MiB`、单 blob `16 MiB`、条目数 `1_000_000`、值嵌套深度 `128`、函数嵌套深度 `16`；
- `encode` 不是所有程序形状都能序列化：例如 `generic_functions` 非空时会返回 “uncacheable program shape: generic functions are not supported”；遇到不支持的形状，运行期缓存路径只是不落盘（`store` 返回 `false`），而 `build` 路径会把错误包装为 “module cannot be encoded as bytecode” 并失败；
- `decode` 会校验 `validate_maps`（`line_map`/`column_map` 若存在必须与指令等长）、版本号、条目上限、尾随字节等（`tests/artifact_validation.rs` 专门测了尾随字节与畸形输入）；
- `load(path)` 读取失败、超限或 `decode` 失败都返回 `None`（运行期视为缓存未命中并重新编译）；`encode_program`/`decode_program` 是给 `build`、fuzz 种子与测试使用的显式 API。

**运行期缓存键与目录**（`src/lib.rs::compile_with_context` 与 `bc_cache`）：

1. 只有 `bc_cache::should_use(file)` 为真且 `!vm.caps.fs_restricted()` 时才读写磁盘缓存；`should_use` 要求 `cache_enabled()`（受 `OPTIVE_BC_CACHE` 控制）且文件名不是 `<...>` 形式（`<repl>`、`<script>`、测试标签跳过）；
2. `dep_ids` 取 `vm.dep_map` 中所有依赖 id 排序后以逗号连接；key 由 `bytecode_cache_version()`、`file`、`source`、`dep_ids` 与 `const_imports::fingerprint(&imports)` 组成，字段间用 NUL 分隔，再做 SHA-256；
3. 目录优先级（`bc_cache::cache_dir`）：`OPTIVE_BC_DIR` → `$OPTIVE_HOME/bc`（若 `OPTIVE_HOME` 非空）→ 当前目录 `.optive/bc`；
4. 命中时 `load(&path)` 成功则 `note_hit()` 并跳过 `Generator`；否则编译，再 `store(&path, &compiled)`（`store` 内部 `encode` 失败则返回 `false`，不报错）。

**加载时校验**：`Vm::load_program` 先调用 `vm::validate_program(&program)`。它检查脚本与各函数体（含 `hot` 紧凑码）的指令操作数、跳转目标、全局下标范围、内嵌函数/常量等；校验失败直接拒绝装载，不会执行半成品字节码。`tests/artifact_validation.rs::validation_execution_child` 还展示了如何用 `validate_program` + `Vm::with_instruction_budget` 在子进程中给执行设上限。

**运行期缓存 vs 构建产物**：`compile_with_context` 的缓存只服务于“直接运行源码”；`Optive build` 的 `.optive/build/modules/*.tivc` 是另一套增量构建输出，二者 key/目录都不同，不要混为一谈。

### 第 3 步：`.tivi` —— 模块接口与增量构建摘要

`src/compiler/module_interface.rs` 定义 JSON 接口：

```rust
// 真实结构节选：src/compiler/module_interface.rs
pub struct ModuleInterface {
    pub format: u32,              // INTERFACE_FORMAT = versions::INTERFACE_FORMAT_VERSION
    pub package_id: String,
    pub module: String,
    pub source_digest: String,
    pub build_digest: String,
    pub interface_digest: String,
    pub imports: Vec<String>,
    pub exports: Vec<Export>,
}
```

- `Export` 描述导出名、种类、可见性、是否编译期常量、值/参数/返回类型/泛型参数/字段/变体/方法/效果与可选文档；`exports_of(program, consts)` 从 AST 与 `ConstContext` 生成；
- `interface_digest_of(package_id, module, exports)` 对 `{schema, package_id, module, exports}` 的规范化 JSON 做 SHA-256；`decode_interface` 在解析后校验：格式号、`exports`/`imports` 数量上限（各 `100_000`）、`interface_digest` 是否匹配、编译期常量值能否按 `const_value_from_json` 恢复；
- `build_one`（`src/cli/build_cmd.rs`）计算 `build_digest = SHA-256(bytecode_cache_version() \0 INTERFACE_FORMAT \0 package_id \0 module \0 source_digest \0 依赖接口摘要...)`。缓存命中条件：上一轮 `.tivi` 能解码、`build_digest`/`package_id`/`module` 都匹配，并且若本次要写字节码则上一轮 `.tivc` 存在；命中后直接复用上一轮字节码字节与接口；
- 输出文件名用 `object_id = SHA-256(package_id \0 module)` 的十六进制，写入 `.optive/build/interfaces/<object_id>.tivi` 与 `.optive/build/modules/<object_id>.tivc`；`--explain` 打印 `BUILD package:module` 或 `HIT  package:module`。

这意味着：源码变化、依赖接口变化、`bytecode_cache_version()` 或 `INTERFACE_FORMAT` 变化都会使 `build_digest` 变化，从而触发重建；而旧缓存文件本身如果无法解码，也会按未命中处理。

### 第 4 步：`.tivb` —— Bundle 容器与运行路径

`src/compiler/bundle.rs`：

```rust
// 真实结构节选：src/compiler/bundle.rs
pub struct BundleImage {
    pub compiler: String,              // 生成它的 Optive 版本
    pub entry_package: String,
    pub entry_module: String,
    pub bindings: Vec<BundleBinding>,  // (parent, name) → package_id
    pub package_entries: BTreeMap<String, String>,
    pub modules: BTreeMap<(String, String), BundleModule>,
}
pub struct BundleModule {
    pub interface_digest: String,
    pub interface: Vec<u8>,            // .tivi JSON 字节
    pub bytecode: Vec<u8>,             // .tivc 字节
    pub dependencies: Vec<String>,     // "package:module"
}
```

**编码格式**（`BundleImage::encode`）：

- 头部 16 字节：`TIVB` 魔数（4）+ `BUNDLE_FORMAT_VERSION`（u32 小端）+ 两个保留 u32（当前写 0）；
- 负载：`compiler`、`entry_package`、`entry_module`、排序后的 `bindings`、`package_entries`、`modules`（每个模块含 `interface_digest`、`interface` blob、`bytecode` blob、依赖列表）；
- 末尾 32 字节：对之前全部字节的 SHA-256。整体大小上限 `64 MiB`，条目数上限 `100_000`，单 blob `16 MiB`，单字符串 `1 MiB`。

**解码与验证**：

- `BundleImage::decode(bytes)` 检查最小长度、最大长度、魔数、版本、末尾校验和，以及各类计数/字符串/blob 上限和重复条目；它**只做容器层检查**，不保证每个模块的字节码都能通过完整校验；
- `BundleImage::validate(&self)` 才做语义校验：入口模块存在、`package_entries` 指向的模块存在、模块路径不含 `\`/`:`/空段/`.`/`..`、每个模块的 `.tivi` 可解码且 `package_id`/`module`/`interface_digest` 与容器记录一致、每个 `.tivc` 可被 `decode_program` 解码、依赖模块存在、绑定不重复且目标包存在；
- 运行路径（`src/cli/run_cmd.rs::cmd_run_bundle_bytes`）：`decode(bytes)?` → `image.validate()?` → 取入口模块 → `bc_cache::decode_program(&entry.bytecode)` → 新建 `Vm`、安装 `caps`、设置 `argv_override`/`current_package_id`/`source_file = "bundle:<pkg>:<module>"`、`vm.bundle = Some(Arc::new(image))` → `load_program` → `run`。`Optive run app.tivb` 会经 `cmd_run` 的 `bundle::is_bundle_path` 判断进入 Bundle 分支；直接把 `.tivb` 当作脚本路径传给 `Optive <path>` 不会走这个分支，请使用 `Optive run <app.tivb>`（或运行独立可执行文件）。

测试 `tests/semantic_differential.rs::module_build_and_bundle_preserve_initialization_and_exact_values` 会把同一项目的直接运行、`build --bundle` 后的运行与 `run .optive/build/app.tivb` 的 stdout 逐字比较，并断言模块只初始化一次。

### 第 5 步：独立可执行与 `standalone` 尾部

`src/compiler/standalone.rs` 定义独立可执行文件的尾部格式（共 60 字节）：

```text
runner 可执行文件字节 | Bundle 字节 | "OPTIVEXE" (8) | VERSION u32=1 | offset u64 | length u64 | SHA-256(bundle) (32)
```

- `attach(runner, bundle)` 生成上述字节；`offset` 是 `runner.len()`，`length` 是 `bundle.len()`；
- `read(path)` 读取文件末尾 60 字节：魔数不匹配返回 `Ok(None)`（普通可执行文件/脚本）；版本不匹配、偏移+长度不等于 `payload_end`、或摘要不匹配返回错误；成功则读回 Bundle 字节；
- `src/main.rs` 的 `main()` 在解析 CLI 参数之前先对 `current_exe()` 调用 `standalone::read`；若有内嵌 Bundle，则以 `Capabilities::full()` 运行 Bundle，并把命令行参数作为脚本 `argv`。因此独立可执行程序不依赖外部 `Optive` 二进制或源码文件。

`Optive build --exe` 的 runner 选择在 `src/cli/build_cmd.rs::runner_path`：

- 不带 `--target`：使用当前正在运行的 `Optive` 可执行文件（`std::env::current_exe()`）作为 runner，再 `attach` 追加 Bundle；
- 带 `--target <triple|file.json>`：调用 `cargo build --release --bin Optive --target <target_arg> --message-format=json-render-diagnostics --manifest-path <manifest>`，其中 manifest 目录由 `OPTIVE_RUNNER_MANIFEST_DIR` 覆盖，否则用编译时的 `CARGO_MANIFEST_DIR`；再从 Cargo JSON 输出中找到 `Optive` 的 `executable`；
- 产物文件名由 runner 的扩展名决定：`standalone_name` 返回 `app`（无扩展名）或 `app.<ext>`（例如 Windows 的 `app.exe`），先写入 staging 再提交到 `.optive/build/`；`--output PATH` 会把它复制到指定文件或目录（`--target`、`--output` 都要求同时使用 `--exe`）；
- 权限：提交前用 runner 的权限位设置产物权限（Unix 可执行位）。

真实示例（`examples/standalone_hello`，详见其 [README](../../../examples/standalone_hello/README.md)）：

```powershell
cargo run --locked --bin Optive -- build examples/standalone_hello --exe --clean

# Windows
examples/standalone_hello/.optive/build/app.exe
examples/standalone_hello/.optive/build/app.exe Alice
```

Linux/macOS 运行 `.optive/build/app`。`--exe` 会要求本次 `--emit` 包含 bytecode（默认 `all` 满足；显式 `--emit interface` 会报错 “--bundle/--exe requires bytecode; use --emit bytecode or --emit all”）。

`--bundle` 与 `--exe` 互不隐含：`--bundle` 额外写出 `.optive/build/app.tivb`，`--exe` 额外写出独立可执行文件；单独 `--exe` **不保留** `app.tivb`（与 `--clean` 同用时尤其明显）。需要同时得到两种产物时，请同时传 `--bundle --exe`。

### 第 6 步：`Optive build` 的完整路径

入口在 `src/cli/build_cmd.rs::cmd_build`；选项解析在 `src/cli/build_options.rs`（`parse_options`、`BuildOptions`、`TargetSpec`、`Emit`）。流程：

1. **选项校验**：`--bundle`/`--exe` 需要写出 bytecode；`--target`/`--output` 需要 `--exe`；`--jobs` 必须 ≥ 1；`--emit` 只能是 `bytecode`/`interface`/`all`；`--target` 接受连字符分隔的 target 或 `.json` 路径；
2. **项目与依赖**：`find_project(path)` 定位 `Optive.toml`；`deps::ensure_for_run(&project)` 确保依赖与锁一致，得到 `DepMap`；
3. **staging 准备**：`live = <root>/.optive/build`；清理遗留的 `build.staging-*`/`build.prev-*`；`--clean` 时删除 `live`；新建 `build.staging-<pid>/{modules,interfaces}`；
4. **收集模块**：项目根与每个不同 package id 的依赖根为起点，递归收集 `.tive` 文件（跳过 `.git`、`.optive`、`target`），解析为 `ModuleNode`；`resolve_dependencies` 解析模块间依赖；未指定 `--all-modules` 时只保留从入口可达的模块；`topological_order` 校验无环，`ready_waves` 生成并行波次；
5. **按波次构建**：`build_wave` 在 `--jobs > 1` 且波次内多于一个模块时用 `std::thread::scope` 并行调用 `build_one`；`build_one` 计算导出、`source_digest`、`interface_digest`、`build_digest`，按第 3 步规则判断是否命中，否则调用 `compile_with_const_imports` 并（按需）`bc_cache::encode_program`；
6. **写产物**：每个模块写 `modules/<object_id>.tivc`（若写 bytecode）与 `interfaces/<object_id>.tivi`（若写 interface）；写 `graph.json`（格式 1，含 compiler 版本与每个模块的接口摘要/依赖）；若 `--bundle` 写 `app.tivb`；若 `--exe` 写 `app(.exe)`（单独 `--exe` 不写 `app.tivb`；两者都要时传 `--bundle --exe`）；最后写 `state.json`（`BuildState { format: 1, artifacts }`）；
7. **原子提交**：`commit_build(&live, &staging)` 把旧 `live` 改名为 `build.prev-<pid>`，再把 staging 改名为 `live`，成功后删除备份；失败时清理 staging 并尝试恢复旧目录；最后打印 `Built N module(s), reused M; output <live>`（`--explain` 额外打印每模块 `BUILD`/`HIT`）。

常用命令（在项目根目录，或把项目路径作为第一个位置参数）：

```powershell
# 默认：从入口可达模块，写出 .tivc 与 .tivi
Optive build

# 只生成模块接口（不生成字节码，也不能与 --bundle/--exe 同用）
Optive build --emit interface

# 生成 Bundle 并运行（单独 --exe 不保留 app.tivb）
Optive build --bundle
Optive run .optive/build/app.tivb

# 生成独立可执行（当前平台；不保留 app.tivb）
Optive build --exe --clean

# 同时保留 Bundle 与独立可执行
Optive build --bundle --exe

# 增量构建解释与构建所有模块
Optive build --explain
Optive build --all-modules --jobs 4
```

### 第 7 步：缓存失效与版本常量

`src/versions.rs` 的当前值：

| 常量 / 函数 | 当前值 | 用途 |
| --- | --- | --- |
| `LANGUAGE_VERSION` | `"0.2"` | 语言语义版本（主.次）；`language_compatible` 接受 `"0.2"` 或 `"0.2.x"` |
| `BYTECODE_FORMAT_VERSION` | `1` | `.tivc` 格式号（`TIVC` 头部） |
| `COMPILER_CACHE_REVISION` | `1` | 编译器缓存修订号 |
| `BUNDLE_FORMAT_VERSION` | `1` | `.tivb` 容器格式号 |
| `INTERFACE_FORMAT_VERSION` | `1` | `.tivi` 的 `format` 字段与 `interface_digest_of` 的 schema |
| `EMBED_API_VERSION` | `1` | embedding facade 标识 |
| `bytecode_cache_version()` | `"lang=0.2;bc=1;compiler=1"` | 运行期 `.tivc` key 与构建 `build_digest` 的输入 |

`versions.rs` 的模块注释与[贡献指南](../contributing.md)明确约定：1.x 之前内部格式和 API 编号**统一固定为 1**，破坏性修改不递增编号，旧缓存和构建产物在需要时直接重新生成；但修改格式时**必须同步更新编码器、解码器、校验器、fuzz 种子与相关测试**。`tests/semantic_differential.rs::internal_format_identifiers_remain_one` 把五个格式常量锁为 `1`；`src/versions.rs` 内的单元测试 `cache_identity_includes_semantic_revision` 锁住 `bytecode_cache_version()` 必须包含 `compiler=...` 段。

缓存失效来源（任一变化都会导致重建）：

- 源码内容变化 → `source_digest` 与运行期 key 的 `source` 变化；
- 依赖接口变化 → `build_digest` 中依赖接口摘要变化；
- `bytecode_cache_version()` 或 `INTERFACE_FORMAT` 变化 → `build_digest` 变化；运行期 key 的 `version` 变化；
- 旧缓存解码失败（损坏、截断、旧行列映射长度不匹配、尾随字节等）→ 运行期 `load` 返回 `None`、构建期 `cached_interface` 为 `None`，按未命中处理；
- 包版本约束：`versions::satisfies_requires_optive` 只接受精确版本或 `>=` 约束（`Optive.toml` 的 `requires_optive`），其它形式返回错误；包自身版本由 `Cargo.toml` 管理，`Optive publish <version>` 打 `vX.Y.Z` 标签（见 `tests/tag_only_version.rs`）。

修改格式时的检查顺序：更新 `src/versions.rs` 相关常量（若确需）→ 更新编码器/解码器/校验器与 `tests/artifact_validation.rs` 中的种子/边界 → 更新 `src/bin/fuzz-corpus.rs`（若种子格式变化）→ 运行 `cargo test --locked --test artifact_validation --test semantic_differential --test fuzz_frontend` 与完整的 `cargo test --locked --all-features`。`src/bin/fuzz-corpus.rs` 生成的合法 `.tivc`/`.tivi`/`.tivb` 种子是 fuzz 的起点；`tests/artifact_validation.rs` 对三种格式做确定性截断与逐字节变异，要求解码器不 panic 且拒绝非法输入（包括篡改后重新计算 `TIVB` 校验和的容器内部字段）。

### 第 8 步：JIT —— 热点、OSR、回退不变量

JIT 是可选加速层，解释器是参考语义。当前主分支默认 `OPTIVE_JIT=auto`；`Auto` 在 M1 阶段与 `Baseline` 行为一致（都启用 T1），不要把它理解成已有完整 T2。

**配置与文件地图**（`src/jit/`）：

| 文件 | 职责 |
| --- | --- |
| `mod.rs` | `JitMode`、`JitConfig::from_env`、`JitFunction`、`JitFunctionState`、`JitVmState`、`JitStats`、`compile_function`、阈值/回退常量 |
| `ir.rs` | `JitIr`、`Block`、`IrInst`、`Terminator`、`DeoptPoint`、`RuntimeSymbol`、`VReg` |
| `lower.rs` | `lower_function`、`check_eligibility`、`UnsupportedKind`、`heavy_jit_callable`；字节码 → IR |
| `codegen.rs` | Cranelift 后端：`compile_ir` 生成 native 入口 |
| `runtime.rs` | JIT 运行期 helper、调用目标与宿主交互 |
| `values.rs` | JIT 值表示（内联整数/布尔/none）、调用目标与内联值判定 |

**状态机与关键常量**（`src/jit/mod.rs`）：

```text
Cold ──(入口调用数 ≥ tier1_threshold，或循环采样数 ≥ loop_sample_threshold)──▶ Hot
Hot ──(compile_function 成功)──▶ Compiled
Hot ──(lower/compile 不支持)──▶ Unsupported（不再重复判定，留解释器）
Compiled ──(连续回退达到 BAIL_DEOPT_STREAK=8)──▶ Deoptimized（不再进入 native；保留已编译元数据供回退物化）
```

- `TIER1_DEFAULT_THRESHOLD = 1024`、`LOOP_SAMPLE_DEFAULT_THRESHOLD = 64`、`BAIL_DEOPT_STREAK = 8`、`JIT_INITIAL_FRAME_CAPACITY = 64`；
- 成功原生返回会清零连续回退计数；连续回退触发 `Deoptimized` 时推进共享 JIT 纪元，使调用点 IC 失效；
- `JitFunctionState` 的 `state()`、`calls()`、`samples()`、`bails()`、`last_bail_pc()`、`enterable()`、`compiled()`、`entry_compiled()` 可供测试断言；
- `JitConfig::from_env` 读取 `OPTIVE_JIT`、`OPTIVE_JIT_THRESHOLD`、`OPTIVE_JIT_SAMPLE_THRESHOLD`、`OPTIVE_JIT_TRACE`；`JitConfig::default_without_env()` 默认 `Auto` 且不读环境；`JitConfig::off()` 关闭。

**哪些函数/指令能进 JIT**（`src/jit/lower.rs`）：

- `check_shape`：生成器直接拒绝；`frame_slots < params.len()` 或参数过多拒绝；`lightweight` 函数要求 `hot_call_argc == params.len()`；非 lightweight 函数必须满足 `heavy_jit_callable`（非生成器、非内建体、不带协作取消、无捕获环境、不使用名字表/帧跟踪/强返回类型、无变参/关键字变参、无默认值/强类型参数等）；
- `classify` 当前把异常控制流指令（`Throw`、`Rethrow`、`EnterTry`、`EndTry`、`PopTry`、`PushExc`、`ExcMatch`、`Snap`）作为**整函数不支持**（`UnsupportedKind::Exception`）；
- `is_natively_lowered` 覆盖常量、栈操作、返回、标签/跳转/`LoopCountdown`、`LoadFast`/`StoreFast`/若干融合快路径、算术/位/比较/逻辑运算、`CallSelf`、`CallGlobal`、`LoadGlobal`/`StoreGlobal`；其它可达指令（容器/结构体、部分调用形状等）在出现位置生成冷回退点（`Terminator::Bailout`），由解释器继续；
- lowering 先做 CFG 可达性与栈深分析（汇合点栈深必须一致），循环头插入 `Safepoint`；所有守卫/helper/自调用失败都有对应字节码 PC 的 `DeoptPoint { pc, stack }`，回退时影子帧槽位与操作数栈快照即完整状态；
- `JitIr` 的约定：vreg 只持有内联 `u64` 值（整数/布尔/none），JIT 帧内没有堆引用，因此 GC 不扫描 JIT 帧；跨块值通过溢出槽传递。
- **直接 `range` 循环（代码生成）**：`for (x in range(...))` 在顶层或函数中，当 callee 可识别为 `std.math.range(...)`（或通过 `use std.math.{ range }` 导入且未被遮蔽的 `range`）时，编译为使用隐藏整数计数器的直接循环，不再创建迭代器；三参数形式仅优化非零整数字面量步长（步长为 0 仍走通用路径以保留 `range` 的报错），其他 `for` 仍走通用迭代器协议。

**脚本 OSR**：顶层简单脚本在循环采样变热后，不再等待下一次 `run()`；在下一个 `H_GOTO` 回跳点（循环头），`try_script_osr_at_loop_header()` 以当前循环头 PC 和操作数栈深调用 `maybe_compile_script_at(entry_pc, entry_depth)`，把脚本字节码复制为入口在循环头的 `<script-osr>` 函数并编译，随后 `try_jit_script_call_at()` 直接从当前解释器状态进入 native。支持普通 `while`、`loop(n)`（入口栈深 1）与直接 `range` 循环；首次 `run()` 内即可完成编译和进入（`compiled >= 1`、`enters >= 1`）。不进入循环的单次短脚本不会触发 OSR 编译；编译后的脚本在后续 `run()` 可复用已编译入口（从入口 `pc=0` 时）。`load_program` 会使旧 OSR 产物失效（`script_jit = None` 等）。

**OSR 回退与复用**：native 在循环正常结束后的冷指令（如 `NewVar`、`CallGlobal`）回退时，`script_jit`、`script_jit_attempted`、`script_jit_hot` 被重置，后续新的顶层热循环可再次触发 OSR；若回退发生在循环体内部（`pc` 未越过回边），则保持 `attempted`，避免同一循环反复编译/回退。单线程且无其它就绪任务时，JIT safepoint 不再因 `should_timeslice_preempt` 直接回退，修正了串行 native 循环立即 bail 的问题。

**进入与回退**：`call_value_ex` 对 `Value::Function` 在非调试、无关键字参数时先尝试 `try_jit_heavy_call`；轻量调用点也会优先进入已编译函数。`Compiled` 状态才 `enterable()`；`Deoptimized` 保留 `compiled` 元数据供回退物化但不再接受新调用。覆盖率激活（`coverage::attach`）时测试 `coverage_active_disables_native_entry` 要求 `stats.enters == 0`，即调试/覆盖率路径不进入 native。

**诊断与测试**：

```powershell
# 解释器参考结果与 Baseline/Auto 差分
cargo test --locked --test jit_differential

# 热点升级、循环头 OSR、回退停用与重载失效
cargo test --locked --test jit_hotness

# 观察事件（stderr；格式不是稳定协议）
$env:OPTIVE_JIT_TRACE = "1"
cargo test --locked --test jit_differential jit_enters_native_code_and_bails_equivalently -- --nocapture
Remove-Item Env:OPTIVE_JIT_TRACE
```

（`jit_differential.rs` 在 `OPTIVE_JIT_TRACE` 存在时启用 `JitConfig.trace`；对 CLI 也可以设置同名变量后运行包含热点循环的 `.tive` 脚本。）

脚本 OSR 相关事件包括 `jit_event=script_hot`、`jit_event=script_osr status=compiled`（或 `skip`/`unsupported reason=...`）、`jit_event=script_enter ...`，以及回退时的 `jit_event=bail name=<script-osr> ...`。

`tests/jit_differential.rs` 在 `JitConfig { tier1_threshold: 8, loop_sample_threshold: 4, .. }` 下比较 `Off`、`Baseline`、`Auto` 的结果与错误：覆盖数值/循环/调用、精确大整数与有理数、异常/try、字符串/容器/闭包/生成器、结构体/方法、`conformance/*.tive`、溢出守卫回退、自递归帧链回退、控制流合并、安全点回退、全局读写 helper、`CallGlobal` IC、全局重绑定失效、M:N 并行 worker 结果、LoadGlobal IC 命中/失效、内联取模/除法快路径、一元与位运算边界等。修改 lowering/codegen 后至少跑它和 `jit_hotness`，并保持 `OPTIVE_JIT=off` 为稳定回退。

### 第 9 步：基准与差分测试的方法

Criterion 基准在 `benches/`：

- `cargo bench --bench optive`（`benches/optive.rs`）：`fib(35)`、`fib(30)_vm_only/reused_vm`、空循环/算术循环、`function_call_loop(50_000)`、`cold_start(compile+run,fib(30))`、`top_level_loop(1_000_000)`、`top_level_arith_loop(100_000)`、`parse(1+2*3)_x1000`、`compile+run(simple)`、`nested_loop(100x100x100)_vm_only`、`primes_seq(2..50001)`、`token_macros`、`channel_ping_20000`、`parallel_primes_to_10001`、`parallel_primes_to_50001`、`primes_to_100001` 等；
- `cargo bench --bench language_compare`（`benches/language_compare.rs`）：预编译 Optive 程序在复用单 worker VM 上的语言对照，覆盖算术/循环/调用/递归 `fib(25)`/`fib(30)`、推导式/列表、字典、字符串、JSON、异常与 `lifecycle/*`；对应 Python 脚本是 `python tools/python-language-compare.py`；
- 整进程启动对照：`cargo build --release --bin Optive` 后运行 `python tools/startup-language-compare.py`；
- CPU 采样负载：`cargo build --profile profiling --bin benchmark-analysis`，用外部采样器（如 `samply`）运行；`benchmark-analysis --list` 可列出内置负载；
- 回归门槛：`tests/bench_regression.rs` 用宽松墙钟上限抓灾难性回退；它不是精确性能测试。

对照时显式固定 JIT 模式（Criterion 默认在 `OPTIVE_JIT=auto` 下运行）：

```powershell
$env:OPTIVE_JIT = "off"
cargo bench --bench optive -- fib
Remove-Item Env:OPTIVE_JIT

cargo bench --bench optive -- fib
cargo bench --bench optive -- primes_to_100001
```

注意：

- 不同机器的绝对耗时不可横向比较；性能结论应来自同一机器的前后配对数据与中位数，并注明 JIT 模式、worker 数、构建 profile 与提交版本；
- `benches/README.md` 记录的历史数字是特定机器的点估计；其中并行扩展受物理核数、每次迭代新建线程池的启动税影响，8 worker 可能慢于 4 worker；`parallel_primes_to_10001` 只测启动税，不适合谈加速比；
- 差分测试优先于性能数字：先保证 `Off`/`Baseline`/`Auto` 在正常路径、错误路径、回退路径上结果一致，再谈加速。

## 如何验证

按你改动的范围选择：

```powershell
# 产物格式/缓存/Bundle/接口
cargo test --locked --test artifact_validation
cargo test --locked --test semantic_differential
cargo test --locked --test fuzz_frontend

# 构建 CLI 与 Bundle 运行
cargo test --locked --test cli_run
cargo test --locked --test tag_only_version

# JIT
cargo test --locked --test jit_hotness
cargo test --locked --test jit_differential

# 基准回归门槛（宽松上限）
cargo test --locked --test bench_regression

# 手工构建并校验（以 standalone_hello 为例）
cargo run --locked --bin Optive -- build examples/standalone_hello --exe --clean
```

预期：

- `artifact_validation` 的截断/变异用例全部不 panic，并且非法输入返回错误；
- `semantic_differential` 中 `internal_format_identifiers_remain_one` 断言五个格式常量仍为 `1`；`module_build_and_bundle_preserve_initialization_and_exact_values` 比较普通运行、缓存运行与 Bundle 运行的 stdout 完全一致；
- `jit_hotness` 覆盖热点升级、`Unsupported`、覆盖率禁用 native、脚本 OSR 在单次 `run()` 的循环头编译并进入 native（`script_osr_compiles_in_single_run_at_loop_header`）、连续 8 次回退后 `Deoptimized`、成功返回清零连续计数、`load_program` 使 OSR 失效；
- `jit_differential` 中 `Off`/`Baseline`/`Auto` 对同一输入返回相同结果或相同错误文本，且 `jit_enters_native_code_and_bails_equivalently` 确认确实进入 native 并发生预期回退；
- 构建后 `.optive/build/` 中存在 `modules/`、`interfaces/`、`graph.json`、`state.json`；使用 `--bundle` 时存在 `app.tivb`；使用 `--exe` 时存在 `app` 或 `app.exe`（取决于 runner 扩展名）。单独 `--exe` 不保留 `app.tivb`；同时传 `--bundle --exe` 时两者都存在。

完整门禁见[贡献指南](../contributing.md)与[测试指南](../testing.md)；`--ignored` 慢测试、并发 GC、Python 互操作与 fuzz 属于专项检查，不在默认 `cargo test` 中全部运行。

## 常见坑

- **手改生成物**：`.tivc` / `.tivi` / `.tivb`、`docs/dev/api-signatures.md`、`Optive.lock` 都应通过工具重新生成；手改会导致摘要/校验失败或 CI 检查失败。
- **把运行期 `.tivc` 缓存和 `.optive/build/modules/*.tivc` 混为一谈**：前者由 `bc_cache::cache_dir()` 决定并受 `OPTIVE_BC_CACHE` 控制；后者由 `Optive build` 写到项目 `.optive/build/`，命中条件基于 `build_digest`。
- **以为 `store` 失败是错误**：运行期 `bc_cache::store` 在不可编码形状（如泛型函数）或写文件失败时返回 `false`，不会让运行失败；但 `build` 路径对不可编码模块会直接报错。
- **改了字节码/接口/Bundle 编码却只改一边**：`encode`、`decode`、`validate`、`fuzz-corpus` 种子、`artifact_validation` 与 `semantic_differential` 都要同步；解码器必须对畸形输入返回错误而不是 panic。
- **以为 Bundle `decode` 成功就安全可运行**：容器校验和只保证字节未被意外损坏；语义校验在 `BundleImage::validate`，入口字节码还要再经 `bc_cache::decode_program` 与 `Vm::load_program` 的 `validate_program`。
- **在 `--exe` 里忘记 runner 语义**：不带 `--target` 时 runner 是当前 `Optive` 可执行文件；`--target` 会调用 `cargo build --release --bin Optive --target ...`，需要目标工具链与 `OPTIVE_RUNNER_MANIFEST_DIR`（或仓库 manifest 目录）可用；`--output` 只复制最终独立可执行产物。
- **以为单独 `--exe` 会保留 `app.tivb`**：`--exe` 只额外产出独立可执行文件，不保留 Bundle；需要两者时显式传 `--bundle --exe`。
- **把 JIT 日志格式当 API**：`OPTIVE_JIT_TRACE` 输出仅供诊断；测试应断言 `JitStats`、`JitFunctionState` 与差分结果。
- **只跑 `Auto` 不看 `Off`**：JIT 改动必须与解释器结果、错误类型和副作用顺序一致；默认对照是 `OPTIVE_JIT=off`，不是只和旧版本对比。
- **以为 OSR 只在第二次 `run()` 才发生，或以为单次短脚本也会编译**：首次 `run()` 中脚本采样变热后会在循环头按需编译一次并进入 native（见 `script_osr_compiles_in_single_run_at_loop_header`）；不进入循环的短脚本不会编译 OSR；编译后的脚本在后续 `run()` 从入口 `pc=0` 时可复用已编译入口。
- **用不同机器的基准数字证明优化**：同一机器、同一 profile、明确 JIT/worker 配置、多次测量取中位数，并报告相对变化；不要把 `benches/README.md` 的历史绝对耗时当成本机基线。

## 练习

1. 画出 `conformance/02-functions.tive` 从源码到 `.optive/build/app.tivb` 的产物链路，标出每个文件对应的生成函数与校验函数；再说明 `Optive run .optive/build/app.tivb` 会调用哪些校验。
2. 修改一个临时项目中的模块源码后连续运行 `Optive build --explain` 两次：第一次应看到 `BUILD`，第二次应看到 `HIT`；再改动它的依赖模块接口，观察依赖方的 `build_digest` 是否变化。
3. 阅读 `tests/artifact_validation.rs` 的 `artifact_decoders_survive_deterministic_truncation_and_mutation`，解释为什么测试在翻转 `TIVB` 字节后还要重新计算末尾 SHA-256。
4. 运行 `tests/jit_hotness.rs::consecutive_bails_deoptimize_native_entry` 与 `tests/jit_differential.rs::jit_enters_native_code_and_bails_equivalently`，说明 `enters == bails == 8` 与 `deopts == 1` 分别对应状态机的哪一步；为什么成功返回会清零连续回退计数。
5. 在同一台机器上分别以 `OPTIVE_JIT=off` 与默认模式运行 `cargo bench --bench optive -- fib`，记录中位数与 `OPTIVE_WORKERS`/profile；说明为什么不能把结果与 `benches/README.md` 里的历史数字直接比较。
6. 如果给 `CompiledProgram` 增加一个字段，列出需要同步检查的编码/解码/校验/测试位置（至少包括 `bc_cache` 的 `encode`/`decode`、`validate_program`、`fuzz-corpus`、`artifact_validation`、`semantic_differential`）。

## 延伸阅读

- [总体架构](../architecture.md)：产物表、二进制清单与模块职责。
- [JIT 编译层](../jit.md)：状态机、回退不变量、脚本 OSR 与设计约束。
- [测试指南](../testing.md)：GC/JIT/Python/沙箱/fuzz 专项与失败排查顺序。
- [贡献指南](../contributing.md)：版本与兼容性、单一来源、提交前检查。
- [基准说明](../../../benches/README.md)：Criterion 核、历史测量与对照方式。
- [独立可执行示例](../../../examples/standalone_hello/README.md)：`build --exe` 的真实项目用法。
- [01 · 代码地图](01-code-tour.md)、[02 · 扩展标准库与全局内建](02-extend-stdlib-and-builtins.md)、[03 · 调试与回归](03-debug-and-regression.md)：前置链路、API 元数据与故障收敛方法。
