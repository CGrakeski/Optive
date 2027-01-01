//! Runtime-loaded Python interoperability. No state is created until an import.
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};

use optive_python_abi as abi;
use parking_lot::Mutex;

use crate::shared::Shared;
use crate::value::{DictMap, ModuleObject, Num, Value, ValueKey, values_identical};
use crate::vm::Vm;
use crate::{Result, RuntimeError};

struct GcGuard(Arc<crate::gc::SharedGc>);
impl GcGuard {
    fn enter(gc: Arc<crate::gc::SharedGc>) -> Self {
        gc.ffi_enter();
        Self(gc)
    }
}
impl Drop for GcGuard {
    fn drop(&mut self) {
        self.0.ffi_leave();
    }
}

struct Loaded {
    api: &'static abi::Backend,
    _library: libloading::Library,
}
static BACKEND: OnceLock<Loaded> = OnceLock::new();
static PYTHON_EXECUTABLE: OnceLock<String> = OnceLock::new();
static PYTHON_MINOR: OnceLock<u32> = OnceLock::new();
thread_local! { static CALLBACK_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

static PORTS: OnceLock<Mutex<HashMap<usize, Weak<Port>>>> = OnceLock::new();

struct Root {
    value: Value,
    references: usize,
}
pub(crate) struct Port {
    template: Mutex<Vm>,
    roots: Mutex<HashMap<u64, Root>>,
    next: std::sync::atomic::AtomicU64,
    closed: std::sync::atomic::AtomicBool,
    python_hosted: bool,
    objects: Mutex<Vec<Weak<PythonObject>>>,
    collection_roots: Mutex<Option<Vec<Value>>>,
    epoch: parking_lot::RwLock<()>,
    collect_after: std::sync::atomic::AtomicUsize,
}

/// The single-pointer payload does not increase Value or the VM operand slots.
pub struct PythonObject {
    pub handle: u64,
    api: &'static abi::Backend,
    port: Weak<Port>,
}

impl Drop for PythonObject {
    fn drop(&mut self) {
        unsafe { (self.api.release)(self.handle) };
    }
}

impl PythonObject {
    #[cold]
    #[inline(never)]
    pub(crate) fn refresh(&self, vm: &Vm) {
        if let Some(port) = self.port.upgrade() {
            *port.template.lock() = vm.fork_python_context();
        }
    }
    #[cold]
    #[inline(never)]
    pub fn invoke(&self, op: u32, args: &[Value]) -> Result<Value> {
        let port = self
            .port
            .upgrade()
            .ok_or_else(|| RuntimeError::msg("Optive engine is closed"))?;
        invoke(self.api, &port, op, self.handle, args)
    }
    fn call(&self, args: &[Value], kwargs: &DictMap) -> Result<Value> {
        let mut packed = vec![Value::Num(Num::Small(args.len() as i64))];
        packed.extend_from_slice(args);
        for (key, value) in kwargs.iter() {
            let ValueKey::Text(key) = key else {
                return Err(RuntimeError::type_err("keyword must be text"));
            };
            packed.push(Value::Text(key.clone()));
            packed.push(value.clone());
        }
        self.invoke(abi::CALL, &packed)
    }
    #[cold]
    #[inline(never)]
    pub(crate) fn scheduled_call(
        self: &Arc<Self>,
        vm: &mut Vm,
        args: Vec<Value>,
        kwargs: DictMap,
    ) -> Result<Value> {
        check_access(vm)?;
        self.refresh(vm);
        if CALLBACK_DEPTH.with(|depth| depth.get() != 0) {
            return self.call(&args, &kwargs);
        }
        if vm.has_native_wait() {
            return vm
                .resume_blocking::<NativeReply>()?
                .map_or(Ok(Value::None), |reply| reply.decode());
        }
        let mut packed = vec![Value::Num(Num::Small(args.len() as i64))];
        packed.extend(args);
        for (key, value) in kwargs.iter() {
            let ValueKey::Text(key) = key else {
                return Err(RuntimeError::type_err("keyword must be text"));
            };
            packed.push(Value::Text(key.clone()));
            packed.push(value.clone());
        }
        let request = Prepared::new(
            self.api,
            self.port
                .upgrade()
                .ok_or_else(|| RuntimeError::msg("Optive engine is closed"))?,
            self.handle,
            &packed,
        );
        vm.run_blocking(move || Ok(request.run()))?
            .map_or(Ok(Value::None), |reply| reply.decode())
    }
    #[cold]
    #[inline(never)]
    pub fn get(&self, name: &str) -> Result<Value> {
        self.invoke(abi::GET, &[Value::Text(name.into())])
    }
    #[cold]
    #[inline(never)]
    pub(crate) fn context_exit(&self, vm: &Vm, args: &[Value]) -> Result<Value> {
        check_access(vm)?;
        if args.len() != 3 {
            return Err(RuntimeError::type_err("__exit__ expects three arguments"));
        }
        self.refresh(vm);
        let mut args = args.to_vec();
        if let Value::Struct(instance) = &args[1]
            && instance.def.name == "PythonError"
        {
            let original = instance.slots.borrow().get(2).cloned();
            if let Some(value) = original {
                args[1] = value;
            }
        }
        self.invoke(abi::CONTEXT_EXIT, &args)
    }
    pub fn display(&self) -> String {
        match self.invoke(abi::REPR, &[]) {
            Ok(Value::Text(s)) => s,
            _ => "<python object>".into(),
        }
    }
    pub fn same(&self, other: &Self) -> bool {
        self.handle == other.handle
    }
    #[cold]
    #[inline(never)]
    pub fn magic(&self, method: &str, args: Vec<Value>) -> Option<Result<Value>> {
        let direct = match method {
            "__bool__" => Some(abi::TRUTH),
            "__len__" => Some(abi::LENGTH),
            "__str__" => Some(abi::STR),
            _ => None,
        };
        if let Some(op) = direct {
            return Some(self.invoke(op, &args));
        }
        let method = match method {
            "__div__" => "__truediv__",
            "__rdiv__" => "__rtruediv__",
            _ => method,
        };
        let mut packed = vec![Value::Text(method.into())];
        packed.extend(args);
        match self.invoke(abi::MAGIC, &packed) {
            Err(error) if error.kind() == crate::ExceptionKind::UnsupportedOp => None,
            result => Some(result),
        }
    }
}

fn host(port: &Arc<Port>) -> abi::Host {
    abi::Host {
        context: Arc::as_ptr(port).cast(),
        invoke: host_invoke,
        retain: host_retain,
        release: host_release,
        retain_context,
        release_context,
        free_reply: free_host_reply,
    }
}

/// Python-hosted engines use exactly the same boundary as CLI-hosted engines.
pub fn new_host() -> abi::Host {
    let vm = Vm::with_workers(1);
    let port = Arc::new(Port {
        template: Mutex::new(vm),
        roots: Mutex::new(HashMap::new()),
        next: 1.into(),
        closed: false.into(),
        epoch: Default::default(),
        collect_after: 4096.into(),
        python_hosted: true,
        objects: Mutex::new(Vec::new()),
        collection_roots: Mutex::new(None),
    });
    {
        let mut ports = PORTS.get_or_init(Default::default).lock();
        ports.retain(|_, port| port.strong_count() != 0);
        ports.insert(
            Arc::as_ptr(&port.template.lock().gc) as usize,
            Arc::downgrade(&port),
        );
    }
    let result = host(&port);
    let _ = Arc::into_raw(port);
    result
}

/// Register an already-running interpreter supplied by the Python extension.
/// # Safety
/// The table and its library must remain loaded for the process lifetime.
pub unsafe fn register_backend(api: &'static abi::Backend) {
    // Python-hosted engines use REGISTERED rather than loading a second extension.
    let _ = REGISTERED.set(api);
}
static REGISTERED: OnceLock<&'static abi::Backend> = OnceLock::new();

fn port_for(vm: &mut Vm) -> Arc<Port> {
    if let Some(port) = vm.python_runtime() {
        return port;
    }
    let key = Arc::as_ptr(&vm.gc) as usize;
    let mut ports = PORTS.get_or_init(Default::default).lock();
    ports.retain(|_, port| port.strong_count() != 0);
    if let Some(port) = ports.get(&key).and_then(Weak::upgrade) {
        vm.attach_python_runtime(port.clone());
        return port;
    }
    let port = Arc::new(Port {
        template: Mutex::new(vm.fork_python_context()),
        roots: Mutex::new(HashMap::new()),
        next: 1.into(),
        closed: false.into(),
        epoch: Default::default(),
        collect_after: 4096.into(),
        python_hosted: false,
        objects: Mutex::new(Vec::new()),
        collection_roots: Mutex::new(None),
    });
    ports.insert(key, Arc::downgrade(&port));
    vm.attach_python_runtime(port.clone());
    port
}

#[cold]
fn project_settings(base: &Path) -> (PathBuf, Option<toml::Value>) {
    for path in base.ancestors() {
        if let Ok(source) = std::fs::read_to_string(path.join("Optive.toml")) {
            return (path.to_path_buf(), source.parse().ok());
        }
    }
    (base.to_path_buf(), None)
}

#[cold]
fn prepare_python(base: &Path) -> Result<()> {
    let (cwd, manifest) = project_settings(base);
    let configured = manifest
        .as_ref()
        .and_then(|v| v.get("python"))
        .and_then(|v| v.get("executable"))
        .and_then(toml::Value::as_str);
    let venv_relative = if cfg!(windows) {
        "Scripts/python.exe"
    } else {
        "bin/python"
    };
    let project = cwd.join(".venv").join(venv_relative);
    let executable = std::env::var_os("OPTIVE_PYTHON")
        .map(PathBuf::from)
        .or_else(|| {
            configured.map(|path| {
                let path = PathBuf::from(path);
                if path.is_absolute() {
                    path
                } else {
                    cwd.join(path)
                }
            })
        })
        .or_else(|| project.is_file().then_some(project))
        .or_else(|| std::env::var_os("VIRTUAL_ENV").map(|p| PathBuf::from(p).join(venv_relative)))
        .unwrap_or_else(|| PathBuf::from(if cfg!(windows) { "python" } else { "python3" }));
    let probe = "import sys,sysconfig,json,pathlib; libs=[sysconfig.get_config_var('LDLIBRARY'),sysconfig.get_config_var('INSTSONAME'),'Python','python3%d.dll' % sys.version_info.minor]; dirs=[pathlib.Path(sys.base_prefix),pathlib.Path(sysconfig.get_config_var('LIBDIR') or sys.base_prefix),pathlib.Path(sys.base_prefix)/'lib']; print(json.dumps({'implementation':sys.implementation.name,'executable':sys.executable,'minor':sys.version_info.minor,'major':sys.version_info.major,'gil':bool(sysconfig.get_config_var('Py_GIL_DISABLED')),'debug':bool(sysconfig.get_config_var('Py_DEBUG')),'library':str(next((d/lib for d in dirs for lib in libs if lib and (d/lib).is_file()),''))}))";
    let output = std::process::Command::new(&executable)
        .args(["-I", "-c", probe])
        .output()
        .map_err(|e| {
            RuntimeError::io_err(format!("cannot run Python {}: {e}", executable.display()))
        })?;
    if !output.status.success() {
        return Err(RuntimeError::io_err(format!(
            "Python environment probe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    let info: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| RuntimeError::io_err(format!("invalid Python probe response: {e}")))?;
    let minor = info["minor"].as_u64().unwrap_or(0);
    if info["implementation"] != "cpython"
        || info["major"] != 3
        || !(12..=15).contains(&minor)
        || info["gil"] == true
        || info["debug"] == true
    {
        return Err(RuntimeError::io_err(
            "Python bridge supports CPython 3.12–3.15 with the GIL enabled",
        ));
    }
    let library = info["library"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            RuntimeError::io_err(
                "selected Python has no shared libpython; install a shared CPython distribution",
            )
        })?;
    #[cfg(unix)]
    let loaded: std::result::Result<libloading::Library, _> = unsafe {
        libloading::os::unix::Library::open(
            Some(library),
            libloading::os::unix::RTLD_NOW | libloading::os::unix::RTLD_GLOBAL,
        )
        .map(Into::into)
    };
    #[cfg(windows)]
    let loaded: std::result::Result<libloading::Library, _> =
        unsafe { libloading::os::windows::Library::load_with_flags(library, 0x100 | 0x1000) }
            .map(Into::into);
    #[cfg(not(any(unix, windows)))]
    let loaded = unsafe { libloading::Library::new(library) };
    let loaded = loaded.map_err(|e| RuntimeError::io_err(format!("cannot load {library}: {e}")))?;
    #[cfg(windows)]
    {
        // abi3 后端在 Windows 上链接稳定 ABI 转发库 python3.dll。必须先从
        // 已选解释器目录加载它，避免 Windows 在 PATH 中误用其它 Python 版本。
        let forwarder = Path::new(library).with_file_name("python3.dll");
        let forwarder_library = unsafe {
            libloading::os::windows::Library::load_with_flags(&forwarder, 0x100 | 0x1000)
        }
        .map_err(|e| {
            RuntimeError::io_err(format!(
                "cannot load Python stable ABI library {}: {e}",
                forwarder.display()
            ))
        })?;
        std::mem::forget(forwarder_library);
    }
    std::mem::forget(loaded); // CPython extension objects can outlive every engine.
    let _ = PYTHON_MINOR.set(minor as u32);
    let _ = PYTHON_EXECUTABLE.set(info["executable"].as_str().unwrap_or_default().into());
    Ok(())
}

#[cold]
fn load_backend() -> Result<&'static abi::Backend> {
    load_backend_at(&std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

#[cold]
fn load_backend_at(base: &Path) -> Result<&'static abi::Backend> {
    if let Some(api) = REGISTERED.get() {
        return Ok(api);
    }
    if let Some(loaded) = BACKEND.get() {
        return Ok(loaded.api);
    }
    // Serialize discovery and DLL loading; only this cold path pays for the lock.
    static LOAD: Mutex<()> = Mutex::new(());
    let _load = LOAD.lock();
    if let Some(loaded) = BACKEND.get() {
        return Ok(loaded.api);
    }
    prepare_python(base)?;
    let filename = if cfg!(windows) {
        "_optive.dll"
    } else if cfg!(target_os = "macos") {
        "lib_optive.dylib"
    } else {
        "lib_optive.so"
    };
    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os("OPTIVE_PYTHON_BACKEND") {
        candidates.push(PathBuf::from(path));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("python").join("abi3").join(filename));
        candidates.push(
            dir.join("python")
                .join(format!("cp3{}", PYTHON_MINOR.get().copied().unwrap_or(13)))
                .join(filename),
        );
        candidates.push(dir.join(filename));
    }
    let path = candidates.into_iter().find(|p| p.is_file()).ok_or_else(|| RuntimeError::io_err(
        "Python backend is not installed; run `python tools/build-python-backend.py --release` or set OPTIVE_PYTHON_BACKEND"))?;
    let library = unsafe { libloading::Library::new(&path) }.map_err(|e| {
        RuntimeError::io_err(format!(
            "cannot load Python backend {}: {e}",
            path.display()
        ))
    })?;
    let api = unsafe {
        let entry = library
            .get::<unsafe extern "C" fn() -> *const abi::Backend>(b"optive_python_backend\0")
            .map_err(|e| RuntimeError::io_err(e.to_string()))?;
        entry()
            .as_ref()
            .ok_or_else(|| RuntimeError::io_err("Python backend returned a null API"))?
    };
    if api.version != abi::ABI_VERSION || api.size != std::mem::size_of::<abi::Backend>() {
        return Err(RuntimeError::io_err(
            "Python backend does not match this Optive build; rebuild it",
        ));
    }
    let selected_minor = PYTHON_MINOR.get().copied().unwrap_or(0);
    if selected_minor < api.min_python_minor || selected_minor > 15 {
        return Err(RuntimeError::io_err(format!(
            "Python backend requires CPython 3.{} or newer (up to 3.15), but the selected interpreter is 3.{}; rebuild with PYO3_PYTHON",
            api.min_python_minor, selected_minor
        )));
    }
    let loaded = Loaded {
        api,
        _library: library,
    };
    if let Err(other) = BACKEND.set(loaded) {
        std::mem::forget(other);
    }
    Ok(BACKEND.get().expect("backend initialized").api)
}

#[cold]
pub fn import(vm: &mut Vm, name: &str) -> Result<Value> {
    vm.caps.check_ffi("Python import")?;
    if vm.caps.fs_restricted() || !vm.caps.network || !vm.caps.env || !vm.caps.process {
        return Err(RuntimeError::io_err(
            "Python requires unrestricted native-code capabilities",
        ));
    }
    if name.is_empty() {
        return Err(RuntimeError::msg("empty Python module name"));
    }
    let base = vm.package_root.as_deref().unwrap_or(&vm.import_base);
    let (root, manifest) = project_settings(base);
    let api = load_backend_at(&root)?;
    let mut args = vec![
        Value::Text(name.into()),
        Value::Text(vm.import_base.to_string_lossy().into()),
        Value::Text(PYTHON_EXECUTABLE.get().cloned().unwrap_or_default()),
        Value::Text(root.to_string_lossy().into()),
    ];
    if let Some(paths) = manifest
        .as_ref()
        .and_then(|value| value.get("python"))
        .and_then(|value| value.get("paths"))
        .and_then(toml::Value::as_array)
    {
        for path in paths.iter().filter_map(toml::Value::as_str) {
            args.push(Value::Text(root.join(path).to_string_lossy().into()));
        }
    }
    let port = port_for(vm);
    invoke(api, &port, abi::IMPORT, 0, &args)
}

pub fn helper_module() -> Value {
    static HELPER: OnceLock<Shared<ModuleObject>> = OnceLock::new();
    Value::Module(
        HELPER
            .get_or_init(|| {
                let mut exports = HashMap::new();
                exports.insert(
                    "from".into(),
                    Value::builtin("from", |vm, args| {
                        let (name, symbol) = match args {
                            [Value::Text(name)] => (name, None),
                            [Value::Text(name), Value::Text(symbol)] if !symbol.is_empty() => {
                                (name, Some(symbol))
                            }
                            _ => {
                                return Err(RuntimeError::type_err(
                                    "Python.from expects (module: text[, symbol: nonempty text])",
                                ));
                            }
                        };
                        let module = import(vm, name)?;
                        match symbol {
                            Some(symbol) => {
                                let Value::Python(module) = module else {
                                    return Err(RuntimeError::type_err(
                                        "Python import did not return a module",
                                    ));
                                };
                                module.invoke(abi::GET, &[Value::Text(symbol.clone())])
                            }
                            None => Ok(module),
                        }
                    }),
                );
                for (name, to_python) in [("to_python", true), ("to_optive", false)] {
                    exports.insert(
                        name.into(),
                        Value::builtin(name, move |vm, args| {
                            let [value] = args else {
                                return Err(RuntimeError::type_err("conversion expects one value"));
                            };
                            check_access(vm)?;
                            let _guard = GcGuard::enter(vm.gc.clone());
                            let builtins = if to_python {
                                Some(import(vm, "builtins")?)
                            } else {
                                None
                            };
                            convert_container(
                                vm,
                                value,
                                to_python,
                                builtins.as_ref(),
                                &mut HashMap::new(),
                            )
                        }),
                    );
                }
                exports.insert(
                    "info".into(),
                    Value::builtin("info", |_vm, args| {
                        if !args.is_empty() {
                            return Err(RuntimeError::type_err("info expects no arguments"));
                        }
                        let mut info = DictMap::new();
                        info.insert(
                            ValueKey::Text("loaded".into()),
                            Value::Bool(backend_loaded()),
                        );
                        info.insert(
                            ValueKey::Text("executable".into()),
                            PYTHON_EXECUTABLE
                                .get()
                                .map_or(Value::None, |path| Value::Text(path.clone())),
                        );
                        Ok(Value::Dict(Shared::new(info)))
                    }),
                );
                Shared::new(ModuleObject {
                    name: "Python".into(),
                    exports,
                    ..Default::default()
                })
            })
            .clone(),
    )
}

pub(crate) fn check_access(vm: &Vm) -> Result<()> {
    vm.caps.check_ffi("Python operation")?;
    if vm.caps.fs_restricted() || !vm.caps.network || !vm.caps.env || !vm.caps.process {
        return Err(RuntimeError::io_err(
            "Python requires unrestricted native-code capabilities",
        ));
    }
    Ok(())
}

fn convert_container(
    vm: &mut Vm,
    value: &Value,
    to_python: bool,
    builtins: Option<&Value>,
    memo: &mut HashMap<usize, Value>,
) -> Result<Value> {
    if to_python {
        let (key, kind) = match value {
            Value::List(items) => (items.as_ptr() as usize, "list"),
            Value::Dict(items) => (items.as_ptr() as usize, "dict"),
            Value::Set(items) => (items.as_ptr() as usize, "set"),
            _ => return Ok(value.clone()),
        };
        if let Some(value) = memo.get(&key) {
            return Ok(value.clone());
        }
        let Some(Value::Python(builtins)) = builtins else {
            return Err(RuntimeError::msg("missing Python builtins"));
        };
        let Value::Python(constructor) = builtins.get(kind)? else {
            return Err(RuntimeError::type_err("Python constructor is not callable"));
        };
        let out = constructor.call(&[], &DictMap::new())?;
        memo.insert(key, out.clone());
        let Value::Python(object) = &out else {
            return Err(RuntimeError::type_err(
                "Python container constructor returned a scalar",
            ));
        };
        match value {
            Value::List(items) => {
                let items = items.borrow().clone();
                let Value::Python(append) = object.get("append")? else {
                    unreachable!()
                };
                for item in items {
                    append.call(
                        &[convert_container(
                            vm,
                            &item,
                            true,
                            Some(&Value::Python(builtins.clone())),
                            memo,
                        )?],
                        &DictMap::new(),
                    )?;
                }
            }
            Value::Dict(items) => {
                let items: Vec<_> = items
                    .borrow()
                    .iter()
                    .map(|(key, value)| (crate::value::value_key_to_value(key), value.clone()))
                    .collect();
                for (key, value) in items {
                    object.invoke(
                        abi::INDEX_SET,
                        &[
                            key,
                            convert_container(
                                vm,
                                &value,
                                true,
                                Some(&Value::Python(builtins.clone())),
                                memo,
                            )?,
                        ],
                    )?;
                }
            }
            Value::Set(items) => {
                let items: Vec<_> = items
                    .borrow()
                    .iter()
                    .map(crate::value::value_key_to_value)
                    .collect();
                let Value::Python(add) = object.get("add")? else {
                    unreachable!()
                };
                for item in items {
                    add.call(&[item], &DictMap::new())?;
                }
            }
            _ => unreachable!(),
        }
        return Ok(out);
    }
    let Value::Python(object) = value else {
        return Ok(value.clone());
    };
    let key = object.handle as usize;
    if let Some(value) = memo.get(&key) {
        return Ok(value.clone());
    }
    let Value::Python(class) = object.get("__class__")? else {
        return Ok(value.clone());
    };
    let module = class.get("__module__")?;
    if !matches!(module, Value::Text(ref name) if name == "builtins") {
        return Ok(value.clone());
    }
    let Value::Text(kind) = class.get("__name__")? else {
        return Ok(value.clone());
    };
    if !matches!(kind.as_str(), "list" | "dict" | "set") {
        return Ok(value.clone());
    }
    // Compare actual type identity; __name__/__module__ can be overridden.
    let Value::Python(builtins) = import(vm, "builtins")? else {
        unreachable!()
    };
    if !matches!(builtins.get(&kind)?, Value::Python(expected) if class.same(&expected)) {
        return Ok(value.clone());
    }
    let out = match kind.as_str() {
        "list" => Value::List(Shared::new(Vec::new())),
        "dict" => Value::Dict(Shared::new(DictMap::new())),
        "set" => Value::Set(Shared::new(crate::value::SetMap::new())),
        _ => return Ok(value.clone()),
    };
    vm.track_value(&out);
    memo.insert(key, out.clone());
    let Value::Python(iterator) = object.invoke(abi::ITER, &[])? else {
        return Err(RuntimeError::type_err("invalid Python iterator"));
    };
    loop {
        let item = match iterator.invoke(abi::NEXT, &[]) {
            Ok(item) => item,
            Err(error) if error.kind() == crate::ExceptionKind::StopIteration => break,
            Err(error) => return Err(error),
        };
        match &out {
            Value::List(items) => items
                .borrow_mut()
                .push(convert_container(vm, &item, false, None, memo)?),
            Value::Dict(items) => {
                let content = object.invoke(abi::INDEX, std::slice::from_ref(&item))?;
                let content = convert_container(vm, &content, false, None, memo)?;
                items
                    .borrow_mut()
                    .insert(ValueKey::from_value(&item)?, content);
            }
            Value::Set(items) => {
                items.borrow_mut().insert(ValueKey::from_value(&item)?);
            }
            _ => unreachable!(),
        }
    }
    Ok(out)
}

fn root(port: &Port, value: &Value) -> u64 {
    let mut roots = port.roots.lock();
    if let Some((id, entry)) = roots
        .iter_mut()
        .find(|(_, root)| values_identical(&root.value, value))
    {
        entry.references += 1;
        return *id;
    }
    let id = port.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    roots.insert(
        id,
        Root {
            value: value.clone(),
            references: 1,
        },
    );
    id
}
unsafe extern "C" fn host_retain(context: *const c_void, id: u64) {
    unsafe {
        if let Some(root) = (*(context as *const Port)).roots.lock().get_mut(&id) {
            root.references += 1;
        }
    }
}
unsafe extern "C" fn host_release(context: *const c_void, id: u64) {
    unsafe {
        let port = &*(context as *const Port);
        let removed = {
            let mut roots = port.roots.lock();
            if let Some(root) = roots.get_mut(&id) {
                root.references -= 1;
                if root.references == 0 {
                    roots.remove(&id)
                } else {
                    None
                }
            } else {
                None
            }
        };
        drop(removed); // May release Python references; never do this under the registry lock.
    }
}
unsafe extern "C" fn retain_context(context: *const c_void) {
    unsafe {
        Arc::increment_strong_count(context as *const Port);
    }
}
unsafe extern "C" fn release_context(context: *const c_void) {
    unsafe {
        Arc::decrement_strong_count(context as *const Port);
    }
}

struct HostReply {
    bytes: Vec<u8>,
    port: Option<Arc<Port>>,
    root: Option<u64>,
    python: Option<u64>,
}
unsafe extern "C" fn free_host_reply(reply: abi::Reply) {
    unsafe {
        if !reply.owner.is_null() {
            let owned = Box::from_raw(reply.owner as *mut HostReply);
            if let Some(id) = owned.python
                && let Ok(api) = load_backend()
            {
                (api.release)(id);
            }
            if let (Some(port), Some(id)) = (&owned.port, owned.root) {
                host_release(Arc::as_ptr(port).cast(), id);
            }
        }
    }
}

fn encode(port: &Arc<Port>, value: &Value) -> (abi::Wire, Vec<u8>) {
    let mut wire = abi::Wire::empty();
    let mut bytes = Vec::new();
    match value {
        Value::None => {}
        Value::Bool(b) => {
            wire.tag = abi::BOOL;
            wire.integer = i64::from(*b);
        }
        Value::Num(Num::Small(n)) => {
            wire.tag = abi::INT;
            wire.integer = *n;
        }
        Value::Num(Num::Int(n)) => {
            wire.tag = abi::BIGINT;
            bytes = n.to_string().into_bytes();
        }
        Value::Num(Num::Rat(n)) => {
            wire.tag = abi::RATIONAL;
            bytes = n.to_string().into_bytes();
        }
        Value::Sized(n) => {
            if let Some(n) = n.to_i64() {
                wire.tag = abi::INT;
                wire.integer = n;
            } else if matches!(
                n,
                crate::sized::SizedNum::F32(_) | crate::sized::SizedNum::F64(_)
            ) {
                wire.tag = abi::FLOAT;
                wire.real = n.to_f64();
            } else {
                wire.tag = abi::BIGINT;
                bytes = n.print_string().into_bytes();
            }
        }
        Value::Text(s) => {
            wire.tag = abi::TEXT;
            bytes = s.as_bytes().to_vec();
        }
        Value::Bytes(b) => {
            wire.tag = abi::BYTES;
            bytes = b.as_ref().clone();
        }
        Value::Python(object) => {
            wire.tag = abi::PYTHON;
            wire.handle = object.handle;
        }
        _ => {
            wire.tag = abi::HOST;
            wire.handle = root(port, value);
            wire.status = u32::from(matches!(value, Value::List(_) | Value::Tuple(_)));
        }
    }
    wire.data = bytes.as_ptr();
    wire.len = bytes.len();
    (wire, bytes)
}

unsafe fn decode(api: &'static abi::Backend, port: &Arc<Port>, wire: abi::Wire) -> Result<Value> {
    unsafe {
        let text = || String::from_utf8_lossy(wire.bytes()).into_owned();
        Ok(match wire.tag {
            abi::NONE => Value::None,
            abi::BOOL => Value::Bool(wire.integer != 0),
            abi::INT => Value::Num(Num::Small(wire.integer)),
            abi::FLOAT => Value::Sized(crate::sized::SizedNum::F64(wire.real)),
            abi::TEXT => Value::Text(text()),
            abi::BYTES => Value::Bytes(Arc::new(wire.bytes().to_vec())),
            abi::BIGINT | abi::RATIONAL => Value::Num(Num::from_literal(&text())?),
            abi::HOST => port
                .roots
                .lock()
                .get(&wire.handle)
                .ok_or_else(|| RuntimeError::msg("expired Optive handle"))?
                .value
                .clone(),
            abi::PYTHON => {
                (api.retain)(wire.handle);
                let object = Arc::new(PythonObject {
                    handle: wire.handle,
                    api,
                    port: Arc::downgrade(port),
                });
                let mut objects = port.objects.lock();
                // Foreign-only scalar loops need not allocate any Python GC-tracked
                // objects. Amortize weak-entry cleanup here as well as at GC batches.
                if objects.len() >= 4096 && objects.len() == objects.capacity() {
                    objects.retain(|entry| entry.strong_count() != 0);
                    if objects.capacity() - objects.len() < 4096 {
                        objects.reserve(4096);
                    }
                }
                objects.push(Arc::downgrade(&object));
                Value::Python(object)
            }
            abi::ERROR => {
                if wire.handle != 0 && wire.integer == 1 {
                    let exception = decode(
                        api,
                        port,
                        abi::Wire {
                            tag: abi::PYTHON,
                            handle: wire.handle,
                            ..abi::Wire::empty()
                        },
                    )?;
                    return Err(RuntimeError::foreign(
                        crate::ExceptionKind::PythonError,
                        text(),
                        exception,
                    ));
                }
                if wire.handle != 0 && wire.integer == 2 {
                    let exception = decode(
                        api,
                        port,
                        abi::Wire {
                            tag: abi::HOST,
                            handle: wire.handle,
                            ..abi::Wire::empty()
                        },
                    )?;
                    let kind = crate::exceptions::kind_of_value(&exception)
                        .unwrap_or(crate::ExceptionKind::Runtime);
                    return Err(RuntimeError::foreign(kind, text(), exception));
                }
                return Err(RuntimeError::typed(
                    crate::ExceptionKind::PythonError,
                    text(),
                ));
            }
            abi::STOP => return Err(RuntimeError::stop_iteration("Python iterator exhausted")),
            abi::NOT_IMPLEMENTED => {
                return Err(RuntimeError::unsupported(
                    "Python protocol returned NotImplemented",
                ));
            }
            _ => return Err(RuntimeError::msg("invalid Python bridge value tag")),
        })
    }
}

// Only ABI data and owned native references enter the I/O executor. VM Values
// remain pinned in the host registry, and are decoded on the requesting worker.
struct Prepared {
    api: &'static abi::Backend,
    port: Arc<Port>,
    object: u64,
    encoded: Vec<(abi::Wire, Vec<u8>)>,
}
// Wire pointers refer to separately owned byte buffers, not the executing thread.
unsafe impl Send for Prepared {}
impl Prepared {
    fn new(api: &'static abi::Backend, port: Arc<Port>, object: u64, args: &[Value]) -> Self {
        let encoded: Vec<_> = args.iter().map(|value| encode(&port, value)).collect();
        unsafe {
            (api.retain)(object);
            for (wire, _) in &encoded {
                if wire.tag == abi::PYTHON {
                    (api.retain)(wire.handle);
                }
            }
        }
        Self {
            api,
            port,
            object,
            encoded,
        }
    }
    fn run(self) -> NativeReply {
        let gc = self.port.template.lock().gc.clone();
        gc.ffi_enter();
        struct Guard(Arc<crate::gc::SharedGc>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.ffi_leave();
            }
        }
        let _guard = Guard(gc);
        let wires: Vec<_> = self.encoded.iter().map(|(wire, _)| *wire).collect();
        let reply = unsafe {
            (self.api.invoke)(
                host(&self.port),
                abi::CALL,
                self.object,
                wires.as_ptr(),
                wires.len(),
            )
        };
        NativeReply {
            api: self.api,
            port: self.port.clone(),
            reply,
        }
    }
}
impl Drop for Prepared {
    fn drop(&mut self) {
        unsafe {
            (self.api.release)(self.object);
            for (wire, _) in &self.encoded {
                if wire.tag == abi::PYTHON {
                    (self.api.release)(wire.handle);
                }
                if wire.tag == abi::HOST {
                    host_release(Arc::as_ptr(&self.port).cast(), wire.handle);
                }
            }
        }
    }
}
struct NativeReply {
    api: &'static abi::Backend,
    port: Arc<Port>,
    reply: abi::Reply,
}
impl NativeReply {
    fn decode(&self) -> Result<Value> {
        unsafe { decode(self.api, &self.port, self.reply.value) }
    }
}
impl Drop for NativeReply {
    fn drop(&mut self) {
        unsafe {
            (self.api.free_reply)(self.reply);
        }
    }
}

fn invoke(
    api: &'static abi::Backend,
    port: &Arc<Port>,
    op: u32,
    object: u64,
    args: &[Value],
) -> Result<Value> {
    use std::sync::atomic::Ordering;
    if port.closed.load(Ordering::Acquire) {
        return Err(RuntimeError::msg("Optive engine is closed"));
    }
    let _guard = GcGuard::enter(port.template.lock().gc.clone());
    let encoded: Vec<_> = args.iter().map(|value| encode(port, value)).collect();
    let wires: Vec<_> = encoded.iter().map(|(wire, _)| *wire).collect();
    let reply = unsafe { (api.invoke)(host(port), op, object, wires.as_ptr(), wires.len()) };
    let result = unsafe { decode(api, port, reply.value) };
    unsafe {
        (api.free_reply)(reply);
    }
    for wire in wires {
        if wire.tag == abi::HOST {
            unsafe {
                host_release(Arc::as_ptr(port).cast(), wire.handle);
            }
        }
    }
    result
}

unsafe extern "C" fn host_invoke(
    host: abi::Host,
    op: u32,
    object: u64,
    args: *const abi::Wire,
    count: usize,
) -> abi::Reply {
    unsafe {
        Arc::increment_strong_count(host.context as *const Port);
        let port = Arc::from_raw(host.context as *const Port);
        CALLBACK_DEPTH.with(|depth| depth.set(depth.get() + 1));
        struct CallbackGuard;
        impl Drop for CallbackGuard {
            fn drop(&mut self) {
                CALLBACK_DEPTH.with(|depth| depth.set(depth.get() - 1));
            }
        }
        let _callback_guard = CallbackGuard;
        // A bridge-hosted heap can be swept only between boundary calls. Graph
        // inspection is reentrant while the collector owns the exclusive epoch.
        if op == abi::COLLECT {
            let count = collect_idle(&port, true);
            return abi::Reply {
                value: abi::Wire {
                    tag: abi::INT,
                    integer: count as i64,
                    ..abi::Wire::empty()
                },
                owner: std::ptr::null_mut(),
            };
        }
        let epoch = (op != abi::GRAPH && op != abi::CLOSE).then(|| port.epoch.read());
        let gc = port.template.lock().gc.clone();
        struct NativeGuard(Arc<crate::gc::SharedGc>, bool);
        impl Drop for NativeGuard {
            fn drop(&mut self) {
                if self.1 {
                    self.0.ffi_leave();
                }
            }
        }
        if op != abi::GRAPH {
            gc.ffi_enter();
        }
        let _native_guard = NativeGuard(gc, op != abi::GRAPH);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Value> {
            use std::sync::atomic::Ordering;
            if op == abi::GRAPH {
                return Ok(Value::Text(graph(&port)));
            }
            if op == abi::CLOSE {
                // Waiting here can deadlock when a Python callback starts another
                // thread, closes this engine there and joins that thread. Exclusive
                // admission makes close deterministic across threads and prevents
                // new calls from racing with teardown.
                let Some(_epoch) = port.epoch.try_write() else {
                    return Err(RuntimeError::msg(
                        "cannot close an engine while calls are active",
                    ));
                };
                port.closed.store(true, Ordering::Release);
                let roots = std::mem::take(&mut *port.roots.lock());
                drop(roots);
                port.template.lock().clear_python_context();
                return Ok(Value::None);
            }
            if port.closed.load(Ordering::Acquire) {
                return Err(RuntimeError::msg("Optive engine is closed"));
            }
            let api = load_backend()?;
            let wires = if count == 0 {
                &[]
            } else {
                std::slice::from_raw_parts(args, count)
            };
            let args = wires
                .iter()
                .map(|wire| decode(api, &port, *wire))
                .collect::<Result<Vec<_>>>()?;
            // Copy only while holding the template lock. Never hold it while executing code.
            let mut vm = port.template.lock().fork_python_context();
            let value = if object == 0 {
                Value::None
            } else {
                port.roots
                    .lock()
                    .get(&object)
                    .ok_or_else(|| RuntimeError::msg("expired Optive object"))?
                    .value
                    .clone()
            };
            let result = vm.python_host_operation(op, value, args).map_err(|error| {
                if error.foreign_value().is_some() {
                    return error;
                }
                let Some(exception) = vm.active_exception.as_ref() else {
                    return error;
                };
                let original = if crate::exceptions::kind_of_value(exception)
                    == Some(crate::ExceptionKind::PythonError)
                {
                    if let Value::Struct(instance) = exception {
                        instance
                            .slots
                            .borrow()
                            .get(2)
                            .cloned()
                            .unwrap_or_else(|| exception.clone())
                    } else {
                        exception.clone()
                    }
                } else {
                    exception.clone()
                };
                RuntimeError::foreign(error.kind(), error.message(), original)
            });
            if op == abi::LOAD {
                port.template.lock().module_cache = vm.module_cache.clone();
            }
            result
        }))
        .unwrap_or_else(|_| Err(RuntimeError::msg("Optive bridge panicked")));
        let (mut wire, bytes) = match result {
            Ok(value) => {
                let encoded = encode(&port, &value);
                if encoded.0.tag == abi::PYTHON
                    && let Ok(api) = load_backend()
                {
                    (api.retain)(encoded.0.handle);
                }
                encoded
            }
            Err(error)
                if op == abi::MAGIC && error.kind() == crate::ExceptionKind::UnsupportedOp =>
            {
                (
                    abi::Wire {
                        tag: abi::NOT_IMPLEMENTED,
                        ..abi::Wire::empty()
                    },
                    vec![],
                )
            }
            Err(error) if error.kind() == crate::ExceptionKind::StopIteration => (
                abi::Wire {
                    tag: abi::STOP,
                    ..abi::Wire::empty()
                },
                vec![],
            ),
            Err(error) => {
                let text = error.to_string().into_bytes();
                let mut wire = abi::Wire::text(abi::ERROR, &text);
                wire.status = match error.kind() {
                    crate::ExceptionKind::AttributeError => 1,
                    crate::ExceptionKind::IndexError => 2,
                    crate::ExceptionKind::KeyError => 3,
                    crate::ExceptionKind::TypeError | crate::ExceptionKind::UnsupportedOp => 4,
                    crate::ExceptionKind::ValueError => 5,
                    _ => 0,
                };
                let promoted = if error.foreign_value().is_none() {
                    crate::exceptions::make_exception_kind(
                        &port.template.lock(),
                        error.kind(),
                        error.message(),
                    )
                    .ok()
                } else {
                    None
                };
                if let Some(value) = error.foreign_value().or(promoted.as_ref()) {
                    match value {
                        Value::Python(object) => {
                            wire.integer = 1;
                            wire.handle = object.handle;
                            (object.api.retain)(object.handle);
                        }
                        _ => {
                            wire.integer = 2;
                            wire.handle = root(&port, value);
                        }
                    }
                }
                if error.foreign_value().is_none()
                    && port.closed.load(std::sync::atomic::Ordering::Acquire)
                {
                    wire.integer = 3;
                }
                (wire, text)
            }
        };
        let owned = Box::new(HostReply {
            bytes,
            root: (wire.tag == abi::HOST
                || (wire.tag == abi::ERROR && (wire.integer == 2 || wire.integer == 3)))
                .then_some(wire.handle)
                .filter(|id| *id != 0),
            python: (wire.tag == abi::PYTHON || (wire.tag == abi::ERROR && wire.integer == 1))
                .then_some(wire.handle),
            port: Some(port.clone()),
        });
        drop(_native_guard);
        drop(epoch);
        if op != abi::GRAPH {
            collect_idle(&port, false);
        }
        wire.data = owned.bytes.as_ptr();
        wire.len = owned.bytes.len();
        abi::Reply {
            value: wire,
            owner: Box::into_raw(owned).cast(),
        }
    }
}

thread_local! { static SKIP_ROOTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

pub(crate) fn roots(gc: &Arc<crate::gc::SharedGc>, into: &mut Vec<Value>) {
    if SKIP_ROOTS.with(std::cell::Cell::get) {
        return;
    }
    let Some(ports) = PORTS.get() else {
        return;
    };
    let Some(port) = ports
        .lock()
        .get(&(Arc::as_ptr(gc) as usize))
        .and_then(Weak::upgrade)
    else {
        return;
    };
    into.extend(port.roots.lock().values().map(|root| root.value.clone()));
}

pub fn backend_loaded() -> bool {
    BACKEND.get().is_some() || REGISTERED.get().is_some()
}

/// Formatting exported containers must tolerate cycles. Snapshot the contents
/// before recursion so Python callbacks cannot reenter while a container is locked.
pub(crate) fn proxy_repr(value: &Value) -> String {
    fn format(value: &Value, seen: &mut rustc_hash::FxHashSet<usize>) -> String {
        let (key, open, close, items) = match value {
            Value::Python(object) => return object.display(),
            Value::List(items) => (items.as_ptr() as usize, "[", "]", items.borrow().clone()),
            Value::Tuple(items) => (
                Arc::as_ptr(items) as *const Value as usize,
                "(",
                ")",
                items.to_vec(),
            ),
            Value::Dict(items) => {
                let key = items.as_ptr() as usize;
                if !seen.insert(key) {
                    return "{...}".into();
                }
                let entries: Vec<_> = items
                    .borrow()
                    .iter()
                    .map(|(key, value)| (crate::value::value_key_to_value(key), value.clone()))
                    .collect();
                let parts: Vec<_> = entries
                    .iter()
                    .map(|(key, value)| {
                        std::format!("{}: {}", format(key, seen), format(value, seen))
                    })
                    .collect();
                seen.remove(&key);
                return std::format!("{{{}}}", parts.join(", "));
            }
            Value::Struct(instance) => {
                let key = Arc::as_ptr(instance) as usize;
                if !seen.insert(key) {
                    return std::format!("{}(...)", instance.def.name);
                }
                let values = instance.slots.borrow().clone();
                let parts: Vec<_> = instance
                    .def
                    .fields
                    .iter()
                    .zip(values.iter())
                    .map(|(name, value)| std::format!("{name}: {}", format(value, seen)))
                    .collect();
                seen.remove(&key);
                return std::format!("{}({})", instance.def.name, parts.join(", "));
            }
            _ => return value.display_string(),
        };
        if !seen.insert(key) {
            return std::format!("{open}...{close}");
        }
        let parts: Vec<_> = items.iter().map(|value| format(value, seen)).collect();
        seen.remove(&key);
        let trailing = if open == "(" && items.len() == 1 {
            ","
        } else {
            ""
        };
        std::format!("{open}{}{trailing}{close}", parts.join(", "))
    }
    format(value, &mut Default::default())
}

fn reachable_python(mut work: Vec<Value>) -> Vec<u64> {
    let mut seen = rustc_hash::FxHashSet::default();
    let mut functions = rustc_hash::FxHashSet::default();
    let mut found = rustc_hash::FxHashSet::default();
    while let Some(value) = work.pop() {
        if let Value::Python(object) = &value {
            found.insert(object.handle);
            continue;
        }
        if let Value::Function(function) = &value {
            if !functions.insert(Arc::as_ptr(function) as usize) {
                continue;
            }
            if let Some(env) = &function.module_env {
                work.extend(env.globals.borrow().values().cloned());
            }
        }
        if let Value::Struct(object) = &value {
            for method in object.def.methods.values() {
                work.push(Value::Function(method.clone()));
            }
        }
        crate::gc::mark_value(&value, &mut seen, &mut work);
    }
    found.into_iter().collect()
}

fn graph(port: &Arc<Port>) -> String {
    let objects: Vec<_> = {
        let mut registered = port.objects.lock();
        registered.retain(|object| object.strong_count() != 0);
        registered
            .iter()
            .filter_map(Weak::upgrade)
            .map(|object| object.handle)
            .collect()
    };
    let native_roots = if let Some(roots) = &*port.collection_roots.lock() {
        reachable_python(roots.clone())
    } else if port.python_hosted {
        let mut roots = Vec::new();
        port.template.lock().gc_push_local_roots(&mut roots);
        reachable_python(roots)
    } else {
        objects.clone()
    }; // A running CLI must reach its own safepoint first.
    let roots: Vec<_> = port
        .roots
        .lock()
        .iter()
        .map(|(id, root)| (*id, root.value.clone()))
        .collect();
    let handles: Vec<_> = roots
        .into_iter()
        .map(|(id, value)| (id, reachable_python(vec![value])))
        .collect();
    serde_json::json!({"objects": objects, "roots": native_roots, "handles": handles, "external": !port.python_hosted}).to_string()
}

/// Joint collection is entered only inside the existing native GC safepoint.
/// Normal programs never initialize a bridge registry or acquire the GIL here.
pub(crate) fn collect_at_safepoint(vm: &Vm) -> bool {
    let port = vm.python_runtime().or_else(|| {
        PORTS.get().and_then(|ports| {
            ports
                .lock()
                .get(&(Arc::as_ptr(&vm.gc) as usize))
                .and_then(Weak::upgrade)
        })
    });
    let Some(port) = port else {
        return true;
    };
    if vm.gc.native_calls_inflight() != 0 {
        return false;
    }
    // Python-hosted heaps perform joint collection before entering the exclusive
    // native epoch. Calling Python finalizers under that epoch could reenter it.
    if port.python_hosted {
        return true;
    }
    let api = match BACKEND
        .get()
        .map(|backend| backend.api)
        .or_else(|| REGISTERED.get().copied())
    {
        Some(api) => api,
        None => return true,
    };
    let mut roots = Vec::new();
    SKIP_ROOTS.with(|skip| skip.set(true));
    vm.gc_push_all_roots(&mut roots);
    SKIP_ROOTS.with(|skip| skip.set(false));
    *port.collection_roots.lock() = Some(roots);
    let reply = unsafe { (api.invoke)(host(&port), abi::COLLECT, 0, std::ptr::null(), 0) };
    unsafe {
        (api.free_reply)(reply);
    }
    *port.collection_roots.lock() = None;
    true
}

// Only Python-hosted runtimes are idle here. CLI-hosted heaps use their own
// scheduler's stop-the-world handshake instead of collecting from a foreign VM.
fn collect_idle(port: &Arc<Port>, force: bool) -> usize {
    use std::sync::atomic::Ordering;
    if !port.python_hosted || port.closed.load(Ordering::Acquire) {
        return 0;
    }
    let gc = port.template.lock().gc.clone();
    if !force && gc.tracked_count() < port.collect_after.load(Ordering::Relaxed) {
        return 0;
    }
    let Some(_epoch) = port.epoch.try_write() else {
        return 0;
    };
    if gc.native_calls_inflight() != 0 {
        return 0;
    }
    let mut vm = port.template.lock().fork_python_context();
    let count = vm.gc_collect();
    port.collect_after
        .store(gc.tracked_count().saturating_add(4096), Ordering::Relaxed);
    count
}
