# JIT 编译层

Optive 的执行层由**字节码解释器**与 **T1 baseline JIT** 组成。解释器是参考语义；JIT 只加速热点函数与顶层简单循环，遇到无法安全编译的形状、异常路径或类型不匹配时回退解释器，结果必须与 `OPTIVE_JIT=off` 一致。

当前主分支默认 `OPTIVE_JIT=auto`，无需切到 `feat/jit` 分支。`Auto` 在 M1 阶段与 `Baseline` 行为一致：先完成 T1，后续 T2 分层仍按里程碑推进；不会因为名称里有 `auto` 就承诺当前已有完整 T2。

## 模式与配置

| 环境变量 | 取值 / 默认 | 说明 |
| --- | --- | --- |
| `OPTIVE_JIT` | `off` / `baseline` / `auto`，默认 `auto` | `off` 完全不计热点、不编译；无法识别时告警并回退 `auto` |
| `OPTIVE_JIT_THRESHOLD` | 正整数，默认 `1024` | 函数入口调用次数达到该值触发 T1 编译 |
| `OPTIVE_JIT_SAMPLE_THRESHOLD` | 正整数，默认 `64` | 预算采样累计达到该值视为存在热循环 |
| `OPTIVE_JIT_TRACE` | `1` / `true` / `on` / `yes` | 向 stderr 输出 `jit_event=...`（如 `compile`、`script_osr`） |

配置定义在 `src/jit/mod.rs` 的 `JitConfig`，每个 `Vm` 一份；`fork_worker` 复制配置但重置统计。`OPTIVE_JIT=baseline` 与 `auto` 都启用 T1，便于把未来分层策略与现有 baseline 行为分开测试。

## 热点与状态机

```text
Cold ──(入口调用阈值 / 循环采样阈值)──▶ Hot ──▶ Compiled
                                            └─▶ Unsupported（保持解释执行）
Compiled ──(连续回退达到 BAIL_DEOPT_STREAK=8)──▶ Deoptimized（不再进入 native）
```

- **轻量热点计数**：函数入口调用计数 + 预算耗尽的循环采样；每函数使用原子计数，JIT 关闭时不计热点；
- **T1 编译入口**：`lower::lower_function` 生成 `JitIr`，`codegen::compile_ir` 通过 Cranelift 生成 native 入口并挂到 `JitFunction`；
- **调用点进入 native**：解释器在轻量调用 / 自调用等热点路径优先进入已编译函数；
- **回退不变量**：凡 T1 未覆盖或运行时守卫失败的路径，都通过 `DeoptPoint` 回到解释器继续执行，不改变语言语义；
- **连续回退停用**：原生入口连续回退达到阈值后转入 `Deoptimized`，避免每次调用都白付「进入 native + 物化回退帧」；成功原生返回会清零连续计数；
- **脚本 OSR**：顶层简单脚本在循环采样变热后，在下一个 `H_GOTO` 回跳点（循环头）直接从当前解释器状态（循环头 PC 与操作数栈深）编译整个脚本为 `<script-osr>` 并进入 native；支持普通 `while`、`loop(n)`（入口栈深 1）与直接 `range` 循环。首次 `run()` 内即可完成编译和进入（`compiled >= 1`、`enters >= 1`）；不进入循环的单次短脚本不会触发编译；编译后的脚本在后续 `run()` 可复用已编译入口（从入口 `pc=0` 时）。`load_program`/重新装载会使旧 OSR 产物失效。
- **函数内循环 OSR**：轻量函数与重函数内的热循环采样变热后，入口编译照常进行，同时登记 `func_osr_pending`；在下一个 `H_GOTO` 回跳点以 `lower::stack_depth_at` 静态求出的入口栈深与当前帧局部槽编译（或复用缓存）OSR 变体并切入 native，不再等待下一次函数调用。OSR 变体拒绝可达 `CallSelf`（其原生调用约定会忽略带 `entry_slots` 的入口）。重函数仅在当前帧无额外词法作用域帧时允许原地 OSR。
- **OSR 预填槽位**：宿主帧局部槽或入口栈槽持有不可内联（堆）值时通常拒绝进入 native；若编译后的 IR 从未引用该槽（无 `LoadSlot`/`StoreSlot`），则以占位 `none` 预填并在回退/成功写回时跳过该槽，保留解释器原值（脚本 OSR 与函数 OSR 均适用）。
- **入口整数守卫特化**：OSR 变体的预填局部槽在入口预头块一次性执行 `UnboxInt` 守卫（失败回退到入口 PC 的完整栈快照）；守卫成功后值种类数据流把对应槽位视为内联整数，循环体内重复的 `UnboxInt` 被消除。普通入口的形参/局部槽也通过 `UnboxInt` 成功事实做同类槽位种类细化。
- **OSR 回退**：native 在循环正常结束后的冷指令（如 `NewVar`、`CallGlobal`）回退时，允许后续新的顶层热循环再次触发 OSR；若在循环体内部回退，则保持 `attempted`，避免同一循环反复编译。单线程且无其它就绪任务时，JIT safepoint 不再因 `should_timeslice_preempt` 直接回退，串行 native 循环可正常执行。

初始 native scratch 预留 64 帧；更深的调用栈由宿主扩容并经解释器重入。阈值、回退与 OSR 细节见 `src/jit/mod.rs`、`src/jit/lower.rs`、`src/runtime/vm.rs` 中的 `JitFunctionState` / `DeoptPoint`。

## 文件地图

| 文件 | 职责 |
| --- | --- |
| `src/jit/mod.rs` | 模式、配置、函数状态机、热点计数、编译/回退/OSR 状态与统计 |
| `src/jit/ir.rs` | `JitIr`、可编译指令与回退点表示 |
| `src/jit/lower.rs` | 从字节码函数降低到 JIT IR，判定可编译范围与不支持原因 |
| `src/jit/codegen.rs` | Cranelift 编译、原生入口与辅助符号调用 |
| `src/jit/runtime.rs` | JIT 运行期 helper、调用目标与宿主交互 |
| `src/jit/values.rs` | JIT 值表示、调用目标与内联值判定 |

## 直接 `range` 循环

`for (x in range(...))` 在顶层或函数中，当可被代码生成识别为 `std.math.range(...)`（或通过 `import std.math.{ range }` 导入且未被遮蔽的 `range`）时，编译为使用隐藏整数计数器的直接循环，不再创建迭代器。三参数形式仅优化非零整数字面量步长（步长为 0 仍走通用路径以保留 `range` 的报错）；其他 `for` 仍使用通用迭代器协议。

## 诊断与验证

```powershell
# 解释器 / baseline / 默认模式对照
OPTIVE_JIT=off cargo test --locked --test jit_differential
OPTIVE_JIT=baseline cargo test --locked --test jit_hotness

# 观察热点升级与脚本 OSR 事件
$env:OPTIVE_JIT_TRACE = "1"
cargo run --locked --release --bin Optive -- -c "loop (100000) { }"
```

`OPTIVE_JIT_TRACE=1` 时脚本 OSR 会输出 `jit_event=script_osr status=compiled`、`jit_event=script_enter ...`；回退时输出 `jit_event=bail name=<script-osr> ...`。形状不支持或被保守拒绝时输出 `jit_event=script_osr status=skip|unsupported ...`。日志仅供诊断，格式不是稳定协议。

指标采样实现位于 `src/runtime/metrics.rs`（opcode / 调用 / GC 慢路径采样）。当前 CLI 不会自动挂载 metrics；嵌入或测试需要调用 `metrics::attach(&mut vm)`，执行后用 `metrics::take_report(&vm)` 读取报告。`OPTIVE_METRICS` 只是 `metrics::env_enabled()` 的读取约定，单独在 CLI 前设置不会产生报告。

Criterion 基准默认在 JIT 下运行；对照时显式设置 `OPTIVE_JIT=off` 或 `baseline`：

```powershell
cargo bench --bench optive -- fib
OPTIVE_JIT=off cargo bench --bench optive -- fib
```

回归测试：

- `tests/jit_hotness.rs`：热点阈值、脚本 OSR 在单次 `run()` 的循环头编译并进入 native（`script_osr_compiles_in_single_run_at_loop_header`）、重载失效、回退计数等；
- `tests/jit_differential.rs`：在 JIT 与解释器模式下比较结果与回退行为；
- `tests/bench_regression.rs`：宽松墙钟上限，捕捉灾难性性能回退而非微抖动；
- `tests/fast_integer_stores.rs`、`tests/fused_integer_ops.rs` 等运行时优化回归；
- `tests/jit_osr_slots.rs`：OSR 对未引用堆槽的进入、引用堆槽时的安全跳过、入口整数守卫对非整数种子回退的语义一致性。

性能数字与基线说明见 `benches/README.md`。不同机器的绝对耗时不可直接横向比较；回归判断应使用同一机器的前后配对数据。

## 设计约束

1. **语义一致**：任何 JIT 快路径都必须与解释器结果、错误类型和副作用顺序一致；不能内联的值或异常路径交给解释器；
2. **回退有界**：可回退不等于无限重试 native；连续回退会停用该函数的 native 入口；
3. **编译成本可控**：首次 `run()` 只在脚本真正进入热循环时于循环头按需编译一次，不进入循环的短脚本不编译；循环正常结束后的冷回退允许后续新热循环再次 OSR，循环体内回退不反复编译；模块重载使旧 OSR 失效；
4. **可诊断**：`OPTIVE_JIT_TRACE` 与统计用于定位编译、回退和 OSR，不应依赖日志格式做程序输入；
5. **默认安全**：`OPTIVE_JIT=off` 必须始终可作为语义对照与故障排查的稳定回退。
