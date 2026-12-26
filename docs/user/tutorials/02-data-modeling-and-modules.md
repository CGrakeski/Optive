# 02 数据建模与模块：从 `struct` 到小项目

第 01 章的程序都写在一个文件里。真实程序需要给数据分类、给返回值加标签、把代码拆进多个文件。Optive 用 `struct` 建模数据和行为，用 `enum` 表示具名常量，用 `variant` 表示“带标签的几种可能”，用 `match` 拆开它们，用泛型与协议写可复用的函数，用模块组织文件。

本章最后会把所有概念用在一个叫 `reading_list` 的小项目里：它有两个源码模块、一个测试文件和一份 `Optive.toml`。

## 本章目标

- 定义带字段默认值、`__init__`、方法、重载和 `__call__` 的 `struct`；
- 理解 `:`（软标注）与 `::`（强约束）、`->` 与 `=>`、`typed struct` 的区别；
- 定义 `enum` 并读取 `__value__`、`name_of`、`members()`；
- 定义 `variant`，构造分支并用 `match` 解构；
- 用模式匹配处理字面量、或模式、列表、元组、结构体字段与嵌套值；
- 写协议（`protocol`）和泛型函数，理解约束在调用点检查；
- 用 `export` 与默认私有组织模块，用 `import` 导入他人代码；
- 独立写出并测试一个多文件小项目。

## 前置知识

- 完成[第 01 章](01-language-basics.md)：函数、列表/字典、字符串、异常；
- 已构建 CLI，能从仓库根目录运行 `./target/release/Optive.exe`；
- 知道 Windows 可执行文件带 `.exe`，Linux / macOS 去掉 `.exe`。

本章的命令与示例默认在仓库根目录执行，示例文件放在 `scratch/` 或你自己的项目目录；最后的小项目可以建在 `scratch/reading_list/`。

## 分步操作

### 第 1 步：`struct`——字段、默认值与行为

`struct` 承担“类”的角色：`let` 字段只读，`var` 字段可改，字段可以有默认值；方法第一个参数是 `self`。把下面内容保存为 `scratch/ch02_struct.tive`：

```tive
struct Point {
    let x
    let y = 0
}

let p = Point(3, 4)
print(p.x + p.y)            // 7
print(Point(3).y)           // 0

struct Counter {
    var n = 0
    func bump(self, step = 1) {
        self.n = self.n + step
        return self.n
    }
    func __call__(self, x = 40, y = 2) {
        return x + y
    }
}

let c = Counter()
print(c.bump())             // 1
print(c.bump(5))            // 6
print(c(1, 2))              // 3
print(c(y = 10, x = 1))     // 11
```

预期输出：

```text
7
0
1
6
3
11
```

再写一个带自定义构造器和 `__str__` 的 `struct`：

```tive
struct Stopwatch {
    let label
    var started = 0

    func __init__(self, label) {
        self.label = label
    }

    func __str__(self) {
        return f"Stopwatch({self.label})"
    }
}

let sw = Stopwatch("load")
print(str(sw))              // Stopwatch(load)
print(sw.label)             // load
```

要点：

- **字段构造器**：没有 `__init__` 时，按字段声明顺序传参，例如 `Point(3, 4)`；有默认值的字段可以省略或用关键字传参，`Point(y = 2, x = 1)` 合法；缺必填字段、关键字拼错都会运行期报错；
- **默认值按字段顺序、每个实例惰性求值一次**：`var books = []` 会让每个 `Shelf()` 拥有独立的新列表，而不是共享同一个列表；
- **`__init__`**：定义后构造走 `__init__`，其参数个数不受字段数限制，且不会预先按字段绑定；支持默认参数、关键字参数、`*rest`、`**kw`；
- **方法**：用 `obj.method(...)` 调用，`self` 自动传入；方法内部可以读写 `var` 字段，对 `let` 字段赋值会报错；
- **`__call__`**：让实例像函数一样被调用，例如 `c(1, 2)`；
- **`__str__` 与 `__repr__`**：`str(x)` 优先调用 `__str__`，没有时退回容器/结构体默认显示；`repr(x)` 调用 `__repr__`，便于调试输出；`__len__` 可让 `len(x)` 工作。

**用 `with` 自动收尾**：实现了 `__enter__(self)` 与 `__exit__(self, exc_type, exc_val, exc_tb)` 的对象可用于 `with (obj as name) { ... }`，退出时（包括抛异常时）自动调用 `__exit__`；`__exit__` 返回 `false` 表示不吞掉异常。

```tive
struct Guard {
    var closed = false
    func __enter__(self) {
        print("enter")
        return self
    }
    func __exit__(self, exc_type, exc_val, exc_tb) {
        self.closed = true
        print("exit")
        return false
    }
}

var g = Guard()
with (g as entered) {
    print("body", entered.closed)
}
print(g.closed)
```

预期输出：

```text
enter
body false
exit
true
```

**方法重载**：同一个名字写多个带类型标注的方法并加 `overload`，调用时按实参类型选择。

```tive
struct Label {
    let text
    func __init__(self, x: num) overload { self.text = f"num:{x}" }
    func __init__(self, x: text) overload { self.text = f"text:{x}" }
}

print(Label(7).text)        // num:7
print(Label("hi").text)     // text:hi
```

重载支持关键字参数与 `**kwargs` 展开；参数个数不匹配或类型不匹配会报错。

### 第 2 步：类型标注——软 `:`、强 `::` 与 `typed struct`

Optive 的类型系统是给动态语言做的**渐进增强**，不是编译期必须写全的静态类型：

| 写法 | 含义 | 例子 |
| --- | --- | --- |
| `x: T` | 软标注；普通 `struct` 字段/参数/返回值上通常不强制检查 | `func add(a: num, b: num) { a + b }` |
| `x:: T` | 强约束；初始化/赋值/传参/返回时检查，不匹配抛 `TypeError` | `let n :: num = 3`、`var value:: num` |
| `-> T` | 软返回标注 | `func f(x) -> text { x }`（可以不返回文本） |
| `=> T` | 强返回标注 | `func f(x: num) => num { x }` |
| `typed struct` | 结构体字段用 `:` 也会在构造时检查 | `typed struct Point { let x: num let y: num }` |

示例：

```tive
let n :: num = 3
print(n + 1)                // 4

typed struct Point {
    let x: num
    let y: num
}
print(Point(3, 4).x)        // 3

struct Box {
    var value:: num
}
print(Box(1).value)         // 1
```

`Point("a", 2)`、`Box("x")`、`let n :: num = "a"` 都会抛出 `TypeError`。而普通 `struct Box { var value: num }` 可以接受 `Box("x")`，之后仍能改成数字——软标注更像文档与工具提示。需要运行时保证时用 `::` 或 `typed struct`。

其他可用的类型形态包括列表元素类型、字典值类型、集合同样支持强检查（如 `let xs:: list[num] = [1, 2]` 这类写法由 `tests/vm_types.rs` 覆盖），以及 `Union`、`Optional`/`Maybe` 等来自 `std.typing` 的类型说明；不确定具体写法时以[类型测试](../../../tests/vm_types.rs)与 `std.typing` 导出为准。

### 第 3 步：`enum`——带名字的常量

```tive
enum Mode {
    Text
    Json
}

enum Http {
    Ok = 200
    NotFound = 404
}

print(Mode.Text.__value__, Mode.Json.__value__)  // 0 1
print(Http.NotFound.__value__)                   // 404
print(Mode.name_of(1), len(Mode.members()))      // Json 2

print(match (Mode.Json) {
    case (Mode.Text) { "text" }
    case (Mode.Json) { "json" }
} else { "other" })                               // json
```

- 成员默认从 `0` 开始编号；写了 `= 200` 这样的值后按显式值走；同一枚举的不同成员与另一枚举的成员即使同名也不相等（`A.x == B.x` 为 `false`）；
- 取数值用 `Member.__value__`；反查名字用 `Enum.name_of(value)`；全部成员用 `Enum.members()`；
- `enum` 成员可以直接作为 `match` 的字面量模式。

### 第 4 步：`variant`——带标签的数据

`variant` 的每个分支是一个小结构体，适合表示“成功或失败”“这个形状或那个形状”这类多种可能。

```tive
variant Shape {
    Circle = struct { let radius }
    Rect = struct { let width let height }
}

func area(shape) {
    match (shape) {
        case Shape.Circle(r) {
            return 3 * r * r            // 教学简化：用 3 代替 π
        }
        case Shape.Rect(w, h) {
            return w * h
        }
    }
    return 0
}

print(area(Shape.Circle(2)))        // 12
print(area(Shape.Rect(3, 4)))       // 12
```

还可以把字段写进声明：

```tive
variant Outcome {
    typed Ok(value: num)
    typed Err(message: text)
}

func value_or_zero(outcome) {
    match (outcome) {
        case Outcome.Ok(n) { return n }
        case Outcome.Err(message) { return 0 }
    }
}

print(value_or_zero(Outcome.Ok(7)))             // 7
print(value_or_zero(Outcome.Err("bad")))        // 0
```

要点：

- 构造分支用 `Variant.Case(字段值...)`；`Shape.Circle(2)` 得到一个值为 `Shape` 的变体；
- 模式用 `case Variant.Case(绑定...)` 解构；`case Outcome.Ok(n)` 会把 `value` 字段绑定到 `n`；
- 需要把外层变体再包一层时也可以嵌套匹配（例如 `case Outcome(Outcome.Ok(x))` 可匹配 `Outcome(Outcome.Ok(9))` 这种包装值）；
- `Optive check` 会检查 `match` 是否覆盖了变体的全部分支，漏掉分支会报 `W3001`（例如 `missing: Err`）；`--deny-warnings` 会让这类警告导致检查失败。

### 第 5 步：模式匹配

`match` 是表达式，可以有返回值；`else` 可省略（没匹配时值为 `none`）。常用模式：

```tive
// 字面量与或模式
print(match (2) {
    case (1) | (2) { "small" }
} else { "big" })                                  // small

// 列表解构
print(match ([10, 20]) {
    case [a, b] { a + b }
} else { 0 })                                      // 30

// 元组解构
let ev = ("done", 42)
print(match (ev) {
    case ("done", code) { code }
    case ("error", msg) { 0 }
} else { -1 })                                     // 42

// 结构体解构：位置绑定或字段名绑定
struct Point { let x let y }
let p = Point(3, 4)
print(match (p) {
    case Point(a, b) { a + b }
} else { 0 })                                      // 7
print(match (p) {
    case Point { x, y } { x * y }
} else { 0 })                                      // 12

// 变体解构
variant Boxed {
    Num = struct { let value }
    Pair = struct { let left let right }
}
print(match (Boxed.Pair(3, 4)) {
    case Boxed.Num(n) { n }
    case Boxed.Pair(a, b) { a + b }
} else { 0 })                                      // 7
```

也可以嵌套，例如 `case Boxed.Pair(Boxed.Num(a), Boxed.Num(b))` 同时拆开 `Pair` 的两个字段并检查它们都是 `Num`；匹配不上时走 `else`。本章只使用测试里验证过的这些模式形态（字面量、或、列表、元组、结构体、变体、嵌套），不要在教程之外自行发明匹配语法。

### 第 6 步：泛型与协议

`protocol` 描述“需要有哪些成员”，泛型函数用 `[T: Protocol]` 约束类型参数。下面的写法来自 `tests/vm_generics.rs` 与 `examples/dupscan/src/scan.tive`：

```tive
protocol Multiplyable {
    func __mul__(self, other) { }
}

func square[T: Multiplyable](x: T) -> T {
    return x * x
}

print(square[num](5))       // 25：显式类型实参
print(square(5))            // 25：从实参推断 T = num
```

- 方法要求用空块 `{ }`（或 `...`）结尾；只写签名没有块会解析失败；
- 协议还可以要求字段：`protocol HasA { var a }`；满足协议的对象按结构检查，不要求显式声明“实现”；
- 绑定在**调用点**检查：给 `square` 传一个没有乘法协议或不满足约束的值会报错；
- 类型参数在函数里是类型值：`T.__name__` 可拿到 `"num"` 等名字；`func pair[A, B](a: A, b: B) { return [A, B] }` 可以返回类型，并用 `text.(t[0])` 把类型名转成文本。

协议 + 泛型的完整小例子：

```tive
protocol Describable {
    func describe(self) {}
}

struct Book {
    let title
    func describe(self) { return "Book:" + self.title }
}

struct Device {
    let name
    func describe(self) { return "Device:" + self.name }
}

func describe_one[T: Describable](item: T) {
    return item.describe()
}

print(describe_one(Book("Optive")))   // Book:Optive
print(describe_one(Device("phone")))  // Device:phone
```

### 第 7 步：模块、导入与可见性

把代码拆进多个 `.tive` 文件。**每个模块有自己的全局作用域**：模块内定义的函数被导入后，仍然读写“定义它的那个模块”的全局变量，而不是调用方的全局变量。

在 `scratch/modules/` 下建两个文件。

`scratch/modules/math_helpers.tive`：

```tive
export const FACTOR = 10

export func double(x) {
    return x * 2
}

func module_private() {
    return 1
}
```

`scratch/modules/main.tive`：

```tive
import "math_helpers.tive".{ double }
import "math_helpers.tive" as helpers

print(double(21))          // 42
print(helpers.double(4))   // 8
print(helpers.FACTOR)      // 10
```

运行：

```powershell
./target/release/Optive.exe scratch/modules/main.tive
```

预期输出：

```text
42
8
10
```

可见性与导入规则：

- `export`：导出给导入方使用；
- 不写 `export`：默认私有，只在本模块内可用，跨模块导入会报 `module has no export`；
- `import "相对路径.tive".{ name, other as alias }`：成员导入（支持 `as` 重命名），只绑定列出的成员；
- `import "相对路径.tive"` / `import "相对路径.tive" as alias`：模块导入，分别绑定文件名（去掉 `.tive`）或别名，之后写 `alias.name(...)`；同一目录下也可省去扩展名写 `import config`（对应 `config.tive`），见 [`examples/standalone_hello/src/main.tive`](../../../examples/standalone_hello/src/main.tive)；
- 模块导入 `import a.b` 绑定模块路径最后一段 `b`（或 `as` 指定的别名）；成员导入 `import a.b.{ c }` 只绑定列出的成员 `c`；
- 同一作用域内导入同名绑定时，后写的导入覆盖先写的（与同名变量重定义一致，不报错）；需要同时保留两者时用 `as` 分别为它们起别名；
- 导入路径相对**发起导入的文件所在目录**解析；测试文件在 `tests/` 下时常用 `"../src/foo.tive"`，例如 [`examples/polyrhythm_lab/tests/rhythm_test.tive`](../../../examples/polyrhythm_lab/tests/rhythm_test.tive)；
- 标准库按模块导入：
  ```tive
  import std.math
  print(math.abs(-5))                  // 5

  import std.math as m
  print(m.abs(-5))                     // 5

  import std.math.{ abs as magnitude, range }
  print(magnitude(-7))                 // 7

  import std as s
  print(s.concat("a", "b", "c"))       // abc
  ```
- 依赖包（在 `Optive.toml` 的 `[dependencies]` 中声明）按包名导入，例如 `import greeter` 后用 `greeter.hi("小明")` 和 `greeter.version`（见 [`tests/file_git_dep.rs`](../../../tests/file_git_dep.rs)）；
- `friend` 是更进阶的可见性/分发写法，示例见 [`examples/dupscan/src/scan.tive`](../../../examples/dupscan/src/scan.tive)；初学阶段掌握 `export` 与默认私有即可；
- 入口模块里的 `__package__` 是 `"__main__"`；被导入的模块不是。

标准库通过 `std.<module>` 使用，常用入口可查[API 签名表](../../dev/api-signatures.md)与[语言速览](../syntax.md)。

### 第 8 步：动手做一个小项目 `reading_list`

现在把结构体、变体、模式匹配、协议、泛型与模块组合起来。请在仓库根目录的 `scratch/` 下创建下面的结构（也可以建在任何你方便的位置，命令里换成对应路径）：

```text
reading_list/
  Optive.toml
  src/
    model.tive
    library.tive
    main.tive
  tests/
    library_test.tive
```

> 这个项目是为教程组合出来的教学项目，每一块语法都能在 `examples/dupscan/`、`examples/polyrhythm_lab/` 与 `tests/` 中找到同形写法。

`scratch/reading_list/Optive.toml`：

```toml
[package]
name = "reading_list"
entry = "src/main.tive"
description = "A small shelf demo: structs, variants, protocols and modules"
requires_optive = ">=0.2.0"

[dependencies]
```

`scratch/reading_list/src/model.tive`——领域模型：书、书架、查找结果：

```tive
protocol Describable {
    func describe(self) {}
}

export struct Book {
    let title
    let author
    let pages

    func describe(self) {
        return f"{self.title} / {self.author} / {self.pages}p"
    }
}

export struct Shelf {
    var books = []

    func add(self, book) {
        self.books.append(book)
    }

    func titles(self) {
        return [book.title for (book in self.books)]
    }
}

export func describe_one[T: Describable](item: T) {
    return item.describe()
}

export func describe_all(books) {
    return [describe_one[Book](book) for (book in books)]
}

export variant Lookup {
    Found = struct { let book }
    Missing = struct { let query }
}

export func find_by_title(shelf, query) {
    for (book in shelf.books) {
        if (book.title.lower() == query.lower()) {
            return Lookup.Found(book)
        }
    }
    return Lookup.Missing(query)
}

export func lookup_message(shelf, query) {
    match (find_by_title(shelf, query)) {
        case Lookup.Found(book) {
            let description = describe_one[Book](book)
            return f"found: {description}"
        }
        case Lookup.Missing(q) {
            return f"missing: {q}"
        }
    }
}
```

请留意 `model.tive` 里的几个设计决定：

- `Book` 的字段全是 `let`，实例创建后不可改字段；行为通过 `describe` 方法挂在类型上；
- `Shelf.books` 用 `var books = []`：每个书架拿到独立的新列表；`add` 只修改列表内容，不重新绑定 `books`；
- `Describable` 是本模块的协议，`describe_one` 带约束 `T: Describable`；`describe_all` 用显式类型实参 `describe_one[Book](book)`，与 `examples/dupscan` 的 `label_of[FileRec](r)` 同形；
- `Lookup` 用 `variant` 表达“找到 / 没找到”；`lookup_message` 在模块内部用 `match` 解构它，对外只暴露一个文本函数——这样调用方不需要知道 `Lookup` 的内部字段。

`scratch/reading_list/src/library.tive`——组装演示数据并对外提供操作：

```tive
import "model.tive" as model

export func demo_shelf() {
    let shelf = model.Shelf()
    shelf.add(model.Book("Optive 入门", "Ada", 120))
    shelf.add(model.Book("精确数值", "Lin", 88))
    return shelf
}

export func print_lookup(shelf, query) {
    print(model.lookup_message(shelf, query))
}

export func describe_shelf(shelf) {
    return model.describe_all(shelf.books)
}
```

`scratch/reading_list/src/main.tive`——入口，读参数：

```tive
import "model.tive" as model
import "library.tive" as library

let shelf = library.demo_shelf()
shelf.add(model.Book("并发入门", "Rin", 150))

print("书架：", shelf.titles())
for (line in library.describe_shelf(shelf)) {
    print(" -", line)
}
library.print_lookup(shelf, "精确数值")
library.print_lookup(shelf, "不存在")

let args = std.os.args()
if (len(args) > 2) {
    print(f"argv[2] = {args[2]}")
}
```

`scratch/reading_list/tests/library_test.tive`——测试文件本身就是一个 `.tive` 脚本，用 `std.test.assert_eq` 断言：

```tive
import std.test.{ assert_eq }
import "../src/library.tive" as library
import "../src/model.tive" as model

let shelf = library.demo_shelf()
assert_eq(shelf.titles(), ["Optive 入门", "精确数值"])
assert_eq(len(shelf.books), 2)

shelf.add(model.Book("并发入门", "Rin", 150))
assert_eq(len(shelf.books), 3)
assert_eq(shelf.books[2].author, "Rin")
assert_eq(model.lookup_message(shelf, "精确数值"), "found: 精确数值 / Lin / 88p")
assert_eq(model.lookup_message(shelf, "不存在"), "missing: 不存在")
```

运行项目、带脚本参数运行、运行测试：

```powershell
./target/release/Optive.exe run scratch/reading_list
./target/release/Optive.exe run scratch/reading_list -- 你好
./target/release/Optive.exe test scratch/reading_list
```

第一次运行会在项目目录里生成 `Optive.lock`、`Optive.cache` 等本机产物，这是正常的（第 03 章会讲哪些该提交、哪些该忽略）。

## 预期输出

`./target/release/Optive.exe run scratch/reading_list` 的程序输出（stdout）：

```text
书架： ["Optive 入门", "精确数值", "并发入门"]
 - Optive 入门 / Ada / 120p
 - 精确数值 / Lin / 88p
 - 并发入门 / Rin / 150p
found: 精确数值 / Lin / 88p
missing: 不存在
```

带参数 `-- 你好` 时，多出最后一行（`std.os.args()[2]` 是第一个脚本参数）：

```text
argv[2] = 你好
```

若命令输出里先看到 `Project ...`、`Running ...` 之类的状态说明，它们在 stderr 上，不属于程序 stdout；加 `--quiet` 可以静默这些状态行。

`./target/release/Optive.exe test scratch/reading_list` 的测试结果应包含：

```text
test tests/library_test.tive ... ok

test result: ok. 1 passed; 0 failed; 1 total
```

> **关于 `build` 的限制**：当前 0.2.0 的字节码构建器不支持对包含泛型函数的模块做缓存/构建（见 [`src/compiler/bc_cache.rs`](../../../src/compiler/bc_cache.rs)：`uncacheable program shape: generic functions are not supported`）。`reading_list` 的 `model.tive` 含有泛型函数 `describe_one[T: Describable]`，所以它可以用 `run`、`check`、`test` 学习，但直接 `Optive build` 会报这个错误。要练习 Bundle 与独立可执行构建，请使用[第 03 章](03-projects-and-tooling.md)中不含泛型的 `tool_demo`；或者把泛型函数改写为普通函数（例如在 `lookup_message` 里直接调用 `book.describe()`、让 `describe_all` 直接收集 `book.describe()`）后再构建。

## 常见坑

| 现象 | 原因 | 处理 |
| --- | --- | --- |
| `P(1)` 报缺参数，或 `P(1, 2, 3)` 报参数过多 | 字段构造器按字段顺序/默认值绑定 | 对照字段声明；必填字段不能省略，或改用 `__init__` 自定义构造 |
| `p.x = 2` 报错 | 字段用 `let` 声明 | 需要修改的字段写 `var` |
| 普通 `struct` 字段类型不匹配却不报错 | `:` 是软标注，普通结构体不在构造时检查 | 需要检查时写 `var value:: num`，或声明 `typed struct` |
| `protocol` 里只写了 `func f(self)` 没有块，解析失败 | 协议方法要求需要一个空块或 `...` | 写成 `func f(self) {}` 或 `func f(self) ...` |
| 泛型调用报约束不满足 | 实参类型不具备协议要求的成员 | 检查方法名/字段名是否和协议一致；给实参显式类型实参看报错定位 |
| 导入未标注 `export` 的函数得到未定义错误 | 默认私有，没有导出 | 在定义模块里给需要跨模块使用的声明加 `export` |
| 在调用方修改同名全局变量，被导入函数却读不到 | 模块函数读写的是定义模块自己的全局变量 | 通过参数、返回值或模块函数显式传值/取状态 |
| `match` 漏掉分支没报错，但 `check` 有 `W3001` | 运行期不匹配会落到 `else` 或返回 `none` | 补齐分支或显式写 `else`；在 CI 用 `check --deny-warnings` |
| 模块路径找不到 | 导入路径相对于发起导入的文件，不是当前工作目录 | 从导入文件所在目录出发写相对路径；跨目录测试常用 `"../src/..."` |
| `Optive run` 之后相对路径文件找不到 | `run` 会把工作目录切到项目根 | 文件路径按项目根来写；或先用 `std.path.join` 拼绝对路径 |

## 检查点或练习

1. **给 `Book` 加一个 `is_long` 方法**：页数大于等于 100 返回 `true`。验证 `Book("A", "B", 120).is_long()` 为 `true`、`Book("A", "B", 20).is_long()` 为 `false`。
2. **扩展 `Outcome`**：写 `func describe_outcome(outcome)`，`Ok` 时返回 `f"ok:{n}"`，`Err` 时返回 `f"err:{message}"`；用 `Outcome.Ok(3)` 和 `Outcome.Err("bad")` 验证。
3. **写一个 `Measure` 协议和两个结构体**（如 `Meter`、`Kilometer`），泛型函数 `label[T: Measure](x: T)` 返回描述文本；先用显式 `label[Meter](...)`，再试推断调用。
4. **加测试**：给 `reading_list` 增加 `tests/add_book_test.tive`，断言新书架追加两本书后 `len(shelf.books)` 与 `shelf.books[1].title` 正确；运行 `Optive test scratch/reading_list` 应看到 2 个测试通过。
5. **带参数运行**：执行 `./target/release/Optive.exe run scratch/reading_list -- alice bob`，验证只打印 `argv[2] = alice`（当前入口只读取了第一个脚本参数）。

完成后再进入[第 03 章](03-projects-and-tooling.md)，用另一个不含泛型的项目把检查、测试、构建与交付流程走一遍。

## 延伸阅读

- [语言速览](../syntax.md)：类型、结构体、变体与模块速览；
- [宏与高级特性](../macros.md)：泛型、装饰器与宏；
- [API 签名表](../../dev/api-signatures.md)：`protocol`、`std.typing` 等相关入口；
- 示例项目：[dupscan](../../../examples/dupscan/src/scan.tive)（`struct`、`variant`、`protocol`、`friend` 与宏）、[polyrhythm_lab](../../../examples/polyrhythm_lab/src/rhythm.tive)（结构体方法、泛型以外的建模与模块依赖）、[standalone_hello](../../../examples/standalone_hello/src/main.tive)（`import config` 与编译期常量）；
- 测试证据：[vm_structs.rs](../../../tests/vm_structs.rs)、[struct_constructors.rs](../../../tests/struct_constructors.rs)、[vm_enum.rs](../../../tests/vm_enum.rs)、[vm_variant.rs](../../../tests/vm_variant.rs)、[vm_match.rs](../../../tests/vm_match.rs)、[vm_generics.rs](../../../tests/vm_generics.rs)、[vm_types.rs](../../../tests/vm_types.rs)、[vm_import.rs](../../../tests/vm_import.rs)、[orthogonality.rs](../../../tests/orthogonality.rs)；
- 一致性样例：[类型](../../../conformance/06-types.tive)、[模块](../../../conformance/10-modules.tive)；
- 下一章：[03 项目与工具链](03-projects-and-tooling.md)。
