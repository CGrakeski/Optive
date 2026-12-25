#[cfg(Py_GIL_DISABLED)]
compile_error!("Optive currently requires a GIL-enabled CPython build");
#[cfg(any(not(Py_3_12), Py_3_16))]
compile_error!("Optive requires CPython 3.12 through 3.15");
// CPython backend and Python-hosted Optive engines. Loaded on demand.
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

// CPython's main thread may have only a 1 MiB native stack on Windows. Keep
// boundary execution on reusable large stacks, including the Python frames
// which reenter Optive. Grow the pool when calls block on foreign threads;
// a fixed-size pool would deadlock Python libraries which join callbacks.
type BoundaryJob = Box<dyn FnOnce() + Send>;
static IDLE: Mutex<Vec<std::sync::mpsc::SyncSender<BoundaryJob>>> = Mutex::new(Vec::new());
thread_local! {
    static ON_BOUNDARY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static BOUNDARY_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn on_boundary<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    if ON_BOUNDARY.with(std::cell::Cell::get) {
        return Ok(f());
    }
    let worker = IDLE.lock().unwrap().pop();
    let worker = match worker {
        Some(worker) => worker,
        None => {
            let (sender, receiver) = std::sync::mpsc::sync_channel::<BoundaryJob>(1);
            let idle = sender.clone();
            std::thread::Builder::new()
                .name("optive-python".into())
                .stack_size(8 * 1024 * 1024)
                .spawn(move || {
                    ON_BOUNDARY.with(|flag| flag.set(true));
                    while let Ok(job) = receiver.recv() {
                        job();
                        let mut workers = IDLE.lock().unwrap();
                        if workers.len() >= 8 {
                            break;
                        }
                        workers.push(idle.clone());
                    }
                })
                .map_err(|e| format!("cannot start Python boundary thread: {e}"))?;
            sender
        }
    };
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    worker
        .send(Box::new(move || {
            let _ = sender.send(f());
        }))
        .map_err(|_| "Python boundary thread stopped".to_string())?;
    receiver
        .recv()
        .map_err(|_| "Python boundary call panicked".to_string())
}

use optive_python_abi as abi;
use pyo3::exceptions::{
    PyAttributeError, PyIndexError, PyKeyError, PyReferenceError, PyRuntimeError, PyStopIteration,
    PyTypeError, PyValueError,
};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBool, PyBytes, PyDict, PyFloat, PyInt, PyModule, PyString, PyTuple};

pyo3::create_exception!(_optive, OptiveError, pyo3::exceptions::PyException);

static API: abi::Backend = abi::Backend {
    version: abi::ABI_VERSION,
    size: std::mem::size_of::<abi::Backend>(),
    // abi3-py312：同一个动态库可在 CPython 3.12–3.15 上加载。
    min_python_minor: 12,
    invoke: backend_invoke,
    retain,
    release,
    free_reply,
};

#[unsafe(no_mangle)]
pub extern "C" fn optive_python_backend() -> *const abi::Backend {
    &API
}

struct OwnedReply {
    bytes: Vec<u8>,
    _object: Option<Py<PyAny>>,
    host_root: Option<(abi::Host, u64)>,
}
unsafe extern "C" fn free_reply(reply: abi::Reply) {
    unsafe {
        if reply.owner.is_null() {
            return;
        }
        let owned = Box::from_raw(reply.owner as *mut OwnedReply);
        if let Some((host, handle)) = owned.host_root {
            (host.release)(host.context, handle);
        }
        drop(owned);
    }
}
unsafe extern "C" fn retain(handle: u64) {
    unsafe {
        Python::attach(|_| pyo3::ffi::Py_IncRef(handle as *mut pyo3::ffi::PyObject));
    }
}
static DEFERRED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
unsafe extern "C" fn release(handle: u64) {
    DEFERRED.lock().unwrap().push(handle);
}
fn drain_releases() {
    let pending = std::mem::take(&mut *DEFERRED.lock().unwrap());
    for handle in pending {
        unsafe {
            pyo3::ffi::Py_DecRef(handle as *mut pyo3::ffi::PyObject);
        }
    }
}

struct HostOwner(abi::Host);
impl HostOwner {
    fn new(host: abi::Host) -> Self {
        unsafe {
            (host.retain_context)(host.context);
        }
        Self(host)
    }
}
impl Drop for HostOwner {
    fn drop(&mut self) {
        unsafe {
            (self.0.release_context)(self.0.context);
        }
    }
}

// Weak references avoid keeping exported objects alive merely because they were cached.
type ProxyCache = HashMap<(usize, u64), Py<PyAny>>;
static PROXIES: OnceLock<Mutex<ProxyCache>> = OnceLock::new();
static ENGINES: OnceLock<Mutex<HashMap<usize, Py<PyAny>>>> = OnceLock::new();
thread_local! { static CURRENT: std::cell::RefCell<Vec<abi::Host>> = const { std::cell::RefCell::new(Vec::new()) }; }
fn register_engine(py: Python<'_>, object: &Bound<'_, PyAny>) -> PyResult<()> {
    let id = object.as_ptr() as usize;
    let old = ENGINES
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .get(&id)
        .map(|weak| weak.clone_ref(py));
    if let Some(old) = old
        && old.bind(py).call0()?.is(object)
    {
        return Ok(());
    }
    let weak = py
        .import("weakref")?
        .getattr("ref")?
        .call1((object,))?
        .unbind();
    ENGINES
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .insert(id, weak);
    Ok(())
}

#[pyclass(module = "optive", weakref, subclass)]
struct Object {
    host: HostOwner,
    handle: AtomicU64,
}
impl Object {
    fn id(&self) -> u64 {
        self.handle.load(Ordering::Acquire)
    }
    fn clear(&self) {
        let id = self.handle.swap(0, Ordering::AcqRel);
        if id != 0 {
            unsafe {
                (self.host.0.release)(self.host.0.context, id);
            }
        }
    }
}
impl Drop for Object {
    fn drop(&mut self) {
        self.clear();
    }
}

fn proxy(py: Python<'_>, host: abi::Host, handle: u64, kind: u32) -> PyResult<Py<PyAny>> {
    let key = (host.context as usize, handle);
    let old = PROXIES
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .get(&key)
        .map(|weak| weak.clone_ref(py));
    if let Some(weak) = old {
        let object = weak.bind(py).call0()?;
        if !object.is_none() {
            return Ok(object.unbind());
        }
    }
    unsafe {
        (host.retain)(host.context, handle);
    }
    let base = Object {
        host: HostOwner::new(host),
        handle: AtomicU64::new(handle),
    };
    let object = if kind == 1 {
        Py::new(py, (Sequence, base))?.into_any()
    } else {
        Py::new(py, base)?.into_any()
    };
    let weak = py
        .import("weakref")?
        .getattr("ref")?
        .call1((object.bind(py),))?
        .unbind();
    PROXIES
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .insert(key, weak);
    Ok(object)
}

struct Args {
    wires: Vec<abi::Wire>,
    _bytes: Vec<Vec<u8>>,
    _objects: Vec<Py<PyAny>>,
}
impl Args {
    fn new() -> Self {
        Self {
            wires: Vec::new(),
            _bytes: Vec::new(),
            _objects: Vec::new(),
        }
    }
    fn push(&mut self, py: Python<'_>, host: abi::Host, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let (wire, bytes, object) = encode(py, host, value)?;
        self.wires.push(wire);
        self._bytes.push(bytes);
        self._objects.push(object.unwrap_or_else(|| py.None()));
        Ok(())
    }
    fn text(&mut self, value: &str) {
        let bytes = value.as_bytes().to_vec();
        self.wires.push(abi::Wire::text(abi::TEXT, &bytes));
        self._bytes.push(bytes);
    }
    fn integer(&mut self, value: i64) {
        self.wires.push(abi::Wire {
            tag: abi::INT,
            integer: value,
            ..abi::Wire::empty()
        });
    }
}

fn encode(
    py: Python<'_>,
    host: abi::Host,
    value: &Bound<'_, PyAny>,
) -> PyResult<(abi::Wire, Vec<u8>, Option<Py<PyAny>>)> {
    let mut wire = abi::Wire::empty();
    let mut bytes = Vec::new();
    let mut object = None;
    if value.is_none() {
    } else if value.is_exact_instance_of::<PyBool>() {
        wire.tag = abi::BOOL;
        wire.integer = i64::from(value.extract::<bool>()?);
    } else if value.is_exact_instance_of::<PyInt>() {
        if let Ok(number) = value.extract::<i64>() {
            wire.tag = abi::INT;
            wire.integer = number;
        } else {
            wire.tag = abi::BIGINT;
            bytes = value.str()?.to_str()?.as_bytes().to_vec();
        }
    } else if value.is_exact_instance_of::<PyFloat>() {
        wire.tag = abi::FLOAT;
        wire.real = value.extract()?;
    } else if value.is_exact_instance_of::<PyString>() {
        wire.tag = abi::TEXT;
        bytes = value.extract::<String>()?.into_bytes();
    } else if value.is_exact_instance_of::<PyBytes>() {
        wire.tag = abi::BYTES;
        bytes = value.cast::<PyBytes>()?.as_bytes().to_vec();
    } else if let Ok(proxy) = value.extract::<PyRef<'_, Object>>() {
        if proxy.host.0.context != host.context {
            return Err(PyTypeError::new_err(
                "Optive objects belong to a different engine",
            ));
        }
        wire.tag = abi::HOST;
        wire.handle = proxy.id();
        object = Some(value.clone().unbind());
    } else {
        wire.tag = abi::PYTHON;
        wire.handle = value.as_ptr() as u64;
        object = Some(value.clone().unbind());
    }
    wire.data = bytes.as_ptr();
    wire.len = bytes.len();
    let _ = py;
    Ok((wire, bytes, object))
}

unsafe fn decode(py: Python<'_>, host: abi::Host, wire: abi::Wire) -> PyResult<Py<PyAny>> {
    unsafe {
        let text = || {
            std::str::from_utf8(wire.bytes()).map_err(|e| PyRuntimeError::new_err(e.to_string()))
        };
        Ok(match wire.tag {
            abi::NONE => py.None(),
            abi::BOOL => (wire.integer != 0)
                .into_pyobject(py)?
                .to_owned()
                .into_any()
                .unbind(),
            abi::INT => wire.integer.into_pyobject(py)?.into_any().unbind(),
            abi::FLOAT => wire.real.into_pyobject(py)?.into_any().unbind(),
            abi::TEXT => PyString::new(py, text()?).into_any().unbind(),
            abi::BYTES => PyBytes::new(py, wire.bytes()).into_any().unbind(),
            abi::BIGINT => py
                .import("builtins")?
                .getattr("int")?
                .call1((text()?,))?
                .unbind(),
            abi::RATIONAL => py
                .import("fractions")?
                .getattr("Fraction")?
                .call1((text()?,))?
                .unbind(),
            abi::HOST => proxy(py, host, wire.handle, wire.status)?,
            abi::PYTHON => {
                Bound::from_borrowed_ptr(py, wire.handle as *mut pyo3::ffi::PyObject).unbind()
            }
            abi::ERROR => {
                if wire.integer == 1 && wire.handle != 0 {
                    return Err(PyErr::from_value(Bound::from_borrowed_ptr(
                        py,
                        wire.handle as *mut pyo3::ffi::PyObject,
                    )));
                }
                if wire.integer == 3 {
                    return Err(PyReferenceError::new_err(text()?.to_owned()));
                }
                let message = text()?.to_owned();
                let error = match wire.status {
                    1 => PyAttributeError::new_err(message),
                    2 => PyIndexError::new_err(message),
                    3 => PyKeyError::new_err(message),
                    4 => PyTypeError::new_err(message),
                    5 => PyValueError::new_err(message),
                    _ => OptiveError::new_err(message),
                };
                if wire.integer == 2 && wire.handle != 0 {
                    let original = proxy(py, host, wire.handle, 0)?;
                    error.value(py).setattr("optive_value", original.bind(py))?;
                    error
                        .value(py)
                        .setattr("optive_traceback", original.bind(py).getattr("traceback")?)?;
                    if wire.status == 0 {
                        error.value(py).setattr("value", original)?;
                    }
                }
                if wire.integer != 2 || wire.handle == 0 {
                    error.value(py).setattr("optive_traceback", text()?)?;
                }
                return Err(error);
            }
            abi::STOP => return Err(PyStopIteration::new_err(())),
            abi::NOT_IMPLEMENTED => py.NotImplemented(),
            _ => return Err(PyRuntimeError::new_err("invalid bridge value tag")),
        })
    }
}

static ACTIVE: AtomicUsize = AtomicUsize::new(0);
struct Active;
impl Active {
    fn enter() -> Self {
        ACTIVE.fetch_add(1, Ordering::AcqRel);
        Self
    }
}
impl Drop for Active {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

fn request(
    py: Python<'_>,
    host: abi::Host,
    op: u32,
    object: u64,
    args: Args,
) -> PyResult<Py<PyAny>> {
    let depth = BOUNDARY_DEPTH.with(std::cell::Cell::get);
    if depth >= 64 {
        return Err(pyo3::exceptions::PyRecursionError::new_err(
            "Optive/Python reentry limit (64) exceeded",
        ));
    }
    BOUNDARY_DEPTH.with(|level| level.set(depth + 1));
    struct DepthGuard;
    impl Drop for DepthGuard {
        fn drop(&mut self) {
            BOUNDARY_DEPTH.with(|level| level.set(level.get() - 1));
        }
    }
    let _depth = DepthGuard;
    let _active = Active::enter();
    drain_releases();
    let pointer = args.wires.as_ptr() as usize;
    let count = args.wires.len();
    // The argument owner remains alive; no borrowed Python references enter Rust VM code.
    let reply = py
        .detach(move || {
            on_boundary(move || unsafe {
                (host.invoke)(host, op, object, pointer as *const abi::Wire, count)
            })
        })
        .map_err(PyRuntimeError::new_err)?;
    let result = unsafe { decode(py, host, reply.value) };
    unsafe {
        (host.free_reply)(reply);
    }
    result
}

impl Object {
    fn operator(
        &self,
        py: Python<'_>,
        method: &str,
        other: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text(method);
        if let Some(other) = other {
            args.push(py, self.host.0, other)?;
        }
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
}

#[pymethods]
impl Object {
    fn __traverse__(&self, _visit: pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        Ok(())
    }
    fn __clear__(&self) {
        self.clear();
    }
    fn __getattr__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text(name);
        request(py, self.host.0, abi::GET, self.id(), args)
    }
    fn __setattr__(&self, py: Python<'_>, name: &str, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let mut args = Args::new();
        args.text(name);
        args.push(py, self.host.0, value)?;
        request(py, self.host.0, abi::SET, self.id(), args).map(|_| ())
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn __call__(
        &self,
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let mut packed = Args::new();
        packed.integer(args.len() as i64);
        for value in args.iter() {
            packed.push(py, self.host.0, &value)?;
        }
        if let Some(kwargs) = kwargs {
            for (key, value) in kwargs.iter() {
                packed.text(&key.extract::<String>()?);
                packed.push(py, self.host.0, &value)?;
            }
        }
        request(py, self.host.0, abi::CALL, self.id(), packed)
    }
    fn __getitem__(&self, py: Python<'_>, index: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        let op = if index.is_instance_of::<pyo3::types::PySlice>() {
            for name in ["start", "stop", "step"] {
                args.push(py, self.host.0, &index.getattr(name)?)?;
            }
            abi::SLICE_GET
        } else {
            args.push(py, self.host.0, index)?;
            abi::INDEX
        };
        request(py, self.host.0, op, self.id(), args)
    }
    fn __setitem__(
        &self,
        py: Python<'_>,
        index: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let mut args = Args::new();
        let op = if index.is_instance_of::<pyo3::types::PySlice>() {
            for name in ["start", "stop", "step"] {
                args.push(py, self.host.0, &index.getattr(name)?)?;
            }
            abi::SLICE_SET
        } else {
            args.push(py, self.host.0, index)?;
            abi::INDEX_SET
        };
        args.push(py, self.host.0, value)?;
        request(py, self.host.0, op, self.id(), args).map(|_| ())
    }
    fn __add__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__add__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __radd__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__radd__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __sub__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__sub__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __rsub__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__rsub__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __mul__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__mul__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __rmul__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__rmul__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __truediv__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__div__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __rtruediv__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__rdiv__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __floordiv__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__floordiv__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __rfloordiv__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__rfloordiv__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __mod__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__mod__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __rmod__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__rmod__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __pow__(
        &self,
        py: Python<'_>,
        other: &Bound<'_, PyAny>,
        modulo: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__pow__");
        args.push(py, self.host.0, other)?;
        if let Some(modulo) = modulo {
            args.push(py, self.host.0, modulo)?;
        }
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __rpow__(
        &self,
        py: Python<'_>,
        other: &Bound<'_, PyAny>,
        modulo: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__rpow__");
        args.push(py, self.host.0, other)?;
        if let Some(modulo) = modulo {
            args.push(py, self.host.0, modulo)?;
        }
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __lt__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__lt__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __le__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__le__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__eq__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __ne__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__ne__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __gt__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__gt__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __ge__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__ge__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __and__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.operator(py, "__and__", Some(other))
    }
    fn __rand__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.operator(py, "__rand__", Some(other))
    }
    fn __or__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.operator(py, "__or__", Some(other))
    }
    fn __ror__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.operator(py, "__ror__", Some(other))
    }
    fn __xor__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.operator(py, "__xor__", Some(other))
    }
    fn __rxor__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.operator(py, "__rxor__", Some(other))
    }
    fn __lshift__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.operator(py, "__lshift__", Some(other))
    }
    fn __rlshift__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.operator(py, "__rlshift__", Some(other))
    }
    fn __rshift__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.operator(py, "__rshift__", Some(other))
    }
    fn __rrshift__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        self.operator(py, "__rrshift__", Some(other))
    }
    fn __neg__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.operator(py, "__neg__", None)
    }
    fn __invert__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.operator(py, "__invert__", None)
    }
    fn __contains__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        let mut args = Args::new();
        args.text("__contains__");
        args.push(py, self.host.0, other)?;
        request(py, self.host.0, abi::MAGIC, self.id(), args)?
            .bind(py)
            .is_truthy()
    }
    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        let mut args = Args::new();
        args.text(name);
        request(py, self.host.0, abi::DEL_ATTR, self.id(), args).map(|_| ())
    }
    fn __delitem__(&self, py: Python<'_>, index: &Bound<'_, PyAny>) -> PyResult<()> {
        let mut args = Args::new();
        args.push(py, self.host.0, index)?;
        request(py, self.host.0, abi::DELETE, self.id(), args).map(|_| ())
    }
    fn __enter__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let mut args = Args::new();
        args.text("__enter__");
        request(py, self.host.0, abi::MAGIC, self.id(), args)
    }
    fn __exit__(
        &self,
        py: Python<'_>,
        ty: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
        traceback: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let mut args = Args::new();
        args.text("__exit__");
        for value in [ty, value, traceback] {
            args.push(py, self.host.0, value)?;
        }
        request(py, self.host.0, abi::MAGIC, self.id(), args)?
            .bind(py)
            .is_truthy()
    }
    fn __iter__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        request(py, self.host.0, abi::ITER, self.id(), Args::new())
    }
    fn __next__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        request(py, self.host.0, abi::NEXT, self.id(), Args::new())
    }
    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        request(py, self.host.0, abi::LENGTH, self.id(), Args::new())?.extract(py)
    }
    fn __bool__(&self, py: Python<'_>) -> PyResult<bool> {
        request(py, self.host.0, abi::TRUTH, self.id(), Args::new())?.extract(py)
    }
    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        request(py, self.host.0, abi::REPR, self.id(), Args::new())?.extract(py)
    }
    fn __str__(&self, py: Python<'_>) -> PyResult<String> {
        request(py, self.host.0, abi::STR, self.id(), Args::new())?.extract(py)
    }
}

#[pyclass(module = "optive", extends=Object, sequence)]
struct Sequence;
#[pymethods]
impl Sequence {
    fn __len__(this: PyRef<'_, Self>, py: Python<'_>) -> PyResult<usize> {
        this.into_super().__len__(py)
    }
    fn __getitem__(
        this: PyRef<'_, Self>,
        py: Python<'_>,
        index: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        this.into_super().__getitem__(py, index)
    }
    fn __setitem__(
        this: PyRef<'_, Self>,
        py: Python<'_>,
        index: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        this.into_super().__setitem__(py, index, value)
    }
}

#[pyclass(module = "optive", weakref)]
struct Engine {
    host: HostOwner,
}
#[pymethods]
impl Engine {
    #[new]
    fn new() -> Self {
        unsafe {
            optive::runtime::python::register_backend(&API);
        }
        let host = optive::runtime::python::new_host();
        Self {
            host: HostOwner(host),
        }
    }
    fn eval(this: PyRef<'_, Self>, py: Python<'_>, source: &str) -> PyResult<Py<PyAny>> {
        register_engine(py, &unsafe { Bound::from_borrowed_ptr(py, this.as_ptr()) })?;
        let mut args = Args::new();
        args.text(source);
        request(py, this.host.0, abi::EVAL, 0, args)
    }
    fn load(this: PyRef<'_, Self>, py: Python<'_>, path: &str) -> PyResult<Py<PyAny>> {
        register_engine(py, &unsafe { Bound::from_borrowed_ptr(py, this.as_ptr()) })?;
        let mut args = Args::new();
        args.text(path);
        request(py, this.host.0, abi::LOAD, 0, args)
    }
    fn close(&self, py: Python<'_>) -> PyResult<()> {
        request(py, self.host.0, abi::CLOSE, 0, Args::new()).map(|_| ())
    }
    fn __enter__(this: PyRef<'_, Self>) -> PyRef<'_, Self> {
        this
    }
    fn __exit__(
        &self,
        py: Python<'_>,
        _ty: &Bound<'_, PyAny>,
        _value: &Bound<'_, PyAny>,
        _tb: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        self.close(py)?;
        Ok(false)
    }
}

#[cfg(not(Py_LIMITED_API))]
unsafe fn initialize(args: *const abi::Wire, count: usize) -> Result<(), String> {
    unsafe {
        static INIT: Mutex<()> = Mutex::new(());
        let _guard = INIT
            .lock()
            .map_err(|_| "Python initialization lock poisoned")?;
        if pyo3::ffi::Py_IsInitialized() != 0 {
            return Ok(());
        }
        let mut config = std::mem::MaybeUninit::<pyo3::ffi::PyConfig>::uninit();
        pyo3::ffi::PyConfig_InitIsolatedConfig(config.as_mut_ptr());
        let mut config = config.assume_init();
        config.parse_argv = 0;
        config.install_signal_handlers = 0;
        if count >= 3 {
            let wire = *args.add(2);
            let exe = std::ffi::CString::new(wire.bytes()).map_err(|e| e.to_string())?;
            let status = pyo3::ffi::PyConfig_SetBytesString(
                &mut config,
                &mut config.executable,
                exe.as_ptr(),
            );
            if pyo3::ffi::PyStatus_Exception(status) != 0 {
                pyo3::ffi::PyConfig_Clear(&mut config);
                return Err("cannot configure Python executable".into());
            }
        }
        let status = pyo3::ffi::Py_InitializeFromConfig(&config);
        let error = if pyo3::ffi::PyStatus_Exception(status) != 0 {
            Some(if status.err_msg.is_null() {
                "cannot initialize Python".into()
            } else {
                std::ffi::CStr::from_ptr(status.err_msg)
                    .to_string_lossy()
                    .into_owned()
            })
        } else {
            None
        };
        pyo3::ffi::PyConfig_Clear(&mut config);
        if let Some(error) = error {
            return Err(error);
        }
        pyo3::ffi::PyEval_SaveThread();
        Ok(())
    }
}

/// Limited API 没有 `PyConfig`；用稳定的旧初始化入口并先设置程序名，
/// 让 CPython 按运行时选择的解释器路径定位标准库。
#[cfg(Py_LIMITED_API)]
unsafe fn initialize(args: *const abi::Wire, count: usize) -> Result<(), String> {
    unsafe {
        static INIT: Mutex<()> = Mutex::new(());
        let _guard = INIT
            .lock()
            .map_err(|_| "Python initialization lock poisoned")?;
        if pyo3::ffi::Py_IsInitialized() != 0 {
            return Ok(());
        }
        if count >= 3 {
            let wire = *args.add(2);
            let exe = std::str::from_utf8(wire.bytes()).map_err(|e| e.to_string())?;
            if !exe.is_empty() {
                #[cfg(windows)]
                let wide: Vec<u16> = exe.encode_utf16().chain(std::iter::once(0)).collect();
                #[cfg(not(windows))]
                let wide: Vec<u32> = exe
                    .chars()
                    .map(|c| c as u32)
                    .chain(std::iter::once(0))
                    .collect();
                // CPython 在解释器生命周期内持有 program name 指针。
                let leaked = Box::leak(wide.into_boxed_slice());
                #[allow(deprecated)]
                pyo3::ffi::Py_SetProgramName(leaked.as_ptr() as *const _);
            }
        }
        pyo3::Python::initialize();
        Ok(())
    }
}

unsafe extern "C" fn backend_invoke(
    host: abi::Host,
    op: u32,
    object: u64,
    args: *const abi::Wire,
    count: usize,
) -> abi::Reply {
    unsafe {
        let pointer = args as usize;
        on_boundary(move || {
            backend_invoke_inner(host, op, object, pointer as *const abi::Wire, count)
        })
        .unwrap_or_else(|error| {
            let bytes = error.into_bytes();
            let value = abi::Wire::text(abi::ERROR, &bytes);
            abi::Reply {
                value,
                owner: Box::into_raw(Box::new(OwnedReply {
                    bytes,
                    _object: None,
                    host_root: None,
                }))
                .cast(),
            }
        })
    }
}

unsafe fn backend_invoke_inner(
    host: abi::Host,
    op: u32,
    object: u64,
    args: *const abi::Wire,
    count: usize,
) -> abi::Reply {
    unsafe {
        if let Err(error) = initialize(args, count) {
            let bytes = error.into_bytes();
            let wire = abi::Wire::text(abi::ERROR, &bytes);
            return abi::Reply {
                value: wire,
                owner: Box::into_raw(Box::new(OwnedReply {
                    bytes,
                    _object: None,
                    host_root: None,
                }))
                .cast(),
            };
        }
        CURRENT.with(|current| current.borrow_mut().push(host));
        struct CurrentGuard;
        impl Drop for CurrentGuard {
            fn drop(&mut self) {
                CURRENT.with(|current| {
                    current.borrow_mut().pop();
                });
            }
        }
        let _current_guard = CurrentGuard;
        let _active = if op == abi::COLLECT {
            None
        } else {
            Some(Active::enter())
        };
        Python::attach(|py| {
            if op == abi::IMPORT {
                let modules = py.import("sys").and_then(|sys| sys.getattr("modules"));
                if let Ok(modules) = modules
                    && modules.get_item("optive").is_err()
                    && let Ok(module) = PyModule::new(py, "optive")
                    && populate_module(py, &module).is_ok()
                {
                    let _ = modules.set_item("optive", module);
                }
            }
            if op == abi::CALL || op == abi::IMPORT {
                drain_releases();
            }
            if op == abi::COLLECT {
                let count = collect_joint(py).unwrap_or(0);
                return abi::Reply {
                    value: abi::Wire {
                        tag: abi::INT,
                        integer: count as i64,
                        ..abi::Wire::empty()
                    },
                    owner: std::ptr::null_mut(),
                };
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || -> PyResult<Py<PyAny>> {
                    let wires = if count == 0 {
                        &[]
                    } else {
                        std::slice::from_raw_parts(args, count)
                    };
                    let values = wires
                        .iter()
                        .map(|wire| decode(py, host, *wire))
                        .collect::<PyResult<Vec<_>>>()?;
                    let obj = if object == 0 {
                        None
                    } else {
                        Some(Bound::from_borrowed_ptr(
                            py,
                            object as *mut pyo3::ffi::PyObject,
                        ))
                    };
                    match op {
                        abi::CONTEXT_EXIT => {
                            let value = values[1].bind(py);
                            let (ty, value, tb) = if value.is_none() {
                                (py.None(), py.None(), py.None())
                            } else if value.is_instance_of::<pyo3::exceptions::PyBaseException>() {
                                (
                                    value.get_type().into_any().unbind(),
                                    value.clone().unbind(),
                                    value.getattr("__traceback__")?.unbind(),
                                )
                            } else {
                                let name: String = values[0].extract(py)?;
                                let message: String = value.getattr("message")?.extract()?;
                                let error = match name.as_str() {
                                    "AttributeError" => PyAttributeError::new_err(message),
                                    "IndexError" => PyIndexError::new_err(message),
                                    "KeyError" => PyKeyError::new_err(message),
                                    "TypeError" => PyTypeError::new_err(message),
                                    "ValueError" => PyValueError::new_err(message),
                                    _ => OptiveError::new_err(message),
                                };
                                let instance = error.value(py);
                                instance.setattr("optive_value", value)?;
                                instance.setattr("optive_traceback", values[2].bind(py))?;
                                (
                                    instance.get_type().into_any().unbind(),
                                    instance.clone().into_any().unbind(),
                                    py.None(),
                                )
                            };
                            obj.unwrap()
                                .call_method1("__exit__", (ty, value, tb))
                                .map(Bound::unbind)
                        }
                        abi::MAGIC => {
                            let name: String = values[0].extract(py)?;
                            let callable = match obj.unwrap().getattr(name.as_str()) {
                                Ok(callable) => callable,
                                Err(error) if error.is_instance_of::<PyAttributeError>(py) => {
                                    return Ok(py.NotImplemented());
                                }
                                Err(error) => return Err(error),
                            };
                            callable
                                .call1(PyTuple::new(py, values[1..].iter().map(|v| v.bind(py)))?)
                                .map(Bound::unbind)
                        }
                        abi::SLICE_GET | abi::SLICE_SET => {
                            let index = py.import("builtins")?.getattr("slice")?.call1((
                                values[0].bind(py),
                                values[1].bind(py),
                                values[2].bind(py),
                            ))?;
                            if op == abi::SLICE_GET {
                                obj.unwrap().get_item(index).map(Bound::unbind)
                            } else {
                                obj.unwrap().set_item(index, values[3].bind(py))?;
                                Ok(py.None())
                            }
                        }
                        abi::IMPORT => {
                            let paths = py.import("sys")?.getattr("path")?;
                            for index in std::iter::once(1).chain(3..values.len()) {
                                if let Some(path) = values.get(index)
                                    && !paths.contains(path.bind(py))?
                                {
                                    paths.call_method1("insert", (0, path.bind(py)))?;
                                }
                            }
                            py.import("importlib")?
                                .getattr("import_module")?
                                .call1((values[0].bind(py),))
                                .map(Bound::unbind)
                        }
                        abi::GET => obj
                            .unwrap()
                            .getattr(values[0].bind(py).cast::<PyString>()?)
                            .map(Bound::unbind),
                        abi::SET => {
                            obj.unwrap().setattr(
                                values[0].bind(py).cast::<PyString>()?,
                                values[1].bind(py),
                            )?;
                            Ok(py.None())
                        }
                        abi::CALL => {
                            let n: usize = values[0].extract(py)?;
                            if values.len() < n + 1 || !(values.len() - n - 1).is_multiple_of(2) {
                                return Err(PyTypeError::new_err("invalid bridge call"));
                            }
                            let positional =
                                PyTuple::new(py, values[1..n + 1].iter().map(|v| v.bind(py)))?;
                            let kwargs = PyDict::new(py);
                            for pair in values[n + 1..].as_chunks::<2>().0 {
                                kwargs.set_item(pair[0].bind(py), pair[1].bind(py))?;
                            }
                            obj.unwrap()
                                .call(positional, Some(&kwargs))
                                .map(Bound::unbind)
                        }
                        abi::DEL_ATTR => {
                            obj.unwrap()
                                .delattr(values[0].bind(py).cast::<PyString>()?)?;
                            Ok(py.None())
                        }
                        abi::DELETE => {
                            obj.unwrap().del_item(values[0].bind(py))?;
                            Ok(py.None())
                        }
                        abi::INDEX => obj.unwrap().get_item(values[0].bind(py)).map(Bound::unbind),
                        abi::INDEX_SET => {
                            obj.unwrap()
                                .set_item(values[0].bind(py), values[1].bind(py))?;
                            Ok(py.None())
                        }
                        abi::ITER => obj.unwrap().try_iter().map(|v| v.into_any().unbind()),
                        abi::NEXT => py
                            .import("builtins")?
                            .getattr("next")?
                            .call1((obj.unwrap(),))
                            .map(Bound::unbind),
                        abi::LENGTH => {
                            Ok(obj.unwrap().len()?.into_pyobject(py)?.into_any().unbind())
                        }
                        abi::TRUTH => Ok(obj
                            .unwrap()
                            .is_truthy()?
                            .into_pyobject(py)?
                            .to_owned()
                            .into_any()
                            .unbind()),
                        abi::REPR => obj.unwrap().repr().map(|v| v.into_any().unbind()),
                        abi::STR => obj.unwrap().str().map(|v| v.into_any().unbind()),
                        _ => Err(PyRuntimeError::new_err(
                            "unsupported Python bridge operation",
                        )),
                    }
                },
            ))
            .unwrap_or_else(|_| Err(PyRuntimeError::new_err("Python bridge panicked")));
            let (mut wire, bytes, object) = match result {
                Ok(value) if op == abi::MAGIC && value.bind(py).is(py.NotImplemented()) => (
                    abi::Wire {
                        tag: abi::NOT_IMPLEMENTED,
                        ..abi::Wire::empty()
                    },
                    Vec::new(),
                    None,
                ),
                Ok(value) => match encode(py, host, value.bind(py)) {
                    Ok(encoded) => encoded,
                    Err(error) => error_reply(py, host, error),
                },
                Err(error) => error_reply(py, host, error),
            };
            let host_root =
                if wire.tag == abi::HOST || (wire.tag == abi::ERROR && wire.integer == 2) {
                    (host.retain)(host.context, wire.handle);
                    Some((host, wire.handle))
                } else {
                    None
                };
            let owned = Box::new(OwnedReply {
                bytes,
                _object: object,
                host_root,
            });
            wire.data = owned.bytes.as_ptr();
            wire.len = owned.bytes.len();
            abi::Reply {
                value: wire,
                owner: Box::into_raw(owned).cast(),
            }
        })
    }
}
fn error_reply(
    py: Python<'_>,
    host: abi::Host,
    error: PyErr,
) -> (abi::Wire, Vec<u8>, Option<Py<PyAny>>) {
    if error.is_instance_of::<PyStopIteration>(py) {
        return (
            abi::Wire {
                tag: abi::STOP,
                ..abi::Wire::empty()
            },
            vec![],
            None,
        );
    }
    let text = py
        .import("traceback")
        .and_then(|m| m.getattr("format_exception"))
        .and_then(|f| f.call1((error.value(py),)))
        .and_then(|lines| lines.extract::<Vec<String>>())
        .map(|lines| lines.join(""))
        .unwrap_or_else(|_| error.to_string());
    let bytes = text.into_bytes();
    let mut wire = abi::Wire::text(abi::ERROR, &bytes);
    {
        if let Ok(value) = error
            .value(py)
            .getattr("optive_value")
            .or_else(|_| error.value(py).getattr("value"))
            && let Ok(object) = value.extract::<PyRef<'_, Object>>()
            && object.host.0.context == host.context
        {
            wire.integer = 2;
            wire.handle = object.id();
            drop(object);
            return (wire, bytes, Some(value.unbind()));
        }
    }
    let value = error.value(py);
    let _ = value.setattr("__traceback__", error.traceback(py));
    wire.integer = 1;
    wire.handle = value.as_ptr() as u64;
    (wire, bytes, Some(value.clone().into_any().unbind()))
}

struct Node {
    object: Py<PyAny>,
    edges: Vec<usize>,
}
struct MixedGraph {
    nodes: HashMap<usize, Node>,
    roots: HashSet<usize>,
    credits: HashMap<usize, isize>,
    owners: HashMap<usize, usize>,
    proxies: HashMap<(usize, u64), usize>,
    hosts: HashMap<usize, HostOwner>,
    external_hosts: HashSet<usize>,
}
impl MixedGraph {
    fn insert(&mut self, object: Py<PyAny>) -> usize {
        let id = object.as_ptr() as usize;
        self.nodes.entry(id).or_insert(Node {
            object,
            edges: Vec::new(),
        });
        id
    }
    fn build(py: Python<'_>) -> PyResult<Self> {
        let mut graph = Self {
            nodes: HashMap::new(),
            roots: HashSet::new(),
            credits: HashMap::new(),
            owners: HashMap::new(),
            proxies: HashMap::new(),
            hosts: HashMap::new(),
            external_hosts: HashSet::new(),
        };
        let weak: Vec<_> = PROXIES
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .values()
            .map(|v| v.clone_ref(py))
            .collect();
        for weak in weak {
            let object = weak.bind(py).call0()?;
            if object.is_none() {
                continue;
            }
            let proxy = object.extract::<PyRef<'_, Object>>()?;
            let host = proxy.host.0;
            let handle = proxy.id();
            if handle == 0 {
                continue;
            }
            graph
                .hosts
                .entry(host.context as usize)
                .or_insert_with(|| HostOwner::new(host));
            graph
                .proxies
                .insert((host.context as usize, handle), object.as_ptr() as usize);
            drop(proxy);
            graph.insert(object.unbind());
        }
        let engines: Vec<_> = ENGINES
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .values()
            .map(|v| v.clone_ref(py))
            .collect();
        for weak in engines {
            let object = weak.bind(py).call0()?;
            if object.is_none() {
                continue;
            }
            let engine = object.extract::<PyRef<'_, Engine>>()?;
            let host = engine.host.0;
            graph
                .hosts
                .entry(host.context as usize)
                .or_insert_with(|| HostOwner::new(host));
            graph
                .owners
                .insert(object.as_ptr() as usize, host.context as usize);
            drop(engine);
            graph.insert(object.unbind());
        }
        let hosts: Vec<_> = graph.hosts.values().map(|h| h.0).collect();
        for host in hosts {
            let reply = unsafe { (host.invoke)(host, abi::GRAPH, 0, std::ptr::null(), 0) };
            let snapshot = unsafe {
                std::str::from_utf8(reply.value.bytes())
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
            };
            unsafe {
                (host.free_reply)(reply);
            }
            let Some(snapshot) = snapshot else {
                return Err(PyRuntimeError::new_err(
                    "cannot inspect Optive bridge roots",
                ));
            };
            if snapshot["external"] == true {
                graph.external_hosts.insert(host.context as usize);
            }
            if let Some(objects) = snapshot["objects"].as_array() {
                for object in objects {
                    if let Some(id) = object.as_u64() {
                        let id = id as usize;
                        *graph.credits.entry(id).or_default() += 1;
                        graph.insert(
                            unsafe { Bound::from_borrowed_ptr(py, id as *mut pyo3::ffi::PyObject) }
                                .unbind(),
                        );
                    }
                }
            }
            if let Some(roots) = snapshot["roots"].as_array() {
                let targets: Vec<_> = roots
                    .iter()
                    .filter_map(|root| root.as_u64())
                    .map(|id| id as usize)
                    .collect();
                if snapshot["external"] == true {
                    graph.roots.extend(targets);
                } else {
                    let proxies: Vec<_> = graph
                        .proxies
                        .iter()
                        .filter(|((context, _), _)| *context == host.context as usize)
                        .map(|(_, id)| *id)
                        .collect();
                    let engines: Vec<_> = graph
                        .owners
                        .iter()
                        .filter(|(_, context)| **context == host.context as usize)
                        .map(|(id, _)| *id)
                        .collect();
                    for id in proxies.into_iter().chain(engines) {
                        graph
                            .nodes
                            .get_mut(&id)
                            .unwrap()
                            .edges
                            .extend(targets.iter().copied());
                    }
                }
            }
            if let Some(handles) = snapshot["handles"].as_array() {
                for edge in handles {
                    let Some(id) = edge[0].as_u64() else {
                        continue;
                    };
                    let targets: Vec<_> = edge[1]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|v| v.as_u64())
                        .map(|id| id as usize)
                        .collect();
                    if let Some(proxy) = graph.proxies.get(&(host.context as usize, id)).copied() {
                        graph.nodes.get_mut(&proxy).unwrap().edges.extend(targets);
                    } else {
                        graph.roots.extend(targets);
                    }
                }
            }
        }
        let gc = py.import("gc")?;
        let mut scanned = HashSet::new();
        loop {
            let todo: Vec<_> = graph
                .nodes
                .keys()
                .copied()
                .filter(|id| !scanned.contains(id))
                .collect();
            if todo.is_empty() {
                break;
            }
            if graph.nodes.len() > 100_000 {
                return Err(PyRuntimeError::new_err(
                    "bridge graph exceeds conservative collection limit",
                ));
            }
            for id in todo {
                scanned.insert(id);
                if graph.roots.contains(&id) {
                    continue;
                }
                let referents =
                    gc.call_method1("get_referents", (graph.nodes[&id].object.bind(py),))?;
                let mut edges = Vec::new();
                for child in referents.try_iter()? {
                    edges.push(graph.insert(child?.unbind()));
                }
                graph.nodes.get_mut(&id).unwrap().edges.extend(edges);
            }
        }
        // Native projection edges convey reachability, but only actual Python
        // container references count against Py_REFCNT. Account those separately.
        let mut incoming: HashMap<usize, isize> = HashMap::new();
        for (id, node) in &graph.nodes {
            if graph.roots.contains(id) {
                continue;
            }
            let refs = gc.call_method1("get_referents", (node.object.bind(py),))?;
            for child in refs.try_iter()? {
                *incoming.entry(child?.as_ptr() as usize).or_default() += 1;
            }
        }
        for (id, node) in &graph.nodes {
            let refs = unsafe { pyo3::ffi::Py_REFCNT(node.object.as_ptr()) };
            let known = 1
                + graph.credits.get(id).copied().unwrap_or(0)
                + incoming.get(id).copied().unwrap_or(0);
            if refs > known {
                graph.roots.insert(*id);
            }
        }
        Ok(graph)
    }
    fn live(&self) -> HashSet<usize> {
        let mut live = HashSet::new();
        let mut todo: Vec<_> = self.roots.iter().copied().collect();
        while let Some(id) = todo.pop() {
            if !live.insert(id) {
                continue;
            }
            if let Some(node) = self.nodes.get(&id) {
                todo.extend(node.edges.iter().copied());
            }
        }
        live
    }
}

fn collect_joint(py: Python<'_>) -> PyResult<usize> {
    static COLLECTING: AtomicBool = AtomicBool::new(false);
    if ACTIVE.load(Ordering::Acquire) != 0 || COLLECTING.swap(true, Ordering::AcqRel) {
        return Ok(0);
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            COLLECTING.store(false, Ordering::Release);
        }
    }
    let _guard = Guard;
    drain_releases();
    let first = MixedGraph::build(py)?;
    let live = first.live();
    if ACTIVE.load(Ordering::Acquire) != 0 {
        return Ok(0);
    }
    // Finalize before breaking any edges, then rebuild to respect resurrection.
    for (id, node) in &first.nodes {
        if !live.contains(id) {
            call_finalizer(py, &node.object);
        }
    }
    drop(first);
    let graph = MixedGraph::build(py)?;
    let live = graph.live();
    if ACTIVE.load(Ordering::Acquire) != 0 {
        return Ok(0);
    }
    let mut cleared = 0;
    for proxy_id in graph.proxies.values() {
        if !live.contains(proxy_id)
            && let Ok(proxy) = graph.nodes[proxy_id]
                .object
                .bind(py)
                .extract::<PyRef<'_, Object>>()
        {
            proxy.clear();
            cleared += 1;
        }
    }
    // An Engine can itself be part of a native-globals -> Python -> Engine
    // cycle without any exported Object proxy. Close an unreachable context
    // only when no live view/proxy or external Optive VM owns that context.
    let mut contexts = HashSet::new();
    for (id, context) in &graph.owners {
        if live.contains(id) || graph.external_hosts.contains(context) {
            continue;
        }
        let has_live_owner = graph
            .owners
            .iter()
            .any(|(id, ctx)| ctx == context && live.contains(id))
            || graph
                .proxies
                .iter()
                .any(|((ctx, _), id)| ctx == context && live.contains(id));
        if !has_live_owner {
            contexts.insert(*context);
        }
    }
    for context in contexts {
        let host = graph.hosts[&context].0;
        py.detach(move || unsafe {
            let reply = (host.invoke)(host, abi::CLOSE, 0, std::ptr::null(), 0);
            (host.free_reply)(reply);
        });
        cleared += 1;
    }
    PROXIES
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .retain(|_, weak| weak.bind(py).call0().is_ok_and(|v| !v.is_none()));
    ENGINES
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .retain(|_, weak| weak.bind(py).call0().is_ok_and(|v| !v.is_none()));
    Ok(cleared)
}

#[pyfunction]
fn current_engine(py: Python<'_>) -> PyResult<Py<Engine>> {
    let host = CURRENT
        .with(|current| current.borrow().last().copied())
        .ok_or_else(|| {
            PyRuntimeError::new_err("no active Optive call; create optive.Engine() explicitly")
        })?;
    let engine = Py::new(
        py,
        Engine {
            host: HostOwner::new(host),
        },
    )?;
    register_engine(py, engine.bind(py).as_any())?;
    Ok(engine)
}

#[pyfunction]
fn collect(py: Python<'_>) -> PyResult<usize> {
    let count = collect_joint(py)?;
    let hosts: Vec<_> = {
        let graph = MixedGraph::build(py)?;
        graph
            .hosts
            .values()
            .map(|host| HostOwner::new(host.0))
            .collect()
    };
    for owner in hosts {
        let host = owner.0;
        py.detach(move || unsafe {
            let reply = (host.invoke)(host, abi::COLLECT, 0, std::ptr::null(), 0);
            (host.free_reply)(reply);
        });
    }
    drain_releases();
    Ok(count)
}

type FinalizerFn = unsafe extern "C" fn(*mut pyo3::ffi::PyObject);

/// `PyObject_CallFinalizer` 不在 Limited API 中，但 CPython 运行时本体始终导出它。
/// 通过当前进程已加载的 libpython 解析符号；abi3 后端因此无需链接非稳定 ABI。
fn object_finalizer() -> Option<FinalizerFn> {
    static SYMBOL: OnceLock<Option<FinalizerFn>> = OnceLock::new();
    *SYMBOL.get_or_init(|| {
        #[cfg(unix)]
        {
            let library = libloading::os::unix::Library::this();
            let symbol = unsafe { library.get::<FinalizerFn>(b"PyObject_CallFinalizer\0") }.ok()?;
            let function = *symbol;
            std::mem::forget(library);
            Some(function)
        }
        #[cfg(windows)]
        {
            let version = unsafe { std::ffi::CStr::from_ptr(pyo3::ffi::Py_GetVersion()) }
                .to_str()
                .ok()?;
            let mut parts = version.split('.');
            parts.next()?;
            let minor = parts.next()?.parse::<u32>().ok()?;
            let name = format!("python3{minor}.dll");
            let library = libloading::os::windows::Library::open_already_loaded(&name).ok()?;
            let symbol = unsafe { library.get::<FinalizerFn>(b"PyObject_CallFinalizer\0") }.ok()?;
            let function = *symbol;
            std::mem::forget(library);
            Some(function)
        }
        #[cfg(not(any(unix, windows)))]
        {
            None
        }
    })
}

fn call_finalizer(py: Python<'_>, object: &Py<PyAny>) {
    if let Some(finalizer) = object_finalizer() {
        unsafe {
            finalizer(object.as_ptr());
        }
        return;
    }
    // 极少数无导出符号的嵌入环境：退化为 Python 层 `__del__` 调用。
    let bound = object.bind(py);
    if bound.hasattr("__del__").unwrap_or(false) {
        let _ = bound.call_method0("__del__");
    }
}
#[pyfunction]
fn _gc_callback(py: Python<'_>, phase: &str, _info: &Bound<'_, PyAny>) {
    if phase == "stop" {
        let _ = collect_joint(py);
    }
}

fn populate_module(py: Python<'_>, module: &Bound<'_, PyModule>) -> PyResult<()> {
    // 主解释器 ID 恒为 0；避免使用 Limited API 不提供的 PyInterpreterState_Main。
    if unsafe { pyo3::ffi::PyInterpreterState_GetID(pyo3::ffi::PyInterpreterState_Get()) != 0 } {
        return Err(PyRuntimeError::new_err(
            "Optive does not support Python subinterpreters",
        ));
    }
    unsafe {
        optive::runtime::python::register_backend(&API);
    }
    module.add_function(wrap_pyfunction!(current_engine, module)?)?;
    module.add_function(wrap_pyfunction!(collect, module)?)?;
    module.add_function(wrap_pyfunction!(_gc_callback, module)?)?;
    py.import("gc")?
        .getattr("callbacks")?
        .call_method1("append", (module.getattr("_gc_callback")?,))?;
    module.add_class::<Engine>()?;
    module.add_class::<Object>()?;
    module.add("OptiveError", py.get_type::<OptiveError>())?;
    Ok(())
}

#[pymodule]
fn _optive(py: Python<'_>, module: &Bound<'_, PyModule>) -> PyResult<()> {
    populate_module(py, module)
}
