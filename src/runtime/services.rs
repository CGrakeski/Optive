//! VM-owned lifecycle hooks. Native jobs never own language values.
use crate::{
    shared::{Shared, WeakShared},
    value::{DictMap, TaskInner, Value},
};
use parking_lot::Mutex;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Weak,
};

#[derive(Clone)]
pub(crate) struct CallbackContext {
    pub in_ffi_callback: bool,
    pub caps: crate::caps::Capabilities,
    pub package_id: String,
    pub package_root: Option<std::path::PathBuf>,
    pub import_base: std::path::PathBuf,
}

pub(crate) struct Service {
    pub owner: AtomicUsize,
    pub children: Mutex<Vec<WeakShared<TaskInner>>>,
    close: Box<dyn Fn() + Send + Sync>,
}

impl Service {
    pub fn new(close: impl Fn() + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            owner: AtomicUsize::new(0),
            children: Mutex::new(Vec::new()),
            close: Box::new(close),
        })
    }
    pub fn close(&self) -> Vec<Shared<TaskInner>> {
        (self.close)();
        self.children
            .lock()
            .iter()
            .filter_map(|t| t.upgrade())
            .collect()
    }
}

#[derive(Default)]
pub(crate) struct Services {
    entries: Mutex<Vec<Weak<Service>>>,
    /// Explicit GC roots for VM-side callback registrations only.
    pub roots: Shared<DictMap>,
}

impl Services {
    pub fn register(&self, service: &Arc<Service>) {
        let mut entries = self.entries.lock();
        entries.retain(|entry| entry.strong_count() > 0);
        entries.push(Arc::downgrade(service));
    }
    pub fn close_owner(&self, owner: usize) -> Vec<Shared<TaskInner>> {
        let entries: Vec<_> = self
            .entries
            .lock()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        entries
            .iter()
            .filter(|s| s.owner.load(Ordering::Acquire) == owner)
            .flat_map(|s| s.close())
            .collect()
    }
    pub fn close_all(&self) {
        let entries: Vec<_> = self
            .entries
            .lock()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        for entry in entries {
            entry.close();
        }
    }
    pub fn push_roots(&self, roots: &mut Vec<Value>) {
        roots.push(Value::Dict(self.roots.clone()));
    }
}
