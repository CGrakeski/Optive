# Python 双向互操作

> **单独的 `Optive` 可执行文件不内嵌 Python 后端。** `optive-python` 是独立的 Rust 动态库，使用 **abi3 通用 ABI**：一份后端即可在 CPython **3.12–3.15** 上加载。`task build` 会把后端构建到 `target/release/python/abi3/`，`task publish` 随发布目录（`dist`）把它放到 `python/abi3/`；Generic Platform Release 生成的三平台压缩包也把 `Optive` 与 `python/abi3/` 放在同一级目录。若只拿到单文件可执行文件，首次调用会报 `Python backend is not installed`，可用 `python tools/build-python-backend.py --release` 构建，或用 `OPTIVE_PYTHON_BACKEND` 显式指定库路径。

Optive 支持两个方向的调用：

1. **Optive 调 Python**：通过 `std.language.Python.from(module[, symbol])` 加载真实 CPython 模块；
2. **Python 调 Optive**：通过 Python 包 `optive` 的 `Engine` 加载 `.tive` 模块、调用导出函数、求值源码并传递对象代理。

默认构建启用 `python` feature，但普通 Optive 脚本不会链接或启动 Python；只有首次跨界调用才按需探测并加载 CPython 与独立后端。后端不在单独的可执行文件内，必须按[构建与验证后端](#构建与验证后端)单独构建，或通过 `OPTIVE_PYTHON_BACKEND` 指向它。

## 环境要求

- 运行时解释器与后端要求 CPython **3.12–3.15**，常规 GIL 构建，非 debug 构建，并带共享 `libpython`；
- 后端使用 `abi3-py312` 通用 ABI，一份 `python/abi3/` 动态库可被任意 CPython 3.12–3.15 加载；CPU 架构与操作系统仍需与后端匹配；
- Python 互操作要求宿主具有完整的原生能力：禁网、禁环境变量、禁进程或禁 FFI 的沙箱模式会拒绝 Python 导入；
- 解释器查找顺序：`OPTIVE_PYTHON` / `--python PATH` → `Optive.toml` 的 `[python].executable`（相对路径基于项目根）→ 项目 `.venv` → `VIRTUAL_ENV` → `python` / `python3`；
- 后端查找：`OPTIVE_PYTHON_BACKEND` → 可执行文件旁 `python/abi3/` → 可执行文件同目录。找不到或不匹配时会给出构建提示。

## 构建与验证后端

在仓库根目录，用任意受支持的 CPython 3.12–3.15 执行（PyO3 的 abi3 配置确保产出的是一份通用后端）：

```powershell
python tools/build-python-backend.py          # debug
python tools/build-python-backend.py --release
```

脚本设置 `PYO3_PYTHON`，构建 `optive-python` 动态库并复制到 `target/<profile>/python/abi3/`（可用 `--output DIR` 指定其他输出目录）。`task build` 会自动完成同样的 release 后端构建；`task publish` 会把它复制到 `dist/python/abi3/`。验证脚本会同时检查两个宿主、真实 Python 库与权限拒绝路径：

```powershell
cargo build --locked --bin Optive
python tools/build-python-backend.py
python tools/validate-python-bridge.py
```

release 构建对应 `python tools/validate-python-bridge.py --profile release`。可选 NumPy 用例需要当前环境已安装 `numpy`。跨平台 Python 互操作 CI 见 `.github/workflows/python.yml`，覆盖 Windows、Linux、macOS 与 3.12–3.15。

## Optive 调 Python

```tive
import std.language.{ Python }

let math = Python.from("math")
print(math.sqrt(81))  // 9.0

func add(a, b) { a + b }
let reduce = Python.from("functools", "reduce")
print(reduce(add, [1, 2, 3], 0))
```

- `Python.from("module")` 返回模块对象，可访问属性；`Python.from("module", "symbol")` 直接取模块符号；
- 模块搜索路径可在项目 `Optive.toml` 中声明：

```toml
[python]
paths = ["."]
executable = ".venv/Scripts/python.exe"  # 可选；Linux/macOS 为 .venv/bin/python
```

- 具体导出以 `std.language.Python` 与[API 签名表](../dev/api-signatures.md)为准。

## Python 调 Optive

安装 Python 包（从源码构建 wheel）：

```powershell
python -m pip install maturin
python -m maturin build --locked --release --out target/wheels
python -m pip install --force-reinstall target/wheels/optive-*.whl
```

最小示例（`ops.tive` 与 Python 位于同一目录）：

```tive
export func transform(values, callback) {
    [callback(x) for (x in values)]
}
```

```python
import optive

with optive.Engine() as engine:
    mod = engine.load("ops.tive")
    print(list(mod.transform([1, 2, 3], lambda x: x * 2)))  # [2, 4, 6]
    print(engine.eval("40 + 2"))  # 42
```

- `Engine` 复用模块缓存与求值环境；应使用 `with` 管理生命周期，关闭后先前取得的导出代理失效；
- 容器、函数与实例默认保留代理身份，Python 侧的修改可能对原 Optive 对象可见；
- Python 入口会释放 GIL 执行 Optive 计算，因此多个宿主线程可并行运行纯 Optive 热循环；Python 回调本身仍受 CPython GIL 约束；
- 完整的对象转换、异常、联合回收与权限行为以 `python/README.md`、`tests/python/` 和源码为准。

## 性能与诊断工具

- `tools/benchmark-python-bridge.py`：单独测量跨语言调用、回调与容器访问成本；
- `tools/build-native-python-cost.py` 与 `tools/check-native-python-cost.py`：构建关闭 Python 与默认配置的 CLI，做配对的原生性能回归检查；
- `tools/native-bridge-audit.rs`：独立核对实现前后的布局与原生分配；
- `examples/python_sales/`：订单计价、Python/ Optive 双向调用与基准脚本。

## 常见错误

| 现象 | 处理 |
| --- | --- |
| `Python backend is not installed` | 单独的可执行文件不包含后端；运行 `task build` 或 `python tools/build-python-backend.py --release`（release CLI 加 `--release`），或设置 `OPTIVE_PYTHON_BACKEND` 指向已构建的后端库 |
| `Python backend requires CPython 3.12 or newer (up to 3.15), but the selected interpreter is 3.x` | 解释器不在后端支持范围内；改用 CPython 3.12–3.15 |
| `selected Python has no shared libpython` | 安装带共享库的常规 CPython 发行版，或改用官方安装包/可用的虚拟环境 |
| `Python requires unrestricted native-code capabilities` | 去掉 `--sandbox`、`--no-ffi` 等限制，或在可信代码中显式允许 |
| wheel 导入失败 | 确认 wheel 与当前进程的系统、架构匹配，且是用当前源码构建的 abi3 wheel（支持 CPython 3.12–3.15）；必要时从当前源码重新 `maturin build` 并安装 |

更多背景见仓库根目录 README 与 `python/README.md`。
