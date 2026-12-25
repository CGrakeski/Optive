//! Cross-thread callbacks: tombstones and native messages contain no Values.
//! Language callables live in the owning VM's explicit GC root table.
use super::services::{CallbackContext, Service};
use crate::{
    Result, RuntimeError,
    ffi::AbiType,
    shared::{Shared, WeakShared},
    sized::SizedNum,
    value::{ModuleObject, Num, TaskInner, Value, ValueKey},
    vm::Vm,
};
use libffi::{low, middle::Cif};
use parking_lot::{Condvar, Mutex};
use std::{
    collections::{HashMap, VecDeque},
    ffi::c_void,
    sync::{
        Arc, LazyLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
enum Scalar {
    Void,
    Signed(i64),
    Unsigned(u64),
    F32(f32),
    F64(f64),
    Bool(bool),
    Bytes(Vec<u8>),
}

impl Scalar {
    fn value(&self) -> Value {
        match self {
            Self::Void => Value::None,
            Self::Signed(n) => Value::Num(Num::Small(*n)),
            Self::Unsigned(n) => Value::Num(Num::from_bigint((*n).into())),
            Self::F32(n) => Value::Sized(SizedNum::F32(*n)),
            Self::F64(n) => Value::Sized(SizedNum::F64(*n)),
            Self::Bool(b) => Value::Bool(*b),
            Self::Bytes(bytes) => Value::Bytes(Arc::new(bytes.clone())),
        }
    }
    fn from_value(value: &Value, abi: &AbiType) -> Result<Self> {
        let bad = || RuntimeError::type_err("callback result does not fit its C ABI type");
        let integer = || {
            match value {
                Value::Num(n) => n.to_i64(),
                Value::Sized(n) => n.to_i64(),
                Value::Bool(b) => Some(i64::from(*b)),
                _ => None,
            }
            .ok_or_else(bad)
        };
        let unsigned = || match value {
            Value::Num(n) => n.to_string().parse::<u64>().map_err(|_| bad()),
            Value::Sized(SizedNum::U64(n)) => Ok(*n),
            Value::Sized(SizedNum::Usize(n)) => Ok(*n as u64),
            _ => u64::try_from(integer()?).map_err(|_| bad()),
        };
        let float = || match value {
            Value::Num(n) => n.to_f64_checked(),
            Value::Sized(n) => Ok(n.to_f64()),
            _ => Err(bad()),
        };
        Ok(match abi {
            AbiType::Void => Self::Void,
            AbiType::Bool => match value {
                Value::Bool(b) => Self::Bool(*b),
                _ => Self::Bool(integer()? != 0),
            },
            AbiType::I8 => Self::Signed(i64::from(i8::try_from(integer()?).map_err(|_| bad())?)),
            AbiType::I16 => Self::Signed(i64::from(i16::try_from(integer()?).map_err(|_| bad())?)),
            AbiType::I32 => Self::Signed(i64::from(i32::try_from(integer()?).map_err(|_| bad())?)),
            AbiType::I64 => Self::Signed(integer()?),
            AbiType::Isize => Self::Signed(isize::try_from(integer()?).map_err(|_| bad())? as i64),
            AbiType::U8 => Self::Unsigned(u64::from(u8::try_from(unsigned()?).map_err(|_| bad())?)),
            AbiType::U16 => {
                Self::Unsigned(u64::from(u16::try_from(unsigned()?).map_err(|_| bad())?))
            }
            AbiType::U32 => {
                Self::Unsigned(u64::from(u32::try_from(unsigned()?).map_err(|_| bad())?))
            }
            AbiType::U64 => Self::Unsigned(unsigned()?),
            AbiType::Usize => {
                Self::Unsigned(usize::try_from(unsigned()?).map_err(|_| bad())? as u64)
            }
            AbiType::F32 => Self::F32(float()? as f32),
            AbiType::F64 => Self::F64(float()?),
            _ => return Err(bad()),
        })
    }
}

struct Invocation {
    entry: Arc<Entry>,
    args: Vec<Scalar>,
    deadline: Option<Instant>,
    reply: Mutex<Reply>,
    ready: Condvar,
}
enum Reply {
    Pending,
    Done(Scalar),
    Abandoned,
}

struct BridgeState {
    closed: bool,
    running: bool,
    queue: VecDeque<Arc<Invocation>>,
    pending: Vec<Weak<Invocation>>,
    errors: VecDeque<String>,
    overflow: usize,
}
struct Bridge {
    state: Mutex<BridgeState>,
    capacity: usize,
}
impl Bridge {
    fn error(&self, message: impl Into<String>) {
        let mut state = self.state.lock();
        if state.errors.len() == 256 {
            state.errors.pop_front();
            state.overflow += 1;
        }
        state.errors.push_back(message.into());
    }
    fn close(&self) {
        let pending = {
            let mut state = self.state.lock();
            state.closed = true;
            state.running = false;
            state.queue.clear();
            state
                .pending
                .drain(..)
                .filter_map(|p| p.upgrade())
                .collect::<Vec<_>>()
        };
        for call in pending {
            *call.reply.lock() = Reply::Abandoned;
            call.ready.notify_all();
        }
    }
}

struct Entry {
    id: usize,
    bridge: Weak<Bridge>,
    args: Vec<AbiType>,
    ret: AbiType,
    buffers: HashMap<usize, usize>,
    default: Scalar,
    timeout: Option<Duration>,
    enabled: AtomicBool,
    active: Mutex<Option<WeakShared<TaskInner>>>,
}

struct Tombstone {
    entry: Arc<Entry>,
    _cif: Box<Cif>,
    _closure: usize,
}
// SAFETY: the CIF and closure are immutable after publication and retained for
// the process lifetime. Only atomic/mutex-protected native userdata is mutable.
unsafe impl Send for Tombstone {}
unsafe impl Sync for Tombstone {}
static CALLBACKS: LazyLock<Mutex<HashMap<usize, Tombstone>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn key(id: usize) -> ValueKey {
    ValueKey::Text(format!("ffi-callback-{id}"))
}

pub(crate) fn free(vm: &mut Vm, id: usize) {
    if vm.services().roots.borrow().get(&key(id)).is_none() {
        return;
    }
    let entry = CALLBACKS.lock().get(&id).map(|t| t.entry.clone());
    let Some(entry) = entry else {
        return;
    };
    entry.enabled.store(false, Ordering::Release);
    let removed = { vm.services().roots.borrow_mut().remove(&key(id)) };
    drop(removed);
    let task = entry.active.lock().take().and_then(|task| task.upgrade());
    if let Some(task) = task {
        vm.cancel_task(&task);
    }
    if let Some(bridge) = entry.bridge.upgrade() {
        let pending = {
            let mut state = bridge.state.lock();
            let pending = state
                .pending
                .iter()
                .filter_map(Weak::upgrade)
                .filter(|call| call.entry.id == id)
                .collect::<Vec<_>>();
            state.queue.retain(|call| call.entry.id != id);
            pending
        };
        for call in pending {
            *call.reply.lock() = Reply::Abandoned;
            call.ready.notify_all();
        }
    }
}

unsafe fn read_scalar(pointer: *const c_void, abi: &AbiType) -> Scalar {
    macro_rules! read {
        ($t:ty) => {
            unsafe { std::ptr::read_unaligned(pointer.cast::<$t>()) }
        };
    }
    match abi {
        AbiType::Bool => Scalar::Bool(read!(u8) != 0),
        AbiType::I8 => Scalar::Signed(i64::from(read!(i8))),
        AbiType::U8 => Scalar::Unsigned(u64::from(read!(u8))),
        AbiType::I16 => Scalar::Signed(i64::from(read!(i16))),
        AbiType::U16 => Scalar::Unsigned(u64::from(read!(u16))),
        AbiType::I32 => Scalar::Signed(i64::from(read!(i32))),
        AbiType::U32 => Scalar::Unsigned(u64::from(read!(u32))),
        AbiType::I64 => Scalar::Signed(read!(i64)),
        AbiType::U64 => Scalar::Unsigned(read!(u64)),
        AbiType::Isize => Scalar::Signed(read!(isize) as i64),
        AbiType::Usize => Scalar::Unsigned(read!(usize) as u64),
        AbiType::F32 => Scalar::F32(read!(f32)),
        AbiType::F64 => Scalar::F64(read!(f64)),
        _ => Scalar::Void,
    }
}

unsafe fn write_return(pointer: *mut c_void, abi: &AbiType, value: &Scalar) {
    let signed = match value {
        Scalar::Signed(n) => *n,
        Scalar::Unsigned(n) => *n as i64,
        Scalar::Bool(b) => i64::from(*b),
        _ => 0,
    };
    macro_rules! write {
        ($t:ty, $v:expr) => {
            unsafe { std::ptr::write_unaligned(pointer.cast::<$t>(), $v) }
        };
    }
    match abi {
        AbiType::Void => {}
        AbiType::Bool | AbiType::I8 | AbiType::U8 => write!(u8, signed as u8),
        AbiType::I16 | AbiType::U16 => write!(u16, signed as u16),
        AbiType::I32 | AbiType::U32 => write!(u32, signed as u32),
        AbiType::I64 | AbiType::U64 => write!(u64, signed as u64),
        AbiType::Isize | AbiType::Usize => write!(usize, signed as usize),
        AbiType::F32 => write!(f32, if let Scalar::F32(n) = value { *n } else { 0.0 }),
        AbiType::F64 => write!(f64, if let Scalar::F64(n) = value { *n } else { 0.0 }),
        _ => {}
    }
}

unsafe extern "C" fn trampoline(
    _cif: *mut low::ffi_cif,
    result: *mut c_void,
    args: *mut *mut c_void,
    data: *mut c_void,
) {
    // No typed reference to libffi's result area: void may have a null area,
    // and scalar sizes/alignments differ across ABI return types.
    let entry = unsafe { &*data.cast::<Arc<Entry>>() };
    let value = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        invoke(entry, args)
    }));
    let value = match value {
        Ok(value) => value,
        Err(_) => {
            if let Some(bridge) = entry.bridge.upgrade() {
                bridge.error("callback trampoline panicked");
            }
            entry.default.clone()
        }
    };
    unsafe {
        write_return(result, &entry.ret, &value);
    }
}

unsafe fn invoke(entry: &Arc<Entry>, args: *mut *mut c_void) -> Scalar {
    let Some(bridge) = entry.bridge.upgrade() else {
        return entry.default.clone();
    };
    let reject = |message: &str| {
        bridge.error(format!("callback {}: {message}", entry.id));
        entry.default.clone()
    };
    if !entry.enabled.load(Ordering::Acquire) {
        return reject("freed");
    }
    if bridge.state.lock().closed {
        return reject("closed");
    }
    let mut copied = Vec::with_capacity(entry.args.len());
    let mut total_bytes = 0usize;
    for (index, abi) in entry.args.iter().enumerate() {
        let pointer = unsafe { *args.add(index) };
        if let Some(length_index) = entry.buffers.get(&index) {
            let length_pointer = unsafe { *args.add(*length_index) };
            let length = unsafe { read_scalar(length_pointer, &entry.args[*length_index]) };
            let length = match length {
                Scalar::Signed(n) => usize::try_from(n).ok(),
                Scalar::Unsigned(n) => usize::try_from(n).ok(),
                _ => None,
            };
            let Some(length) = length else {
                return reject("invalid buffer length");
            };
            total_bytes = match total_bytes.checked_add(length) {
                Some(n) if n <= 1024 * 1024 => n,
                _ => return reject("buffer limit exceeded"),
            };
            let address = unsafe { std::ptr::read_unaligned(pointer.cast::<*const u8>()) };
            if address.is_null() && length > 0 {
                return reject("null buffer");
            }
            let bytes = if length == 0 {
                Vec::new()
            } else {
                unsafe { std::slice::from_raw_parts(address, length) }.to_vec()
            };
            copied.push(Scalar::Bytes(bytes));
        } else {
            copied.push(unsafe { read_scalar(pointer, abi) });
        }
    }
    if entry.timeout.is_some()
        && let Ok(vm) = super::ffi_extra::active_vm()
    {
        match dispatch_inline(vm, entry.id, &copied) {
            Ok(value) => return value,
            Err(error) => return reject(error.message()),
        }
    }
    let call = Arc::new(Invocation {
        entry: entry.clone(),
        args: copied,
        deadline: entry
            .timeout
            .and_then(|duration| Instant::now().checked_add(duration)),
        reply: Mutex::new(Reply::Pending),
        ready: Condvar::new(),
    });
    {
        let mut state = bridge.state.lock();
        let failure = if state.closed {
            Some("closed")
        } else if !state.running {
            Some("not running")
        } else if state.queue.len() >= bridge.capacity {
            Some("queue full")
        } else {
            None
        };
        if let Some(message) = failure {
            drop(state);
            return reject(message);
        }
        state.pending.retain(|p| p.strong_count() > 0);
        state.pending.push(Arc::downgrade(&call));
        state.queue.push_back(call.clone());
    }
    let Some(deadline) = call.deadline else {
        return Scalar::Void;
    };
    let mut reply = call.reply.lock();
    loop {
        match &*reply {
            Reply::Done(value) => return value.clone(),
            Reply::Abandoned => return reject("closed, freed or cancelled"),
            Reply::Pending => {}
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            *reply = Reply::Abandoned;
            return reject("timeout");
        };
        call.ready.wait_for(&mut reply, remaining);
    }
}

struct VmBridge {
    native: Arc<Bridge>,
    service: Arc<Service>,
    roots: WeakShared<crate::value::DictMap>,
    ids: Mutex<Vec<usize>>,
}

impl VmBridge {
    fn clear_roots(&self) {
        if let Some(roots) = self.roots.upgrade() {
            for id in self.ids.lock().iter() {
                let removed = { roots.borrow_mut().remove(&key(*id)) };
                drop(removed);
            }
        }
    }
}
impl Drop for VmBridge {
    fn drop(&mut self) {
        self.native.close();
        self.clear_roots();
    }
}

fn option(options: &Value, name: &str) -> Option<Value> {
    if let Value::Dict(dict) = options {
        dict.borrow()
            .get(&ValueKey::Text(name.to_string()))
            .cloned()
    } else {
        None
    }
}
fn integer(value: &Value) -> Result<usize> {
    let n = match value {
        Value::Num(n) => n.to_i64(),
        Value::Sized(n) => n.to_i64(),
        _ => None,
    };
    n.and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| RuntimeError::value_err("expected nonnegative integer"))
}
fn abi(value: &Value) -> Result<AbiType> {
    let Value::TypeRef(name) = value else {
        return Err(RuntimeError::type_err(
            "callback ABI requires type references",
        ));
    };
    AbiType::from_type_name(name)
}

pub(crate) fn create(vm: &mut Vm, args: &[Value]) -> Result<Value> {
    vm.caps.check_ffi("callback_bridge")?;
    if args.len() > 1
        || args
            .first()
            .is_some_and(|arg| !matches!(arg, Value::Dict(_)))
    {
        return Err(RuntimeError::type_err(
            "callback_bridge requires optional options dictionary",
        ));
    }
    let capacity = args
        .first()
        .and_then(|arg| option(arg, "capacity"))
        .map(|value| integer(&value))
        .transpose()?
        .unwrap_or(256);
    if !(1..=4096).contains(&capacity) {
        return Err(RuntimeError::value_err(
            "callback bridge capacity must be 1..4096",
        ));
    }
    let native = Arc::new(Bridge {
        state: Mutex::new(BridgeState {
            closed: false,
            running: false,
            queue: VecDeque::new(),
            pending: Vec::new(),
            errors: VecDeque::new(),
            overflow: 0,
        }),
        capacity,
    });
    let state = native.clone();
    let service = Service::new(move || state.close());
    vm.services().register(&service);
    let bridge = Arc::new(VmBridge {
        native,
        service,
        roots: vm.services().roots.downgrade(),
        ids: Mutex::new(Vec::new()),
    });
    let state = bridge.clone();
    let callback = Value::builtin("callback", move |vm, args| register(vm, &state, args));
    let state = bridge.clone();
    let close = Value::builtin("close", move |vm, args| {
        if !args.is_empty() {
            return Err(RuntimeError::type_err("close takes no arguments"));
        }
        vm.close_service(&state.service);
        state.clear_roots();
        Ok(Value::None)
    });
    let state = bridge.clone();
    let start = Value::builtin("callback_start", move |vm, _| {
        let mut guard = state.native.state.lock();
        if guard.closed {
            return Err(RuntimeError::io_err("callback bridge is closed"));
        }
        if guard.running {
            return Err(RuntimeError::io_err(
                "callback bridge already has an active run",
            ));
        }
        guard.running = true;
        state
            .service
            .owner
            .store(vm.current_task_key(), Ordering::Release);
        Ok(Value::None)
    });
    let state = bridge.clone();
    let next = Value::builtin("callback_next", move |vm, _| next_call(vm, &state));
    let state = bridge.clone();
    let closed = Value::builtin("callback_closed", move |_, _| {
        Ok(Value::Bool(state.native.state.lock().closed))
    });
    let state = bridge.clone();
    let running = Value::builtin("running", move |_, args| {
        if !args.is_empty() {
            return Err(RuntimeError::type_err("running takes no arguments"));
        }
        let guard = state.native.state.lock();
        Ok(Value::Bool(guard.running && !guard.closed))
    });
    let state = bridge;
    let errors = Value::builtin("errors", move |_, args| {
        if !args.is_empty() {
            return Err(RuntimeError::type_err("errors takes no arguments"));
        }
        let mut guard = state.native.state.lock();
        let mut errors: Vec<_> = guard.errors.drain(..).map(Value::Text).collect();
        if guard.overflow > 0 {
            errors.push(Value::Text(format!(
                "{} earlier callback errors omitted",
                guard.overflow
            )));
            guard.overflow = 0;
        }
        Ok(Value::List(Shared::new(errors)))
    });
    let mut helper = Vm::with_workers(1);
    let factory =
        crate::run_source_in_vm(&mut helper, include_str!("ffi_bridge.tive"), "<ffi-bridge>")?;
    let Value::Function(factory) = factory else {
        return Err(RuntimeError::msg("invalid callback factory"));
    };
    let run = vm.call_user_function(factory, vec![start, next, closed, close.clone()])?;
    Ok(Value::Module(Shared::new(ModuleObject {
        name: "CallbackBridge".into(),
        exports: [
            ("callback".to_string(), callback),
            ("run".to_string(), run),
            ("running".to_string(), running),
            ("close".to_string(), close),
            ("errors".to_string(), errors),
        ]
        .into_iter()
        .collect(),
        ..Default::default()
    })))
}

fn register(vm: &mut Vm, bridge: &Arc<VmBridge>, args: &[Value]) -> Result<Value> {
    vm.caps.check_ffi("callback")?;
    if args.len() != 4 {
        return Err(RuntimeError::type_err(
            "bridge.callback requires callable, arg_types, ret_type, options",
        ));
    }
    if !matches!(
        args[0],
        Value::Function(_) | Value::Builtin(_) | Value::GenericFunction(_)
    ) {
        return Err(RuntimeError::type_err("callback requires a callable"));
    }
    if bridge.native.state.lock().closed {
        return Err(RuntimeError::io_err("callback bridge is closed"));
    }
    let Value::List(types) = &args[1] else {
        return Err(RuntimeError::type_err(
            "callback requires argument type list",
        ));
    };
    let types = types.borrow().iter().map(abi).collect::<Result<Vec<_>>>()?;
    let ret = abi(&args[2])?;
    let options = &args[3];
    if !matches!(options, Value::Dict(_)) {
        return Err(RuntimeError::type_err(
            "callback options must be a dictionary",
        ));
    }
    let mode = match option(options, "mode") {
        Some(Value::Text(mode)) => mode,
        _ => return Err(RuntimeError::value_err("callback mode is required")),
    };
    if mode != "request" && mode != "notify" {
        return Err(RuntimeError::value_err(
            "callback mode must be request or notify",
        ));
    }
    if mode == "notify" && !matches!(ret, AbiType::Void) {
        return Err(RuntimeError::type_err("notify callback must return void"));
    }
    let default = if matches!(ret, AbiType::Void) {
        Scalar::Void
    } else {
        Scalar::from_value(
            &option(options, "default")
                .ok_or_else(|| RuntimeError::value_err("request callback requires default"))?,
            &ret,
        )?
    };
    let timeout = if mode == "request" {
        let ms = option(options, "timeout_ms")
            .map(|v| integer(&v))
            .transpose()?
            .unwrap_or(5000);
        if ms == 0 || ms > 86_400_000 {
            return Err(RuntimeError::value_err(
                "callback timeout_ms must be 1..86400000",
            ));
        }
        Some(Duration::from_millis(ms as u64))
    } else {
        None
    };
    let mut buffers = HashMap::new();
    if let Some(value) = option(options, "buffers") {
        let Value::Dict(dict) = value else {
            return Err(RuntimeError::type_err(
                "buffers must map pointer argument indices to length argument indices",
            ));
        };
        for (index, length) in dict.borrow().iter() {
            let index = match index {
                ValueKey::Text(s) => s
                    .parse::<usize>()
                    .map_err(|_| RuntimeError::value_err("buffer index must be an integer"))?,
                _ => integer(&crate::value::value_key_to_value(index))?,
            };
            let length = integer(length)?;
            if index >= types.len()
                || length >= types.len()
                || !matches!(types[index], AbiType::Pointer)
                || !matches!(
                    types[length],
                    AbiType::I8
                        | AbiType::U8
                        | AbiType::I16
                        | AbiType::U16
                        | AbiType::I32
                        | AbiType::U32
                        | AbiType::I64
                        | AbiType::U64
                        | AbiType::Isize
                        | AbiType::Usize
                )
            {
                return Err(RuntimeError::type_err(
                    "buffer requires pointer argument and integral length argument",
                ));
            }
            buffers.insert(index, length);
        }
    }
    for (index, ty) in types.iter().enumerate() {
        if matches!(
            ty,
            AbiType::Void | AbiType::CharPtr | AbiType::WCharPtr | AbiType::CStruct { .. }
        ) || (matches!(ty, AbiType::Pointer) && !buffers.contains_key(&index))
        {
            return Err(RuntimeError::type_err(
                "callback argument ownership is not defined; use scalar types or explicitly sized buffers",
            ));
        }
    }
    let id = super::ffi_extra::reserve_callback_id()?;
    let entry = Arc::new(Entry {
        id,
        bridge: Arc::downgrade(&bridge.native),
        args: types,
        ret,
        buffers,
        default,
        timeout,
        enabled: AtomicBool::new(true),
        active: Mutex::new(None),
    });
    let cif = Box::new(Cif::new(
        entry.args.iter().map(AbiType::ffi_type),
        entry.ret.ffi_type(),
    ));
    let (closure, code) = low::try_closure_alloc()
        .ok_or_else(|| RuntimeError::io_err("cannot allocate callback trampoline"))?;
    let userdata = Box::into_raw(Box::new(entry.clone()));
    // SAFETY: native signature validated above; CIF, userdata and executable
    // closure remain alive in the bounded process-lifetime tombstone registry.
    let status = unsafe {
        libffi::raw::ffi_prep_closure_loc(
            closure,
            cif.as_raw_ptr(),
            Some(trampoline),
            userdata.cast(),
            code.as_mut_ptr(),
        )
    };
    if status != libffi::raw::ffi_status_FFI_OK {
        unsafe {
            low::closure_free(closure);
            drop(Box::from_raw(userdata));
        }
        return Err(RuntimeError::io_err("cannot prepare callback trampoline"));
    }
    let context = vm.callback_context();
    let contexts: Arc<Mutex<Vec<CallbackContext>>> = Arc::new(Mutex::new(Vec::new()));
    let saved = contexts.clone();
    let enter = Value::builtin("callback_enter", move |vm, _| {
        saved
            .lock()
            .push(vm.replace_callback_context(context.clone()));
        vm.in_ffi_callback = true;
        Ok(Value::None)
    });
    let leave = Value::builtin("callback_leave", move |vm, _| {
        if let Some(context) = contexts.lock().pop() {
            vm.replace_callback_context(context);
        }
        Ok(Value::None)
    });
    vm.services().roots.borrow_mut().insert(
        key(id),
        Value::Tuple(vec![args[0].clone(), enter, leave].into()),
    );
    bridge.ids.lock().push(id);
    CALLBACKS.lock().insert(
        id,
        Tombstone {
            entry,
            _cif: cif,
            _closure: closure as usize,
        },
    );
    Ok(Value::List(Shared::new(vec![
        Value::Ptr(code.as_mut_ptr() as usize),
        Value::Num(Num::Small(id as i64)),
    ])))
}

fn next_call(vm: &mut Vm, bridge: &Arc<VmBridge>) -> Result<Value> {
    loop {
        let call = bridge.native.state.lock().queue.pop_front();
        let Some(call) = call else {
            vm.coop_sleep_ms(2)?;
            return Ok(Value::None);
        };
        vm.finish_cooperative_poll();
        if !call.entry.enabled.load(Ordering::Acquire)
            || !matches!(*call.reply.lock(), Reply::Pending)
            || call
                .deadline
                .is_some_and(|deadline| deadline <= Instant::now())
        {
            continue;
        }
        let payload = vm
            .services()
            .roots
            .borrow()
            .get(&key(call.entry.id))
            .cloned();
        let Some(Value::Tuple(payload)) = payload else {
            *call.reply.lock() = Reply::Abandoned;
            call.ready.notify_all();
            continue;
        };
        let success_call = call.clone();
        let native = bridge.native.clone();
        let success = Value::builtin("callback_result", move |_, args| {
            let result = Scalar::from_value(
                args.first().unwrap_or(&Value::None),
                &success_call.entry.ret,
            );
            let mut reply = success_call.reply.lock();
            if matches!(*reply, Reply::Pending) {
                *reply = Reply::Done(match result {
                    Ok(value) => value,
                    Err(error) => {
                        native.error(error.message());
                        success_call.entry.default.clone()
                    }
                });
                success_call.ready.notify_all();
            }
            Ok(Value::None)
        });
        let failure_call = call.clone();
        let native = bridge.native.clone();
        let failure = Value::builtin("callback_error", move |_, args| {
            native.error(format!(
                "callback {}: {}",
                failure_call.entry.id,
                args.first()
                    .map_or_else(|| "handler failed".into(), Value::display_string)
            ));
            let mut reply = failure_call.reply.lock();
            if matches!(*reply, Reply::Pending) {
                *reply = Reply::Done(failure_call.entry.default.clone());
                failure_call.ready.notify_all();
            }
            Ok(Value::None)
        });
        let entry = call.entry.clone();
        let control = bridge.service.clone();
        let native = bridge.native.clone();
        let remember = Value::builtin("callback_task", move |vm, args| {
            if let Some(Value::Task(task)) = args.first() {
                *entry.active.lock() = Some(task.downgrade());
                let mut children = control.children.lock();
                children.retain(|child| {
                    child.upgrade().is_some_and(|t| {
                        !matches!(
                            t.borrow().state,
                            crate::value::TaskState::Done(_) | crate::value::TaskState::Failed(_)
                        )
                    })
                });
                children.push(task.downgrade());
                drop(children);
                if !entry.enabled.load(Ordering::Acquire) || native.state.lock().closed {
                    vm.cancel_task(task);
                }
            }
            Ok(Value::None)
        });
        return Ok(Value::Tuple(
            vec![
                payload[0].clone(),
                Value::List(Shared::new(call.args.iter().map(Scalar::value).collect())),
                success,
                failure,
                payload[1].clone(),
                payload[2].clone(),
                remember,
            ]
            .into(),
        ));
    }
}

fn dispatch_inline(vm: &mut Vm, id: usize, args: &[Scalar]) -> Result<Scalar> {
    let payload = vm.services().roots.borrow().get(&key(id)).cloned();
    let Some(Value::Tuple(payload)) = payload else {
        return Err(RuntimeError::io_err("callback does not belong to this VM"));
    };
    let Value::Builtin(enter) = &payload[1] else {
        unreachable!()
    };
    let Value::Builtin(leave) = &payload[2] else {
        unreachable!()
    };
    enter.call(vm, &[])?;
    let arguments = args.iter().map(Scalar::value).collect();
    let result = vm.call_foreign_inline(payload[0].clone(), arguments);
    leave.call(vm, &[])?;
    let entry = CALLBACKS
        .lock()
        .get(&id)
        .map(|t| t.entry.clone())
        .ok_or_else(|| RuntimeError::io_err("callback was freed"))?;
    Scalar::from_value(&result?, &entry.ret)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notification_queue_bound_does_not_depend_on_thread_timing() {
        let bridge = Arc::new(Bridge {
            capacity: 1,
            state: Mutex::new(BridgeState {
                closed: false,
                running: true,
                queue: VecDeque::new(),
                pending: Vec::new(),
                errors: VecDeque::new(),
                overflow: 0,
            }),
        });
        let entry = Arc::new(Entry {
            id: 0,
            bridge: Arc::downgrade(&bridge),
            args: vec![AbiType::I32],
            ret: AbiType::Void,
            buffers: HashMap::new(),
            default: Scalar::Void,
            timeout: None,
            enabled: AtomicBool::new(true),
            active: Mutex::new(None),
        });
        let mut number = 42i32;
        let mut args = [std::ptr::from_mut(&mut number).cast::<c_void>()];
        unsafe {
            invoke(&entry, args.as_mut_ptr());
            invoke(&entry, args.as_mut_ptr());
        }
        let state = bridge.state.lock();
        assert_eq!(state.queue.len(), 1);
        assert!(state.errors.front().unwrap().contains("queue full"));
    }

    #[test]
    fn buffer_notifications_own_their_bytes_before_returning() {
        let bridge = Arc::new(Bridge {
            capacity: 1,
            state: Mutex::new(BridgeState {
                closed: false,
                running: true,
                queue: VecDeque::new(),
                pending: Vec::new(),
                errors: VecDeque::new(),
                overflow: 0,
            }),
        });
        let entry = Arc::new(Entry {
            id: 0,
            bridge: Arc::downgrade(&bridge),
            args: vec![AbiType::Pointer, AbiType::Usize],
            ret: AbiType::Void,
            buffers: [(0, 1)].into_iter().collect(),
            default: Scalar::Void,
            timeout: None,
            enabled: AtomicBool::new(true),
            active: Mutex::new(None),
        });
        let mut bytes = *b"abc";
        let mut pointer = bytes.as_ptr();
        let mut length = bytes.len();
        let mut arguments = [
            std::ptr::from_mut(&mut pointer).cast::<c_void>(),
            std::ptr::from_mut(&mut length).cast::<c_void>(),
        ];
        unsafe {
            invoke(&entry, arguments.as_mut_ptr());
        }
        bytes.fill(b'z');
        let state = bridge.state.lock();
        let Scalar::Bytes(copied) = &state.queue.front().unwrap().args[0] else {
            panic!("owned byte buffer expected")
        };
        assert_eq!(copied, b"abc");
    }

    #[test]
    fn errors_keep_recent_records_and_count_omissions() {
        let bridge = Bridge {
            capacity: 1,
            state: Mutex::new(BridgeState {
                closed: false,
                running: true,
                queue: VecDeque::new(),
                pending: Vec::new(),
                errors: VecDeque::new(),
                overflow: 0,
            }),
        };
        for index in 0..300 {
            bridge.error(index.to_string());
        }
        let state = bridge.state.lock();
        assert_eq!(state.errors.len(), 256);
        assert_eq!(state.overflow, 44);
        assert_eq!(state.errors.front().unwrap(), "44");
    }
}
