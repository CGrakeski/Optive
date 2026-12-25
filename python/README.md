# Optive Python 包

`optive` 让 CPython 主程序加载 Optive 模块、调用导出函数，并接收 Optive 对象代理。后端支持 CPython 3.12–3.15 的常规 GIL 构建；wheel 使用 abi3 通用 ABI，可在受支持的 3.12–3.15 上使用，但操作系统与 CPU 架构仍需匹配。Python 与 Optive 的第三方依赖分别由各自的环境管理。

## 从源码构建 wheel

在仓库根目录用目标 Python 解释器执行：

```sh
python -m pip install maturin
python -m maturin build --locked --release --out target/wheels
```

安装生成的、与当前平台和 CPU 架构匹配的 `.whl` 文件（abi3 wheel 支持 CPython 3.12–3.15）。构建 wheel 无需先构建独立的 `Optive` CLI。

## 最小调用

将下面内容保存为 `ops.tive`：

```tive
export func transform(values, callback) {
    [callback(x) for (x in values)]
}
```

在该文件所在目录运行 Python：

```python
import optive

with optive.Engine() as engine:
    mod = engine.load("ops.tive")
    print(list(mod.transform([1, 2, 3], lambda x: x * 2)))  # [2, 4, 6]
    print(engine.eval("40 + 2"))  # 42
```

`Engine` 复用模块缓存和求值环境。使用 `with` 管理生命周期；关闭后先前取得的导出代理失效。容器、函数和实例默认保留代理身份，修改可能对原语言可见。

## 源码开发与验证

在仓库根目录执行；三个命令使用同一 debug 配置：

```sh
cargo build --locked --bin Optive
python tools/build-python-backend.py
python tools/validate-python-bridge.py
```

验证工具会配置本地包与后端路径，并运行双方宿主和权限拒绝检查。可选 NumPy 用例需要当前环境安装 `numpy`。

完整的解释器选择、`Optive.toml` 配置、显式复制、异常、联合回收、权限与性能约束统一维护在[Python 双向互操作指南](../docs/user/python.md)。仓库外阅读本包时，可从 [Optive 项目](https://github.com/CGrakeski/Optive) 获取文档。
