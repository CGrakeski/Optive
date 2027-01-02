# 上手教程

本教程从源码构建开始，依次运行脚本、进入 REPL、创建项目并生成构建产物。

## 1. 准备环境

需要支持 2024 edition 的 Rust 稳定工具链（1.95+，`cargo`、`rustc`）与 Git。Windows 上还需要可用的 MSVC 链接器；C FFI 在非 Android 平台使用 `libffi`，由 Cargo 自动构建。

在仓库根目录构建 release CLI：

```powershell
cargo build --locked --release --bin Optive
./target/release/Optive.exe --version
```

Linux 或 macOS 将可执行文件名换成 `Optive`，路径为 `target/release/Optive`。也可以直接运行仓库根目录的 `build.bat`（Windows）完成同样的构建与版本冒烟检查。

## 2. 运行第一段代码

```powershell
./target/release/Optive.exe -c "print(1 / 3 + 1 / 6)"
# 1/2

./target/release/Optive.exe -c "print(2 + 3 * 4)"
# 14
```

保存为 `hello.tive` 后直接运行：

```tive
func total(price, count) { price * count }

print(1 / 3 + 1 / 6)  // 1/2：除法保留精确有理数
let task = go total(12, 3)
print(await task)      // 36
```

```powershell
./target/release/Optive.exe hello.tive
```

`-c` 会打印最后一个表达式的值（若不为 `none`）；脚本文件和 `run` 只输出程序显式 `print` 的内容。

## 3. 进入 REPL

```powershell
./target/release/Optive.exe
```

REPL 支持多行续行、补全和会话内检查。输入 `:help` 查看全部会话命令；常用命令包括 `:vars`、`:functions`、`:check [code]`、`:history`、`:show <cell>`、`:reset`、`:quit`。

项目目录中可用 `Optive repl [path]` 启动带项目依赖上下文的 REPL。历史记录默认位于 `OPTIVE_HOME/repl.history`，可用 `OPTIVE_HISTORY` 指定其他文件。

## 4. 创建并运行项目

```powershell
./target/release/Optive.exe new my_app
cd my_app
../target/release/Optive.exe run
```

`Optive new <ProjectName>` 创建：

```text
my_app/
  Optive.toml
  src/main.tive
  .gitignore
```

`Optive init` 则用于在当前**空目录**中初始化项目，并以目录名作为包名。运行 `Optive run` 时，CLI 会先确保依赖与 `Optive.lock` 一致，再执行 `[package].entry` 指定的入口（默认 `src/main.tive`）。

在 `src/main.tive` 中尝试修改：

```tive
func greet(name) {
    print(f"Hello, {name}!")
}

greet("Optive")
```

```powershell
../target/release/Optive.exe run
```

## 5. 格式化、检查与测试

```powershell
../target/release/Optive.exe fmt src/main.tive --check
../target/release/Optive.exe check
../target/release/Optive.exe test
```

- `fmt` 默认写回；`--check` 只检查是否已格式化；
- `check` 做静态分析，不启动完整执行；
- `test` 运行项目测试，可用 `--filter`、`--jobs`、`--cover`、`--junit` 等选项，详见 `Optive --help`。

## 6. 构建 Bundle 与独立可执行程序

```powershell
../target/release/Optive.exe build --bundle
../target/release/Optive.exe build --exe
```

`--bundle` 生成 `.tivb` 容器，可用 `Optive run <app.tivb>` 执行；`--exe` 生成自包含的可执行程序。完整选项见 [命令行手册](cli.md)，示例见 `examples/standalone_hello/README.md`。

## 7. 添加依赖

```powershell
../target/release/Optive.exe add <git-url>
../target/release/Optive.exe deps
../target/release/Optive.exe update
../target/release/Optive.exe run
```

依赖意图记录在 `Optive.toml`，可复现的解析结果记录在 `Optive.lock`。本机提示缓存 `Optive.cache` 与 `.optive/` 构建产物不应提交到版本库。依赖代码默认不能使用宿主的网络、环境变量、进程和 FFI 能力；需要时显式传入 `--allow-dep-*` 或 `--trust-deps`，详见[安全与能力边界](security.md)。

## 下一步

- 想系统练习：进入[实战教程系列](tutorials/README.md)，从[01 语言基础](tutorials/01-language-basics.md)开始逐步完成练习；
- 速查语法与命令：[语言速览](syntax.md)、[命令行手册](cli.md)，以及 `examples/` 中的完整项目；
- 需要 Python 互操作时阅读[Python 双向互操作](python.md)与[05 Python 互操作](tutorials/05-python-interop.md)；
- 想修改解释器或工具链时阅读[开发手册](../dev/README.md)与[开发者实战教程](../dev/tutorials/README.md)。
