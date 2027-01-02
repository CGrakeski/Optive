# 05 Python 互操作：双向调用、配置与边界

Optive 可以在两个方向上与 CPython 协作：

1. **Optive 调 Python**：用 `std.language.Python.from(...)` 加载真实 CPython 模块，把 Optive 函数作为回调传给 Python，或用 `functools.reduce` 反过来调用 Optive；
2. **Python 调 Optive**：在 Python 里 `import optive`，用 `optive.Engine` 加载 `.tive` 模块、求值源码、调用导出函数并传递对象代理。

两条路都依赖一个**独立构建的本地 Python 后端**；它使用 abi3 通用 ABI，一份动态库支持 CPython 3.12–3.15。`task build` 会把后端构建到 `target/release/python/abi3/`，`task publish` 随发布目录把它放到 `python/abi3/`；单独的可执行文件开箱调用会明确报错（如 `Python backend is not installed`）。本章先构建与验证它，再分别走通两个方向，最后说明权限限制与排错。

## 本章目标

- 知道 Python 互操作对 CPython 版本、构建类型与共享库的要求；
- 会用 `tools/build-python-backend.py` 构建后端，会用 `tools/validate-python-bridge.py` 验证；
- 会在 Optive 里用 `Python.from(module[, symbol])` 调用 Python，并处理回调、异常与显式拷贝；
- 会配置 `Optive.toml` 的 `[python]`，理解解释器与后端的查找顺序；
- 会构建/安装 `optive` wheel，用 `optive.Engine` 的 `load`/`eval` 调用 Optive，理解代理身份、异常与生命周期；
- 知道为什么 `--sandbox`、`--no-network`、`--no-ffi` 会拒绝 Python 互操作，并能排查常见错误。

## 前置知识

- 完成[第 03 章](03-projects-and-tooling.md)；Python 侧示例需要[第 01、02 章](02-data-modeling-and-modules.md)的 `.tive` 函数、结构体与导出语法；
- 本机有 CPython **3.12–3.15** 的常规 GIL 构建（非 debug、带共享库），并能运行 `python --version`；
- 已构建 Optive CLI：`./target/release/Optive.exe --version` 输出 `Optive 0.2.0`；
- 本章命令默认在仓库根目录执行；Python 命令中的 `python` 指你选定的那个 CPython 解释器。

> 默认构建启用 `python` feature，但普通 Optive 脚本不会链接或启动 Python；**只有首次跨界调用**才按需探测并加载 CPython 与后端。只执行 `cargo build` 不会构建后端，单独的可执行文件也不附带后端；`task build` / `task publish` 会自动构建通用 abi3 后端，也可以按本章手动构建或通过 `OPTIVE_PYTHON_BACKEND` 指定它。

## 分步操作

### 第 1 步：检查 Python 并构建后端

先确认解释器版本与构建类型：

```powershell
python --version
python -c "import sysconfig; print('GIL disabled:', bool(sysconfig.get_config_var('Py_GIL_DISABLED'))); print('debug:', bool(sysconfig.get_config_var('Py_DEBUG')))"
```

预期 `python --version` 显示 `Python 3.12.x` 到 `3.15.x` 之间的版本，后两行都是 `False`。自由线程（无 GIL）构建与 debug 构建目前不被支持，构建脚本会直接拒绝。

后端使用 abi3 通用 ABI：用任意受支持的 CPython 3.12–3.15 构建一次，即可被 CPython 3.12–3.15 的运行时加载：

```powershell
# debug 后端：配合 ./target/debug/Optive.exe（或 target/debug/Optive）
python tools/build-python-backend.py

# release 后端：配合 ./target/release/Optive.exe
python tools/build-python-backend.py --release
```

脚本会设置 `PYO3_PYTHON` 并构建 `optive-python` 动态库，然后复制到：

```text
target/<profile>/python/abi3/<后端库文件>
```

Windows 上库文件名是 `_optive.dll`；Linux 是 `lib_optive.so`，macOS 是 `lib_optive.dylib`。release CLI 对应 `target/release/python/abi3/`。脚本最后会打印实际复制的目标路径；可用 `--output DIR` 指定其他输出目录。`task build` 会同时构建 release CLI 与这个后端，`task publish` 还会把它复制到 `dist/python/abi3/`。

验证两个宿主、真实 Python 库与权限拒绝路径：

```powershell
# 使用与 validate 脚本一致的 debug CLI 与 debug 后端
cargo build --locked --bin Optive
python tools/build-python-backend.py
python tools/validate-python-bridge.py

# release 组合
cargo build --locked --release --bin Optive
python tools/build-python-backend.py --release
python tools/validate-python-bridge.py --profile release
```

验证成功时最后一行是：

```text
Python-host and Optive-host checks passed
```

可选 NumPy 用例需要当前 Python 环境已安装 `numpy`。完整的跨平台 CI 配置见 `.github/workflows/python.yml`。

### 第 2 步：Optive 调 Python

把下面代码保存为 `scratch/python_math.tive`：

```tive
import std.language.{ Python }

let math = Python.from("math")
print(math.sqrt(81))            // 9.0

func add(a, b) { a + b }
let reduce = Python.from("functools", "reduce")
print(reduce(add, [1, 2, 3], 0)) // 6
```

用 release CLI 与 release 后端运行：

```powershell
./target/release/Optive.exe --python python scratch/python_math.tive
```

预期输出：

```text
9.0
6
```

规则与能力：

- `Python.from("module")` 返回 Python 模块对象，可以访问属性、调用函数；`Python.from("module", "symbol")` 直接返回模块里的符号；`Python.from` 只接受模块名（以及可选的非空符号名），不接受文件路径——自定义模块通过 `[python].paths` 或 Python 的 `sys.path` 查找；
- Python 函数支持位置参数与关键字参数，例如 `isclose(1.0, 1.00001, rel_tol=0.001)`；
- **Optive 函数可以作为回调传给 Python**：上面的 `reduce(add, [1, 2, 3], 0)` 中，Python 的 `reduce` 反复调用 Optive 的 `add`；`examples/python_sales/pricing.tive` 还演示了 Python 折扣函数 `policy(order, subtotal(order))` 回调进 Optive，再由 `functools.reduce` 调用 Optive `add`；
- **Python 异常在 Optive 中是 `PythonError`**：`try { ... } catch (e: PythonError) { ... }` 可以捕获；`e.value` 是原始 Python 异常对象（例如原来的 `ValueError` 实例），异常身份与回溯信息保留；
- **显式拷贝**：`Python.to_python(value)` 把 Optive 的列表/字典/集合复制成真正的 Python 容器（循环引用与别名关系会保留）；`Python.to_optive(value)` 反向复制。不调用这两个函数时，容器、函数与实例默认以代理身份传递，双方看到的是同一个对象；
- **`Python.info()`** 返回字典，包含 `loaded`（后端是否已加载）与 `executable`（已选定的 Python 路径或 `none`），适合在脚本里做诊断。

关于对象身份：在 Python 侧把列表交给 Optive 函数，Optive 原样返回后 `is` 仍是同一个列表；在 Optive 里对传入的 Python 列表做索引赋值，Python 侧能看到修改。`tests/python/test_interop.py` 的 `test_shared_containers_and_roundtrip_identity` 验证了这一点。

### 第 3 步：配置 `Optive.toml` 的 `[python]`

在项目清单里可以声明 Python 模块搜索路径与解释器：

```toml
[python]
paths = ["."]
executable = ".venv/Scripts/python.exe"   # 可选；Linux/macOS 为 .venv/bin/python
```

- `paths` 中的相对路径基于**项目根**解析，并传给 Python 的模块导入；例如 `examples/python_sales/Optive.toml` 写的是 `paths = ["."]`，所以 Optive 能 `Python.from("sales_io")` 找到同目录的 `sales_io.py`；
- `executable` 可选，相对路径同样基于项目根；省略时按下面的顺序查找解释器。

解释器查找顺序：

1. `--python PATH` 或环境变量 `OPTIVE_PYTHON`；
2. `Optive.toml` 的 `[python].executable`；
3. 项目目录下的 `.venv`；
4. 环境变量 `VIRTUAL_ENV` 指向的虚拟环境；
5. `python`（Windows）或 `python3`（Linux / macOS）。

后端查找顺序：

1. 环境变量 `OPTIVE_PYTHON_BACKEND` 指向的库文件；
2. 可执行文件同目录下的 `python/abi3/<库文件>`；
3. 可执行文件同目录下的 `<库文件>`。

选中的解释器必须满足：CPython 3.12–3.15、常规 GIL、非 debug、带共享 `libpython`；abi3 后端可跨次版本使用，但操作系统与 CPU 架构必须匹配。

### 第 4 步：跑通官方示例 `python_sales`

这个示例同时覆盖两个方向与并行计算，文件与说明见 [`examples/python_sales/README.md`](../../../examples/python_sales/README.md)。

**从 Optive 启动**（需要已构建 release CLI 与匹配的 release 后端，不需要安装 wheel）：

```powershell
$env:OPTIVE_WORKERS = "4"
./target/release/Optive.exe --python python run ./examples/python_sales
Remove-Item Env:OPTIVE_WORKERS
```

它会先调用 Python 模块 `sales_io` 读取 CSV、计算折扣并打印收据，再由 Optive 的 `go`/`await` 并行执行 CPU 任务并比较串行/并行校验和。程序输出应为：

```text
Mixed Optive + Python checkout
  Keyboard x 2
  Mouse x 3
  Monitor x 1
Total: 2104.50
Optive go/await checksums match: true
```

（`Optive run` 的 `Project ...` 等状态行在 stderr。）

**从 Python 启动**：先构建并安装 wheel（见第 5 步），然后：

```powershell
python examples/python_sales/main.py --workers 4 --jobs 16 --rounds 1000000
```

输出前半部分固定为收据与共享对象修改，后半部分的耗时与加速比随机器和负载变化：

```text
Mixed Optive + Python checkout
  Keyboard x 2
  Mouse x 3
  Monitor x 1
Total: 2104.50
Shared update: Keyboard x 1 = 299.00
CPU jobs: 16, rounds/job: 1000000, workers: 4
Optive serial:   <秒>s
Optive parallel: <秒>s
Measured speedup: <倍率>x
Checksums match: True
```

这个示例说明了几个重要事实：Python 把列表、字典与折扣函数交给 Optive；Optive 调用 Python 策略；Python 修改原字典后，Optive 保留的函数能读到修改；Python 的 `ThreadPoolExecutor` 只负责分发任务，桥接在 Optive 计算期间释放 GIL，所以多个线程可以同时运行纯 Optive 热循环（回调 Python 的部分仍受 GIL 约束）。基准脚本与统计口径见示例 README；统计回归检查：

```powershell
python -m unittest discover -s examples/python_sales -p "test_benchmark.py" -v
```

### 第 5 步：Python `Engine` 调 Optive

**构建并安装 wheel**（用目标 Python 解释器执行）：

```powershell
python -m pip install maturin
python -m maturin build --locked --release --out target/wheels
$wheel = (Get-ChildItem target/wheels/optive-*.whl | Select-Object -First 1).FullName
python -m pip install --force-reinstall $wheel
```

wheel 使用 abi3 通用 ABI，支持 CPython 3.12–3.15；操作系统与 CPU 架构仍需匹配。构建 wheel 不要求先构建独立的 `Optive` CLI。Linux / macOS 可把最后两条换成 shell 的 glob 展开写法。

接下来创建两个文件。

`scratch/py_ops/ops.tive`：

```tive
export func transform(values, callback) {
    [callback(x) for (x in values)]
}

export func add(a, b = 1) { a + b }

export struct Counter {
    var value
    func __init__(self, value = 0) { self.value = value }
    func increment(self, amount = 1) {
        self.value = self.value + amount
        return self.value
    }
}
```

`scratch/py_ops/run_ops.py`：

```python
from pathlib import Path
import optive

here = Path(__file__).resolve().parent

with optive.Engine() as engine:
    mod = engine.load(str(here / "ops.tive"))
    print(list(mod.transform([1, 2, 3], lambda x: x * 2)))
    print(mod.add(a=20, b=22))
    print(engine.eval("40 + 2"))

    counter = mod.Counter(10)
    print(counter.increment(amount=5))
    counter.value = 40
    print(counter.increment(2))
```

从仓库根目录运行：

```powershell
python scratch/py_ops/run_ops.py
```

预期输出：

```text
[2, 4, 6]
42
42
15
42
```

`Engine` 只有三个方法，行为如下：

| 方法 | 作用 |
| --- | --- |
| `engine.load(path)` | 加载 `.tive` 文件为模块对象；同一路径再次加载返回同一模块（模块缓存）；模块的 `export` 函数、结构体、常量作为属性访问 |
| `engine.eval(source)` | 在当前求值环境执行一段 Optive 源码并返回结果（最后一个表达式的值；没有值时对应 Python 的 `None`）；可多次调用，环境与模块缓存复用 |
| `engine.close()` | 关闭引擎；`with optive.Engine() as engine:` 退出时自动调用。关闭后先前取得的导出代理失效，再调用会抛 `ReferenceError` |

使用要点（均来自 [`tests/python/test_interop.py`](../../../tests/python/test_interop.py)）：

- **调用 Optive 函数**：位置参数与关键字参数都支持，例如 `mod.add(a=20, b=22)`；默认参数生效；
- **回调**：Python 的 lambda/函数可以作为 `callback` 传给 Optive，Optive 再回调 Python；Optive 的 `go` 任务里调用 Python 回调也可以（`test_native_tasks_can_call_python_callbacks`）；
- **共享对象与身份**：容器、函数和结构体实例默认保留代理身份。`identity(values) is values` 为真；`own = engine.eval("[1, 2, 3]")` 得到的代理可以 `own[1] = 42`，再 `list(own)` 得到 `[1, 42, 3]`；结构体实例的属性读写、方法调用与关键字参数都可用；
- **数值**：Optive 的精确整数传到 Python 是 Python `int`（任意精度，如 `2**200` 原样往返）；Optive 的有理数传到 Python 是 `fractions.Fraction`，例如 `engine.eval("1 / 3")` 等于 `Fraction(1, 3)`；打印 `engine.eval("1 / 3")` 会得到 `1/3`；
- **异常**：Python 回调里抛出的异常会在 Optive 调用链中原样传播回 Python（保留原异常对象与 traceback，`except ValueError as e` 捕获到的就是原来那个对象）；Optive 抛出的异常在 Python 侧是 `optive.OptiveError`，带 `.optive_value`（原始 Optive 异常，例如 `.message`）与 `.optive_traceback`；把同一个 `OptiveError` 重新抛回 Optive 可以还原原始异常对象；
- **生命周期**：用 `with optive.Engine()` 或在 `finally` 中 `close()`；不要在回调执行期间从回调内部关闭引擎（会被拒绝并抛 `OptiveError`）；关闭引擎前不要跨出 `with` 继续使用代理；
- **辅助函数**：`optive.current_engine()` 在回调里取回当前引擎（例如 `optive.current_engine().eval("40+2")`）；`optive.collect()` 触发跨运行时循环回收；跨 Python/Optive 的循环引用可由 GC 自动回收，也可显式 `collect()` 加速；
- **生成器**：函数体含 `yield` 的 Optive 函数（生成器）返回的迭代器在 Python 里可迭代（`list(generator)`）；Python 生成器也可以传给 Optive 的 `transform` 之类的函数；
- **不安装 wheel 的源码开发方式**：构建好 `optive-python` 后端后，把 `PYTHONPATH` 指向仓库的 `python/` 目录即可导入 `optive`（`tools/validate-python-bridge.py` 就是这样驱动测试的）；正式分发仍建议使用 wheel。

### 第 6 步：权限限制与安全边界

Python 互操作属于**原生代码边界**。在 Optive 宿主里，`Python.from`、`Python.to_python`、`Python.to_optive` 等操作要求：

- FFI 能力开启；
- 文件系统不受限（非 `--sandbox`）；
- 网络、环境变量、进程能力都开启（非 `--no-network` 等）。

不满足时会拒绝：

| 命令 | 现象 |
| --- | --- |
| `./target/release/Optive.exe --no-ffi scratch/python_math.tive` | 报 `"Python import": native FFI disabled (sandbox; pass --allow-ffi to enable)` 一类错误 |
| `./target/release/Optive.exe --no-network scratch/python_math.tive` | 报 `Python requires unrestricted native-code capabilities` |
| `./target/release/Optive.exe --sandbox scratch/python_math.tive` | 同上（即使再加 `--allow-ffi` 也仍因文件系统/网络/环境/进程限制被拒绝） |

一旦允许 Python，Python 代码及其原生扩展就可以绕过解释器自身的文件系统、网络与进程限制。因此：

- 不要对不可信 `.tive` 脚本或依赖同时开放 Python 与敏感宿主资源；
- 依赖代码默认不能使用 Python 互操作所需的能力；需要时按[安全与能力边界](../security.md)逐项授权，避免直接 `--trust-deps`；
- 需要硬隔离时，使用容器、独立低权限账户、只读挂载、无外网与资源配额，而不是只依赖解释器标志。

在 Python 宿主侧，`Engine` 运行在 Python 进程内，天然拥有 Python 进程的全部权限；它同样可以读写文件、访问网络。`with` 管理生命周期只是资源管理，不是安全沙箱。

### 第 7 步：常见错误排查

| 现象 / 报错 | 原因 | 处理 |
| --- | --- | --- |
| `Python backend is not installed` | 没构建后端，或后端不在查找路径 | 运行 `task build` 或 `python tools/build-python-backend.py --release`（debug CLI 不加 `--release`），或设置 `OPTIVE_PYTHON_BACKEND` 指向库文件 |
| `Python backend requires CPython 3.12 or newer (up to 3.15), but the selected interpreter is 3.x` | 解释器不在支持范围内 | 改用 CPython 3.12–3.15；检查 `--python`/`OPTIVE_PYTHON` 是否选错解释器 |
| `Python backend does not match this Optive build; rebuild it` | 后端 ABI 与 CLI 构建不匹配（例如混用 debug/release 或后端来自其他构建） | 用当前 CLI 的 profile 重新构建后端 |
| `selected Python has no shared libpython` | 解释器不是带共享库的常规 CPython（或使用了不合适的发行版/虚拟环境） | 改用官方安装包或带共享库的常规 CPython 3.12–3.15 虚拟环境 |
| `Python requires unrestricted native-code capabilities` | 当前能力集受限（沙箱、禁网等） | 去掉 `--sandbox`、`--no-network` 等限制；不要在不可信代码上开放 |
| `Python import: native FFI disabled ...` | 使用了 `--no-ffi` 或沙箱禁用了 FFI | 去掉 `--no-ffi`；仅当代码可信时再考虑放宽 |
| `ModuleNotFoundError: ...` / `AttributeError: ...`（来自 `Python.from`） | 模块/符号不存在，或自定义模块目录不在 `[python].paths` | 检查模块名、`paths` 与 Python 环境；在 Python 宿主里异常会保留原类型 |
| wheel 安装或导入失败 | wheel 与当前系统或架构不匹配，或不是由当前源码构建的 abi3 wheel | 从当前源码重新 `maturin build` 并安装；确认 `pip` 指向目标 Python |
| `ReferenceError`（调用已关闭引擎的代理） | 超出 `with optive.Engine()` 生命周期后继续使用导出对象 | 把代理的使用放进 `with` 块内，或不要提前 `close()` |
| `optive.OptiveError`（Python 调用 Optive 时） | Optive 代码抛出了异常 | 读取 `error.optive_value.message` 与 `error.optive_traceback`；在 Optive 侧修复或捕获 |
| 构建脚本报 `use CPython 3.12 through 3.15` / `use a regular, GIL-enabled CPython build` | 解释器版本不在范围，或为自由线程/debug 构建 | 换用受支持的常规 CPython |

更多背景与完整约定见 [Python 双向互操作](../python.md) 与 [`python/README.md`](../../../python/README.md)。

## 预期输出

| 操作 | 预期输出 |
| --- | --- |
| `./target/release/Optive.exe --python python scratch/python_math.tive` | `9.0`、`6`（两行） |
| `python tools/validate-python-bridge.py`（debug 组合） | 最后一行 `Python-host and Optive-host checks passed` |
| `./target/release/Optive.exe --python python run ./examples/python_sales` | 收据四行 + `Optive go/await checksums match: true`（见第 4 步） |
| `python scratch/py_ops/run_ops.py` | `[2, 4, 6]`、`42`、`42`、`15`、`42`（五行） |
| `python examples/python_sales/main.py --workers 4 --jobs 16 --rounds 1000000` | 收据、`Shared update: Keyboard x 1 = 299.00`、`CPU jobs: ...`、两行耗时、`Measured speedup: ...x`、`Checksums match: True`；耗时与倍率随机器变化 |

## 常见坑

- **用 abi3 后端配合超出范围的解释器**：后端可跨 CPython 3.12–3.15 使用，但 3.11 及更早、3.16 及更新或自由线程构建仍会被拒绝；CPU 架构/操作系统也必须匹配；
- **release CLI 配 debug 后端**：后端查找按可执行文件同目录的 `python/abi3/` 进行；`target/release/Optive.exe` 只会找 `target/release/python/...`，所以 release 组合要加 `--release` 构建后端；
- **只构建了 wheel，没有构建 Optive 后端**：从 Python 启动只需要 wheel；从 Optive 启动需要后端。两者独立；
- **`[python].paths` 写了相对路径但以为相对当前 shell 目录**：它相对项目根；`Optive run` 会把工作目录切到项目根；
- **把 `none` 或 Optive 容器传给 Python 后期待自动变成 `list`/`dict`**：默认是代理；需要真正的 Python 容器时在 Optive 里用 `Python.to_python(value)` 显式拷贝（或反过来 `to_optive`）；
- **在 `with` 块外使用模块/函数代理**：`close()` 后代理失效，会抛 `ReferenceError`；
- **在回调里关闭引擎**：会被拒绝（抛 `OptiveError`），应在回调返回后再关闭；
- **把 Python 互操作当作沙箱里的安全能力**：它需要完整原生能力，开放后原生代码可绕过解释器限制；不可信代码请用进程/容器级隔离；
- **Python 侧 `except` 捕获不到 Optive 异常**：Optive 异常在 Python 中是 `optive.OptiveError`，不是 `ValueError`；用 `except optive.OptiveError` 并查看 `.optive_value`；
- **在 Optive 里 `catch (e: ValueError)` 捕获不到 Python 异常**：Python 异常在 Optive 中是 `PythonError`，应写 `catch (e: PythonError)`，原始异常在 `e.value`。

## 检查点或练习

1. **构建自检**：分别跑通 debug 与 release 两套“后端 + 验证”，确认 `Python-host and Optive-host checks passed`；再运行 `Python.from("math", "sqrt")(81)`，输出 `9.0`。
2. **回调求和**：在 Optive 里写 `func add(a, b) { a + b }`，用 `Python.from("functools", "reduce")` 计算 `reduce(add, [1, 2, 3, 4], 0)`，验证输出 `10`。
3. **捕获 Python 异常**：用 `Python.from("math", "sqrt")` 对一个负数开方（或调用不存在的符号），用 `catch (e: PythonError)` 捕获并打印 `"caught"`；观察 `e.value` 是原始 Python 异常对象。
4. **Engine 最小练习**：把 `ops.tive` 的 `transform` 用 Python 回调 `lambda x: x + 1` 调用，验证 `list(mod.transform([1, 2, 3], lambda x: x + 1)) == [2, 3, 4]`；再 `engine.eval("1 / 3")`，确认它等于 `fractions.Fraction(1, 3)`。
5. **生命周期**：在 `with optive.Engine() as engine:` 内保存 `add = engine.load(...).add`，退出 `with` 后调用 `add(1)`，观察 `ReferenceError`；把调用移回 `with` 内确认恢复正常。
6. **权限实验**：用 `--no-ffi`、`--no-network`、`--sandbox` 分别运行 `scratch/python_math.tive`，记录错误信息，并解释为什么 `--sandbox --allow-ffi` 仍然不能使用 Python。

## 延伸阅读

- [Python 双向互操作](../python.md)：解释器/后端查找、构建、限制与错误总表；
- [安全与能力边界](../security.md)：能力标志与原生代码边界；
- [`python/README.md`](../../../python/README.md)：Python 包与 wheel 构建；
- [`examples/python_sales/README.md`](../../../examples/python_sales/README.md)：双向调用、共享对象、并行基准与统计口径；
- 示例源码：[main.tive](../../../examples/python_sales/main.tive)、[pricing.tive](../../../examples/python_sales/pricing.tive)、[workloads.tive](../../../examples/python_sales/workloads.tive)、[main.py](../../../examples/python_sales/main.py)、[sales_io.py](../../../examples/python_sales/sales_io.py)、[Optive.toml](../../../examples/python_sales/Optive.toml)；
- 测试与工具：[tests/python/test_interop.py](../../../tests/python/test_interop.py)、[tests/python/ops.tive](../../../tests/python/ops.tive)、[tests/vm_python.rs](../../../tests/vm_python.rs)、[build-python-backend.py](../../../tools/build-python-backend.py)、[validate-python-bridge.py](../../../tools/validate-python-bridge.py)；
- 实现参考：[src/runtime/python.rs](../../../src/runtime/python.rs)、[crates/python/src/lib.rs](../../../crates/python/src/lib.rs)、[python/optive/__init__.py](../../../python/optive/__init__.py)。
