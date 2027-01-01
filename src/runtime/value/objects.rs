//! Inherent impls and helpers for runtime object payload types.

use num_traits::One;
use std::sync::atomic::Ordering;

use crate::error::RuntimeError;

use super::hash::key_display;
use super::*;

impl BuiltinObject {
    pub fn new(name: impl Into<Arc<str>>, func: BuiltinFn) -> Arc<Self> {
        Arc::new(Self {
            name: name.into(),
            func,
            keyword_func: None,
            roots: Vec::new(),
        })
    }

    pub fn call(&self, vm: &mut crate::vm::Vm, args: &[Value]) -> Result<Value> {
        (self.func)(vm, args)
    }

    pub fn call_with_keywords(
        &self,
        vm: &mut crate::vm::Vm,
        args: &[Value],
        kwargs: &DictMap,
    ) -> Result<Value> {
        if kwargs.is_empty() {
            return self.call(vm, args);
        }
        match &self.keyword_func {
            Some(f) => f(vm, args, kwargs),
            None => Err(RuntimeError::type_err(format!(
                "{}() does not accept keyword arguments",
                self.name
            ))),
        }
    }

    #[must_use]
    pub fn repr(&self) -> String {
        builtin_repr(&self.name)
    }
}

/// 与 [`BuiltinObject::repr`] 同形：诊断前缀用短名，禁止手写 `"<builtin …>"` 字面量漂移。
#[must_use]
pub fn builtin_repr(name: &str) -> String {
    format!("<builtin {name}>")
}

impl ModuleObject {
    #[must_use]
    pub fn new_user(name: String) -> Self {
        Self {
            name,
            exports: HashMap::new(),
            all_attrs: HashMap::new(),
            children: HashMap::new(),
            is_user: true,
            live_globals: None,
        }
    }

    #[must_use]
    pub fn get_export(&self, name: &str) -> Option<Value> {
        self.live_export(name)
            .or_else(|| self.exports.get(name).cloned())
    }

    #[must_use]
    pub fn get_attr(&self, name: &str) -> Option<Value> {
        if let Some(v) = self.live_export(name) {
            return Some(v);
        }
        if let Some(v) = self.exports.get(name) {
            return Some(v.clone());
        }
        #[cfg(feature = "python")]
        if !self.is_user && self.name == "language" && name == "Python" {
            return Some(crate::runtime::python::helper_module());
        }
        self.children.get(name).map(|m| Value::Module(m.clone()))
    }

    /// Public names, including modules whose contents are constructed on access.
    pub fn export_names(&self) -> Vec<String> {
        let names: Vec<_> = self.exports.keys().cloned().collect();
        #[cfg(feature = "python")]
        let names = {
            let mut names = names;
            if !self.is_user && self.name == "language" {
                names.push("Python".into());
            }
            names
        };
        names
    }

    fn live_export(&self, name: &str) -> Option<Value> {
        if !self.exports.contains_key(name) {
            return None;
        }
        let g = self.live_globals.as_ref()?;
        let val = g.borrow().get(name)?.clone();
        Some(match val {
            Value::Cell(c) => c.borrow().clone(),
            other => other,
        })
    }
}

impl SetMap {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, key: ValueKey) -> bool {
        if self.map.insert(key.clone()) {
            self.order.push(key);
            true
        } else {
            false
        }
    }

    #[must_use]
    pub fn contains(&self, key: &ValueKey) -> bool {
        self.map.contains(key)
    }

    pub fn remove(&mut self, key: &ValueKey) -> bool {
        if self.map.remove(key) {
            self.order.retain(|k| k != key);
            true
        } else {
            false
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = &ValueKey> {
        self.order.iter()
    }
}

impl DictMap {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, key: ValueKey, val: Value) {
        match self.map.entry(key) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                entry.insert(val);
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                self.order.push(entry.key().clone());
                entry.insert(val);
            }
        }
    }

    #[must_use]
    pub fn get(&self, key: &ValueKey) -> Option<&Value> {
        self.map.get(key)
    }

    #[must_use]
    pub fn contains_key(&self, key: &ValueKey) -> bool {
        self.map.contains_key(key)
    }

    pub fn remove(&mut self, key: &ValueKey) -> Option<Value> {
        if let Some(val) = self.map.remove(key) {
            self.order.retain(|k| k != key);
            Some(val)
        } else {
            None
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = (&ValueKey, &Value)> {
        self.order
            .iter()
            .filter_map(|k| self.map.get(k).map(|v| (k, v)))
    }

    pub fn keys(&self) -> impl Iterator<Item = &ValueKey> {
        self.order.iter()
    }

    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.order.iter().filter_map(|k| self.map.get(k))
    }
}

impl HeapInner {
    /// 全序比较：先按 (优先级, 反向)，并列时按插入序号 FIFO。
    #[must_use]
    pub fn before(&self, a: &HeapEntry, b: &HeapEntry) -> bool {
        let ord = a.priority.cmp_priority(&b.priority);
        let ord = if self.reverse { ord.reverse() } else { ord };
        match ord {
            std::cmp::Ordering::Less => true,
            std::cmp::Ordering::Greater => false,
            std::cmp::Ordering::Equal => a.seq < b.seq,
        }
    }

    /// 按优先级顺序返回非破坏性快照（默认升序，`reverse` 时降序）。
    #[must_use]
    pub fn sorted_values(&self) -> Vec<Value> {
        let mut entries = self.entries.clone();
        entries.sort_by(|a, b| {
            if self.before(a, b) {
                std::cmp::Ordering::Less
            } else if self.before(b, a) {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        });
        entries.into_iter().map(|entry| entry.value).collect()
    }
}

impl TaskInner {
    #[must_use]
    pub fn pending(callable: Value, args: Vec<Value>) -> Self {
        Self::pending_with_keywords(callable, args, DictMap::new())
    }

    #[must_use]
    pub fn pending_with_keywords(callable: Value, args: Vec<Value>, kwargs: DictMap) -> Self {
        let cooperative_cancel = match &callable {
            Value::Function(f) => f.cooperative_cancel,
            Value::GenericFunction(f) => {
                crate::frontend::function_descriptors::has_cancel_flag(&f.body)
            }
            _ => false,
        };
        Self {
            state: TaskState::Pending {
                callable,
                args,
                kwargs,
            },
            task_group: None,
            timeouts: Vec::new(),
            cancelled: false,
            cancel_signal: None,
            cooperative_cancel,
            cooperative_depth: 0,
            debug_paused: false,
            scheduler_noted: std::sync::atomic::AtomicBool::new(false),
        }
    }

    #[must_use]
    pub const fn done(value: Value) -> Self {
        Self {
            state: TaskState::Done(value),
            task_group: None,
            timeouts: Vec::new(),
            cancelled: false,
            cancel_signal: None,
            cooperative_cancel: false,
            cooperative_depth: 0,
            debug_paused: false,
            scheduler_noted: std::sync::atomic::AtomicBool::new(false),
        }
    }

    #[must_use]
    pub const fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    pub fn request_cancel(&mut self) {
        self.cancelled = true;
        if let Some(signal) = &self.cancel_signal {
            signal.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    #[must_use]
    pub const fn should_abort_on_cancel(&self) -> bool {
        self.cancelled && !self.cooperative_cancel && self.cooperative_depth == 0
    }
}

impl TimeoutScope {
    #[must_use]
    pub fn new(deadline: std::time::Instant, owner: usize) -> Self {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            deadline,
            owner,
            fired: std::sync::atomic::AtomicBool::new(false),
            active: std::sync::atomic::AtomicBool::new(true),
            children: parking_lot::Mutex::new(Vec::new()),
        }
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// 标记取消已投递；只有首个调用者返回 `true`。
    pub fn mark_fired(&self) -> bool {
        !self.fired.swap(true, Ordering::AcqRel)
    }

    pub fn deactivate(&self) {
        self.active.store(false, Ordering::Release);
    }

    pub fn register_child(&self, task: &Shared<TaskInner>) {
        self.children.lock().push(task.downgrade());
    }

    /// 取走全部子任务引用（升级成功的强引用）。
    #[must_use]
    pub fn take_children(&self) -> Vec<Shared<TaskInner>> {
        let mut guard = self.children.lock();
        guard.drain(..).filter_map(|w| w.upgrade()).collect()
    }

    pub fn clear_children(&self) {
        self.children.lock().clear();
    }
}

impl ChannelInner {
    #[must_use]
    pub const fn new(capacity: Option<usize>) -> Self {
        Self {
            queue: VecDeque::new(),
            capacity,
            closed: false,
        }
    }

    pub fn try_recv(&mut self) -> Option<Option<Value>> {
        if let Some(v) = self.queue.pop_front() {
            return Some(Some(v));
        }
        if self.closed {
            return Some(None);
        }
        None
    }

    /// `Some(Ok(()))` 已发送；`Some(Err(()))` 已关闭；`None` 会阻塞。
    pub fn try_send(&mut self, value: Value) -> Option<std::result::Result<(), ()>> {
        if self.closed {
            return Some(Err(()));
        }
        match self.capacity {
            None => {
                self.queue.push_back(value);
                Some(Ok(()))
            }
            Some(0) => {
                if self.queue.is_empty() {
                    self.queue.push_back(value);
                    Some(Ok(()))
                } else {
                    None
                }
            }
            Some(n) => {
                if self.queue.len() < n {
                    self.queue.push_back(value);
                    Some(Ok(()))
                } else {
                    None
                }
            }
        }
    }
}

impl MutexInner {
    #[must_use]
    pub const fn new(value: Value) -> Self {
        Self {
            value,
            locked: false,
        }
    }
}

impl MutexGuardInner {
    #[must_use]
    pub fn new(
        mutex: Shared<MutexInner>,
        scheduler: std::sync::Weak<crate::runtime::scheduler::MnScheduler>,
    ) -> Self {
        Self {
            mutex,
            released: std::sync::atomic::AtomicBool::new(false),
            scheduler: Some(scheduler),
        }
    }

    pub fn mutex(&self) -> Shared<MutexInner> {
        self.mutex.clone()
    }

    /// 幂等释放；`__exit__` / `unlock` / `Drop` 均可调用。返回是否本次真正释放了锁。
    pub fn release(&self) -> bool {
        if self
            .released
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return false;
        }
        self.mutex.borrow_mut().locked = false;
        true
    }

    /// 隐式释放（作用域结束 / 临时守卫丢弃）时唤醒等待该互斥锁的任务。
    pub fn release_and_notify(&self) {
        if self.release()
            && let Some(scheduler) = self.scheduler.as_ref().and_then(std::sync::Weak::upgrade)
        {
            scheduler.notify_all();
        }
    }

    /// `Cond.wait` 重新获得锁时复活守卫，使后续 Drop/`__exit__` 再次负责 unlock。
    pub fn clear_released(&self) {
        self.released
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Drop for MutexGuardInner {
    fn drop(&mut self) {
        if self.release() {
            // 显式 unlock/__exit__ 已自行 notify；这里兜底隐式释放（临时守卫、作用域结束）。
            if let Some(scheduler) = self.scheduler.as_ref().and_then(std::sync::Weak::upgrade) {
                scheduler.notify_all();
            }
        }
    }
}

impl FrozenValue {
    pub(super) fn type_name(&self) -> &'static str {
        match self {
            Self::List(_) => "frozenlist",
            Self::Dict(_) => "frozendict",
            Self::Set(_) => "frozenset",
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        match self {
            Self::List(v) => v.is_empty(),
            Self::Dict(v) => v.is_empty(),
            Self::Set(v) => v.is_empty(),
        }
    }

    pub(super) fn display_string(&self) -> String {
        match self {
            Self::List(v) => {
                let parts: Vec<_> = v.iter().map(Value::display_string).collect();
                format!("frozen[{}]", parts.join(", "))
            }
            Self::Dict(v) => {
                let parts: Vec<_> = v
                    .iter()
                    .map(|(k, v)| format!("{}: {}", key_display(k), v.display_string()))
                    .collect();
                format!("frozen{{{}}}", parts.join(", "))
            }
            Self::Set(v) => {
                let parts: Vec<_> = v.iter().map(key_display).collect();
                format!("frozenset{{{}}}", parts.join(", "))
            }
        }
    }
}

impl PartialEq for TypeSpecData {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.args.len() == other.args.len()
            && self
                .args
                .iter()
                .zip(other.args.iter())
                .all(|(a, b)| crate::types::type_values_equal(a, b))
    }
}

impl TypeSpecData {
    pub fn new(name: impl Into<String>, args: Vec<Value>) -> Arc<Self> {
        Arc::new(Self {
            name: name.into(),
            args,
        })
    }
}

impl ValueKey {
    pub fn from_value(v: &Value) -> Result<Self> {
        match v {
            Value::Bool(b) => Ok(Self::Bool(*b)),
            Value::Num(Num::Small(n)) => Ok(Self::NumInt((*n).into())),
            Value::Num(Num::Int(n)) => Ok(Self::NumInt(n.as_ref().clone())),
            Value::Num(Num::Rat(r)) => {
                if r.denom() == &One::one() {
                    Ok(Self::NumInt(r.numer().clone()))
                } else {
                    Ok(Self::NumRat(r.numer().clone(), r.denom().clone()))
                }
            }
            Value::Text(s) => Ok(Self::Text(s.clone())),
            Value::Variant(inst) => {
                let key = super::hash::variant_key_from_value(
                    inst,
                    &mut std::collections::HashSet::new(),
                )
                .map_err(RuntimeError::type_err)?;
                Ok(Self::Variant(Arc::new(key)))
            }
            Value::Struct(inst) if is_variant_case_def(&inst.def) => {
                let key = super::hash::case_struct_key_from_value(
                    inst,
                    &mut std::collections::HashSet::new(),
                )
                .map_err(RuntimeError::type_err)?;
                Ok(Self::Variant(Arc::new(key)))
            }
            other => Err(RuntimeError::type_err(format!(
                "unhashable type: {}",
                other.type_name()
            ))),
        }
    }
}

/// 用户可见类型名：内部 variant case 键使用 `\u{1f}` 分隔，显示成 `Variant.Case`。
#[must_use]
pub fn struct_display_name(name: &str) -> String {
    if name.contains('\u{1f}') {
        name.replace('\u{1f}', ".")
    } else {
        name.to_string()
    }
}
