# polyrhythm_lab

用**精确有理数**描述复节奏（polyrhythm）的小工具：把 `3:4:5` 画成 ASCII 网格，算出脉冲之间**精确**的重合点，并可以导出一段真的能听的 WAV 点击轨。

这个示例专门用来展示 Optive 的精确数值：整条时间轴从头到尾不经过浮点。

```text
$ Optive run examples/polyrhythm_lab -- 3:4:5

polyrhythm 3:4:5
  60 steps/cycle · 4000 ms · 66.67 ms/step

    │0           1           2           3           4           5
  3 │●···· ····· ····· ····· ●···· ····· ····· ····· ●···· ····· ····· ·····
  4 │●···· ····· ····· ●···· ····· ····· ●···· ····· ····· ●···· ····· ·····
  5 │●···· ····· ··●·· ····· ····● ····· ····· ·●··· ····· ···●· ····· ·····
  Σ │3···· ····· ····· ····· ····· ····· ····· ····· ····· ····· ····· ·····

  exact hit times (fraction of one cycle):
     3  0, 1/3, 2/3
     4  0, 1/4, 1/2, 3/4
     5  0, 1/5, 2/5, 3/5, 4/5

  exact coincidences:
    3 ∩ 4 → 0
    3 ∩ 5 → 0
    4 ∩ 5 → 0
```

可约分的组合才是这个工具真正想说明的：

```text
$ Optive run examples/polyrhythm_lab -- demo

polyrhythm 4:6
  12 steps/cycle · 4000 ms · 333.33 ms/step
  ...
  exact coincidences:
    4 ∩ 6 → 0, 1/2

polyrhythm 6:9
  18 steps/cycle · 4000 ms · 222.22 ms/step
  ...
  exact coincidences:
    6 ∩ 9 → 0, 1/3, 2/3
```

`4 ∩ 6` 命中 `1/2`、`6 ∩ 9` 命中 `1/3` 与 `2/3`，都来自有理数的交叉相乘比较（`ka * b == kb * a`），而不是浮点近似。用浮点写这类判定，`2/6` 和 `1/3` 是否相等取决于你算了哪条路径。

## 用法

```powershell
# 默认演示：3:4、4:6、6:9 与三条欧几里得节奏
Optive run examples/polyrhythm_lab

# 单条复节奏
Optive run examples/polyrhythm_lab -- 3:4:5

# 换周期长度、导出点击轨
Optive run examples/polyrhythm_lab -- 6:9 --cycle-ms 6000 --wav groove.wav

# 欧几里得节奏（Bjorklund），可旋转起点
Optive run examples/polyrhythm_lab -- euclid 5 13 --rotate 1

# 机器可读输出
Optive run examples/polyrhythm_lab -- 3:4:5 --json
```

| 选项 | 说明 |
| --- | --- |
| `--cycle-ms N` | 一个完整周期的长度，默认 `4000`，范围 `500..60000` |
| `--rate N` | WAV 采样率，默认 `22050`，范围 `8000..96000` |
| `--wav PATH` | 写出 16-bit 单声道 PCM 点击轨 |
| `--json` | 输出 JSON 报表 |
| `-h`, `--help` | 帮助 |

复节奏最多 6 条脉冲，每条 `1..64` 下。周期步数是所有脉冲数的**最小公倍数**，所以 `3:4:5` 需要 60 步，`6:9` 只需要 18 步。

`Optive run` 会把工作目录切到项目根，`--wav` 的相对路径因此相对于 `examples/polyrhythm_lab/`。

## 实现

```text
src/rhythm.tive   有理数网格、重合分析、ASCII 渲染
src/wav.tive      点击音合成、PCM 编码、WAV 封装
src/main.tive     CLI、报表、demo / euclid 模式
tests/rhythm_test.tive
```

几个实现选择：

- **位置**：第 `k` 次击打就是 `k / count`。`hit_steps` 把它映射到 `0..steps-1` 的整数步；因为 `count` 整除 `steps`，除法结果是精确整数。
- **重合**：`shared_hits(a, b)` 对每一对击打做交叉相乘，只有数学上相等的分数才对上。
- **采样**：`sample = k * rate * cycle_ms / (count * 1000)`，全程保持有理数；落盘前用 `int(...)` 向零截断取整（这里都是非负数，等价于取整一次）。几十万采样之后也不会累积漂移。
- **WAV 头**：44 字节头用 `std.bin.pack("<4sI4s4sIHHIIHH4sI", ...)` 一次生成，不再手写 `push_u16`/`push_u32` 拆字节。
- **PCM 编码**：16-bit PCM 是**有符号**的，逐样本按补码拆小端字节（`s & 0xFF`、`(s >> 8) & 0xFF`）；8-bit 才需要 `+128` 偏置。逐样本编码而不是每样本调 `pack`，否则 18 万个样本会慢得多。
- **并发**：每个脉冲的轨道由 `go render_track(...)` 独立渲染，主线程 `await` 后逐样本混音。这是真实的 CPU 并行，不是把任务包装成语法糖。
- **生成器**：欧几里得模式用 `func` 函数体里的 `yield` 惰性产生每一步（函数体出现 `yield` 即自动成为生成器）。循环处直接 `for (k in range(n))`；只有 `join` 需要具体列表时才 `to_list(euclid_cells(...))`，因为 `join` 不接受迭代器。
- **字符串**：报表和 `Stopwatch` 的耗时都用 f-string，例如 `f"  {steps} steps/cycle · {cycle_ms} ms · {step_ms:.2f} ms/step"`，不再用 `+` 和 `floatstring`。
- **资源清理**：WAV 渲染包在 `with (Stopwatch(...))` 里，`__exit__` 在正常返回或异常时都会打印耗时。
- **`defer`**：入口注册一次，退出前打印 `done.`；`--json` 模式下跳过，保证输出能被直接解析。
- **`for ... else`**：`has_inner_coincidence` 用「找到 `break` 就不进 `else`」判断整个周期内有没有内部重合。

## 测试

```powershell
cd examples/polyrhythm_lab
Optive test
Optive check
```

测试覆盖：LCM 周期、步映射、`4:6` 与 `6:9` 的精确重合、有理数相等、每步击打计数。

## 限制

- 音频是点击轨，不是完整编曲：没有速度曲线、没有 swing、没有音符时值。
- 一次只渲染一个周期；要循环播放请让播放器 loop。
- WAV 是 16-bit 单声道，够用来听清每个脉冲的落点，不适合当音乐成品。
