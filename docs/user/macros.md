# 宏与高级特性

## 装饰器

装饰器必须与 `func` 或 `do` 写在同一行，并且不使用 `@`：

```tive
memoize func square(x) {
    x * x
}
```

多个装饰器依次写在声明前。它们从靠近 `func` 的一层开始包装，因此：

```tive
deco2 deco1 func compute(x) {
    x * x
}
```

等价于先得到 `deco1(compute)`，再得到 `deco2(...)`。装饰器前缀可以是任意表达式，不局限于标识符、成员访问或调用。例如匿名函数也可以直接充当装饰器：

```tive
do(wrapper) { wrapper() } func run_now() {
    print("running")
}
```

装饰器表达式的末尾与被装饰的声明必须在同一行；表达式自己的块可以跨行，只要闭合 `}` 后同行紧接 `func` 或 `do`。

可用装饰器和参数以 `std.decos` 当前导出为准，例如 `log`、`once`、`memoize`、`timer`、`debug`、`retry`、`validate`、`catch`、`deprecated`、`trace`、`singleton`。使用标准装饰器前先从 `std.decos` 导入：

```tive
import std.decos.{ memoize }

memoize func square(x) {
    x * x
}
```

## 宏

宏接收的是**未求值的语法片段**（token 串），而不是已经求值的值。宏调用使用花括号，与圆括号的函数调用一眼可分：

```tive
import std.macros.{ assert_eq, or_else }

assert_eq{1 + 1, 2}
let value = or_else{none, 42}
```

标准宏来自 `src/stdlib/macros.tive`，当前包括 `dbg`、`assert`、`assert_eq`、`assert_ne`、`todo`、`unimplemented`、`unreachable`、`or_else`、`ignore`、`time_it`、`when`、`unless`、`identity`、`stringify`。使用前需要从 `std.macros` 导入。

`time_it` 接受表达式、单条语句、多行语句块（换行分隔）或空输入：它执行大括号内的代码并返回结果。表达式或单条语句返回其求值结果，多语句块返回最后一条表达式语句的值，空输入 `time_it{}` 返回 `none`；若输入本身是函数值（如 `do() { 40 + 2 }`），则直接返回该函数而不立即调用它。计时使用 `std.time.monotonic()`，并通过标准输出打印一行 `[time_it] <耗时> s`（`<耗时>` 是运行时数值的正常显示，不承诺固定小数位；空输入也会打印耗时）。例如：

```tive
import std.macros.{ time_it }

let answer = time_it{ 40 + 2 }    // 打印 [time_it] ... s，返回 42
print(answer)                     // 42

print(time_it{                    // 多语句块：打印耗时，返回最后表达式的值 42
    let a = 1
    a + 41
})

let f = time_it{ do() { 40 + 2 } } // 输入是函数值：返回函数，不立即调用
print(f())                         // 42

let empty = time_it{}              // 空输入：打印耗时，返回 none
print(empty)                       // none
```

### 声明宏

宏声明的参数恰好 1 个，是调用点的 token 串；宏体的返回值必须是 AST：

```tive
macro twice(tokens) {
    let e = std.tokens.parse(tokens)
    quote with(v) {
        {
            let t = v
            t + t
        }
    }.bind(v = e)
}

print(twice{21})   // 42
```

- `quote ... { ... }` 构造模板，产物是 AST；`quote_token` 则产 token 串。
- 模板里的占位符用 `with(a, b)` 声明，由 `.bind(a = 表达式, b = 表达式)` 填入；右侧表达式正常求值，且**只求值一次**（先绑定到局部变量再使用）。
- 语法糖：可在 `with` 里直接内联绑定——`quote with(v = e, w) { ... }` 等价于 `quote with(v, w) { ... }.bind(v = e)`；糖之后再写 `.bind(...)` 也合法，后写覆盖同名占位符。
- `quote(名字)` 括号里声明的是**卫生名**：模板中的同名标识符会被重命名为唯一的内部名，展开不会污染调用处的作用域。
- 宏必须先声明后使用，仅限本文件；`name{...}` 的实参不按逗号切分，需要切分时在宏体内调用 `std.tokens.split_commas`。

### const macro：编译期展开

`const macro` 在**编译期**执行并替换调用点，运行期不保留任何调用痕迹：

```tive
const macro mk(tokens) {
    let n = std.tokens.parse(tokens)
    quote with(v) { v * 100 }.bind(v = n)
}

print(mk{42})   // 4200，编译期已算好
```

边界：const macro 的实参同样可以是任意 token 片段，但**const 调用不能嵌在运行期宏的实参里**——运行期宏的实参对编译期展开器是原始 token，展开器不进入其内部；运行期真正调用到编译期宏时会报专用错误（`编译期宏 ... 不能在运行期调用`）。两者应并排使用：先取 const 值，再传给运行期宏。

### 原始界定符 `#{...}#`

宏调用默认要求花括号配平；用 `#{...}#` 可以接收任意 token 片段（到匹配的 `}#` 为止，内部不做括号配平）：

```tive
macro raw_demo(tokens) {
    print(std.tokens.unparse(tokens))
    quote { 0 }
}
raw_demo#{ 这里 } 有不配平的花括号 { { 嵌套 } }#
```

### std.tokens 工具箱

宏体通过 `std.tokens` 处理 token 串：

| 类别 | 常用函数 |
|---|---|
| 切分与查询 | `split_commas`、`split_by`、`group_brackets`、`find`、`trim`、`concat`、`len`、`get` |
| 构造 token | `ident`、`keyword`、`num`、`text`、`op`、`punct`、`newline` |
| 访问 token | `kind`、`value`、`line`、`column` |
| 互转 | `lex(text) -> token 串`、`parse(tokens) -> AST`、`unparse(tokens) -> text` |

配套的内建函数：

- `eval(ast)`：执行 AST，返回结果值；在调用处作用域内求值。
- `eval_token(tokens)`：token 串先 parse 再执行。

### 典型示例：自定义 unless

```tive
macro unless(tokens) {
    let parts = std.tokens.split_commas(tokens)
    let cond = std.tokens.parse(parts[0])
    let body = std.tokens.parse(parts[1])
    quote with(a, b) { if (not (a)) b }.bind(a = cond, b = body)
}

var x = -1
unless{x > 0} { print("x 非正数") }
```

完整可运行的演示见 `examples/token-macros.tive`；设计细节、错误码（`E_NOT_A_MACRO`、`E_CONST_MACRO_RUNTIME`、`E_EXPAND_BUDGET` 等）与实现状态见[设计参考](../design-token-macros.md)。

## Pipeline

pipeline 使用 `|>`：左侧表达式求值一次并绑定到临时变量，右侧表达式中的 `_` 占位符替换为该临时变量；它在编译期展开，不是独立的 VM 类型。

```tive
func double(n) { return n * 2 }
func inc(n) { return n + 1 }

print(5 |> double(_))             // 10
print(3 |> inc(_) |> double(_))   // 8
print(6 | 3)                      // 7：`|` 是位或，不是 pipeline
```

`|` 是整数的按位或（`6 | 3` 为 `7`），也是 `match` 的模式或（如 `case (1) | (2)`）；pipeline 必须写 `|>`。

## 泛型、协议和运行时类型

```tive
protocol Multiplyable {
    func __mul__(self, other) { }
}

func identity[T](x: T) -> T {
    x
}

func twice[T: Multiplyable](x: T) -> T {
    x * 2
}

print(identity(42))    // 42
print(twice[num](5))   // 10
```

协议必须先用 `protocol` 声明再作为约束使用，方法要求以空块 `{ }` 结尾；约束在调用点检查。
`isinstance(value, Type)` 做运行时类型判断；`::` 是强约束，`:` 是软注解。类型系统目前是动态语言上的渐进增强，而不是要求所有值在编译时完全确定类型。

## 为什么宏使用花括号

花括号让 `swap{a, b}` 这样的宏调用与普通函数调用一眼可分。函数只能接收已经求值的值，宏则能操作调用处的 AST 和绑定；这正是宏存在的理由，而不只是为了缩短函数写法。完整契约见 [Token 宏设计参考](../design-token-macros.md)。
