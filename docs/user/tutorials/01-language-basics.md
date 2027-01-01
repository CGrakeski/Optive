# 01 语言基础：值、精确数值与程序结构

这一章带你从“能算出结果”走到“能写小函数、处理文本和集合、捕获错误”。Optive 是动态语言，但它的数值系统比多数脚本语言更严格：**整数任意精度，除法保留精确有理数**。先把这一点理解透，后面学建模、并发和 Python 互操作都会轻松很多。

## 本章目标

- 认识 Optive 的一等值：`num`、`text`、`bool`、`none`、`list`、`dict`、`set`、`tuple`、`bytes`、函数与类型；
- 用 `let`、`var`、`const` 管理绑定，分清“不可重新绑定”和“对象内容可修改”；
- 写带默认参数、关键字参数、可变参数、闭包和隐式返回的函数；
- 掌握字符串、原始字符串、字节串与 f-string 格式说明符；
- 用列表、字典、集合、元组、切片、推导式和生成器表达式处理数据；
- 用 `if`/`elif`/`else`、`while`、`loop`、`for`、`break`/`continue`、`for ... else` 控制流程；
- 用 `throw`、`try`/`catch`/`else`、`?` 处理错误，知道常见异常类型。

## 前置知识

- 已按[教程导览](README.md)从源码构建 CLI，并能运行 `./target/release/Optive.exe --version`；
- 会用终端进入仓库根目录、创建文件、运行命令。Windows 示例用 PowerShell 写法 `./target/release/Optive.exe`；Linux / macOS 换成 `./target/release/Optive`。

本教程中的 `.tive` 示例可以保存到仓库根目录下的 `scratch/`（自己新建，不属于仓库内容），例如 `scratch/ch01.tive`。逐段运行：

```powershell
./target/release/Optive.exe scratch/ch01.tive
```

脚本文件和 `run` 只输出程序显式 `print` 的内容；`Optive -c "<代码>"` 还会在最后打印最后一个非 `none` 的表达式结果。

## 分步操作

### 第 1 步：值、类型与精确数值

Optive 的常用值如下（`type(x)` 返回类型名）：

| 值 | 例子 | `type(x)` |
| --- | --- | --- |
| 数值 | `42`、`1 / 2`、`3.14`、`0x10`、`0b1010` | `num` |
| 文本 | `"hello"`、`f"{name}"`、`r"raw"` | `text` |
| 布尔 | `true`、`false` | `bool` |
| 空值 | `none` | `nonetype` |
| 列表 | `[1, 2, 3]` | `list` |
| 字典 | `{"a": 1}` | `dict` |
| 集合 | `{1, 2, 3}`、`set()` | `set` |
| 元组 | `(3, 4)`、`(42,)` | `tuple` |
| 字节串 | `b"hi"`、`b"\x00\xff"` | `bytes` |

把下面代码保存为 `scratch/ch01_numbers.tive` 并运行：

```tive
print(type(1), type("hi"), type(true), type(none))  // num text bool nonetype
print(1 + 2 * 3)                                    // 7
print(1 / 2)                                        // 1/2
print(8 / 2)                                        // 4
print(3.14 + 3.14)                                  // 157/25
print(0.1(6)... + 1 / 6)                            // 1/3
print(int(7 / 2), int(-7 / 2))                      // 3 -3
print(0x10 + 0b1010)                                // 26
print(999999999999999999 + 1)                       // 1000000000000000000
print(f"{22 / 7:.2f}")                              // 3.14
```

预期输出：

```text
num text bool nonetype
7
1/2
4
157/25
1/3
3 -3
26
1000000000000000000
3.14
```

要点：

- **`/` 永远做精确除法**：`1 / 2` 是 `1/2`，`8 / 2` 是整数 `4`，`3.14 + 3.14` 是 `157/25`。小数和科学计数法（如 `1.5e1`）同样按精确有理数解析，不会引入二进制浮点误差；
- **循环小数有专门写法**：`0.(3)...` 表示 `1/3`，`0.1(6)...` 表示 `1/6`；
- **`int(x)` 向零截断**：`int(7 / 2)` 是 `3`，`int(-7 / 2)` 是 `-3`；它也能解析整数字符串，如 `int("123")`；
- **`%` 的余数符号跟随除数**：`7 % 3` 是 `1`，`(-1 / 3) % 1` 是 `2/3`；
- **展示小数请用格式说明符**：`f"{22 / 7:.2f}"` 得到 `3.14`。`floatstring(n)` 可以把数值转成十进制字符串，但需要固定精度时 f-string 更可控；
- **文本转数值**：`num.("42")` 得到 `42`，`num.("abc")` 抛出 `ValueError`，消息为 `invalid number literal: abc`；`int("42")` 也能用。
- **相等与比较**：`==`/`!=` 对任意类型都返回布尔值，不相关类型不会抛错，只是不相等（`1 == "1"` 为 `false`、`1 != "1"` 为 `true`、`1 == true` 为 `false`、`1 == none` 为 `false`）；不同数值表示仍按精确值相等（`1 == 1/1`、`1/2 == 2/4` 为 `true`）；排序 `<`、`<=`、`>`、`>=` 只接受可比较类型（数值之间或文本之间），跨类型抛 `TypeError`；`is` 仍是身份比较。

> 这些行为由 `tests/vm_arithmetic.rs`、`tests/fstring_spec.rs` 与 `tests/vm_try.rs` 直接断言，见[算术测试](../../../tests/vm_arithmetic.rs)。

### 第 2 步：绑定——`let`、`var` 与 `const`

```tive
let answer = 42        // 不可重新绑定
var count = 0          // 可以重新绑定
const LIMIT = 3        // 常量式绑定，同样不能重新赋值

count = count + 1
print(answer, count, LIMIT)  // 42 1 3

let xs = [1, 2]
xs.append(3)           // 允许：修改列表内容
xs[0] = 10             // 允许：修改列表元素
print(xs)              // [10, 2, 3]
```

预期输出：

```text
42 1 3
[10, 2, 3]
```

规则与建议：

- `let` 和 `const` 绑定不能再次赋值，`var` 可以；`const` 还用于编译期常量与 `const func`（后续章节会见到）；
- “不可重新绑定”不等于“对象不可变”：`let xs = [...]` 之后仍可 `xs.append(...)`、`xs[i] = ...`，但不能写 `xs = [...]`；
- 在块内对已存在的 `var` 赋值会更新外层绑定，例如 `if (true) { count = count + 10 }` 之后 `count` 变为 `11`；
- 惯用法：默认写 `let`，确实需要重新赋值时才写 `var`；不打算修改的常量写 `const`。

### 第 3 步：函数、默认参数、关键字参数与闭包

把下面代码保存为 `scratch/ch01_functions.tive`：

```tive
func add(a, b = 2) {
    a + b                     // 最后一条表达式就是返回值
}

func sub(a, b) {
    return a - b              // 也可以显式 return
}

func collect(a, *rest, **kw) {
    return [a, rest, kw]
}

print(add(3))                   // 5
print(add(3, 10))               // 13
print(sub(b = 3, a = 10))       // 7
print(collect(1, 2, 3, x = 9))  // [1, [2, 3], {"x": 9}]

func make_adder(n) {
    return do(x) { return x + n }
}
let add10 = make_adder(10)
print(add10(5))                 // 15

let doubled = do {
    let x = 21
    x * 2
}
print(doubled)                  // 42
```

预期输出：

```text
5
13
7
[1, [2, 3], {"x": 9}]
15
42
```

要点：

- **隐式返回**：函数体最后一条表达式就是返回值；`return` 可提前返回；不带值的 `return` 返回 `none`；
- **默认参数**：默认值表达式在函数**定义时**求值一次。例如 `var n = 1; func f(x = n) { x }; n = 99; f()` 返回 `1`，不是 `99`；
- **关键字参数与可变参数**：调用时可以写 `sub(b = 3, a = 10)`；`*rest` 收集多余位置参数为列表，`**kw` 收集多余关键字参数为字典；调用时也可以用 `f(*xs, **kw)` 展开实参；
- **函数是一等值**：可以赋给变量、作为参数传递、从函数返回；`do(x) { ... }` 创建匿名函数，`do { ... }` 创建并立即执行一个块（块的最后一条表达式是它的值）；
- **闭包**：函数内部的 `do` 或嵌套 `func` 可以捕获外层局部变量；
- **生成器**：函数体（包括 `do` 以及 `struct` / `enum` 的方法体）中出现 `yield` 时，该函数自动成为生成器，调用返回惰性迭代器；`yield from` 可委托另一个迭代器。没有 `yield` 的函数直接返回结果：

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

- 注意：单独的 `{ ... }` **不是**表达式（会解析失败）；需要“带值的块”时写 `do { ... }`。

### 第 4 步：字符串、原始字符串与 f-string

```tive
let name = "Optive"
let ratio = 22 / 7
print(f"Hello, {name}! {ratio:.2f}")        // Hello, Optive! 3.14

print(f"{255:x} {255:X} {8:o} {5:b}")        // ff FF 10 101
print(f"{1234567:,}")                       // 1,234,567
print(f"[{"ab":>6}] [{"ab":<6}] [{"ab":^6}]")  // [    ab] [ab    ] [  ab  ]
print(f"[{"ab":*^6}]")                      // [**ab**]
print(f"{7:04} {42:+d}")                    // 0007 +42
print(f"{{a}}")                             // {a}

let s = "世界 hello"
print(len(s))                               // 8
print(s[0])                                 // 世
print("hello"[1:4])                         // ell
print("世界你好"[2:4])                      // 你好
print("  Optive  ".strip().lower())         // optive
print("a,b,c".split(","))                   // ["a", "b", "c"]
print("Optive".contains("tiv"))             // true
```

预期输出：

```text
Hello, Optive! 3.14
ff FF 10 101
1,234,567
[    ab] [ab    ] [  ab  ]
[**ab**]
0007 +42
{a}
8
世
ell
你好
optive
["a", "b", "c"]
true
```

补充说明：

- 文本字面量使用双引号 `"..."`；当前 0.2.0 的词法分析器不接受单引号字符串（`'hi'` 会报 `unexpected character`，以当前二进制为准）。三引号 `"""..."""` 可写多行文本；`f"""..."""` 是多行 f-string；
- `r"..."` 是原始字符串，不解析反斜杠转义；`b"..."` 是字节串，例如 `b"hi"[0]` 是 `104`，`b"\x00\xff"` 长度为 `2`；
- 常见转义：`\n`、`\t`、`\\`、`\"`、`\x41`（`A`）、`\u0041`（`A`）；未知转义（如 `\q`）会原样保留；
- f-string 的格式说明符支持：`.2f`/`.0f` 固定小数位，`e`/`.3e` 科学计数，`g` 通用格式，`x`/`X`/`o`/`b` 进制，`,` 千分位，`>`/`<`/`^` 对齐（前面可加填充字符如 `*`），`0` 补零，`+` 显示正号，`d` 整数十进制；
- `d` 说明符要求整数：`f"{1 / 3:d}"` 会报错；非法说明符（如 `f"{1:q}"`）同样报错；
- 插值里可以放表达式、嵌套引号和注释，例如 `f"{1 /* } */ + 1}"` 得到 `2`；`{{` 与 `}}` 输出字面花括号；
- 文本方法：`upper()`、`lower()`、`strip()`、`split(sep)`、`contains(sub)`；更多文本函数见 `std.text`（如 `std.text.join`、`std.text.rjust`）。

### 第 5 步：列表、字典、集合、元组、字节串与推导式

```tive
let xs = [1, 2, 3]
xs.append(4)
print(len(xs), xs[0], xs[len(xs) - 1])   // 4 1 4
print(xs[1:3])                            // [2, 3]
print(xs[-2:])                            // [3, 4]
print(xs + [5])                           // [1, 2, 3, 4, 5]
print([x * x for (x in xs) if (x > 1)])   // [4, 9, 16]

let bag = {1, 2, 2}
bag.add(3)
print(len(bag))                           // 3

let user = {"name": "Ada", "lang": "Optive"}
print(user["name"])                       // Ada
print(len(user.keys()))                   // 2
print(user.get("city", "unknown"))        // unknown

let pair = (3, 4)
print(pair[0] + pair[1])                  // 7
let raw = b"hi"
print(len(raw), raw[0])                   // 2 104
print(bytes.([65, 66]).decode())          // AB

import std.iter.{ to_list }
let g = (x * 2 for (x in [1, 2, 3]))
print(to_list(g))                         // [2, 4, 6]
```

预期输出：

```text
4 1 4
[2, 3]
[3, 4]
[1, 2, 3, 4, 5]
[4, 9, 16]
3
Ada
2
unknown
7
2 104
AB
[2, 4, 6]
```

要点与习惯：

- **列表**：`append(x)` 追加、`extend(xs)` 扩展、`pop()` 弹出；`len(xs)` 是内建函数，**不是** `xs.len()`；
- **切片**：`xs[start:stop:step]`，省略起点/终点表示到边界，负数下标从末尾算，例如 `xs[-2:]`；字符串切片按 Unicode 字符计；
- **字典**：`d[k]` 在键不存在时抛 `KeyError`；`d.get(k, default)` 更安全；`set(k, v)` 写入，`keys()`/`values()`/`items()` 返回列表；**字典保证插入顺序**：`keys()`/`values()`/`items()` 与 `for` 遍历严格按插入序，覆盖已有键不改变位置，删除后重新插入排到末尾；`remove(k)`（缺失抛 `KeyError`）/ `discard(k)`（缺失不报错）/ `update(other)` / `clear()` / `copy()` 与集合的方法词汇一致；
- **集合**：`{1, 2, 2}` 去重；空集合必须写 `set()`，因为 `{}` 是空字典；`add`/`remove`/`discard` 增删，`in` 判断成员；集合代数方法 `union`/`intersection`/`difference`/`symmetric_difference` 与 `issubset`/`issuperset` 接受任意可迭代对象（以及就地版本 `update`/`intersection_update`/`difference_update`/`symmetric_difference_update`/`clear`）；运算符 `|`、`&`、`-`、`^` 只接受两个 `set`，`{1, 2} | [3]` 抛 `TypeError`（不做隐式转换）；集合不保证顺序；
- **元组**：`(3, 4)` 不可变；单元素元组写 `(42,)`；`tuple.([1, 2])`、`list.({1, 2})`、`bytes.([65, 66])` 做类型转换；
- **推导式**：列表 `[expr for (x in xs) if (cond)]`、集合 `{expr for (...)}`、字典 `{k: v for (...)}`；生成器表达式 `(expr for (...))` 是惰性的，常配合 `std.iter.to_list` 物化；
- **混合类型容器**：`in`、`unique` 以及集合、字典键按值比较并区分类型，可处理混合类型；`{1, "1", true}` 有 3 个元素，`unique([1, "1", true, 1, none, none])` 得到 `[1, "1", true, none]`；
- **多个迭代器是并行 zip，不是笛卡尔积**：`[x + y for (x in [1, 2], y in [10, 20])]` 得到 `[11, 22]`。

### 第 6 步：控制流

```tive
func classify(n) {
    if (n < 0) {
        return "negative"
    } elif (n == 0) {
        return "zero"
    } else {
        return "positive"
    }
}
print(classify(-1), classify(0), classify(2))  // negative zero positive

var total = 0
for (x in [1, 2, 3, 4]) {
    if (x == 2) { continue }
    total = total + x
}
print(total)          // 8

var n = 0
loop (3) { n = n + 1 } // 固定次数循环
print(n)               // 3

var t = 0
while (true) {
    t = t + 1
    if (t == 4) { break }
}
print(t)               // 4

print(if total > 5 then "big" else "small")  // big

func has_even(xs) {
    for (x in xs) {
        if (x % 2 == 0) { break }
    } else {
        return false      // 没有 break 时才执行
    }
    return true
}
print(has_even([1, 3]), has_even([1, 2, 3]))  // false true

var pairs = 0
outer for (row in [[1, 2], [3, 4]]) {
    for (cell in row) {
        pairs = pairs + 1
        if (cell == 2) { break outer }
    }
}
print(pairs)           // 2
```

预期输出：

```text
negative zero positive
8
3
4
big
false true
2
```

补充：

- `elif` 是关键字（不是 `else if`）；`else if` 写法不被这里使用，统一用 `elif`；
- `loop (n) { ... }` 固定执行 `n` 次；`loop { ... }` 是无限循环，需要 `break`、`return` 或取消请求退出；
- `for (x in xs)` 可遍历列表、字符串、范围（`std.math.range`）、生成器和 `Channel`；
- 带标签的循环写作 `outer for (...) { ... }` 或 `outer loop { ... }`，用 `break outer` / `continue outer` 跳出或继续指定层；标签拼错会被 `Optive check` 报为 `E6002`；
- `for ... else`：循环正常结束（未 `break`）时执行 `else`；
- `if cond then a else b` 是**表达式**，可以直接放在 `let`、函数实参或运算里；`if (cond) { ... } else { ... }` 是语句形式；
- 小技巧：`if (p := 3) { print(p) }` 在条件里做一次命名赋值；`5 |> double(_)` 是管道写法，等价于把 `5` 作为 `_` 位置的实参传给 `double`（`double(5)` 得到 `10`）。

### 第 7 步：异常处理

```tive
func parse_age(text) {
    var n = none
    try {
        n = num.(text)
        if (n < 0) {
            throw ValueError("age must be non-negative")
        }
    } catch (e: ValueError) {
        print("bad value:", e.message)
        return none
    } else {
        print("parsed ok")
    }
    return n
}

print(parse_age("42"))
print(parse_age("-1"))
print(parse_age("abc"))
```

预期输出：

```text
parsed ok
42
bad value: age must be non-negative
none
bad value: invalid number literal: abc
none
```

规则：

- `throw` 只接受异常对象；`throw 1` 会得到 `TypeError: can only throw exception`；
- `try { ... } catch (e) { ... }` 捕获任意异常（等价于捕获 `BaseException`）；`catch (e: ValueError)` 只捕获指定类型及其子类；`else` 在 `try` 块**没有抛异常**时执行；
- 异常对象有 `e.message`（文本）和 `e.traceback`；未捕获的异常会终止程序并打印调用栈；
- 常用内建异常：`BaseException`（所有异常的根）、`Exception`（多数业务异常的基类）、`RuntimeError`、`ValueError`、`TypeError`、`NameError`、`AttributeError`、`ArithmeticError`、`ZeroDivisionError`、`LookupError`、`KeyError`、`IndexError`、`IOError`、`AssertionError`、`NotImplementedError`、`RecursionError`、`DeadlockError`、`TimeoutError`、`Cancelled`、`PythonError`；继承关系来自 `src/frontend/error.rs`（例如 `KeyError`/`IndexError` 属于 `LookupError`，`ZeroDivisionError` 属于 `ArithmeticError`，`RecursionError`/`DeadlockError` 属于 `RuntimeError`，`TimeoutError` 直接继承 `Exception`，可被 `catch (e: Exception)` 捕获）；`Cancelled` 直接继承 `BaseException` 而不是 `Exception`，因此 `catch (e: Exception)` 不会捕获取消，需要 `catch (e: Cancelled)`、`catch (e: BaseException)` 或不带类型的 `catch (e)`；
- `expr?` 用于 `Result` / `Option`：成功时解包取值，失败时从当前函数提前返回失败值（只能在非生成器函数内使用）；
- 宿主内建错误可以直接捕获：未定义名称是 `NameError`（消息 `undefined name: ...`），`[1][99]` 是 `IndexError`（`index out of range`），`{"a": 1}["b"]` 是 `KeyError`（`key not found`），`1 / 0` 是 `ZeroDivisionError`（`division by zero`）。

### 第 8 步：综合检查点

把下面程序保存为 `scratch/ch01_checkpoint.tive` 并运行：

```tive
func average(xs) {
    if (len(xs) == 0) {
        throw ValueError("empty list")
    }
    var total = 0
    for (x in xs) {
        total = total + x
    }
    return total / len(xs)
}

func safe_average(xs) {
    var result = none
    try {
        result = average(xs)
    } catch (e: ValueError) {
        result = none
    }
    return result
}

print(average([1, 2, 3, 4]))
print(f"{average([1, 2, 3, 4]):.2f}")
print(safe_average([]))
print(safe_average([10, 20]))
```

运行：

```powershell
./target/release/Optive.exe scratch/ch01_checkpoint.tive
```

## 预期输出

上面的综合检查点应输出：

```text
5/2
2.50
none
15
```

如果结果不同，先检查是否误用了 `let` 给累计变量赋值、是否把 `f"{...:.2f}"` 写成了普通字符串，以及空列表是否真的进入了 `throw` 分支。

## 常见坑

| 现象 | 原因 | 处理 |
| --- | --- | --- |
| 期望 `0.5` 却得到 `1/2` | `/` 返回精确有理数，不是浮点 | 需要小数展示时用 `f"{x:.2f}"`；需要截断时用 `int(x)` |
| `let` 变量再次赋值报错 | `let` 绑定不可重新绑定 | 需要重新赋值就声明为 `var`；只修改容器内容时保留 `let` 即可 |
| `!1` 报 `TypeError: ! requires bool` | `!` 只接受布尔值 | 用 `not 1`（`not` 按真值判断；`0`、空串、空容器为假） |
| `[1, 2].len()` 报错 | `len` 是全局内建函数 | 写 `len([1, 2])`；文本方法另有 `upper`/`lower`/`strip`/`split`/`contains` |
| `d["missing"]` 抛 `KeyError` | 下标读取不存在的键会抛错 | 用 `d.get("missing", default)`；或先 `if ("missing" in d)` |
| `num.("abc")` 抛 `ValueError` | 文本不是合法数值字面量 | 先校验或放进 `try`/`catch`；`int("abc")` 同样会失败 |
| `f"{1:q}"` 或 `f"{1 / 3:d}"` 运行时报错 | 格式说明符非法，或 `d` 用在非整数上 | 对照第 4 步的说明符表；对有理数用 `f`/`e`/`g` |
| `sorted([10, 9, 2, 100, 33])` 得到 `[10, 100, 2, 33, 9]` | `std.collections.sorted` 默认按显示字符串排序 | 需要数值序时传 key 回调：`sorted(xs, do(n) { return n })` 得到 `[2, 9, 10, 33, 100]` |
| `[x + y for (x in [1, 2], y in [10, 20])]` 只有两个元素 | 多个迭代器是 zip，不是笛卡尔积 | 需要笛卡尔积时用嵌套循环或嵌套推导式 |
| `let s = set()` 写成 `{}` 得到字典 | `{}` 是空字典字面量 | 空集合用 `set()`；非空集合写 `{1, 2}` |
| `1 == "a"` 得到 `false` | `==`/`!=` 对任意类型都返回布尔值，跨类型只是不相等 | 需要按数值比较时先转换类型（如 `num.(raw) == 1`）；排序 `<`/`>` 跨类型仍会抛 `TypeError` |
| `input("> ")` 返回值不能直接参与数值运算 | `input` 返回文本 | 用 `num.(raw)` 或 `int(raw)` 转成数值，并处理非法输入 |

## 检查点或练习

1. **最大公约数**：写 `func gcd(a, b)`，用 `while` 和 `%` 实现欧几里得算法，使 `print(gcd(48, 18))` 输出 `6`。
2. **安全除法**：写 `func safe_div(a, b)`，`b == 0` 时捕获 `ZeroDivisionError` 并返回 `none`；验证 `safe_div(1, 0)` 输出 `none`、`safe_div(1, 2)` 输出 `1/2`。
3. **列表统计**：不用 `std.collections`，手写 `func stats(xs)` 返回 `[最小值, 最大值, 总和]`，使 `print(stats([4, 1, 7, 2]))` 输出 `[1, 7, 14]`。
4. **文本清洗**：写 `func normalize(text)` 返回去掉首尾空白并转小写的结果，使 `print(normalize("  Optive  "))` 输出 `optive`。
5. **格式化收据**：给定 `name = "Keyboard"`、`qty = 2`、`price = 29900`（单位：分），用 f-string 输出 `Keyboard x 2 = 598.00`，其中金额用 `:.2f` 保留两位小数（先把分除以 100）。
6. **错误处理**：写 `func to_int(text)`，成功返回整数，失败（`ValueError`）返回 `none`；验证 `to_int("42")` 输出 `42`、`to_int("4x")` 输出 `none`。

参考答案可以对照本章各步的代码；完成后把练习代码放在 `scratch/` 下运行，再继续下一章。

## 延伸阅读

- [语言速览](../syntax.md)：更紧凑的语法总览；
- [上手教程](../tutorial.md)：CLI、REPL 与项目创建；
- [宏与高级特性](../macros.md)：装饰器、`quote`、`const macro` 与泛型；
- 一致性样例：[算术](../../../conformance/01-arithmetic.tive)、[函数](../../../conformance/02-functions.tive)、[异常](../../../conformance/03-exceptions.tive)、[作用域](../../../conformance/05-scope.tive)、[类型](../../../conformance/06-types.tive)；
- 测试证据：[vm_arithmetic.rs](../../../tests/vm_arithmetic.rs)、[vm_functions.rs](../../../tests/vm_functions.rs)、[vm_call_args.rs](../../../tests/vm_call_args.rs)、[vm_collections.rs](../../../tests/vm_collections.rs)、[vm_slices.rs](../../../tests/vm_slices.rs)、[vm_comprehensions.rs](../../../tests/vm_comprehensions.rs)、[vm_control.rs](../../../tests/vm_control.rs)、[vm_try.rs](../../../tests/vm_try.rs)、[fstring_spec.rs](../../../tests/fstring_spec.rs)、[string_escapes.rs](../../../tests/string_escapes.rs)；
- 下一章：[02 数据建模与模块](02-data-modeling-and-modules.md)。
