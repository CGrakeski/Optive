# 语言速览

本页是 Optive 0.2.0 的实用入口，不是逐条语法规格。可执行的行为样例位于 `conformance/`、`tests/` 与 `examples/`；宏的完整契约见[宏与高级特性](macros.md)。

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

函数体（包括 `func`、`do` 以及 `struct` / `enum` 方法体）中出现 `yield` 时，该函数自动成为生成器：调用返回惰性迭代器，可用 `for ... in`、`next` 或 `std.iter` 消费；`yield from` 可委托另一个迭代器。没有 `yield` 的函数直接返回结果。

```tive
func count(n) {
    var i = 0
    while (i < n) {
        yield i
        i = i + 1
    }
}

print([x for (x in count(4))])  // [0, 1, 2, 3]
```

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

## 相等、排序与成员判断

- `==` 与 `!=` 对任意两个值都返回布尔值，是总函数：不相关类型不会抛错，只是不相等，例如 `1 == "1"` 为 `false`、`1 != "1"` 为 `true`、`1 == true` 为 `false`、`1 == none` 为 `false`；
- 不同数值表示仍按精确值相等：`1 == 1/1`、`1/2 == 2/4`、`0x10u64 == 16u64` 都为 `true`；`bool` 不与数值互相转换（`true == 1`、`false == 0` 都为 `false`）；
- 排序 `<`、`<=`、`>`、`>=` 仍要求可比较类型：数值之间或文本之间可比较，跨类型（如 `1 < "1"`、`1 <= true`、`none < 1`）抛 `TypeError`；
- `in`、`unique` 以及集合、字典键按值比较并区分类型，可处理混合类型容器：`"a" in [1, "a"]` 为 `true`、`1 in [true, "1"]` 为 `false`、`unique([1, "1", true, 1, none, none])` 得到 `[1, "1", true, none]`、`{1, "1", true}` 有 3 个元素；
- `dict` 保证插入顺序：`keys()`/`values()`/`items()` 与 `for` 遍历严格按插入序；覆盖已有键不改变位置，删除后重新插入排到末尾。`set` 不保证遍历顺序；
- `set` 的集合代数：方法 `union`/`intersection`/`difference`/`symmetric_difference`、`issubset`/`issuperset`、`update`/`intersection_update`/`difference_update`/`symmetric_difference_update`/`clear`、`discard` 接受任意可迭代对象；运算符 `|`（并）、`&`（交）、`-`（差）、`^`（对称差）要求两侧都是 `set`，否则抛 `TypeError`；`dict` 方法 `remove(k)`（缺失抛 `KeyError`）、`discard(k)`、`update(other)`、`clear()`、`copy()`；
- `is` 与 `is not` 仍是身份/同一性比较（`let a = [1]; a is a` 为 `true`，两个内容相同的不同列表 `is` 为 `false`）；
- `struct` 默认按身份相等，可通过 `__eq__` 自定义相等；`variant` 按结构与 payload 相等，payload 都是可哈希值时可作为集合元素或字典键。普通 `struct` 实例不可哈希，`variant` 的 payload 含可变容器或函数等不可哈希值时也不能作为集合元素/字典键。

## 模块与可见性

```tive
// math_helpers.tive
export func double(x) { x * 2 }
export func triple(x) { x * 3 }
func private_helper() { 0 }

// main.tive
import "math_helpers.tive" as helpers
import "math_helpers.tive".{ double, triple as times3 }
print(helpers.double(21), double(21), times3(7))  // 42 42 21
```

- `import std.math` 绑定模块名 `math`；`import std.math as m` 绑定别名 `m`；`import std.math.{ abs, range as r }` 只绑定列出的成员并可用 `as` 重命名；
- `import "相对路径.tive"`、`import "相对路径.tive" as h`、`import "相对路径.tive".{ double, other as alias }` 分别按模块对象或成员导入本地文件；模块导入不写 `as` 时绑定文件名（去掉 `.tive`）；
- `import a.b` 是模块导入，绑定路径最后一段 `b`（或 `as` 指定的别名）；`import a.b.{ c }` 是成员导入，只绑定 `c`；`import std` 绑定根模块 `std`；
- 同一作用域内导入同名绑定时，后写的导入覆盖先写的（与同名变量重定义一致，不报错）；需要同时保留两者时用 `as` 分别为它们起别名；
- 同目录模块用相对路径导入；`export` 导出符号，未标注声明默认不导出、只在本模块内可用；
- 标准库通过 `std.<module>` 使用，例如 `import std.test.{ assert_eq }`、`import std.math.{ range }`、`import std.language.{ Python }`；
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

异常根类型是 `BaseException`；`Exception` 继承 `BaseException`，多数业务异常继承 `Exception`。`Cancelled` 直接继承 `BaseException` 而不是 `Exception`：`catch (e: Exception)` 不会捕获取消，需写 `catch (e: Cancelled)`、`catch (e: BaseException)` 或不带类型的 `catch (e)`。`expr?` 用于 `Result` / `Option`：成功时解包取值，失败时从当前函数提前返回失败值（只能在非生成器函数内使用）。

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

标准库模块名与导出可通过 LSP 补全或[API 签名表](../dev/api-signatures.md)查阅（`src/api_registry.rs` 是元数据单一来源）。常用模块包括：

| 领域 | 模块 |
| --- | --- |
| 数学、随机、时间 | `std.math`、`std.random`、`std.time` |
| 文本、格式、正则、编码、哈希 | `std.text`、`std.format`、`std.re`、`std.encoding`、`std.hash` |
| 序列化、配置与压缩 | `std.json`、`std.csv`、`std.xml`、`std.toml`、`std.yaml`、`std.archive`、`std.bin` |
| 集合、迭代器、字典、函数式 | `std.collections`、`std.iter`、`std.dict`、`std.functional` |
| 文件、路径、操作系统、进程 | `std.fs`、`std.io`、`std.path`、`std.package`、`std.os`、`std.process`、`std.cli`、`std.console` |
| 网络与 HTTP | `std.net`、`std.http` |
| 数据库 | `std.sqlite` |
| 并发与异步 | `std.sync`、`std.async` |
| 测试、调试、断言宏 | `std.test`、`std.debug`、`std.macros`、`std.exceptions` |
| 外部语言互操作 | `std.language.Python`、`std.language.C` |
| 元编程、类型与运算符 | `std.tokens`、`std.ast`、`std.decos`、`std.typing`、`std.variants` |
| 日志、标识与网络辅助 | `std.log`、`std.uri`、`std.secrets`、`std.uuid` |

## 速查与常见误区

- 没有 `+=`、`-=` 等复合赋值：写 `count = count + 1`；语句以换行或块分隔，**没有分号**（`;` 会报词法错误）。
- 迭代器组合子主入口是 `std.iter.*`（如 `std.iter.zip` / `flat_map` / `accumulate` / `pairwise` / `zip_longest`）；`std.functional.zip` 与 `std.iter.zip` 是同一实现的两个导出。`deque` / `heap` / 集合代数 / `T.(x)` 转换速查见[容器类型对照表](containers.md)，并发与超时写法见[并发模式与超时选型](concurrency-patterns.md)。
- `^` 是整数的按位异或，不是乘方；乘方用 `**`（`2 ** 10` 为 `1024`）。`//` 与 `/* ... */` 是注释，不是整除。
- `len(x)` 与 `std.text.trim` 等 `std.text.*` 是函数；列表常用方法 `.append()` / `.extend()` / `.pop()`，字典常用 `.get()` / `.set()` / `.keys()` / `.values()` / `.items()` / `.remove()` / `.discard()` / `.update()` / `.copy()`，集合常用 `.add()` / `.remove()` / `.discard()` / `.union()` / `.intersection()` / `.difference()` / `.symmetric_difference()`。
- `std.os.args()` 的前两项是解释器/可执行文件路径与入口标识（脚本路径、`-c` 的 `<string>` 或 `bundle:<包>:<模块>`），脚本参数从下标 `2` 开始，常用 `let args = std.os.args()[2:]`。
- `--sandbox=DIR` 不改变进程工作目录：脚本里的相对路径仍按 cwd 解析，只有落在沙箱目录内的路径才被允许。例如 `Optive --sandbox=./work app.tive` 中写文件应使用 `work/out.txt`（或沙箱内绝对路径），写 `out.txt` 会因落到 cwd 而被拒绝。

## 进一步阅读

- 命令行与构建产物：[命令行手册](cli.md)；
- 第三方代码与沙箱：[安全与能力边界](security.md)；
- Python 互操作：[Python 双向互操作](python.md)；
- 内部执行流程：[总体架构](../dev/architecture.md)。
