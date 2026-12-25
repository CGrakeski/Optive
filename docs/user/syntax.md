# 语言速览

本页是 Optive 0.2.0 的实用入口，不是逐条语法规格。可执行的行为样例位于 `conformance/`、`tests/` 与 `examples/`；宏的完整契约见[宏与高级特性](macros.md)及 [Token 宏设计参考](../design-token-macros.md)。

## 值与数值

- 数字、文本、布尔值、`none`、列表、字典、元组、集合、字节与迭代器等是运行时一等值；
- 整数使用任意精度整数；除法保留**精确有理数**，不会自动退化为浮点：

```tive
print(1 / 3 + 1 / 6)  // 1/2
print(0x10)           // 16
```

- 文本使用双引号；支持三引号多行字符串、原始字符串与 f-string 插值，例如 `f"total = {price * count:.2f}"`；
- 注释支持 `//` 行注释与 `/* ... */` 块注释。

## 变量与函数

```tive
let answer = 42          // 不可重新绑定
var count = 0            // 可重新绑定
count = count + 1

func add(a, b) {
    a + b                // 块的最后一条表达式是返回值
}

print(add(answer, count))
```

函数是一等值，支持默认参数、可变参数、命名参数与闭包；`return` 可提前返回。`do { ... }` 可构造匿名函数或立即执行的代码块。

## 类型、结构体与变体

类型系统是动态语言上的渐进增强：

- `:` 是软注解，`::` 是强约束；
- 协议先用 `protocol` 声明所需成员（方法要求以空块 `{ }` 结尾），再用 `[T: Protocol]` 约束泛型函数；约束在调用点检查，调用时可显式指定类型实参，例如 `twice[num](5)`；
- `isinstance(value, Type)` 在运行时检查类型；`type` 与 `convert(Type, value)` 可用于动态类型场景。

```tive
protocol Multiplyable {
    func __mul__(self, other) { }
}

func twice[T: Multiplyable](x: T) -> T { x * 2 }
print(twice[num](5))   // 10
```

```tive
struct Point {
    let x
    let y
}

enum Mode {
    Text
    Json
}

variant Result {
    Ok = struct { let value }
    Err = struct { let message }
}

let p = Point(3, 4)
print(p.x + p.y)  // 7
```

`struct` 承担类的角色，可定义字段、字段默认值、`__init__` 构造器、方法、重载与 `__call__` 等魔术方法。`variant` 适合带标签的返回值与模式匹配；`match` 可解构嵌套变体。

## 模块与可见性

```tive
// math_helpers.tive
export func double(x) { x * 2 }
func private_helper() { 0 }

// main.tive
use "math_helpers.tive".{ double }
print(double(21))  // 42
```

- 同目录模块用相对路径导入；`export` 导出符号，未标注声明默认不导出、只在本模块内可用；
- 标准库通过 `std.<module>` 使用，例如 `use std.test.{ assert_eq }`、`use std.math.{ range }`、`use std.language.{ Python }`；
- 包依赖在 `Optive.toml` 中声明，由 `Optive add/update/run` 解析并写入 `Optive.lock`。

## 控制流、异常与模式匹配

支持 `if` / `else`、`while`、`loop`、`for (x in xs)`、`break` / `continue`、`match` 与 `try` / `catch`：

```tive
try {
    throw ValueError("boom")
} catch (e) {
    print(type(e), e)
}
```

`loop (n) { ... }` 表示固定次数的循环；`loop { ... }` 表示无限循环，需由 `break` 或取消信号退出。`match` 支持字面量、类型、变体与解构模式；`for ... else` 在循环未 `break` 时执行 `else`。

## 并发与取消

`go` 提交任务，`await` 等待结果；任务不要求函数声明 `async`。默认 `mn` feature 启用 M:N 调度器实现，worker 数由 `OPTIVE_WORKERS` 控制（未设置时为 1，保持 M:1 协作语义）；关闭 `mn` 后仍保持协作式任务语义。

```tive
let ch = Channel()
go do {
    ch.send(41)
}
print(ch.recv() + 1)  // 42

func work(x) { x * 2 }
let task = go work(21)
print(await task)      // 42
```

标准库提供 `Channel`、`Mutex`、`WaitGroup`、`RwLock`、原子量、定时器与取消检查等并发工具。`go` 的参数表达式在提交时求值一次；任务的返回值通过 `await` 取得。

## 宏、装饰器与 pipeline

- 宏调用使用花括号：`assert_eq{1 + 1, 2}`；宏接收未求值的 token 串并返回 AST；
- `const macro` 在编译期展开；
- 装饰器写在 `func` / `do` 声明前，例如 `memoize func square(x) { x * x }`；
- pipeline 使用 `|>`：左侧值求值一次并绑定到右侧的 `_` 占位符；`|` 是整数的位或与 `match` 的模式或，不是 pipeline。

```tive
func double(n) { return n * 2 }
func inc(n) { return n + 1 }

print(5 |> double(_))             // 10
print(3 |> inc(_) |> double(_))   // 8
print(6 | 3)                      // 7：`|` 是位或
```

完整示例见 `examples/token-macros.tive` 与[宏与高级特性](macros.md)。

## 标准库

标准库模块名可通过 `Optive --help`、LSP 补全或[API 签名表](../dev/api-signatures.md)查阅。常用模块包括：

| 领域 | 模块 |
| --- | --- |
| 数学、随机、时间 | `std.math`、`std.random`、`std.time` |
| 文本、格式、正则、编码、JSON | `std.text`、`std.format`、`std.re`、`std.encoding`、`std.json` |
| 集合、迭代器、字典、函数式 | `std.collections`、`std.iter`、`std.dict`、`std.functional` |
| 文件、路径、操作系统、进程 | `std.fs`、`std.io`、`std.path`、`std.os` |
| 网络与 HTTP | `std.net`、`std.http` |
| 数据库 | `std.sqlite` |
| 并发与异步 | `std.sync`、`std.async` |
| 测试、调试、断言宏 | `std.test`、`std.debug`、`std.macros` |
| 外部语言互操作 | `std.language.Python`、`std.language.C` |
| 元编程 | `std.tokens`、`std.decos`、`std.typing` |

## 速查与常见误区

- 没有 `+=`、`-=` 等复合赋值：写 `count = count + 1`；语句以换行或块分隔，**没有分号**（`;` 会报词法错误）。
- `^` 是整数的按位异或，不是乘方；乘方用 `**`（`2 ** 10` 为 `1024`）。`//` 与 `/* ... */` 是注释，不是整除。
- `len(x)` 与 `std.text.trim` 等 `std.text.*` 是函数；列表常用方法 `.append()` / `.extend()` / `.pop()`，字典常用 `.get()` / `.set()` / `.keys()` / `.values()` / `.items()`。
- `std.os.args()` 的前两项是解释器/可执行文件路径与入口标识（脚本路径、`-c` 的 `<string>` 或 `bundle:<包>:<模块>`），脚本参数从下标 `2` 开始，常用 `let args = std.os.args()[2:]`。
- `--sandbox=DIR` 不改变进程工作目录：脚本里的相对路径仍按 cwd 解析，只有落在沙箱目录内的路径才被允许。例如 `Optive --sandbox=./work app.tive` 中写文件应使用 `work/out.txt`（或沙箱内绝对路径），写 `out.txt` 会因落到 cwd 而被拒绝。

## 进一步阅读

- 命令行与构建产物：[命令行手册](cli.md)；
- 第三方代码与沙箱：[安全与能力边界](security.md)；
- Python 互操作：[Python 双向互操作](python.md)；
- 内部执行流程：[总体架构](../dev/architecture.md)。
