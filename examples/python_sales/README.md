# Optive + Python 混合项目：订单计价与并行计算

Python 负责 CSV、折扣策略和输出，Optive 负责计价逻辑与 CPU 密集型计算。基础示例只使用 Python 标准库和 `optive`；四版本统计绘图另需 `matplotlib` 与 `scipy`（见 `requirements-benchmark.txt`）。

Python 库通过标准库 API 显式加载，模块和符号由程序指定：

```tive
import std.language.{ Python }
let sales = Python.from("sales_io")
let reduce = Python.from("functools", "reduce")
```

这与 C FFI 先取得库句柄、再选择符号的方式一致，不需要专用 Python 导入语法。

## 文件

| 文件 | 职责 |
| --- | --- |
| `main.py` | Python 主程序：加载 Optive，比较串行与多线程计算 |
| `main.tive` | Optive 主程序：导入 Python，以 `go` / `await` 并行计算 |
| `pricing.tive` | Optive 计价：调用 Python 折扣回调，再调用 `functools.reduce` |
| `workloads.tive` | 纯 Optive 整数计算，以及串行和 `go` / `await` 批处理 |
| `python_workloads.py` | 同一计算内核的纯 Python asyncio、线程、多进程实现 |
| `benchmark.py` | 四版本随机化重复测量、置信区间、原始数据导出与绘图 |
| `requirements-benchmark.txt` | 统计绘图依赖 |
| `test_benchmark.py` | 批内重复、检查次数校正及时间单位的统计回归检查 |
| `sales_io.py` | Python CSV 读取、折扣策略与收据输出 |
| `orders.csv` | 三笔示例订单，金额单位为分 |
| `Optive.toml` | 项目入口与 Python 模块搜索目录 |

## 准备 Python 包与后端

从仓库根目录用目标 CPython（3.12–3.15，常规 GIL、带共享库）构建并安装 wheel：

```powershell
python -m pip install maturin
python -m maturin build --locked --release --out target/wheels
$wheel = (Get-ChildItem target/wheels/optive-*.whl | Select-Object -First 1).FullName
python -m pip install --force-reinstall $wheel
```

Linux / macOS 可用 `python -m pip install --force-reinstall target/wheels/optive-*.whl`。wheel 使用 abi3 通用 ABI，支持 CPython 3.12–3.15；操作系统与 CPU 架构仍需匹配。从 Python 侧启动只需要 wheel；若要从 Optive 入口启动，还需用同一解释器构建后端：

```powershell
python tools/build-python-backend.py
```

完整的解释器选择、配置与限制见[Python 双向互操作](../../docs/user/python.md)。

## 从 Python 启动

```powershell
python examples/python_sales/main.py
python examples/python_sales/main.py --workers 4 --jobs 16 --rounds 1000000
```

`--workers` 为线程数，`--jobs` 为任务数，`--rounds` 为每个任务的迭代规模。输出包含串行与并行耗时、加速比以及校验和一致性；数值随机器与负载变化。

订单结算演示回调和共享对象：Python 把列表、字典与折扣函数交给 Optive；Optive 调用 Python 策略；Python 修改原字典后，Optive 保留的函数能读到修改。CPU 测试使用确定性整数递推，模拟每批订单的计价场景；串行与并行执行相同任务并逐项校验结果。

Python 的 `ThreadPoolExecutor` 只负责分发任务。每个线程调用 Optive 的 `simulate`，桥接在执行期间释放 GIL；耗时循环全部在 Optive 中执行，因此多个原生调用可以同时计算。热循环不回调 Python；Python 函数自身仍受当前 CPython 的 GIL 约束。比较时保持 `jobs`、`rounds` 相同，只改变 `workers`；任务太小时调度与跨界开销可能抵消并行收益。

## 从 Optive 启动

使用当前源码构建的 CLI 与匹配的 Python 后端。下面以 debug 构建为例；已有 release 构建时把 `debug` 改为 `release`：

```powershell
cargo build --locked --bin Optive
$env:OPTIVE_WORKERS = "4"
./target/debug/Optive.exe --python python run ./examples/python_sales
```

Linux / macOS 将可执行文件路径换成 `./target/debug/Optive`。该入口先调用自定义 Python 模块读取 CSV 与输出收据，再由 Optive 的原生 M:N 调度器执行 `go` / `await`：

```tive
var tasks = []
for (seed in std.math.range(1, jobs + 1)) {
    tasks.append(go simulate(seed, rounds))
}
[await task for (task in tasks)]
```

先提交所有任务，再等待结果，允许不同任务同时运行。末尾输出 `Optive go/await checksums match: true`。所有 `Engine` 代理都在 `with optive.Engine()` 生命周期内使用。

## 四版本统计基准与绘图

安装统计绘图依赖并运行：

```powershell
python -m pip install -r examples/python_sales/requirements-benchmark.txt
python examples/python_sales/benchmark.py
```

默认只保存图表；加 `--show` 弹出窗口。Windows 的 asyncio 事件循环需要本地 socketpair，多进程也需要本机 IPC；请在允许这些本地通信的普通终端运行。

四条曲线对应：

| 曲线 | 实现 |
| --- | --- |
| Optive + Python threads | Python 线程池调度 Optive `simulate`，桥接在计算时释放 GIL |
| Pure Python / asyncio | `asyncio.gather` 调度纯 Python 协程，在事件循环线程运行相同内核 |
| Pure Python / threads | `ThreadPoolExecutor` 执行纯 Python 内核 |
| Pure Python / multiprocessing | `ProcessPoolExecutor` 使用 `spawn`，在独立 Python 进程执行相同内核 |

横轴是**总模拟场景数 = 任务数 × 每任务迭代次数**，不是 CSV 文件大小。默认固定 8 个任务、4 个工作线程/进程，每任务依次计算 1 万、2.5 万、5 万、10 万、25 万、50 万轮（总场景数 8 万至 400 万）。四个版本使用相同种子、整数计算顺序、任务划分与返回值，并逐次检查校验和相同。

### 测量口径

- **稳态耗时**：先启动并预热解释器、模块、事件循环、全部线程及进程；计时包含任务提交、调度、Optive 桥接或进程序列化/通信、计算及结果回传，排除首次启动、预热、正确性检查与绘图。该图不比较冷启动速度。
- **独立测量批次**：每个 session 是新宿主进程，重新建立 Engine 与所有池；数据量和方法的执行顺序分别随机打乱，随机种子固定并保存。
- **短任务批量计时**：预试验决定每个数据量的批内重复次数，使最快方法的观测时间约至少 0.1 秒；同一数据量四种方法使用相同重复次数，总耗时除以次数得到一次负载耗时。批内重复不计为独立样本，预试验不进入最终统计。
- **误差条与阴影**：表示均值的 Student t 置信区间，采用 Bonferroni 校正，使全部数据点、方法与检查时点构成的区间族具有近似 95% 的同时覆盖率。临界值由 SciPy `stats.t` 计算。
- **事先声明检查时点**：默认只在 30、60、120 个 session 后检查精度；全部数据点的置信区间半宽都不超过各自均值的 5% 时结束。多次检查已计入校正，不采用反复查看普通 95% 区间后随意停止的规则。
- **保留噪声**：不删除异常值，也不取最快的一次。达到最大样本数仍未达标时照实保存误差、将 `precision_target_met` 记为 `false`，并以退出码 2 提示；不会把宽区间画窄。

置信区间依赖 session 观测的独立性与均值近似正态等统计假设。新进程能隔离池和运行时状态，但不能消除机器温度、后台负载或系统性偏差；区间不是单次运行耗时的波动范围，也不是所有机器的性能保证。这里比较的是执行模型与两个语言实现的整体成本，不能把全部差距都归因于 GIL。

所有输出默认保存在 `examples/python_sales/benchmark_results/`（已在 `.gitignore` 中忽略，不随仓库分发）：

| 文件 | 内容 |
| --- | --- |
| `comparison.png` | 带置信区间的四版本折线图 |
| `comparison.svg` / `comparison.pdf` | 可缩放、可导出的图表 |
| `results.json` | 原始观测、预试验、汇总、精度判定、环境与内核源码哈希 |
| `raw.csv` | 每个 session、方法与数据量的测量明细 |
| `summary.csv` | 均值、标准差、样本数及置信区间 |

自定义数据量或检查时点：

```powershell
python examples/python_sales/benchmark.py --workers 4 --jobs 8 --rounds 10000,50000,100000,500000 --looks 30,60,120 --relative-ci 0.05 --show
```

只重绘已有结果，不重新计时：

```powershell
python examples/python_sales/benchmark.py --plot-only examples/python_sales/benchmark_results/results.json --show
```

`--output DIR` 可改变输出目录；`--seed` 固定随机种子。若把不同时间或不同配置测得的结果放在一起，请像比较任何统计图一样说明测量批次差异，不要当作同轮配对数据。

## 统计回归检查

```powershell
python -m unittest discover -s examples/python_sales -p "test_benchmark.py" -v
```
