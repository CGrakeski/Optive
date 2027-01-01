# 容器类型对照表

Optive 的内置容器包括 `list`、`tuple`、`set`、`dict`、`bytes`，以及一等容器类型 `deque`（双端队列）与 `heap`（优先队列堆）。本页汇总它们的语义约定、常用方法、相等规则与互相转换方式。

## 一览

| 类型 | 构造 | 顺序语义 | `==` | 可变 | 可作 dict 键 / set 元素 |
| --- | --- | --- | --- | --- | --- |
| `list` | `[1, 2]` | 插入序 | 与另一 `list` 逐元素按序比较 | 是 | 否 |
| `tuple` | `(1, 2)` | 固定序 | 与另一 `tuple` 逐元素按序比较 | 否 | 是（元素都可哈希时） |
| `set` | `{1, 2}` / `set()` | **不保证**遍历顺序 | 集合相等（无序） | 是 | 否 |
| `dict` | `{"a": 1}` | **严格插入序**（见下） | 键值映射相等 | 是 | 否 |
| `deque` | `deque()` / `deque(xs, maxlen = n)` | 双端队列顺序（从前到后） | 仅与另一 `deque` 逐元素按序比较；与 `list` 恒为 `false` | 是 | 否 |
| `heap` | `heap()` / `heap(xs, key = f, reverse = true)` | 按优先级弹出：默认最小堆，`reverse = true` 最大堆 | 按内容**多重集**相等（忽略 key/reverse/历史） | 是 | 否 |

通用约定：

- `len(x)` 用内置函数（新容器不提供 `.len()` 方法）；`for (v in x)` 非破坏遍历；`v in x` 线性/集合查找；
- `copy(x)` 浅拷贝（`heap` 保留 key/reverse 配置与元素）；
- `deque` / `heap` **不参与 `std.json` 自动序列化**，需要时显式 `list.(x)`；
- 与 Python 互操作时 `deque` / `heap` 按普通 list 导出，Python 列表导入后仍是 `list`；
- 打印形式：`deque([1, 2, 3])`、`heap([1, 2, 3])`；类型名 `type(d)` 为 `"deque"`，`type(h)` 为 `"heap"`，可用 `isinstance(d, deque)` / `isinstance(h, heap)`。

## `dict`：保证插入序

- `keys()` / `values()` / `items()` 与 `for` 遍历严格按插入顺序；`for (e in d)` 每轮产出 `[key, value]` 条目对（要只遍历键写 `for (k in d.keys())`）；
- 覆盖已存在键只更新值，**不改变位置**；删除键后重新插入排到末尾；
- JSON 解析与 Python 互操作只对应唯一的 `dict`（不存在 `ordered_dict`）。

方法补齐（与 `set` 使用同一套词汇）：

| 方法 | 行为 |
| --- | --- |
| `remove(k)` | 键不存在抛 `KeyError` |
| `discard(k)` | 键不存在不报错 |
| `update(other)` | 右侧覆盖；已存在键保持原位置，新键按插入序追加 |
| `clear()` | 清空 |
| `copy()` | 浅拷贝 |

函数式入口 `std.dict.update / merge / invert / setdefault / from_items` 与类型方法并存；`merge` 为后者覆盖、可变参，`invert` 重复值后者覆盖，不另设 `merged` / `inverted`。

## `set`：运算符与方法双轨

- **运算符**只接受两侧都是 `set`：`s | t`（并）、`s & t`（交）、`s - t`（差）、`s ^ t`（对称差）；`{1, 2} | [3]` 抛 `TypeError`，不做隐式转换；
- **方法**接受任意可迭代对象（`union(xs)` / `intersection(xs)` / `difference(xs)` / `symmetric_difference(xs)`）；
- 判定与增删：`issubset(xs)`、`issuperset(xs)`、`add(x)`、`discard(x)`（不存在不报错）、`remove(x)`（缺失抛 `KeyError`）；
- 就地家族：`update(xs)`、`intersection_update(xs)`、`difference_update(xs)`、`symmetric_difference_update(xs)`、`clear()`；
- 不提供 `to_list()`：需要列表时写 `list.(s)`。

```tive
let s = {1, 2, 3}
let t = {3, 4}
print(s | t)                    // 含 1、2、3、4 的集合（打印顺序不作保证）
print(s.intersection([2, 3]))   // {2, 3}
print(s.difference([1]))        // {2, 3}
print({1, 2}.issubset([1, 2]))  // true
```

## `deque`

- 构造：`deque()`（无上限）、`deque(iterable, maxlen = none)`；转换 `deque.(xs)`（无 maxlen）；
- `maxlen` 满时：`append` 自动 `popleft`，`appendleft` 自动 `pop`；`extend` / `extendleft` 遵守上限；用超长可迭代构造时保留最后 `maxlen` 个；
- `maxlen` 是只读属性（无上限为 `none`）；`maxlen = 0` 合法（永远为空，不保留元素）；
- 完整方法：`append(x)`、`appendleft(x)`、`pop()`、`popleft()`、`extend(xs)`、`extendleft(xs)`、`rotate(n = 1)`（正数向右）、`insert(i, x)`（越界按 Python 夹取）、`remove(x)`（缺失抛 `ValueError`）、`index(x)`（缺失抛 `ValueError`）、`count(x)`、`reverse()`、`copy()`；
- 下标支持完整整数下标与负索引：`d[0]` / `d[-1]` 为 O(1)，中段 `O(min(i, n - i))`；**不支持切片**（需要切片先 `list.(d)`）；
- 空队列 `pop()` / `popleft()` 抛 `IndexError`；
- `for (x in d)` 从前到后、非破坏；`d == other_deque` 逐元素按序，与 `list` 恒为 `false`。

```tive
let d = deque([1, 2], maxlen = 2)
d.append(3)                     // 自动丢弃 1
print(list.(d))                 // [2, 3]
print(d[-1], len(d))            // 3 2
```

## `heap`

- 构造：`heap()`、`heap(iterable, key = none, reverse = false)`；默认**最小堆**，`reverse = true` 为最大堆（与 `sorted(reverse=)` 用词一致）；转换 `heap.(xs)` 不带 key/reverse，默认最小堆（带 key 请用构造器）；
- 方法：`push(x)`、`pop()`、`peek()`；空堆上 `pop()` / `peek()` 抛 `IndexError`；`reheap()` 按当前 key 重建（O(n)）；
- **key 语义**：在 `push` / 构造时求值一次并随元素缓存，之后外部修改对象字段（如 priority）不会自动生效——调用 `reheap()` 或先 `pop` 再 `push`；key 调用次数等于元素数；
- **并列稳定**：key 相等时按插入序号 FIFO，弹出序为 `(key, 插入序号)` 全序；
- 遍历/转换：`for (x in h)` 与 `list.(h)` 都按优先级顺序返回**非破坏性快照**（O(n log n)），与反复 `pop` 的序列一致；
- 相等：按内容多重集比较（忽略 key/reverse/插入历史，重复元素计次数）：`heap([3, 1, 2]) == heap([1, 2, 3])` 为 `true`，`heap([1, 2]) == [1, 2]` 为 `false`；
- `in` 线性；`len(h)` 内置；`copy(h)` 保留配置与元素。

```tive
let h = heap([3, 1, 2])
print(h.peek(), list.(h))       // 1 [1, 2, 3]
h.push(0)
print(h.pop(), h.pop())         // 0 1
```

## 互相转换：`T.(x)` 与 `convert(T, x)`

转换统一走 `T.(x)` 语法糖 → `convert(T, x)` → `__convert__:<类型>` 分派表：

| 目标 \ 来源 | `list` / `tuple` / `set` | `dict` | `deque` | `heap` |
| --- | --- | --- | --- | --- |
| `list.(x)` | list / tuple / set / iterator：取元素序列 | 不支持（抛 `TypeError`；先 `d.items()` 或 `d.keys()` 再转） | 从前到后的列表 | **按优先级排序的列表** |
| `set.(x)` | list / tuple / deque / heap / iterator：去重集合 | 不支持（抛 `TypeError`） | 元素集合 | 元素集合 |
| `tuple.(x)` | list / tuple / set / deque / heap / iterator | 不支持（抛 `TypeError`） | 从前到后的元组 | 按优先级排序的元组 |
| `deque.(x)` | 按顺序构造 | 按迭代顺序构造（字典迭代产出 `[key, value]` 条目） | 从前到后重建（不保留 `maxlen`） | 按优先级顺序的 deque |
| `heap.(x)` | 构造最小堆 | 由 `[key, value]` 条目构造的最小堆 | 最小堆 | 按元素重建成默认最小堆（不保留 key / reverse） |

`heap.(xs)` 不带 key/reverse；即使来源本身是 `heap`，也按迭代顺序取出元素后重建默认最小堆（保留配置请用 `copy(h)`）。需要自定义 key 请写 `heap(xs, key = f)` 或 `heap(xs, reverse = true)`。`deque.(xs)` 不带 maxlen；需要上限请写 `deque(xs, maxlen = n)`。`list` / `set` / `tuple` 的 `T.(x)` 转换不接受 `dict`，需要时先用 `d.keys()` / `d.items()` 取列表。
