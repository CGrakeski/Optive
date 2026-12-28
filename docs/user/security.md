# 安全与能力边界

Optive 是通用脚本语言，**默认以当前用户身份完整运行本地代码**。能力标志用于缩小运行第三方脚本或依赖时的权限，不是操作系统级安全沙箱的替代品。

## 默认权限

本地脚本与 `-c` 代码默认拥有：

- 当前用户可访问的文件系统；
- 环境变量、子进程、标准输入输出；
- 网络（`std.http`、`std.net` 等）；
- C FFI（`extern`、`C.frompath`）与 Python 互操作（后者需另行构建 Python 后端，见[Python 双向互操作](python.md)）；
- 模块导入与包加载。

依赖代码（Git 或索引包）默认不继承宿主的网络、环境变量、进程与 FFI 权限。需要时由宿主显式放开，见下文。

## 常用限制

| 标志 | 效果 |
| --- | --- |
| `--sandbox[=DIR]` | 禁用网络、环境变量与 FFI，并将文件系统访问限制在 DIR（默认当前目录） |
| `--no-network` | 禁用 `std.http` / `std.net` |
| `--no-ffi` | 禁用原生 FFI（`C.*` 内存原语、`C.frompath`、`extern`、回调与 Python；不可与 `--allow-ffi` 同用） |
| `--allow-ffi` | 允许 FFI；不改变文件系统沙箱范围，且不可与 `--no-ffi` 同用 |
| `--allow-path DIR` | 允许访问 DIR 下的文件系统，可重复；可与 `--sandbox` 组合 |

示例：

```powershell
# 无网络、无环境变量、无 FFI，仅可读当前项目目录
Optive run --sandbox ./third_party_app

# 允许读取项目目录与只读数据目录，但禁用网络
Optive run --sandbox=./third_party_app --allow-path ./data --no-network ./third_party_app
```

说明：

- `--sandbox` 的默认目录是当前工作目录；`Optive run <path>` 会切换 / 配置项目文件系统范围，依赖安装目录单独放行；
- `--sandbox=DIR` 不会改变进程工作目录：脚本中的相对路径仍按 cwd 解析，只有落在 `DIR` 内的路径才被允许。例如 `--sandbox=./work` 时，写文件应使用 `work/out.txt`（或沙箱内绝对路径）；写 `out.txt` 会因路径在沙箱外而被拒绝；
- `--allow-path` 只扩大文件访问范围，不会重新打开网络或 FFI；
- `--no-network` 与 `--no-ffi` 可独立于 `--sandbox` 使用；
- **FFI 与 Python 互操作属于原生代码边界**。允许它们后，原生库可以绕过解释器自身的文件系统、网络或进程限制；不要对不可信代码同时开放 FFI/Python 与敏感宿主资源；
- 能力检查失败会返回带异常类型的运行期错误，而不是静默忽略。

## 依赖代码的权限

依赖默认受限，可用以下标志逐项或整体放开（作用于 `run` / `up` / `debug` / `test` 等会加载依赖的入口）：

| 标志 | 放开的能力 |
| --- | --- |
| `--allow-dep-network` | 网络 |
| `--allow-dep-env` | 环境变量 |
| `--allow-dep-process` | `std.os.run` / `capture` 等进程能力 |
| `--allow-dep-ffi` | 原生 FFI |
| `--trust-deps` | 让依赖继承宿主的全部能力 |

优先只开放依赖实际需要的能力，避免直接使用 `--trust-deps`。依赖来源与锁文件校验见[命令行手册](cli.md)。

## 运行不可信代码

解释器能力标志适合限制普通 `.tive` 脚本的 API 使用，但以下内容**不应被视为对恶意代码的强隔离**：

- 允许 FFI、Python 或原生扩展后，原生代码可绕过解释器层限制；
- 进程内资源耗尽（CPU、内存、无限循环）不等同于操作系统配额；需要硬限制时配合容器、独立低权限账户、cgroup / Job Object 或虚拟机；
- 网络与文件访问控制依赖解释器对标准库 API 的检查，不覆盖原生代码直接发起的系统调用。

对不受信任的脚本或包，建议组合使用：独立低权限用户、只读挂载、无外网、进程/内存配额，以及 `--sandbox` 与最小 `--allow-path`。

## 包索引与供应链

- 索引信任策略由 `OPTIVE_INDEX_POLICY` 控制：`off`（默认）、`signed` 或 `strict`；
- `OPTIVE_INDEX_PIN` 可要求索引 HEAD 等于指定完整提交 ID；
- 依赖意图在 `Optive.toml`，解析结果在 `Optive.lock`；`Optive run` 会严格校验锁文件与清单一致；
- 需要复现构建时不要启用跟随 tip；优先提交锁文件并审查依赖变更；
- 本机缓存 `Optive.cache` 与 `.optive/` 构建产物不应提交或跨机器复制。

## 相关文档

- [命令行手册](cli.md)：全部标志与退出码约定；
- [Python 双向互操作](python.md)：原生互操作的限制与配置；
- [测试指南](../dev/testing.md)：沙箱、FFI 与并发回归用例。
