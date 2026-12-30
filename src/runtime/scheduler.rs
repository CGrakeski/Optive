//! M:N work-stealing 调度核心。
//!
//! - `OPTIVE_WORKERS`：OS worker 数；未设置或 `1` 时保持 M:1 协作语义（现有测试顺序不变）。
//! - `>1` 时额外线程从全局 Injector / 彼此 Stealer 取任务，真正并行跑纤程。
//! - 阻塞等待（channel/mutex）在无就绪任务时 `Condvar` 休眠，由 `notify` 唤醒。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crossbeam_deque::{Injector, Steal, Stealer, Worker};
use parking_lot::{Condvar, Mutex, RwLock};
use rustc_hash::FxHashMap;

use crate::shared::{Shared, WeakShared};
use crate::value::{TaskInner, Value};

/// 独占缓存行的原子字段包装：避免不同线程写入的调度热点变量伪共享。
#[repr(align(64))]
struct Padded<T>(T);

impl<T> std::ops::Deref for Padded<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

/// 挂起纤程快照存于此（跨 worker 迁移）。
pub(crate) type FiberStore = Mutex<FxHashMap<usize, crate::vm::TaskFiber>>;

#[derive(Default)]
struct SleepTimers {
    deadlines: BTreeMap<(Instant, usize), Shared<TaskInner>>,
    tasks: FxHashMap<usize, Instant>,
}

pub struct MnScheduler {
    pub(crate) services: Arc<crate::runtime::services::Services>,
    pub(crate) injector: Injector<Shared<TaskInner>>,
    /// 构造 worker 时登记的 stealer；主线程 local worker 的 stealer 也在内。
    stealers: RwLock<Vec<Stealer<Shared<TaskInner>>>>,
    pub(crate) fibers: FiberStore,
    wake_mu: Mutex<()>,
    /// 主线程 / 条件等待者（`wait_for_change`）。
    wake_cv: Condvar,
    /// 空闲 helper 线程（`wait_brief`）：仅在确有任务/定时器时定向唤醒。
    helper_cv: Condvar,
    shutdown: Padded<AtomicBool>,
    /// 配置的 worker 总数（含主线程）；helper 全部启动失败时可收缩为 1。
    worker_count: AtomicUsize,
    /// 正在执行任务的线程数（取任务 +1 / 跑完 -1）；M:N 死锁检测用。
    busy_count: Padded<AtomicUsize>,
    /// 已启动的辅助线程数。
    helpers_started: AtomicUsize,
    /// helper 线程成功认领并开跑的任务次数（诊断 M:N 是否真在干活）。
    helper_runs: AtomicUsize,
    /// 主线程发布的脚本全局槽快照；helper 任务开始时拷到本地，避免热路径抢 SharedMap。
    script_snap: Mutex<(Vec<String>, Vec<Value>)>,
    /// GC stop-the-world：请求置位后各 worker 在安全点停住。
    pub(crate) stw_requested: AtomicBool,
    stw_parked: AtomicUsize,
    /// STW 超时次数（可观测性）。
    stw_failures: AtomicUsize,
    /// Helper 请求 primary 做一次 GC（避免双端同时 `begin_stw` 死锁）。
    gc_requested: AtomicBool,
    /// Helper 在 STW 安全点发布的根快照（按线程 id）。
    pub(crate) parked_roots: Mutex<FxHashMap<usize, Vec<Value>>>,
    /// 曾入队的任务弱引用（injector 不可遍历时的根补充）。
    /// 按任务指针去重：挂起后重入队是热路径，绝不能每次 push 一条 Weak。
    pub(crate) scheduled_tasks: Mutex<FxHashMap<usize, WeakShared<TaskInner>>>,
    sleep_timers: Mutex<SleepTimers>,
    has_sleep_timers: AtomicBool,
    /// 同步原语阻塞而挂起的任务（按任务指针索引）。
    /// 仅在 `notify_all`（共享状态发生变化）时重新入队，避免 M:N 下空转抢占。
    sync_parked: Mutex<FxHashMap<usize, Shared<TaskInner>>>,
    /// `sync_parked` 条目计数（无锁读，避免热路径上对空表加锁）。
    sync_parked_count: Padded<AtomicUsize>,
    /// 各 worker local 队列中的任务总数（供 `queues_empty` / `steal_task` 跳过扫描）。
    local_tasks: Padded<AtomicIsize>,
    /// 状态变化序号；`notify_all` 递增，`park_sync` 在挂起表锁内比对，防止丢失唤醒。
    state_epoch: Padded<AtomicU64>,
    /// helper 写脚本全局的序号：主线程据此跳过无变化的 overlay。
    global_write_seq: Padded<AtomicU64>,
    /// 状态/条件等待者专用的快序号（notify_all / wake_workers / notify_one 均递增）。
    wake_seq: Padded<AtomicU64>,
    /// helper 专用的快序号：仅当确有任务入队或显式唤醒 helper 时递增。
    helper_seq: Padded<AtomicU64>,
    /// 正在自旋轮询的空闲 helper 数；`notify` 据此决定是否需要叫醒睡眠中的 helper。
    helpers_spinning: Padded<AtomicUsize>,
    /// 最近一次执行过任务的 helper 线程 key：只有它做短暂自旋等待，其余空闲 helper 直接睡 condvar。
    last_helper: Padded<AtomicUsize>,
    /// 睡在 `wake_cv` / `helper_cv` 上的等待者数；为 0 时 notify 不必取锁/调 condvar。
    wake_waiters: Padded<AtomicUsize>,
    helper_waiters: Padded<AtomicUsize>,
}

/// `wait_brief` 单次等待时长。
const WAIT_BRIEF_MS: u64 = 2;
/// helper 空闲自旋窗口（无新的唤醒序号变化则进入 condvar 睡眠）。
const HELPER_SPIN_US: u64 = 30;
/// 唤醒序号变化后给通知者留出的认领宽限期（µs）。
const HELPER_GRACE_US: u64 = 20;

impl MnScheduler {
    #[must_use]
    pub fn new(worker_count: usize) -> Arc<Self> {
        Arc::new(Self {
            services: Arc::new(crate::runtime::services::Services::default()),
            injector: Injector::new(),
            stealers: RwLock::new(Vec::new()),
            fibers: Mutex::new(FxHashMap::default()),
            wake_mu: Mutex::new(()),
            wake_cv: Condvar::new(),
            helper_cv: Condvar::new(),
            shutdown: Padded(AtomicBool::new(false)),
            worker_count: AtomicUsize::new(worker_count.max(1)),
            busy_count: Padded(AtomicUsize::new(0)),
            helpers_started: AtomicUsize::new(0),
            helper_runs: AtomicUsize::new(0),
            script_snap: Mutex::new((Vec::new(), Vec::new())),
            stw_requested: AtomicBool::new(false),
            stw_parked: AtomicUsize::new(0),
            stw_failures: AtomicUsize::new(0),
            gc_requested: AtomicBool::new(false),
            parked_roots: Mutex::new(FxHashMap::default()),
            scheduled_tasks: Mutex::new(FxHashMap::default()),
            sleep_timers: Mutex::new(SleepTimers::default()),
            has_sleep_timers: AtomicBool::new(false),
            sync_parked: Mutex::new(FxHashMap::default()),
            sync_parked_count: Padded(AtomicUsize::new(0)),
            local_tasks: Padded(AtomicIsize::new(0)),
            state_epoch: Padded(AtomicU64::new(0)),
            global_write_seq: Padded(AtomicU64::new(0)),
            wake_seq: Padded(AtomicU64::new(0)),
            helper_seq: Padded(AtomicU64::new(0)),
            helpers_spinning: Padded(AtomicUsize::new(0)),
            last_helper: Padded(AtomicUsize::new(0)),
            wake_waiters: Padded(AtomicUsize::new(0)),
            helper_waiters: Padded(AtomicUsize::new(0)),
        })
    }

    pub fn request_gc(&self) {
        self.gc_requested.store(true, Ordering::Release);
        self.notify_one();
    }

    #[inline]
    pub fn gc_request_pending(&self) -> bool {
        self.gc_requested.load(Ordering::Relaxed)
    }

    /// 若有挂起的 GC 请求则清除并返回 true。
    pub fn take_gc_request(&self) -> bool {
        self.gc_requested.swap(false, Ordering::AcqRel)
    }

    /// 解释循环 / 阻塞等待处调用：若 GC 请求 STW 则停在此直到结束。
    pub fn poll_safepoint(&self) {
        self.poll_safepoint_with_roots(None);
    }

    /// 携带可选根快照进入 STW 停车（helper 应用此路径）。
    pub fn poll_safepoint_with_roots(&self, roots: Option<Vec<Value>>) {
        if !self.stw_requested.load(Ordering::Acquire) {
            return;
        }
        if let Some(roots) = roots {
            let tid = thread_id_key();
            self.parked_roots.lock().insert(tid, roots);
        }
        self.stw_parked.fetch_add(1, Ordering::Release);
        self.wake_workers();
        while self.stw_requested.load(Ordering::Acquire) {
            if self.is_shutdown() {
                break;
            }
            std::thread::yield_now();
        }
        self.stw_parked.fetch_sub(1, Ordering::Release);
        let tid = thread_id_key();
        self.parked_roots.lock().remove(&tid);
    }

    /// 取出所有已停车 worker 发布的根（STW 期间由主线程调用）。
    pub fn take_parked_roots(&self) -> Vec<Value> {
        let mut out = Vec::new();
        for roots in self.parked_roots.lock().values() {
            out.extend(roots.iter().cloned());
        }
        out
    }

    pub fn note_scheduled_task(&self, task: &Shared<TaskInner>) {
        if task.borrow().scheduler_noted.load(Ordering::Acquire) {
            return;
        }
        let key = task.as_ptr() as usize;
        let mut v = self.scheduled_tasks.lock();
        if let Some(w) = v.get(&key)
            && w.upgrade().is_some()
        {
            task.borrow().scheduler_noted.store(true, Ordering::Release);
            return;
        }
        v.insert(key, task.downgrade());
        task.borrow().scheduler_noted.store(true, Ordering::Release);
        // 偶尔修剪已结束任务的死弱引用
        if v.len() > 4096 {
            v.retain(|_, w| w.upgrade().is_some());
        }
    }

    pub fn scheduled_task_values(&self) -> Vec<Value> {
        let mut v = self.scheduled_tasks.lock();
        v.retain(|_, w| w.upgrade().is_some());
        v.values()
            .filter_map(|w| w.upgrade().map(Value::Task))
            .collect()
    }

    /// 主线程 GC：拦住其它 worker。成功返回 `true`；超时则取消 STW 并返回 `false`。
    pub fn begin_stw(&self) -> bool {
        if self.worker_count.load(Ordering::Acquire) <= 1 {
            return true;
        }
        self.stw_requested.store(true, Ordering::Release);
        self.wake_workers();
        let need = self.helpers_started.load(Ordering::Acquire);
        let timeout = stw_timeout();
        let start = std::time::Instant::now();
        while self.stw_parked.load(Ordering::Acquire) < need {
            if start.elapsed() > timeout {
                self.stw_requested.store(false, Ordering::Release);
                self.wake_workers();
                return false;
            }
            std::thread::yield_now();
        }
        true
    }

    /// 记录一次 STW 超时，返回累计失败次数。
    pub fn note_stw_failure(&self) -> usize {
        self.stw_failures.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn end_stw(&self) {
        self.stw_requested.store(false, Ordering::Release);
        self.wake_workers();
    }

    pub fn register_stealer(&self, stealer: Stealer<Shared<TaskInner>>) {
        self.stealers.write().push(stealer);
    }

    pub fn push_task(&self, task: Shared<TaskInner>) {
        self.note_scheduled_task(&task);
        self.injector.push(task);
        self.wake_seq.fetch_add(1, Ordering::Release);
        // 一次 `go` 可能对应多个空闲 helper；`notify_one` 会漏叫醒。
        self.wake_workers();
    }

    pub fn notify_one(&self) {
        self.wake_seq.fetch_add(1, Ordering::Release);
        self.helper_seq.fetch_add(1, Ordering::Release);
        // 已有自旋 helper 会立刻看到序号变化；不必再叫醒睡在 condvar 上的其它 helper
        // （它们醒来也会因任务已被取走而再次入睡，纯属额外调度税）。
        let spinner = self.helpers_spinning.load(Ordering::Acquire) > 0;
        let need_wake = self.wake_waiters.load(Ordering::SeqCst) > 0;
        let need_helper = !spinner && self.helper_waiters.load(Ordering::SeqCst) > 0;
        if !need_wake && !need_helper {
            return;
        }
        // 与 waiters 共用 wake_mu，避免 waiter 尚未进入 Condvar 等待时丢失唤醒。
        let _guard = self.wake_mu.lock();
        if need_wake {
            self.wake_cv.notify_all();
        }
        if need_helper {
            self.helper_cv.notify_one();
        }
    }

    /// 叫醒全部空闲 helper（新任务、定时器、STW、关机等）。
    pub fn wake_workers(&self) {
        self.wake_seq.fetch_add(1, Ordering::Release);
        self.helper_seq.fetch_add(1, Ordering::Release);
        let need_wake = self.wake_waiters.load(Ordering::SeqCst) > 0;
        let need_helper = self.helper_waiters.load(Ordering::SeqCst) > 0;
        if !need_wake && !need_helper {
            return;
        }
        let _guard = self.wake_mu.lock();
        if need_wake {
            self.wake_cv.notify_all();
        }
        if need_helper {
            self.helper_cv.notify_all();
        }
    }

    /// 共享状态发生变化：递增序号、把同步挂起的任务重新入队，并叫醒 worker。
    pub fn notify_all(&self) {
        self.state_epoch.fetch_add(1, Ordering::SeqCst);
        thread_local! {
            static DRAIN_BUF: std::cell::RefCell<Vec<Shared<TaskInner>>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        let mut drained = DRAIN_BUF.with(|b| std::mem::take(&mut *b.borrow_mut()));
        if self.sync_parked_count.load(Ordering::SeqCst) > 0 {
            let mut parked = self.sync_parked.lock();
            if !parked.is_empty() {
                if drained.capacity() < parked.len() {
                    drained.reserve(parked.len() - drained.capacity());
                }
                for (_, task) in parked.drain() {
                    drained.push(task);
                }
                self.sync_parked_count.store(0, Ordering::SeqCst);
            }
        }
        let mut pushed = 0usize;
        while let Some(task) = drained.pop() {
            // 已被定时器提前唤醒的任务不再重复入队。
            if !matches!(task.borrow().state, crate::value::TaskState::Suspended) {
                continue;
            }
            self.remove_sleep(&task);
            self.note_scheduled_task(&task);
            self.injector.push(task);
            pushed += 1;
        }
        DRAIN_BUF.with(|b| *b.borrow_mut() = drained);
        if pushed > 0 {
            self.helper_seq.fetch_add(1, Ordering::Release);
        }
        let spinner = self.helpers_spinning.load(Ordering::Acquire) > 0;
        // 条件等待者（主纤程 / 其他操作系统线程）需要看到状态变化。
        let need_wake = self.wake_waiters.load(Ordering::SeqCst) > 0;
        // 单个任务交给正在自旋的 helper；没有自旋者时按入队数唤醒。
        let need_helper = pushed > 0 && !spinner && self.helper_waiters.load(Ordering::SeqCst) > 0;
        if !need_wake && !need_helper {
            return;
        }
        let _guard = self.wake_mu.lock();
        if need_wake {
            self.wake_cv.notify_all();
        }
        if need_helper {
            if pushed == 1 {
                self.helper_cv.notify_one();
            } else {
                self.helper_cv.notify_all();
            }
        }
    }

    #[inline]
    pub fn note_global_write(&self) {
        self.global_write_seq.fetch_add(1, Ordering::Release);
    }

    #[inline]
    pub fn global_write_seq(&self) -> u64 {
        self.global_write_seq.load(Ordering::Acquire)
    }

    /// 当前状态变化序号。阻塞原语应在检查条件前读取。
    #[inline]
    pub fn state_epoch(&self) -> u64 {
        self.state_epoch.load(Ordering::SeqCst)
    }

    /// 尝试挂起同步阻塞任务；若读取序号之后已有状态变化则返回 `false`（调用方应立即重试）。
    pub(crate) fn park_sync(&self, task: Shared<TaskInner>, seen_epoch: u64) -> bool {
        let mut parked = self.sync_parked.lock();
        self.sync_parked_count.fetch_add(1, Ordering::SeqCst);
        if self.state_epoch.load(Ordering::SeqCst) != seen_epoch {
            self.sync_parked_count.fetch_sub(1, Ordering::SeqCst);
            return false;
        }
        parked.insert(task.as_ptr() as usize, task);
        true
    }

    /// 解除同步挂起（若存在），返回是否原本处于挂起状态。
    pub(crate) fn unpark_sync(&self, task: &Shared<TaskInner>) -> bool {
        let mut parked = self.sync_parked.lock();
        if parked.remove(&(task.as_ptr() as usize)).is_some() {
            self.sync_parked_count.fetch_sub(1, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    /// 短暂自旋轮询唤醒序号，吸收跨核短临界区（如 channel 乒乓）而不必立刻陷入内核睡眠。
    fn spin_for_wake(&self, epoch: u64) {
        let start = self.wake_seq.load(Ordering::Acquire);
        let spin_deadline = Instant::now() + Duration::from_micros(30);
        while Instant::now() < spin_deadline {
            if self.wake_seq.load(Ordering::Acquire) != start
                || (epoch != u64::MAX && self.state_epoch.load(Ordering::SeqCst) != epoch)
                || self.is_shutdown()
            {
                return;
            }
            std::hint::spin_loop();
        }
    }

    /// helper 无任务时的等待：
    ///
    /// - 仅最近活跃的 helper 做短窗自旋（其余直接睡 condvar），避免多个空闲 helper
    ///   同时轮询共享缓存行；
    /// - 唤醒序号变化后先给通知者一个宽限窗口（`HELPER_GRACE_US`）：通知者若在阻塞前
    ///   自己取走任务（channel ping-pong / 纤程内联续跑），helper 不抢任务，避免任务
    ///   在多个线程间来回迁移；宽限期后任务仍在队列才认领（并行 worker 场景）；
    /// - 活跃期间持续收到序号变化则延长自旋窗口，避免落入 condvar 睡眠后每轮被唤醒。
    pub fn wait_brief(&self) {
        self.poll_safepoint();
        let deadline = Instant::now() + Duration::from_millis(WAIT_BRIEF_MS);
        let spin_us = HELPER_SPIN_US;
        let grace = Duration::from_micros(HELPER_GRACE_US);
        let spin_window = Duration::from_micros(spin_us);
        let me = thread_id_key();
        let mut settled = false;
        if spin_us > 0 && self.last_helper.load(Ordering::Acquire) == me {
            self.helpers_spinning.fetch_add(1, Ordering::AcqRel);
            let mut spin_until = Instant::now() + spin_window;
            let mut seq_seen = self.helper_seq.load(Ordering::Acquire);
            let mut work_since: Option<Instant> = None;
            loop {
                if self.is_shutdown() {
                    break;
                }
                let now = Instant::now();
                let cur = self.helper_seq.load(Ordering::Acquire);
                if cur != seq_seen {
                    seq_seen = cur;
                    spin_until = now + spin_window;
                    if self.last_helper.load(Ordering::Acquire) == me {
                        work_since = Some(now);
                    }
                }
                if let Some(t) = work_since
                    && now.duration_since(t) >= grace
                {
                    if !self.queues_empty() {
                        settled = true;
                        break;
                    }
                    work_since = None;
                }
                if now >= spin_until {
                    break;
                }
                std::hint::spin_loop();
            }
            self.helpers_spinning.fetch_sub(1, Ordering::AcqRel);
        }
        if settled || self.is_shutdown() {
            return;
        }
        loop {
            if self.is_shutdown() {
                return;
            }
            if !self.queues_empty() {
                let end = Instant::now() + grace;
                while Instant::now() < end && !self.queues_empty() {
                    std::hint::spin_loop();
                }
                if !self.queues_empty() {
                    return;
                }
            }
            if self
                .next_sleep_deadline()
                .is_some_and(|until| until <= Instant::now())
            {
                return;
            }
            let now = Instant::now();
            if now >= deadline {
                return;
            }
            let mut guard = self.wake_mu.lock();
            self.helper_waiters.fetch_add(1, Ordering::SeqCst);
            std::sync::atomic::fence(Ordering::SeqCst);
            if self.is_shutdown() || !self.queues_empty() {
                self.helper_waiters.fetch_sub(1, Ordering::SeqCst);
                drop(guard);
                continue;
            }
            if self
                .next_sleep_deadline()
                .is_some_and(|until| until <= Instant::now())
            {
                self.helper_waiters.fetch_sub(1, Ordering::SeqCst);
                return;
            }
            let now = Instant::now();
            if now >= deadline {
                self.helper_waiters.fetch_sub(1, Ordering::SeqCst);
                return;
            }
            self.helper_cv.wait_for(&mut guard, deadline - now);
            self.helper_waiters.fetch_sub(1, Ordering::SeqCst);
        }
    }

    pub(crate) fn wait_for(&self, timeout: Duration) {
        self.wait_for_change(timeout, u64::MAX);
    }

    /// 等待共享状态变化（`epoch` 变化）、出现就绪任务/到期定时器或超时。
    /// 在 `wake_mu` 锁内检查谓词，避免「刚检查完就丢失通知」导致睡满超时。
    pub(crate) fn wait_for_change(&self, timeout: Duration, epoch: u64) {
        self.poll_safepoint();
        let deadline = Instant::now() + timeout;
        self.spin_for_wake(epoch);
        let mut guard = self.wake_mu.lock();
        self.wake_waiters.fetch_add(1, Ordering::SeqCst);
        std::sync::atomic::fence(Ordering::SeqCst);
        loop {
            if self.is_shutdown() {
                break;
            }
            if epoch != u64::MAX && self.state_epoch.load(Ordering::SeqCst) != epoch {
                break;
            }
            if !self.queues_empty() {
                break;
            }
            if self
                .next_sleep_deadline()
                .is_some_and(|until| until <= Instant::now())
            {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            self.wake_cv.wait_for(&mut guard, deadline - now);
        }
        self.wake_waiters.fetch_sub(1, Ordering::SeqCst);
    }

    /// Park only the task, never the worker. Timer ownership also keeps its GC root alive.
    pub(crate) fn park_sleep(&self, task: Shared<TaskInner>, until: Instant) {
        let key = task.as_ptr() as usize;
        let mut timers = self.sleep_timers.lock();
        if let Some(old) = timers.tasks.insert(key, until) {
            timers.deadlines.remove(&(old, key));
        }
        timers.deadlines.insert((until, key), task);
        self.has_sleep_timers.store(true, Ordering::Release);
        drop(timers);
        self.wake_workers();
    }

    pub(crate) fn remove_sleep(&self, task: &Shared<TaskInner>) {
        if !self.has_sleep_timers.load(Ordering::Acquire) {
            return;
        }
        let key = task.as_ptr() as usize;
        let mut timers = self.sleep_timers.lock();
        if let Some(until) = timers.tasks.remove(&key) {
            timers.deadlines.remove(&(until, key));
        }
        self.has_sleep_timers
            .store(!timers.tasks.is_empty(), Ordering::Release);
    }

    pub(crate) fn is_sleeping(&self, task: &Shared<TaskInner>) -> bool {
        self.has_sleep_timers.load(Ordering::Acquire)
            && self
                .sleep_timers
                .lock()
                .tasks
                .contains_key(&(task.as_ptr() as usize))
    }

    pub(crate) fn next_sleep_deadline(&self) -> Option<Instant> {
        if !self.has_sleep_timers.load(Ordering::Acquire) {
            return None;
        }
        self.sleep_timers
            .lock()
            .deadlines
            .first_key_value()
            .map(|((until, _), _)| *until)
    }

    pub(crate) fn take_due_sleepers(&self) -> Vec<Shared<TaskInner>> {
        if !self.has_sleep_timers.load(Ordering::Acquire) {
            return Vec::new();
        }
        let now = Instant::now();
        let mut timers = self.sleep_timers.lock();
        let mut ready = Vec::new();
        while timers
            .deadlines
            .first_key_value()
            .is_some_and(|((until, _), _)| *until <= now)
        {
            if let Some(((_, key), task)) = timers.deadlines.pop_first() {
                timers.tasks.remove(&key);
                // 定时到期的任务也可能同时挂在同步挂起表（携带超时截止时间）。
                {
                    let mut parked = self.sync_parked.lock();
                    if parked.remove(&key).is_some() {
                        self.sync_parked_count.fetch_sub(1, Ordering::SeqCst);
                    }
                }
                ready.push(task);
            }
        }
        self.has_sleep_timers
            .store(!timers.tasks.is_empty(), Ordering::Release);
        ready
    }

    pub(crate) fn sleeping_task_values(&self) -> Vec<Value> {
        if !self.has_sleep_timers.load(Ordering::Acquire) {
            return Vec::new();
        }
        self.sleep_timers
            .lock()
            .deadlines
            .values()
            .cloned()
            .map(Value::Task)
            .collect()
    }

    /// 成功取到一个任务（随 `scheduler_run_task` 配对 `note_task_done`）。
    pub fn note_task_taken(&self) {
        self.busy_count.fetch_add(1, Ordering::AcqRel);
    }

    pub fn note_task_done(&self) {
        self.busy_count.fetch_sub(1, Ordering::AcqRel);
    }

    /// 正在执行任务的线程数。
    pub fn busy(&self) -> usize {
        self.busy_count.load(Ordering::Acquire)
    }

    /// 全局 injector 与所有已注册 stealer 队列均为空。
    #[inline]
    pub fn note_local_task_pushed(&self) {
        self.local_tasks.fetch_add(1, Ordering::Release);
    }

    #[inline]
    fn note_local_task_taken(&self) {
        self.local_tasks.fetch_sub(1, Ordering::AcqRel);
    }

    pub fn queues_empty(&self) -> bool {
        self.injector.is_empty() && self.local_tasks.load(Ordering::Acquire) <= 0
    }

    pub fn worker_count(&self) -> usize {
        self.worker_count.load(Ordering::Acquire)
    }

    /// 全部 helper 启动失败时收缩为单 worker（回退 M:1 语义）。
    pub fn shrink_to_single(&self) {
        self.worker_count.store(1, Ordering::Release);
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        self.wake_workers();
    }

    /// 从 local worker → injector → 其他 stealer 取一个任务。
    pub fn steal_task(&self, local: &Worker<Shared<TaskInner>>) -> Option<Shared<TaskInner>> {
        if let Some(t) = local.pop() {
            self.note_local_task_taken();
            return Some(t);
        }
        loop {
            match self.injector.steal() {
                Steal::Success(t) => return Some(t),
                Steal::Empty => break,
                Steal::Retry => continue,
            }
        }
        if self.local_tasks.load(Ordering::Acquire) <= 0 {
            return None;
        }
        let stealers = self.stealers.read();
        for s in stealers.iter() {
            if s.is_empty() {
                continue;
            }
            loop {
                match s.steal() {
                    Steal::Success(t) => {
                        self.note_local_task_taken();
                        return Some(t);
                    }
                    Steal::Empty => break,
                    Steal::Retry => continue,
                }
            }
        }
        None
    }

    pub fn mark_helper_started(&self) {
        self.helpers_started.fetch_add(1, Ordering::Release);
    }

    pub fn note_helper_run(&self) {
        self.helper_runs.fetch_add(1, Ordering::Relaxed);
        self.last_helper.store(thread_id_key(), Ordering::Release);
    }

    #[must_use]
    pub fn helper_runs(&self) -> usize {
        self.helper_runs.load(Ordering::Relaxed)
    }

    pub fn publish_script_globals(&self, names: Vec<String>, vals: Vec<Value>) {
        *self.script_snap.lock() = (names, vals);
    }

    #[must_use]
    pub fn snapshot_script_globals(&self) -> (Vec<String>, Vec<Value>) {
        self.script_snap.lock().clone()
    }
}

/// 默认 1（M:1）；`OPTIVE_WORKERS` 可覆盖。`mn` feature 下也可用 `0` 表示 `num_cpus`。
#[must_use]
pub fn configured_workers() -> usize {
    match std::env::var("OPTIVE_WORKERS") {
        Ok(s) => {
            let n: usize = s.parse().unwrap_or(1);
            if n == 0 { num_cpus::get().max(1) } else { n }
        }
        Err(_) => 1,
    }
}

#[must_use]
pub fn new_local_worker() -> Worker<Shared<TaskInner>> {
    Worker::new_fifo()
}

fn thread_id_key() -> usize {
    thread_local! {
        static KEY: usize = {
            use std::hash::{Hash, Hasher};
            let mut h = rustc_hash::FxHasher::default();
            std::thread::current().id().hash(&mut h);
            h.finish() as usize
        };
    }
    KEY.with(|k| *k)
}

fn stw_timeout() -> Duration {
    static CACHED: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *CACHED.get_or_init(|| {
        let ms = std::env::var("OPTIVE_STW_TIMEOUT_MS")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|&n: &u64| n > 0)
            .unwrap_or(2_000);
        Duration::from_millis(ms)
    })
}
