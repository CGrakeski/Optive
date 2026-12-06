# Optive + Python 混合项目：订单计价与并行计算

Python 负责 CSV、折扣策略和输出，Optive 负责计价逻辑与 CPU 密集型计算。基础示例只使用 Python 标准库和 `optive`；四版本统计绘图另外使用 matplotlib 与 SciPy。

Python 库通过标准库 API 显式加载，模块和符号都由程序指定：

```tive
use std.language.{ Python }
let sales = Python.from("sales_io")
let reduce = Python.from("functools", "reduce")
```

这与 C FFI 先取得库句柄、再选择符号的使用方式一致，不需要专用的 Python 导入语法。

## 文件

| 文件 | 职责 |
| --- | --- |
| `main.py` | Python 主程序，加载 Optive，比较串行与多线程计算 |
| `main.tive` | Optive 主程序，导入 Python，以 `go/await` 并行计算 |
| `pricing.tive` | Optive 计价，调用 Python 折扣回调，再调用 Python 标准库 `functools.reduce` |
| `workloads.tive` | 纯 Optive 整数计算，以及串行和 `go/await` 批处理 |
| `python_workloads.py` | 同一计算内核的纯 Python asyncio、线程、多进程实现 |
| `benchmark.py` | 四版本随机化重复测量、置信区间、原始数据导出和 matplotlib 绘图 |
| `requirements-benchmark.txt` | 统计绘图依赖 |
| `test_benchmark.py` | 批内重复、检查次数校正及时间单位的统计回归检查 |
| `sales_io.py` | Python CSV 读取、折扣策略、收据输出 |
| `orders.csv` | 三笔示例订单，金额单位为分 |
| `Optive.toml` | Optive 项目入口和 Python 模块搜索目录 |

## 从 Python 启动

下面的 PowerShell 命令从仓库根目录 `D:\Optive` 执行。先把匹配解释器的 wheel 安装到该 Python 环境；以下使用本机已有的 CPython 3.13 和 Windows x64 wheel：

```powershell
& "D:\Python\Python313\python.exe" -m pip install --force-reinstall .\target\python-baseline\wheels-final\optive-0.2.0-cp313-cp313-win_amd64.whl
& "D:\Python\Python313\python.exe" .\examples\python_sales\main.py
```

如果已安装 wheel，直接运行第二条。其他机器替换解释器与 wheel 路径；wheel 必须匹配 Python 次版本、系统和架构。

一次本机实际输出如下，耗时随机器、负载和任务规模变化：

```text
Mixed Optive + Python checkout
  Keyboard x 2
  Mouse x 3
  Monitor x 1
Total: 2104.50
Shared update: Keyboard x 1 = 299.00
CPU jobs: 8, rounds/job: 500000, workers: 4
Optive serial:   0.678s
Optive parallel: 0.199s
Measured speedup: 3.41x
Checksums match: True
```

订单结算演示了回调和共享对象：Python 把列表、字典、折扣函数交给 Optive；Optive 调用 Python 策略；Python 修改原字典后，Optive 保留的函数能读到修改。

CPU 测试使用确定性的整数递推，模拟每笔订单的一批计价场景，便于复现计算负载；它不是金融风险模型。串行和并行执行完全相同的任务，并逐项校验结果。

Python 的 `ThreadPoolExecutor` 只负责分发任务。每个线程调用 Optive 的 `simulate`，桥接在执行期间释放 GIL；耗时循环全部在 Optive 中执行，因此多个原生调用可以同时计算。热循环不回调 Python；Python 函数自身仍受当前 CPython 的 GIL 约束。

可以调整线程数、任务数和每个任务的规模：

```powershell
& "D:\Python\Python313\python.exe" .\examples\python_sales\main.py --workers 4 --jobs 16 --rounds 1000000
```

比较时保持 `jobs`、`rounds` 相同，只改变 `workers`。任务太小时调度与跨界开销可能抵消并行收益；输出是一次运行的直观比较，不是严格的性能基准。

## 从 Optive 启动

使用当前源码构建的 CLI，以及与所选 Python 匹配的后端。下面以 debug 构建为例；已有 release 构建时，把命令中的 `debug` 改为 `release`：

```powershell
cargo build --locked --bin Optive
$env:OPTIVE_WORKERS = "4"
& .\target\debug\Optive.exe --python "D:\Python\Python313\python.exe" run .\examples\python_sales
```

CLI 从可执行文件旁的 `python/cp313/` 加载匹配后端。源码环境缺少该后端时，可先在仓库根目录执行：

```powershell
& "D:\Python\Python313\python.exe" .\tools\build-python-backend.py
```

此入口先调用自定义 Python 模块读取 CSV 和输出收据，再由 Optive 的原生 M:N 调度器执行 `go/await`：

```tive
var tasks = []
for (seed in std.math.range(1, jobs + 1)) {
    tasks.append(go simulate(seed, rounds))
}
[await task for (task in tasks)]
```

先提交所有任务，再等待结果，允许不同任务同时运行。末尾输出 `Optive go/await checksums match: true`。

Python 入口通过多个宿主线程调用 Optive 来展示并行；Optive 入口通过自身的 `go/await` 展示并行。所有 Engine 代理都在 `with optive.Engine()` 生命周期内使用。

## 四版本折线图与统计误差

从仓库根目录安装统计绘图依赖，然后运行：

```powershell
& "D:\Python\Python313\python.exe" -m pip install -r .\examples\python_sales\requirements-benchmark.txt
& "D:\Python\Python313\python.exe" .\examples\python_sales\benchmark.py --show
```

省略 `--show` 时会保存图表，不弹出窗口。Windows 的 asyncio 事件循环需要本地 socketpair，多进程也需要本机 IPC；请在允许这些本地通信的普通终端运行。

四条曲线对应：

| 曲线 | 实现 |
| --- | --- |
| Optive + Python threads | Python 线程池调度 Optive `simulate`，桥接在计算时释放 GIL |
| Pure Python / asyncio | `asyncio.gather` 调度纯 Python 协程，在事件循环线程运行相同内核 |
| Pure Python / threads | `ThreadPoolExecutor` 执行纯 Python 内核 |
| Pure Python / multiprocessing | `ProcessPoolExecutor` 使用 `spawn`，在独立 Python 进程执行相同内核 |

横轴是**总模拟场景数 = 任务数 × 每任务迭代次数**，不是 CSV 文件大小。默认固定 8 个任务和 4 个工作线程/进程，每任务依次计算 1 万、2.5 万、5 万、10 万、25 万、50 万轮，总数据量为 8 万至 400 万个模拟场景。四个版本使用相同种子、整数计算顺序、任务划分和返回值，并逐次检查校验和相同。

asyncio 版本没有把计算偷偷转移给线程或进程。这个 CPU 内核没有 I/O 挂起点，协程会在事件循环线程中完成计算，因此不能凭 `async` 使纯 Python CPU 运算并行。这与 [Python asyncio 官方文档](https://docs.python.org/3.13/library/asyncio-dev.html#running-blocking-code)描述的执行模型一致。多进程版本则可以利用多个 CPU 核心，测试不会预设它比混合版慢。

### 测量口径

- **稳态耗时**：先启动并预热解释器、模块、事件循环、全部线程及进程。计时包含任务提交、调度、Optive 桥接或进程序列化/通信、计算及结果回传；排除首次启动、预热、正确性检查和绘图。该图不能用来比较冷启动速度。
- **独立测量批次**：每个 session 是一个新宿主进程，重新建立 Engine 和所有池，每种方法、每个数据量产生一个观测值。数据量和方法的执行顺序分别随机打乱，随机种子固定并保存。
- **短任务批量计时**：单独的预试验决定每个数据量的批量重复次数，使最快方法的观测时间约至少为 0.1 秒。同一个数据量四种方法使用相同重复次数；总耗时除以次数，得到一次负载的耗时。内部重复不会被当成独立样本，预试验也不进入最终统计。
- **误差条和阴影**：表示均值的 Student t 置信区间，采用 Bonferroni 校正，使预设全部数据点、四种方法以及所有检查时点构成的区间族具有近似 95% 的同时覆盖率。临界值由 [SciPy `stats.t`](https://docs.scipy.org/doc/scipy/reference/generated/scipy.stats.t.html)计算。
- **事先声明检查时点**：默认只在 30、60、120 个 session 后检查精度。全部数据点的置信区间半宽都不超过各自均值的 5% 时结束。多次检查已计入校正，不采用反复查看普通 95% 区间后随意停止的规则。
- **保留噪声**：不删除异常值，也不取最快的一次。达到最大样本数仍未达到目标时照实保存误差、将 `precision_target_met` 记为 `false`，并以退出码 2 提示；不会把宽区间画窄。

置信区间依赖 session 观测的独立性与均值近似正态等统计假设。新建进程能隔离池和运行时状态，但不能消除机器温度、后台负载或系统性偏差；区间不是单次运行耗时的波动范围，也不是所有机器的性能保证。比较时应关闭其他重负载程序。这里比较的是执行模型与这两个语言实现的整体成本，不能把全部差距都归因于 GIL。

所有输出默认保存在 `examples/python_sales/benchmark_results/`：

| 文件 | 内容 |
| --- | --- |
| `comparison.png` | 带置信区间的四版本折线图 |
| `comparison.svg` / `comparison.pdf` | 可缩放、可导出的图表 |
| `results.json` | 原始观测、预试验、汇总、精度判定、环境与内核源码哈希 |
| `raw.csv` | 每个 session、方法和数据量的测量明细 |
| `summary.csv` | 均值、标准差、样本数及置信区间 |

自定义数据量或检查时点：

```powershell
& "D:\Python\Python313\python.exe" .\examples\python_sales\benchmark.py --workers 4 --jobs 8 --rounds 10000,50000,100000,500000 --looks 30,60,120 --relative-ci 0.05 --show
```

只重绘已有结果，不重新计时：

```powershell
& "D:\Python\Python313\python.exe" .\examples\python_sales\benchmark.py --plot-only .\examples\python_sales\benchmark_results\results.json --show
```

优化前的本机正式测量使用 CPython 3.13.15、4 个工作线程/进程、8 个任务，共完成 120 个 session 和 2,880 个计时观测。400 万场景处的结果如下；误差为经过全部数据点和检查次数校正的 95% 同时置信区间半宽：

| 实现 | 均值 ± 置信区间半宽 |
| --- | --- |
| Optive + Python 线程 | 228.44 ± 14.89 ms |
| 纯 Python asyncio | 665.44 ± 38.02 ms |
| 纯 Python 线程 | 639.82 ± 35.91 ms |
| 纯 Python 多进程 | 196.15 ± 15.16 ms |

此次全图最宽相对半宽为 **10.15%**，出现在 20 万场景的多进程版本，未达到额外设置的 5% 精度目标。结果文件明确保留 `precision_target_met: false`。这份数据支持展示测得的不确定性，不应写成“所有点的误差小于 5%”。纯 Python 多进程在最大负载处的均值也低于混合版；本例没有为了突出混合版而修改算法或筛掉不利结果。

### VM 优化后，仅重测混合版

更新后的图见 [optimized/comparison.png](benchmark_results/optimized/comparison.png)，另有 [SVG](benchmark_results/optimized/comparison.svg)、[PDF](benchmark_results/optimized/comparison.pdf) 和 [原始结果](benchmark_results/optimized/results.json)。

混合版重新测量了固定 120 个独立进程批次，沿用相同的 4 个工作线程、8 个任务、6 个数据量、批内重复次数和计算内核。三个纯 Python 版本的原始观测及其统计结果完整复用上一次测量；它们与新混合版属于不同时间的测量批次，不能作为同轮配对比较。图下注明了这一点。

400 万场景处，更新后的混合版为 **121.78 ± 2.37 ms**，沿用的纯 Python asyncio、线程和多进程分别为 **665.44 ± 38.02 ms**、**639.82 ± 35.91 ms**、**196.15 ± 15.16 ms**。误差继续使用保守的 95% 同时置信区间；旧 Python 数据的较宽区间仍然保留，全图依然未达到 5% 相对半宽目标。

只重绘这份更新后的结果：

```powershell
& "D:\Python\Python313\python.exe" .\examples\python_sales\benchmark.py --plot-only .\examples\python_sales\benchmark_results\optimized\results.json --output .\examples\python_sales\benchmark_results\optimized
```

运行统计回归检查：

```powershell
& "D:\Python\Python313\python.exe" -m unittest discover -s .\examples\python_sales -p test_benchmark.py -v
```
