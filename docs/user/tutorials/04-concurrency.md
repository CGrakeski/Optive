# 04 并发：`go`/`await`、通道、锁与取消

Optive 的并发模型很直接：函数不需要写 `async`，用 `go` 提交任务，用 `await` 取结果；任务之间通过 `Channel` 传值，用 `Mutex`、原子量保护共享状态，用 `WaitGroup` 汇合，用 `cancel_flag` / `Task.cancel()` 协作式取消。本章还会讲清一个容易忽略的事实：**默认只有一个 worker（M:1 协作调度）**，只有设置 `OPTIVE_WORKERS` 大于 1 才会真正多线程并行（M:N）。

## 本章目标

- 用 `go` 提交任务、`await` 等待结果，理解 `suspend` 与任务状态；
- 说清 M:1 协作调度与 M:N 真并行的区别，以及 `OPTIVE_WORKERS`、`std.async.workers()` 的作用；
- 用 `Channel`（无缓冲/有缓冲）、`close`、`for ... in` 与 `select` 组织数据流；
- 用 `Mutex`、`with (m.lock() as g)`、`std.sync.Atomic` 保护共享状态；
- 用 `WaitGroup`、`std.async.taskgroup`、`gather`、`race`、`par_map`、`par for` 汇合任务；
- 用 `Task.cancel()`、`cancel_flag{...}`、`with_timeout` 做协作式取消；
- 识别并排查死锁、竞态、漏 `done()`、误用 `none` 等常见问题。

## 前置知识

- 完成[第 01 章](01-language-basics.md)与[第 02 章](02-data-modeling-and-modules.md)：函数、`do` 块、结构体、`match`、异常；
- 已构建 CLI，能从仓库根目录运行 `./target/release/Optive.exe`；
- 本章示例放在 `scratch/` 下，例如 `scratch/ch04.tive`；Linux / macOS 去掉可执行文件后缀 `.exe`。

## 分步操作

### 第 1 步：第一个并发程序——`go`、`await` 与 `suspend`

```tive
func total(price, count) { price * count }

let task = go total(12, 3)
print(await task)          // 36

// 直接 await 一个调用：发起并等待结果
print(await total(2, 3))   // 6

// go 也可以接 do 块
let lazy = go do {
    std.time.sleep(0.01)
    return "done"
}
print(await lazy)          // done
```

预期输出：

```text
36
6
done
```

规则：

- `go expr` 把一次调用提交为任务并立即返回一个 `Task` 值（`type(task)` 是 `"Task"`），**任务体稍后由调度器执行**；函数无需 `async` 声明；
- `go` 的实参表达式在提交时求值一次；调用形式支持普通位置参数、关键字参数、`*` 与 `**` 展开，例如 `go work(x = arg())` 中 `arg()` 只执行一次；参数绑定错误（如关键字拼错）在 `await` 时才暴露为该任务的异常；
- `await task` 等待任务完成并返回结果；任务抛出的异常会在 `await` 处重新抛出，所以 `try { await t } catch (e) { ... }` 可以捕获任务错误；
- 任务完成前 `t.done()` 为 `false`；`t.value()` 只能对已完成任务调用，结果可重复读取，若任务失败则重新抛出原异常；
- `suspend` 让当前任务主动让出执行机会；`std.sync.yield()` 也用于让出；`std.time.sleep(seconds)` / `std.time.sleep_ms(ms)` 在等待期间也会推进其他可运行任务；
- 提交任务后必须有人 `await` 它（或通过 `gather`/`race`/`taskgroup`/`WaitGroup` 汇合），否则任务可能还没执行完程序就结束了。

### 第 2 步：M:1 与 M:N——先弄清默认是单 worker

Optive 的 `mn` feature 默认启用，但**默认 worker 数是 1**：`OPTIVE_WORKERS` 未设置或为 `1` 时走 M:1 协作调度，所有任务在同一个 OS 线程上协作切换；设为 `2` 以上才会启动额外 worker 线程，形成 M:N work-stealing 真并行（`0` 在 `mn` feature 下表示 `num_cpus`）。`std.async.workers()` 返回当前 worker 数。

```tive
print(std.async.workers())
```

在 PowerShell 中切换 worker 数：

```powershell
# 默认 / M:1 协作语义
$env:OPTIVE_WORKERS = "1"
./target/release/Optive.exe scratch/ch04_workers.tive

# M:N 真并行（4 个 worker）
$env:OPTIVE_WORKERS = "4"
./target/release/Optive.exe scratch/ch04_workers.tive

# 结束后清除，避免影响后续命令
Remove-Item Env:OPTIVE_WORKERS
```

预期输出分别是 `1` 与 `4`。

这个区别会直接改变任务交错顺序。下面这段代码在 `OPTIVE_WORKERS=1` 时必然输出 `2`：

```tive
var n = 0
go do {
    n = 1
    suspend
    n = 2
}
suspend
suspend
print(n)
```

但在 M:N（例如 `OPTIVE_WORKERS=4`）下，主任务与被唤醒任务可以并行推进，输出 `1` 也是合法结果——**不要依赖“让出几次后对方一定跑到哪一行”**。`tests/vm_mn_parallel.rs` 明确记录了这个差异：顺序敏感的断言只在 M:1 下成立；需要可复现顺序时把 worker 固定为 1，或用 `Channel`/`WaitGroup` 建立显式同步。

> 实用建议：先用 `OPTIVE_WORKERS=1` 验证逻辑与消息顺序，再用 `OPTIVE_WORKERS=4` 或 `8` 跑压力测试，检查共享状态是否被正确保护。

### 第 3 步：`Channel`——任务之间传值

`Channel()` 是无缓冲通道，`Channel(n)` 是有缓冲通道（容量 `n`）。`send(v)` 与 `recv()` 在无法立即完成时会挂起当前任务；`close()` 关闭通道后，`recv()` 返回 `none`，`for (x in ch)` 随之结束。`ch.recv()` 的别名是 `ch.next()`；`ch.as_stream()` 可得到只能拉取的 `Stream` 视图。

下面的“多生产者 + WaitGroup 关闭通道 + 主任务求和”模式来自 `tests/vm_mn_parallel.rs`：

```tive
var ch = Channel()
var wg = WaitGroup(4)

go do {
    ch.send(10)
    wg.done()
}
go do {
    ch.send(20)
    wg.done()
}
go do {
    ch.send(30)
    wg.done()
}
go do {
    ch.send(40)
    wg.done()
}
go do {
    wg.wait()
    ch.close()
}

var sum = 0
loop {
    var v = ch.recv()
    if (v == none) { break }
    sum = sum + v
}
print(sum)
```

预期输出：

```text
100
```

要点：

- **关闭方只应有一个**：等所有发送者完成后，由一个任务 `wg.wait()` 再 `ch.close()`；向已关闭通道 `send` 是运行期错误；
- **`none` 是“通道已关闭”的哨兵**：不要把 `none` 当作正常业务数据发送，否则接收方无法区分“收到 none”和“通道关闭”；
- **无缓冲通道的 `send` 会等到有接收方**；有缓冲通道在缓冲满之前可以连续发送，满了同样阻塞。`Channel(1)` 常用于“一次性信号”；
- **`for (x in ch)`** 会持续接收，直到通道关闭；适合消费端不需要手动判断 `none` 的场景：
  ```tive
  let ch = Channel(2)
  go do {
      loop (5) { ch.send(1) }
      ch.close()
  }
  var n = 0
  for (x in ch) { n = n + x }
  print(n)      // 5
  ```
- **阻塞即挂起**：`recv()` 在无数据时会让出执行，不会忙等；如果所有任务都在等待且没有可运行任务，调度器会报 `DeadlockError`。
- **带超时的通道等待**：`ch.recv_timeout(secs)` 与 `ch.send_timeout(value, secs)` 以秒为单位（整数/浮点均可）；到时仍未完成会抛 `TimeoutError`。`recv_timeout` 在通道已关闭时立即返回 `none`（与 `recv` 一致，不等到超时）；`send_timeout` 向已关闭通道发送仍报 `ChannelClosed` 错误。示例：

  ```tive
  let ch = Channel(1)
  ch.send(1)
  try {
      ch.send_timeout(2, 0.05)
  } catch (e: TimeoutError) {
      print("send timed out:", e.message)   // send timed out: timeout
  }
  let a = ch.recv_timeout(1.0)              // 1
  ```

### 第 4 步：`select`——同时等待多个事件

`select` 同时等待多个 `case`，最先就绪的分支执行；多个同时就绪时大致公平（不按书写顺序固定优先）。`as name` 绑定结果，`as _` 丢弃。

```tive
let ch = Channel()
go do {
    std.time.sleep(0.05)
    ch.send("ready")
}
select {
    case ch.recv() as msg { print(msg) }
    case std.time.sleep(2.0) as _ { print("timeout") }
}
```

预期输出（0.05 秒远小于 2 秒）：

```text
ready
```

`select` 的 `case` 还可以等待任务（`case await t as x { ... }`）。`tests/vm_concurrency.rs` 用两个始终就绪的通道各执行 200 轮，验证两个分支都会被选中且不会严重偏斜；这说明不要用书写顺序当优先级——需要优先级时显式加条件或改用其他结构。

### 第 5 步：`Mutex`、原子量与共享状态

多个任务读写同一个 `var`、列表或字典时，必须用同步原语保护；在 M:N 下，非原子的“读—改—写”会丢失更新。

**`Mutex` + 锁守卫**：

```tive
let m = Mutex(0)
with (m.lock() as g) {
    g.set(g.get() + 5)
}
with (m.lock() as g) {
    print(g.get())      // 5
}
```

- `Mutex(value)` 包装一个共享值；`m.lock()` 返回守卫 `g`（类型 `MutexGuard`）；
- `g.get()` 读值，`g.set(v)` 写值，`g.unlock()` 手动释放；
- 推荐用 `with (m.lock() as g) { ... }`：离开块时自动解锁，即使块内抛异常也会执行解锁；
- 不要长期持有守卫：临时读取可以写 `m.lock().get()`（临时守卫会释放，测试验证过不会永久占锁），但“读—改—写”必须在同一个 `with` 块内完成。

**用 `Mutex` 做多任务计数**（来自 `tests/vm_mn_parallel.rs`，50 个任务、4 个 worker 时结果仍为 50）：

```tive
var m = Mutex(0)
var wg = WaitGroup(50)
loop (50) {
    go do {
        var g = m.lock()
        g.set(g.get() + 1)
        g.unlock()
        wg.done()
    }
}
wg.wait()
var g = m.lock()
let n = g.get()
g.unlock()
print(n)
```

预期输出：

```text
50
```

**原子量**：`std.sync.Atomic.num(0)` 创建数值原子量，支持 `add`、`get`、`set`、`swap`、`compare_exchange(expect, new)`；另有 `std.sync.Atomic.bool(false)`。`compare_exchange` **返回旧值**：旧值 `== expect` 时写入 `new`，否则不修改并返回当前值，可直接用于下一轮 CAS 重试。适合简单计数器与标志位：

```tive
let counter = std.sync.Atomic.num(0)
var wg = WaitGroup(20)
loop (20) {
    go do {
        counter.add(1)
        wg.done()
    }
}
wg.wait()
print(counter.get())

let lock = std.sync.Atomic.bool(false)
var old = lock.compare_exchange(false, true)  // 成功返回 false（拿到“锁”）
var busy = lock.compare_exchange(false, true) // 失败返回 true（当前值）
print(old, busy)
```

预期输出：

```text
20
false true
```

`Atomic` 的原子性保证的是 **VM 内任务之间**（含 M:N 多 worker）的读改写不被交织，不是跨进程共享内存。

**其他同步工具**（来自 `std.sync`，需要时再查[API 签名表](../../dev/api-signatures.md)）：

| 工具 | 构造与常用方法 | 用途 |
| --- | --- | --- |
| 读写锁 | `RWMutex(v)`（别名 `RwLock`），`read()` / `write()` 返回守卫，支持 `with` | 读多写少 |
| 信号量 | `Semaphore(n)`，`acquire()` / `release()`；`acquire_timeout(secs) -> bool` | 限制并发数 |
| 一次性初始化 | `Once()`，`run(fn)`（别名 `do`） | 只执行一次 |
| 屏障 | `Barrier(n)`，`wait()`；`wait_timeout(secs) -> bool` | 等齐 n 个参与者 |
| 条件变量 | `Cond()`，`wait(guard)` / `signal()` / `broadcast()`；`wait_timeout(guard, secs) -> bool` | 在锁保护下等待条件 |
| 任务组 | `std.async.taskgroup()`，`run(fn)` / `wait()` / `cancel()`，支持 `with` | 结构化并发，退出时汇合 |

`acquire_timeout` / `wait_timeout` 是**探查型等待**：分别返回是否取得许可、是否通过屏障、是否被 signal/broadcast 唤醒（超时返回 `false`），不抛 `TimeoutError`；`Cond.wait_timeout` 两种返回都已在返回前重新持有锁，超时也会撤销 waiter 登记，可直接用返回的布尔值决定是否消费条件。

### 第 6 步：`WaitGroup`、任务组与并行辅助函数

**`WaitGroup(count?)`**：`WaitGroup(n)` 把计数器初始化为 n；`add(k)` 增加；`done()` 减一并唤醒等待者；`wait()` 阻塞到计数为 0。每个任务必须保证执行 `done()`（用 `defer` 或放在函数末尾，避免异常路径漏掉）。`done()` 在计数已经为 0 时调用会报错。

**`std.async.taskgroup()`**：`with` 块退出时自动等待组内任务；若某个任务抛错，组内其他任务会被取消并把错误传播出来。下面例子中，`sleep(10.0)` 的兄弟任务被取消，主任务捕获到异常：

```tive
var cancelled = false
try {
    with (std.async.taskgroup() as g) {
        g.run(do() {
            std.time.sleep(10.0)
        })
        g.run(do() {
            throw ValueError("boom")
        })
    }
} catch (e) {
    cancelled = true
}
print(cancelled)
```

预期输出：

```text
true
```

**其他汇合与并行方式**：

```tive
// gather：结构化 fail-fast；任一失败会取消其余任务并重抛首错，全部成功时按提交顺序返回结果
let tasks = [go do { return 1 }, go do { return 2 }, go do { return 3 }]
let xs = std.async.gather(tasks)
print(xs[0] + xs[1] + xs[2])       // 6

// join_all：等全部任务结束，不因失败取消其他任务；返回每项的 {ok, value, error}
let mixed = [go do { return 1 }, go do { throw ValueError("bad") }]
let report = std.async.join_all(mixed)
print(report[0]["ok"], report[1]["ok"])  // true false

// race：返回最先完成的结果，并取消其余任务
let slow = go do {
    suspend
    suspend
    return 99
}
let fast = go do { return 7 }
print(std.async.race([slow, fast])) // 7（M:1 下确定；slow 会被取消）

// par_map：并行映射，输入顺序对应输出
func double(x) { return x * 2 }
let ys = std.async.par_map([1, 2, 3], double)
print(ys[0] + ys[1] + ys[2])       // 12

// par for：并行推导；函数体里不允许给共享变量赋值
let zs = par for (x in [1, 2, 3]) { x * 10 }
print(zs[0] + zs[1] + zs[2])       // 60
```

注意：`par for` 里写 `n = n + x`（修改外部共享变量）会被编译器拒绝，这是有意的保护；需要汇总时用 `Channel`、`Mutex`、原子量，或先收集各任务结果再串行合并。

### 第 7 步：取消——协作式请求，不是强杀

**`Task` 方法**：`t.cancel()` 发出取消请求；`t.cancelled()` 查询是否已请求取消；`t.done()` 查询是否已结束；`t.value()` 读取已完成任务的结果（失败则重抛原异常）。

**`cancel_flag{name}` 描述符**：写在函数签名里，给任务一个不可变的取消标志绑定 `name`；函数内用 `name.requested()` 轮询。标志是粘性的（请求后一直为真），每个任务独立；子任务不会继承父任务的取消请求。普通（非 `go`）调用时标志永远不会被请求。若函数自己正常返回，即使收到过取消请求，`await` 也会拿到它的返回值——**是否以及何时响应取消由函数决定**。

下面就是 [`examples/cancel-flag.tive`](../../../examples/cancel-flag.tive) 的完整内容：

```tive
func work() cancel_flag{a} -> num {
    if (a.requested()) {
        return 0
    }
    return 42
}

func monitor(ready) cancel_flag{stop} {
    ready.send(true)
    while (not stop.requested()) {
        suspend
    }
    return "monitor stopped normally"
}

func main() {
    let task = go work()
    task.cancel()
    print("work result:", await task)

    let ready = Channel()
    let watcher = go monitor(ready)
    ready.recv()
    watcher.cancel()
    print(await watcher)
}

main()
```

预期输出：

```text
work result: 0
monitor stopped normally
```

说明：

- 第一个任务在**执行第一条指令前**就被请求取消，`a.requested()` 为真，于是返回 `0`；
- 第二个任务用 `ready` 通道握手，确保它已经开始运行，再发取消请求；`monitor` 在 `suspend` 中恢复后重新检查循环条件并正常返回；
- 取消**不会打断** `std.time.sleep`：带 `cancel_flag` 的函数里，`t.cancel()` 之后 `sleep` 仍会睡完，函数若返回 `42`，`await t` 就得到 `42`（`tests/cancel_flag.rs` 的 `cancellation_does_not_interrupt_cooperative_sleep`）；
- 没有声明 `cancel_flag` 的任务被取消后，可能在其挂起点或结束时收到 `Cancelled` 异常，`await t` 会把它抛给调用方；声明了标志的函数可以轮询后自行决定抛 `Cancelled` 还是正常返回。需要“停止计算”时，在长循环里定期检查 `flag.requested()` 并 `throw Cancelled(...)` 或 `return`，必要时加 `suspend` 让其他任务运行（参考 [`examples/prime-spinner.tive`](../../../examples/prime-spinner.tive)）；
- `Cancelled` 直接继承 `BaseException`，不是 `Exception`：`catch (e: Exception)` 不会捕获取消，避免普通业务错误处理意外吞掉任务取消；需要捕获时写 `catch (e: Cancelled)`、`catch (e: BaseException)` 或不带类型的 `catch (e)`；
- `std.async.with_timeout(seconds)` 是真正生效的截止时间上下文：块内超时会在可取消点/安全点抛出 `TimeoutError`（继承 `Exception`，`e.message == "timeout"`）并取消作用域内的子任务（子任务收到的是 `Cancelled`）；0 或负数秒会在进入块时立即抛出 `TimeoutError`。块内即使 `catch (e: TimeoutError)` 处理了错误，只要还在该作用域内，后续可取消点/阻塞点仍立即抛 `TimeoutError`；离开 `with` 作用域（或异常传播出块外）后恢复正常。`ctx.expired()`/`ctx.cancelled()`/`ctx.check()` 仍可用于手动查询（`check()` 到期抛 `TimeoutError`）；`race` 与 `taskgroup` 也会取消失败者/兄弟任务。

```tive
try {
    with (std.async.with_timeout(0.05)) {
        std.time.sleep(1.0)
        print("not reached")
    }
} catch (e: TimeoutError) {
    print("timed out", e.message)   // timed out timeout
}
```

超时与取消要区分开：`TimeoutError` 属于 `Exception` 体系，`catch (e: Exception)` 可以捕获；`Cancelled` 直接继承 `BaseException`，`catch (e: Exception)` 捕不到，需要 `catch (e: Cancelled)`、`catch (e: BaseException)` 或不带类型的 `catch (e)`。常见写法选型：探查型等待（`Semaphore.acquire_timeout` / `Barrier.wait_timeout` / `Cond.wait_timeout`）看返回的 `bool`；需要携带返回值的等待用 `Channel.recv_timeout` / `Channel.send_timeout` 并捕获 `TimeoutError`；整块限时用 `with_timeout` 并捕获 `TimeoutError`；多路等待加超时优先用 `select` 的 `sleep` 分支。

注意：`with_timeout` 已过期的作用域内，块内 `defer` 清理由同样处于作用域内，不能在其中做阻塞等待（会立刻再抛 `TimeoutError`）；清理应保持非阻塞，或放在 `with` 之外执行。

### 第 8 步：常见死锁、竞态与排查清单

**死锁（任务在等，但没有可运行任务）**：

```tive
let ch = Channel()
ch.recv()
```

运行后会以非零退出码结束并抛出 `DeadlockError`（消息随阻塞点不同，例如通道接收或 `WaitGroup.wait`）。常见来源：

1. 无缓冲通道先 `recv()` 后 `send()`，且发送与接收在同一个任务里——应先提交发送任务，或用 `Channel(1)`；
2. `WaitGroup(n)` 启动了少于 n 个任务，或某个任务异常/提前返回没有执行 `done()`——用 `defer { wg.done() }` 或 `taskgroup` 降低漏调风险；
3. 两个任务以相反顺序获取两把锁；或持有一把锁时又等待一个需要同一把锁的任务——固定加锁顺序，缩短临界区；
4. 在持有 `MutexGuard` 时调用会阻塞的操作（`Channel.recv()`、等待另一个任务），而对方又需要同一把锁——先释放锁再等待，或重新设计数据流；
5. `select` 里等待的事件永远不会发生（例如没有发送者的通道且没有超时分支）。

**竞态（结果依赖调度顺序）**：

```tive
var counter = 0
var wg = WaitGroup(200)
loop (200) {
    go do {
        counter = counter + 1
        wg.done()
    }
}
wg.wait()
print(counter)
```

在 M:N（`OPTIVE_WORKERS=4`）下，这段程序的结果可能小于 `200`，也可能偶然等于 `200`——是否复现取决于调度，不能当作可靠测试。修复方式：改用 `Mutex`、`std.sync.Atomic.num`，或让每个任务把结果发到 `Channel` 由主任务串行累加。`tests/vm_mn_parallel.rs` 中“并行求和”的测试都使用 `Mutex` 或 `Channel` 汇总，并在注释里明确说明非原子自增在 M:N 下会丢失更新。

**排查顺序**：

1. 先设 `OPTIVE_WORKERS=1` 重跑，排除“顺序假设”造成的假问题；
2. 在可疑处打印 `std.async.workers()`、任务 `t.done()` / `t.cancelled()`，确认任务确实被提交和完成；
3. 检查每个 `go` 是否最终被 `await`/`gather`/`taskgroup`/`WaitGroup` 汇合；
4. 检查共享写入是否都在 `Mutex`/原子量/通道之内；不要在持锁期间阻塞等待；
5. 用 `Optive debug <脚本或项目>` 的 `break` 停在可疑函数，`fibers` 列出任务，`fiber N` 切换关注任务后用 `bt`、`locals` 查看状态；
6. 回归测试同时覆盖 `OPTIVE_WORKERS=1` 与 `>1`，并优先断言与顺序无关的结果（总和、计数、集合相等）。

回归保障：`WaitGroup` + `Mutex` 在 M:1 下的组合（多任务共享累加、持锁跨越挂起点等）由 [`tests/vm_m1_lock_waitgroup.rs`](../../../tests/vm_m1_lock_waitgroup.rs) 覆盖；调度器与同步对象的实现分别在 [`src/runtime/scheduler.rs`](../../../src/runtime/scheduler.rs) 与 [`src/runtime/concurrency.rs`](../../../src/runtime/concurrency.rs)。

### 第 9 步：综合检查点——M:N 下结果不变

把下面脚本保存为 `scratch/ch04_checkpoint.tive`：

```tive
func burn(n) {
    var total = 0
    var i = 0
    while (i < n) {
        total = total + i
        i = i + 1
    }
    return total
}

let tasks = []
for (seed in std.math.range(1, 5)) {
    tasks.append(go burn(seed * 1000))
}
let results = [await task for (task in tasks)]
print(len(results), results[0], results[3])
print("workers =", std.async.workers())
```

分别用 1 个和 4 个 worker 运行并比较墙钟时间：

```powershell
$env:OPTIVE_WORKERS = "1"
./target/release/Optive.exe scratch/ch04_checkpoint.tive
$env:OPTIVE_WORKERS = "4"
./target/release/Optive.exe scratch/ch04_checkpoint.tive
Remove-Item Env:OPTIVE_WORKERS
```

## 预期输出

两次运行的**程序输出**都应相同：

```text
4 499500 7998000
workers = 1
```

或（第二次）：

```text
4 499500 7998000
workers = 4
```

`results[0]` 是 `burn(1000)` 的结果 `499500`，`results[3]` 是 `burn(4000)` 的结果 `7998000`。墙钟耗时通常 4 个 worker 更短，但具体数字取决于机器与后台负载，本教程不给出固定秒数；可以用 PowerShell 的 `Measure-Command { ... }` 自行比较。

其余示例的预期输出：`go`/`await` 示例为 `36`、`6`、`done`；通道求和为 `100`；`select` 为 `ready`；`Mutex` 计数为 `50`；原子量计数为 `20`；`taskgroup` 示例为 `true`；取消示例为 `work result: 0` 与 `monitor stopped normally`。

## 常见坑

| 现象 | 原因 | 处理 |
| --- | --- | --- |
| 程序很快结束，任务似乎没执行 | 提交了 `go` 但没有汇合 | 用 `await`、`WaitGroup`、`gather` 或 `taskgroup` 等待任务 |
| `DeadlockError: ... blocked` | 所有任务都在等待：无发送者的 `recv`、漏 `done()`、锁顺序环等 | 对照第 8 步排查；无缓冲通道先启动发送方；`defer { wg.done() }` |
| 在 M:N 下计数偏小 | 非原子 `counter = counter + 1` 丢失更新 | 用 `Mutex` 守卫内完成读改写、`Atomic.add` 或 `Channel` 汇总 |
| `go` 任务里的异常没在主流程出现 | 异常保存在任务里，直到 `await`/`t.value()` 才重抛 | 汇合时用 `try`/`catch` 包住 `await`，或用 `taskgroup` |
| 调用 `t.value()` 报 “requires a completed task” | 任务还没结束 | 先 `await t` 或轮询 `t.done()` |
| 收到 `none` 就退出，但业务数据丢了 | 把 `none` 当正常值发送，或没关闭通道 | 不要把 `none` 作为通道数据；生产者完成后只关闭一次 |
| 向通道发送报错 | 通道已被关闭 | 只由关闭方在确认所有发送者完成后调用 `close()`；发送前确认未关闭 |
| 取消后任务还在跑 | 取消是协作式的；`sleep` 不会被打断；未声明 `cancel_flag` 的任务也可能忽略 | 在长循环中轮询 `flag.requested()` 并定期 `suspend`/抛 `Cancelled`；不要指望 `cancel()` 强杀 |
| `catch (e: Exception)` 捕不到任务取消 | `Cancelled` 直接继承 `BaseException`，不是 `Exception` | 写 `catch (e: Cancelled)`、`catch (e: BaseException)` 或不带类型的 `catch (e)` |
| 在 M:N 下顺序与 M:1 不同 | M:N 是真并行，`suspend` 次数不构成顺序保证 | 用通道/`WaitGroup` 显式同步，顺序敏感测试固定 `OPTIVE_WORKERS=1` |
| `par for` 里给外部变量赋值报错 | 编译器禁止并行推导写共享变量 | 用 `Mutex`/原子量/通道汇总，或收集结果后串行处理 |
| `select` 总是选同一个分支 | 多个分支同时就绪时不应依赖书写顺序 | 不要用 `select` 表达优先级；给不想要的分支加条件，或改用显式逻辑 |

## 检查点或练习

1. **无缓冲通道握手**：写两个任务，一个向 `Channel()` 发送 `"ping"`，主任务接收并打印；再改成先 `recv` 后 `send`（同一任务）观察 `DeadlockError`。
2. **有缓冲通道**：用 `Channel(2)` 让生产者发送 5 个整数后关闭，消费者用 `for (x in ch)` 累加并打印总和（应为 15）。
3. **原子计数**：把第 8 步的竞态示例改成 `std.sync.Atomic.num(0)`，在 `OPTIVE_WORKERS=1` 与 `4` 下都验证结果是 `200`。
4. **带取消的求和**：写 `func sum_until(limit) cancel_flag{stop}`，在循环里每若干次检查 `stop.requested()`，被取消时 `throw Cancelled("stopped")`；主任务在 10 毫秒后取消它并用 `try`/`catch (e: Cancelled)` 打印 `stopped`。
5. **`taskgroup` 汇合**：用 `std.async.taskgroup()` 启动 4 个各自 `return` 不同数值的任务，在 `with` 块内用 `Channel` 收集结果，退出块后打印总和（应为 10）。

## 延伸阅读

- [语言速览](../syntax.md)：并发与取消小节；
- [命令行手册](../cli.md)：`OPTIVE_WORKERS`、`OPTIVE_JIT` 等环境变量；`OPTIVE_METRICS` 当前 CLI 不自动挂载，需嵌入/测试调用 `metrics::attach` 后生效；
- [安全与能力边界](../security.md)：并发之外的能力限制；
- 示例：[cancel-flag.tive](../../../examples/cancel-flag.tive)、[prime-spinner.tive](../../../examples/prime-spinner.tive)、[polyrhythm_lab/src/wav.tive](../../../examples/polyrhythm_lab/src/wav.tive)（`go render_track` 并行渲染 + 主任务混音）、[python_sales/workloads.tive](../../../examples/python_sales/workloads.tive)（`go`/`await` 批处理）；
- 测试证据：[vm_concurrency.rs](../../../tests/vm_concurrency.rs)、[vm_mn_parallel.rs](../../../tests/vm_mn_parallel.rs)、[vm_m1_lock_waitgroup.rs](../../../tests/vm_m1_lock_waitgroup.rs)、[go_calls.rs](../../../tests/go_calls.rs)、[cancel_flag.rs](../../../tests/cancel_flag.rs)、[timed_waits.rs](../../../tests/timed_waits.rs)、[mn_send.rs](../../../tests/mn_send.rs)；
- 一致性样例：[并发](../../../conformance/08-concurrency.tive)；
- 实现与回归测试：[scheduler.rs](../../../src/runtime/scheduler.rs)、[concurrency.rs](../../../src/runtime/concurrency.rs)、[vm_m1_lock_waitgroup.rs](../../../tests/vm_m1_lock_waitgroup.rs)；
- 下一章：[05 Python 互操作](05-python-interop.md)。
