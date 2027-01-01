# 并发模式与超时选型指南

本页是[04 并发教程](tutorials/04-concurrency.md)的速查补充：先给选型表，再说明超时（`TimeoutError`）与结构化取消（`Cancelled`）的分工。完整的语法与分步示例见教程正文。

## 选哪个同步工具？

| 需求 | 首选 | 说明 |
| --- | --- | --- |
| 任务间传值 / 生产者-消费者 | `Channel`（无缓冲或缓冲） | `send` / `recv` 无法立即完成时挂起；`recv` 返回 `none` 表示关闭；`for ... in ch` 消费到关闭；发完由单一任务 `close()` |
| 同时等多个事件，取最先就绪者 | `select { case ... }` | 语言语法，支持 `ch.recv()`、`ch.send(v)`、`await t`、`sleep(secs)` 与 `else`；多就绪分支随机轮询、大致公平 |
| 保护共享可变状态 / 读-改-写 | `Mutex` + `with (m.lock() as g)` | 临界区尽量短；不要在持锁时做阻塞等待 |
| 读多写少 | `RWMutex` / `RwLock` | `read()` / `write()` 返回守卫，支持 `with` |
| 简单计数器 / 标志位 | `std.sync.Atomic` | `add` / `get` / `set` / `swap` / `compare_exchange(expect, new)`（返回旧值）；提供 VM 内任务间原子性 |
| 等待 n 个任务全部完成 | `WaitGroup(n)` 或 `taskgroup` | `WaitGroup` 需手动保证每个任务 `done()`（常配 `defer`）；`taskgroup` 结构化等待，子任务异常会取消兄弟任务 |
| 一组任务要么全部成功、要么快速失败 | `std.async.gather(tasks)` | 任一失败取消其余并重抛首错；全部成功按提交顺序返回结果 |
| 等全部结束、逐个收集成败 | `std.async.join_all(tasks)` | 不因失败取消其他任务；返回每项 `{ok, value, error}` |
| 只要最先完成的结果并取消其余 | `std.async.race(tasks)` | 返回最先完成者，取消其余任务 |
| 并行映射 / 并行循环 | `std.async.par_map` / `par for` | `par for` 禁止对闭包外变量赋值，需要汇总时用 `Channel` / `Mutex` / `Atomic` 或收集结果 |
| 限制并发度 | `Semaphore(n)` | `acquire()` / `release()`，或 `acquire_timeout(secs) -> bool` |
| 条件等待（配 Mutex） | `Cond()` | `wait(guard)` / `wait_timeout(guard, secs) -> bool` / `signal()` / `broadcast()` |
| 等齐 n 个参与者 | `Barrier(n)` | `wait()` 或 `wait_timeout(secs) -> bool` |
| 一次性初始化 | `Once()` | `run(fn)`（别名 `do`），只执行一次 |

## 超时写法选型表

超时参数**统一用秒**（整数或浮点均可，如 `0.05`、`2`），不提供 `_ms` 变体（毫秒睡眠仍用 `std.time.sleep_ms`）。使用哪种写法由“等待是否需要返回值 / 是否整块限时”决定：

| 场景 | 写法 | 超时表现 |
| --- | --- | --- |
| 探查型等待（只关心是否成功） | `Semaphore.acquire_timeout(secs) -> bool`<br>`Barrier.wait_timeout(secs) -> bool`<br>`Cond.wait_timeout(guard, secs) -> bool` | **不抛异常**，超时返回 `false`；`true` 表示取得许可 / 通过屏障 / 被 signal 或 broadcast 唤醒。`Cond.wait_timeout` 两种返回都已重新持有锁 |
| 带返回值的等待 | `Channel.recv_timeout(secs)` / `Channel.send_timeout(value, secs)` | 超时抛 `TimeoutError`（`e.message == "timeout"`）；`recv_timeout` 在通道已关闭时立即返回 `none`，`send_timeout` 向已关闭通道发送仍报 `ChannelClosed` 错误 |
| 给一整块代码限时 | `with (std.async.with_timeout(secs)) { ... }` | 到期抛 `TimeoutError`，并取消作用域内创建的子任务（子任务收到 `Cancelled`）；0 或负数秒进入块时立即抛 `TimeoutError` |
| 多路等待中带超时 | `select { case ... }` 加一个 `case std.time.sleep(secs) as _ { ... }` 分支，或用 `else` 做非阻塞探测 | 由 `sleep` 分支先就绪来走超时逻辑，不抛异常 |
| 主动取消单个任务 | `t.cancel()` + `t.cancelled()`；函数内 `cancel_flag{name}` 轮询 `requested()` | 协作式取消；未声明 `cancel_flag` 的任务在安全点收到 `Cancelled` |
| 结构化取消一组任务 | `taskgroup` 内任务失败 / `g.cancel()`、`gather` 失败快速、`race` 取消其余、`par_map` 失败、`with_timeout` 到期 | 取消兄弟/子任务，表现为 `Cancelled` |

### `TimeoutError` vs `Cancelled`

- **超时 = `TimeoutError`**：直接继承 `Exception`，可被 `catch (e: Exception)` / `catch (e: TimeoutError)` 捕获；`e.message == "timeout"`。
- **取消 = `Cancelled`**：直接继承 `BaseException`，普通 `catch (e: Exception)` 捕不到，需要 `catch (e: Cancelled)`、`catch (e: BaseException)` 或不带类型的 `catch (e)`。
- `with_timeout` 作用域内：拥有者纤程在超时后收到 `TimeoutError`；作用域内创建的子任务被取消，收到 `Cancelled`。即使块内 `catch (e: TimeoutError)` 处理了错误，只要仍在作用域内，后续可取消点/阻塞点仍立即抛 `TimeoutError`；离开 `with` 作用域后恢复。已过期作用域内的 `defer` 清理不要做阻塞等待。
- 不提供 `CancellationToken` 显式传参模型：结构化取消由 `taskgroup` / `gather` / `race` / `par_map` / `with_timeout` 级联 + `Task.cancel` + `cancel_flag` 承担。

```tive
// 带返回值的等待：捕获 TimeoutError
let ch = Channel()
try {
    let v = ch.recv_timeout(0.05)
    print("got", v)
} catch (e: TimeoutError) {
    print("recv timed out:", e.message)   // recv timed out: timeout
}

// 整块限时：拥有者捕获 TimeoutError，作用域内创建的子任务收到 Cancelled
try {
    with (std.async.with_timeout(0.05)) {
        let child = go do { std.time.sleep(5.0) }
        await child
    }
} catch (e: TimeoutError) {
    print("scope expired")
} catch (e: Cancelled) {
    print("cancelled")
}
```

## 排查清单

1. 无缓冲 `Channel()` 先 `recv()` 后 `send()` 且在同一任务里——先提交发送任务，或改用 `Channel(1)`；
2. `WaitGroup(n)` 启动的任务少于 n 个或异常路径漏掉 `done()`——用 `defer { wg.done() }` 或 `taskgroup`；
3. 持锁等待（`ch.recv()`、`await`、等另一把锁）——先释放锁再等待，固定加锁顺序；
4. `select` 没有 `else` / 超时分支且事件永不发生——加 `std.time.sleep(secs)` 分支或 `else`；
5. 依赖调度顺序（`suspend` 次数、M:N 下的交错）——顺序敏感断言固定 `OPTIVE_WORKERS=1`，M:N 用 `Channel` / `WaitGroup` 建立显式同步。
