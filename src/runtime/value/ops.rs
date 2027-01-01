//! `Value` display, truthiness, equality, ordering and arithmetic operations.

use num_traits::Zero;

use crate::error::RuntimeError;

use super::hash::key_display;
use super::num::{
    add_num, bitand_num, bitor_num, bitxor_num, invert_num, lshift_num, mul_num, neg_num, pow_num,
    rem_num, rshift_num, sub_num,
};
use super::*;

/// `Value` 上仅接受 `Num` 的二元运算包装。
macro_rules! value_num_binop {
    ($($name:ident, $helper:ident, $op:literal),+ $(,)?) => {
        $(
            pub fn $name(&self, other: &Value) -> Result<Value> {
                match (self, other) {
                    (Value::Num(a), Value::Num(b)) => Ok(Value::Num($helper(a, b)?)),
                    _ => Err(RuntimeError::unsupported(concat!(
                        "unsupported ",
                        $op,
                        " operation"
                    ))),
                }
            }
        )+
    };
}

/// Ordering comparison shared by runtime comparisons and constant folding.
///
/// Magic/user-type dispatch stays in the VM; this only covers the built-in
/// numeric and lexicographic text orderings.
pub(crate) fn compare_values(a: &Value, b: &Value) -> Result<std::cmp::Ordering> {
    match (a, b) {
        (Value::Num(x), Value::Num(y)) => Ok(x.cmp_num(y)),
        (Value::Text(x), Value::Text(y)) => Ok(x.as_str().cmp(y.as_str())),
        _ => Err(RuntimeError::type_err(
            "comparison requires num or text (lexicographic)",
        )),
    }
}

/// Byte-substring search shared by runtime `in` and constant folding.
pub(crate) fn bytes_contains(haystack: &[u8], needle: &[u8]) -> bool {
    needle.is_empty()
        || haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

impl Value {
    #[inline]
    pub fn text(s: impl Into<String>) -> Self {
        Self::Text(s.into())
    }

    pub fn type_ref(name: impl Into<String>) -> Self {
        Self::TypeRef(name.into())
    }

    /// 具名内建（短名；repr 为 `<builtin name>`）。
    pub fn builtin(
        name: impl Into<Arc<str>>,
        f: impl Fn(&mut crate::vm::Vm, &[Value]) -> Result<Value> + Send + Sync + 'static,
    ) -> Self {
        Self::Builtin(BuiltinObject::new(name, Arc::new(f)))
    }

    /// 由 `fn` 指针构造具名内建。
    pub fn builtin_fn(
        name: impl Into<Arc<str>>,
        f: fn(&mut crate::vm::Vm, &[Value]) -> Result<Value>,
    ) -> Self {
        Self::Builtin(BuiltinObject::new(name, Arc::new(f)))
    }

    pub fn builtin_with_keywords(
        name: impl Into<Arc<str>>,
        f: impl Fn(&mut crate::vm::Vm, &[Value]) -> Result<Value> + Send + Sync + 'static,
        keyword_f: impl Fn(&mut crate::vm::Vm, &[Value], &DictMap) -> Result<Value>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self::Builtin(Arc::new(BuiltinObject {
            name: name.into(),
            func: Arc::new(f),
            keyword_func: Some(Arc::new(keyword_f)),
            roots: Vec::new(),
        }))
    }

    pub(crate) fn with_builtin_roots(mut self, roots: Vec<Value>) -> Self {
        if let Self::Builtin(builtin) = &mut self {
            Arc::make_mut(builtin).roots = roots;
        }
        self
    }

    /// 索引 / 注解用的类型名操作数（`TypeRef`，以及旧式 `Text`）。
    #[must_use]
    pub const fn as_type_name_operand(&self) -> Option<&str> {
        match self {
            Self::TypeRef(n) => Some(n.as_str()),
            Self::Text(n) => Some(n.as_str()),
            _ => None,
        }
    }

    #[must_use]
    pub fn type_name(&self) -> &str {
        match self {
            Self::None => "nonetype",
            Self::Bool(_) => "bool",
            Self::Num(_) => "num",
            Self::Sized(s) => s.type_name(),
            Self::Ptr(_) => "ptr",
            Self::DllHandle(_) => "DllHandle",
            Self::Text(_) => "text",
            // 类型句柄的值属于元类型 `type`（如 `type(A)` → type，`type(A())` → A）。
            Self::TypeRef(_) => "type",
            Self::List(_) => "list",
            Self::Dict(_) => "dict",
            Self::Set(_) => "set",
            Self::Deque(_) => "deque",
            Self::Heap(_) => "heap",
            Self::Frozen(v) => v.type_name(),
            Self::Tuple(_) => "tuple",
            Self::Bytes(_) => "bytes",
            Self::Iterator(_) => "iterator",
            Self::Function(_) => "function",
            Self::GenericFunction(_) => "generic function",
            Self::Macro(_) => "Macro",
            Self::Builtin(_) => "function",
            Self::Dispatch(_) => "friend func",
            Self::Struct(s) => &s.def.display_name,
            Self::Module(_) => "module",
            Self::RuntimeAst(_) => "AST",
            Self::Token(_) => "token",
            Self::Cell(_) => "cell",
            Self::TypeSpec(_) => "type",
            Self::EnumMember(m) => m.def.name.as_str(),
            Self::Variant(v) => &v.inst_name,
            Self::Task(_) => "Task",
            Self::Channel(_) => "Channel",
            Self::Stream(_) => "Stream",
            Self::Mutex(_) => "Mutex",
            Self::MutexGuard(_) => "MutexGuard",
            Self::Sync(s) => match &*s.borrow() {
                SyncInner::RWMutex { .. } => "RWMutex",
                SyncInner::WaitGroup { .. } => "WaitGroup",
                SyncInner::Semaphore { .. } => "Semaphore",
                SyncInner::Once { .. } => "Once",
                SyncInner::Barrier { .. } => "Barrier",
                SyncInner::Cond { .. } => "Cond",
                SyncInner::TaskGroup { .. } => "TaskGroup",
                SyncInner::TimeoutCtx { .. } => "TimeoutCtx",
                SyncInner::Atomic { .. } => "Atomic",
                SyncInner::CancelFlag { .. } => "CancelFlag",
            },
            Self::SyncGuard(g) => match &*g.borrow() {
                SyncGuardInner::Read { .. } => "RWMutexReadGuard",
                SyncGuardInner::Write { .. } => "RWMutexWriteGuard",
            },
            Self::Layout(_) => "Layout",
            #[cfg(feature = "python")]
            Self::Python(_) => "python.object",
        }
    }

    #[must_use]
    pub fn type_name_string(&self) -> String {
        self.type_name().to_string()
    }

    #[must_use]
    pub fn is_truthy(&self) -> bool {
        match self {
            Self::None => false,
            Self::Bool(b) => *b,
            Self::Num(n) => !n.is_zero(),
            Self::Sized(s) => s.is_truthy(),
            Self::Ptr(p) => *p != 0,
            Self::DllHandle(_) => true,
            Self::Text(s) => !s.is_empty(),
            Self::List(v) => !v.borrow().is_empty(),
            Self::Dict(d) => !d.borrow().is_empty(),
            Self::Set(s) => !s.borrow().is_empty(),
            Self::Deque(d) => !d.borrow().items.is_empty(),
            Self::Heap(h) => !h.borrow().entries.is_empty(),
            Self::Frozen(v) => !v.is_empty(),
            Self::Tuple(t) => !t.is_empty(),
            Self::Bytes(b) => !b.is_empty(),
            Self::Cell(c) => c.borrow().is_truthy(),
            _ => true,
        }
    }

    pub fn display_string(&self) -> String {
        match self {
            #[cfg(feature = "python")]
            // Formatting diagnostics may run under a native container lock and
            // has no Vm capability context. Only explicit language operations
            // may execute Python's user-defined formatting protocols.
            Self::Python(object) => format!("<python.object 0x{:x}>", object.handle),
            Self::None => "none".to_string(),
            Self::Bool(b) => b.to_string(),
            Self::Num(n) => n.to_string(),
            Self::Sized(s) => s.display_string(),
            Self::Ptr(p) => format!("ptr(0x{p:x})"),
            Self::DllHandle(h) => format!("<DllHandle {}>", h.path),
            Self::Text(s) => format!("\"{s}\""),
            Self::TypeRef(n) => n.clone(),
            Self::List(v) => {
                let parts: Vec<_> = v.borrow().iter().map(Self::display_string).collect();
                format!("[{}]", parts.join(", "))
            }
            Self::Dict(d) => {
                let parts: Vec<_> = d
                    .borrow()
                    .iter()
                    .map(|(k, v)| format!("{}: {}", key_display(k), v.display_string()))
                    .collect();
                format!("{{{}}}", parts.join(", "))
            }
            Self::Set(s) => {
                let borrowed = s.borrow();
                if borrowed.is_empty() {
                    "{,}".to_string()
                } else {
                    let parts: Vec<_> = borrowed.iter().map(key_display).collect();
                    format!("{{{}}}", parts.join(", "))
                }
            }
            Self::Deque(d) => {
                let parts: Vec<_> = d
                    .borrow()
                    .items
                    .iter()
                    .map(Self::display_string)
                    .collect();
                format!("deque([{}])", parts.join(", "))
            }
            Self::Heap(h) => {
                let parts: Vec<_> = h
                    .borrow()
                    .sorted_values()
                    .iter()
                    .map(Self::display_string)
                    .collect();
                format!("heap([{}])", parts.join(", "))
            }
            Self::Frozen(v) => v.display_string(),
            Self::Tuple(t) => {
                let parts: Vec<_> = t.iter().map(Self::display_string).collect();
                if t.len() == 1 {
                    format!("({},)", parts[0])
                } else {
                    format!("({})", parts.join(", "))
                }
            }
            Self::Bytes(b) => {
                let mut out = String::from("b\"");
                for &byte in b.iter() {
                    match byte {
                        b'\n' => out.push_str("\\n"),
                        b'\t' => out.push_str("\\t"),
                        b'\r' => out.push_str("\\r"),
                        b'"' => out.push_str("\\\""),
                        b'\\' => out.push_str("\\\\"),
                        0x20..=0x7e => out.push(byte as char),
                        _ => out.push_str(&format!("\\x{byte:02x}")),
                    }
                }
                out.push('"');
                out
            }
            Self::Iterator(_) => "<iterator>".to_string(),
            Self::Function(f) => f
                .display_name
                .clone()
                .unwrap_or_else(|| format!("<function {}>", f.name)),
            Self::GenericFunction(g) => g
                .display_name
                .clone()
                .unwrap_or_else(|| format!("<generic function {}>", g.name)),
            Self::Macro(m) => format!("<macro {}>", m.name),
            Self::Dispatch(d) => format!("<friend func {}>", d.borrow().name),
            Self::Builtin(b) => b.repr(),
            Self::Module(m) => format!("<module {}>", m.borrow().name),
            Self::Struct(s) => {
                let parts: Vec<_> = s
                    .def
                    .fields
                    .iter()
                    .enumerate()
                    .map(|(i, name)| format!("{}: {}", name, s.slots.borrow()[i].display_string()))
                    .collect();
                format!("{}({})", s.def.display_name, parts.join(", "))
            }
            Self::RuntimeAst(_) => "<AST>".to_string(),
            Self::Token(t) => format!("<token {} {:?}>", t.value, t.kind),
            Self::Cell(c) => c.borrow().display_string(),
            Self::TypeSpec(spec) => {
                if spec.args.is_empty() {
                    format!("\"{}\"", spec.name)
                } else {
                    let inner: Vec<String> = spec
                        .args
                        .iter()
                        .map(crate::types::type_expr_display)
                        .collect();
                    format!("{}[{}]", spec.name, inner.join(", "))
                }
            }
            Self::EnumMember(m) => format!("{}.{}", m.def.name, m.def.members[m.member_index].name),
            Self::Variant(v) => format!("{}({})", v.inst_name, v.payload.display_string()),
            Self::Task(_) => "<Task>".to_string(),
            Self::Channel(_) => "<Channel>".to_string(),
            Self::Stream(_) => "<Stream>".to_string(),
            Self::Mutex(_) => "<Mutex>".to_string(),
            Self::MutexGuard(_) => "<MutexGuard>".to_string(),
            Self::Sync(s) => match &*s.borrow() {
                SyncInner::RWMutex { .. } => "<RWMutex>".to_string(),
                SyncInner::WaitGroup { .. } => "<WaitGroup>".to_string(),
                SyncInner::Semaphore { .. } => "<Semaphore>".to_string(),
                SyncInner::Once { .. } => "<Once>".to_string(),
                SyncInner::Barrier { .. } => "<Barrier>".to_string(),
                SyncInner::Cond { .. } => "<Cond>".to_string(),
                SyncInner::TaskGroup { .. } => "<TaskGroup>".to_string(),
                SyncInner::TimeoutCtx { .. } => "<TimeoutCtx>".to_string(),
                SyncInner::Atomic { .. } => "<Atomic>".to_string(),
                SyncInner::CancelFlag { .. } => "<CancelFlag>".to_string(),
            },
            Self::SyncGuard(g) => match &*g.borrow() {
                SyncGuardInner::Read { .. } => "<RWMutexReadGuard>".to_string(),
                SyncGuardInner::Write { .. } => "<RWMutexWriteGuard>".to_string(),
            },
            Self::Layout(_) => "<Layout>".to_string(),
        }
    }

    #[must_use]
    pub fn print_string(&self) -> String {
        match self {
            Self::Text(s) => s.clone(),
            other => other.display_string(),
        }
    }

    pub fn add(&self, other: &Self) -> Result<Self> {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => Ok(Self::Num(add_num(a, b))),
            (Self::Text(a), Self::Text(b)) => Ok(Self::Text(format!("{a}{b}"))),
            (Self::List(a), Self::List(b)) => {
                let mut out = a.borrow().clone();
                out.extend(b.borrow().iter().cloned());
                Ok(Self::List(Shared::new(out)))
            }
            (Self::Tuple(a), Self::Tuple(b)) => {
                let mut out = a.to_vec();
                out.extend(b.iter().cloned());
                Ok(Self::Tuple(Arc::from(out.into_boxed_slice())))
            }
            (Self::Bytes(a), Self::Bytes(b)) => {
                let mut out = a.as_ref().clone();
                out.extend_from_slice(b.as_ref());
                Ok(Self::Bytes(Arc::new(out)))
            }
            (Self::Set(a), Self::Set(b)) => {
                let mut out = a.borrow().clone();
                for k in b.borrow().iter() {
                    out.insert(k.clone());
                }
                Ok(Self::Set(Shared::new(out)))
            }
            _ => Err(RuntimeError::unsupported(format!(
                "unsupported + between {} and {}",
                self.type_name(),
                other.type_name()
            ))),
        }
    }

    pub fn sub(&self, other: &Self) -> Result<Self> {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => Ok(Self::Num(sub_num(a, b))),
            (Self::Set(a), Self::Set(b)) => Ok(Self::Set(Shared::new(set_difference(
                &a.borrow(),
                &b.borrow(),
            )))),
            (Self::Set(_), _) | (_, Self::Set(_)) => {
                Err(set_operand_type_err("-", self, other))
            }
            _ => Err(RuntimeError::unsupported("unsupported - operation")),
        }
    }

    pub fn bitand(&self, other: &Self) -> Result<Self> {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => Ok(Self::Num(bitand_num(a, b)?)),
            (Self::Set(a), Self::Set(b)) => Ok(Self::Set(Shared::new(set_intersection(
                &a.borrow(),
                &b.borrow(),
            )))),
            (Self::Set(_), _) | (_, Self::Set(_)) => {
                Err(set_operand_type_err("&", self, other))
            }
            _ => Err(RuntimeError::unsupported("unsupported & operation")),
        }
    }

    pub fn bitor(&self, other: &Self) -> Result<Self> {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => Ok(Self::Num(bitor_num(a, b)?)),
            (Self::Set(a), Self::Set(b)) => Ok(Self::Set(Shared::new(set_union(
                &a.borrow(),
                &b.borrow(),
            )))),
            (Self::Set(_), _) | (_, Self::Set(_)) => {
                Err(set_operand_type_err("|", self, other))
            }
            _ => Err(RuntimeError::unsupported("unsupported | operation")),
        }
    }

    pub fn bitxor(&self, other: &Self) -> Result<Self> {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => Ok(Self::Num(bitxor_num(a, b)?)),
            (Self::Set(a), Self::Set(b)) => Ok(Self::Set(Shared::new(set_symmetric_difference(
                &a.borrow(),
                &b.borrow(),
            )))),
            (Self::Set(_), _) | (_, Self::Set(_)) => {
                Err(set_operand_type_err("^", self, other))
            }
            _ => Err(RuntimeError::unsupported("unsupported ^ operation")),
        }
    }

    pub fn mul(&self, other: &Self) -> Result<Self> {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => Ok(Self::Num(mul_num(a, b))),
            _ => Err(RuntimeError::unsupported("unsupported * operation")),
        }
    }

    pub fn div(&self, other: &Self) -> Result<Self> {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => {
                let rb = b.to_rational();
                if rb.is_zero() {
                    return Err(RuntimeError::zero_div_diag());
                }
                let ra = a.to_rational();
                Ok(Self::Num(Num::from_rational(ra / rb)))
            }
            _ => Err(RuntimeError::unsupported("unsupported / operation")),
        }
    }

    value_num_binop! {
        pow, pow_num, "**",
        rem, rem_num, "%",
        lshift, lshift_num, "<<",
        rshift, rshift_num, ">>",
    }

    pub fn neg(&self) -> Result<Self> {
        match self {
            Self::Num(n) => Ok(Self::Num(neg_num(n))),
            _ => Err(RuntimeError::unsupported("unsupported unary -")),
        }
    }

    pub fn invert(&self) -> Result<Self> {
        match self {
            Self::Num(n) => Ok(Self::Num(invert_num(n)?)),
            _ => Err(RuntimeError::unsupported("unsupported unary ~")),
        }
    }

    /// `is` / `is not` 的同一性比较（非 `==`）。
    #[must_use]
    pub fn identical(&self, other: &Self) -> bool {
        values_identical(self, other)
    }

    pub fn eq(&self, other: &Self) -> Result<bool> {
        self.eq_depth(other, 0)
    }

    fn eq_depth(&self, other: &Self, depth: usize) -> Result<bool> {
        const MAX_EQ_DEPTH: usize = 64;
        if depth > MAX_EQ_DEPTH {
            return Ok(false);
        }
        match (self, other) {
            (Self::None, Self::None) => Ok(true),
            (Self::None, _) | (_, Self::None) => Ok(false),
            (Self::Bool(a), Self::Bool(b)) => Ok(a == b),
            (Self::Num(a), Self::Num(b)) => Ok(a.eq_num(b)),
            (Self::Sized(a), Self::Sized(b)) => Ok(a == b),
            (Self::Ptr(a), Self::Ptr(b)) => Ok(a == b),
            (Self::Text(a), Self::Text(b)) => Ok(a == b),
            (Self::TypeRef(a), Self::TypeRef(b)) => Ok(a == b),
            (Self::TypeRef(a), Self::Text(b)) | (Self::Text(b), Self::TypeRef(a)) => Ok(a == b),
            (Self::List(a), Self::List(b)) => {
                if Shared::ptr_eq(a, b) {
                    return Ok(true);
                }
                let aa = a.borrow();
                let bb = b.borrow();
                if aa.len() != bb.len() {
                    return Ok(false);
                }
                for (x, y) in aa.iter().zip(bb.iter()) {
                    if !x.eq_depth(y, depth + 1)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            (Self::Frozen(a), Self::Frozen(b)) => {
                if Arc::ptr_eq(a, b) {
                    return Ok(true);
                }
                frozen_values_equal(a, b, depth)
            }
            (Self::Dict(a), Self::Dict(b)) => {
                if Shared::ptr_eq(a, b) {
                    return Ok(true);
                }
                let aa = a.borrow();
                let bb = b.borrow();
                if aa.len() != bb.len() {
                    return Ok(false);
                }
                for (k, va) in aa.iter() {
                    match bb.get(k) {
                        Some(vb) if va.eq_depth(vb, depth + 1)? => {}
                        _ => return Ok(false),
                    }
                }
                Ok(true)
            }
            (Self::Set(a), Self::Set(b)) => {
                if Shared::ptr_eq(a, b) {
                    return Ok(true);
                }
                let aa = a.borrow();
                let bb = b.borrow();
                if aa.len() != bb.len() {
                    return Ok(false);
                }
                let ok = aa.iter().all(|k| bb.contains(k));
                Ok(ok)
            }
            (Self::Deque(a), Self::Deque(b)) => {
                if Shared::ptr_eq(a, b) {
                    return Ok(true);
                }
                let aa = a.borrow();
                let bb = b.borrow();
                if aa.items.len() != bb.items.len() {
                    return Ok(false);
                }
                for (x, y) in aa.items.iter().zip(bb.items.iter()) {
                    if !x.eq_depth(y, depth + 1)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            (Self::Heap(a), Self::Heap(b)) => {
                if Shared::ptr_eq(a, b) {
                    return Ok(true);
                }
                let aa = a.borrow();
                let bb = b.borrow();
                if aa.entries.len() != bb.entries.len() {
                    return Ok(false);
                }
                // 多重集相等：忽略 key / reverse / 插入历史，重复元素计次数。
                let mut used = vec![false; bb.entries.len()];
                for ea in &aa.entries {
                    let mut matched = false;
                    for (j, eb) in bb.entries.iter().enumerate() {
                        if !used[j] && ea.value.eq_depth(&eb.value, depth + 1)? {
                            used[j] = true;
                            matched = true;
                            break;
                        }
                    }
                    if !matched {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            (Self::Tuple(a), Self::Tuple(b)) => {
                if Arc::ptr_eq(a, b) {
                    return Ok(true);
                }
                if a.len() != b.len() {
                    return Ok(false);
                }
                for (x, y) in a.iter().zip(b.iter()) {
                    if !x.eq_depth(y, depth + 1)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            (Self::Bytes(a), Self::Bytes(b)) => Ok(a.as_ref() == b.as_ref()),
            (Self::Struct(a), Self::Struct(b)) => {
                if Arc::ptr_eq(a, b) {
                    return Ok(true);
                }
                if !is_variant_case_def(&a.def) || !is_variant_case_def(&b.def) {
                    return Ok(false);
                }
                case_structs_equal(a, b, depth)
            }
            (Self::Iterator(a), Self::Iterator(b)) => Ok(Shared::ptr_eq(a, b)),
            (Self::RuntimeAst(a), Self::RuntimeAst(b)) => Ok(Arc::ptr_eq(a, b)),
            (Self::Token(a), Self::Token(b)) => Ok(a.as_ref() == b.as_ref()),
            (Self::Dispatch(a), Self::Dispatch(b)) => Ok(Shared::ptr_eq(a, b)),
            (Self::Macro(a), Self::Macro(b)) => Ok(Arc::ptr_eq(a, b)),
            (Self::Cell(a), Self::Cell(b)) => Ok(Shared::ptr_eq(a, b)),
            (Self::Task(a), Self::Task(b)) => Ok(Shared::ptr_eq(a, b)),
            (Self::Channel(a), Self::Channel(b)) => Ok(Shared::ptr_eq(a, b)),
            (Self::Stream(a), Self::Stream(b)) => Ok(Shared::ptr_eq(a, b)),
            (Self::Mutex(a), Self::Mutex(b)) => Ok(Shared::ptr_eq(a, b)),
            (Self::MutexGuard(a), Self::MutexGuard(b)) => Ok(Shared::ptr_eq(a, b)),
            (Self::Sync(a), Self::Sync(b)) => Ok(Shared::ptr_eq(a, b)),
            (Self::SyncGuard(a), Self::SyncGuard(b)) => Ok(Shared::ptr_eq(a, b)),
            (Self::TypeSpec(a), Self::TypeSpec(b)) => Ok(a.as_ref() == b.as_ref()),
            (Self::EnumMember(a), Self::EnumMember(b)) => {
                Ok(Arc::ptr_eq(&a.def, &b.def) && a.member_index == b.member_index)
            }
            (Self::EnumMember(m), Self::Num(n)) | (Self::Num(n), Self::EnumMember(m)) => {
                Ok(crate::enum_variant::enum_member_numeric_value(m).eq_num(n))
            }
            (Self::Variant(a), Self::Variant(b)) => variant_values_equal(a, b, depth),
            (Self::Layout(a), Self::Layout(b)) => Ok(Arc::ptr_eq(a, b) || a.strategy == b.strategy),
            (Self::Builtin(a), Self::Builtin(b)) => Ok(Arc::ptr_eq(a, b)),
            (Self::Function(a), Self::Function(b)) => Ok(Arc::ptr_eq(a, b)),
            (Self::GenericFunction(a), Self::GenericFunction(b)) => Ok(Arc::ptr_eq(a, b)),
            // 相等是总函数：类型不相关的值（含 bool 与 num）一律不相等，
            // 不再抛 TypeError；排序 `< <= > >=` 仍由 compare_values 保持严格类型错误。
            _ => Ok(false),
        }
    }
}

fn variant_values_equal(
    a: &Arc<VariantInstance>,
    b: &Arc<VariantInstance>,
    depth: usize,
) -> Result<bool> {
    if Arc::ptr_eq(a, b) {
        return Ok(true);
    }
    if !Arc::ptr_eq(&a.def, &b.def) || a.case_idx != b.case_idx {
        return Ok(false);
    }
    if a.generic_args.len() != b.generic_args.len() {
        return Ok(false);
    }
    for (left, right) in a.generic_args.iter().zip(b.generic_args.iter()) {
        if !left.eq_depth(right, depth + 1)? {
            return Ok(false);
        }
    }
    variant_payload_equal(&a.payload, &b.payload, depth + 1)
}

/// variant payload 顶层的内部 case struct 是字段包，需要结构比较；字段内部出现的
/// 普通 struct 仍交给普通 `Value::eq`（默认身份相等），不会被强行结构比较。
fn variant_payload_equal(left: &Value, right: &Value, depth: usize) -> Result<bool> {
    match (left, right) {
        (Value::Struct(a), Value::Struct(b)) => {
            if Arc::ptr_eq(a, b) {
                return Ok(true);
            }
            if !is_variant_case_def(&a.def) || !is_variant_case_def(&b.def) {
                return Ok(false);
            }
            case_structs_equal(a, b, depth)
        }
        (Value::Struct(_), _) | (_, Value::Struct(_)) => Ok(false),
        _ => left.eq_depth(right, depth + 1),
    }
}

fn case_structs_equal(
    left: &Arc<StructInstance>,
    right: &Arc<StructInstance>,
    depth: usize,
) -> Result<bool> {
    if !Arc::ptr_eq(&left.def, &right.def) {
        return Ok(false);
    }
    if left.generic_args.len() != right.generic_args.len() {
        return Ok(false);
    }
    for (x, y) in left.generic_args.iter().zip(right.generic_args.iter()) {
        if !x.eq_depth(y, depth + 1)? {
            return Ok(false);
        }
    }
    let left_slots = left.slots.borrow();
    let right_slots = right.slots.borrow();
    if left_slots.len() != right_slots.len() {
        return Ok(false);
    }
    for (x, y) in left_slots.iter().zip(right_slots.iter()) {
        if !x.eq_depth(y, depth + 1)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `is` / `is not` 的同一性比较。
#[must_use]
pub fn values_identical(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::None, Value::None) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Num(x), Value::Num(y)) => x.eq_num(y),
        (Value::Text(x), Value::Text(y)) => x == y,
        (Value::TypeRef(x), Value::TypeRef(y)) => x == y,
        (Value::List(x), Value::List(y)) => Shared::ptr_eq(x, y),
        (Value::Dict(x), Value::Dict(y)) => Shared::ptr_eq(x, y),
        (Value::Set(x), Value::Set(y)) => Shared::ptr_eq(x, y),
        (Value::Deque(x), Value::Deque(y)) => Shared::ptr_eq(x, y),
        (Value::Heap(x), Value::Heap(y)) => Shared::ptr_eq(x, y),
        (Value::Tuple(x), Value::Tuple(y)) => Arc::ptr_eq(x, y),
        (Value::Frozen(x), Value::Frozen(y)) => Arc::ptr_eq(x, y),
        (Value::Bytes(x), Value::Bytes(y)) => Arc::ptr_eq(x, y),
        (Value::Struct(x), Value::Struct(y)) => Arc::ptr_eq(x, y),
        (Value::Iterator(x), Value::Iterator(y)) => Shared::ptr_eq(x, y),
        (Value::RuntimeAst(x), Value::RuntimeAst(y)) => Arc::ptr_eq(x, y),
        (Value::Token(x), Value::Token(y)) => x == y,
        (Value::Dispatch(x), Value::Dispatch(y)) => Shared::ptr_eq(x, y),
        (Value::Macro(x), Value::Macro(y)) => Arc::ptr_eq(x, y),
        (Value::Cell(x), Value::Cell(y)) => Shared::ptr_eq(x, y),
        (Value::Task(x), Value::Task(y)) => Shared::ptr_eq(x, y),
        (Value::Channel(x), Value::Channel(y)) => Shared::ptr_eq(x, y),
        (Value::Stream(x), Value::Stream(y)) => Shared::ptr_eq(x, y),
        (Value::Mutex(x), Value::Mutex(y)) => Shared::ptr_eq(x, y),
        (Value::MutexGuard(x), Value::MutexGuard(y)) => Shared::ptr_eq(x, y),
        (Value::Sync(x), Value::Sync(y)) => Shared::ptr_eq(x, y),
        (Value::SyncGuard(x), Value::SyncGuard(y)) => Shared::ptr_eq(x, y),
        (Value::Function(x), Value::Function(y)) => Arc::ptr_eq(x, y),
        (Value::GenericFunction(x), Value::GenericFunction(y)) => Arc::ptr_eq(x, y),
        (Value::Builtin(x), Value::Builtin(y)) => Arc::ptr_eq(x, y),
        (Value::Module(x), Value::Module(y)) => Shared::ptr_eq(x, y),
        (Value::TypeSpec(a), Value::TypeSpec(b)) => a.as_ref() == b.as_ref(),
        (Value::EnumMember(x), Value::EnumMember(y)) => Arc::ptr_eq(x, y),
        (Value::Variant(x), Value::Variant(y)) => Arc::ptr_eq(x, y),
        (Value::Layout(x), Value::Layout(y)) => Arc::ptr_eq(x, y),
        #[cfg(feature = "python")]
        (Value::Python(x), Value::Python(y)) => x.same(y),
        _ => false,
    }
}

fn frozen_values_equal(a: &FrozenValue, b: &FrozenValue, depth: usize) -> Result<bool> {
    match (a, b) {
        (FrozenValue::List(a), FrozenValue::List(b)) => {
            if a.len() != b.len() {
                return Ok(false);
            }
            for (left, right) in a.iter().zip(b.iter()) {
                if !left.eq_depth(right, depth + 1)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (FrozenValue::Dict(a), FrozenValue::Dict(b)) => {
            if a.len() != b.len() {
                return Ok(false);
            }
            for (key, left) in a.iter() {
                let Some((_, right)) = b.iter().find(|(candidate, _)| candidate == key) else {
                    return Ok(false);
                };
                if !left.eq_depth(right, depth + 1)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (FrozenValue::Set(a), FrozenValue::Set(b)) => {
            Ok(a.len() == b.len() && a.iter().all(|key| b.contains(key)))
        }
        _ => Ok(false),
    }
}

/// `set` 与非 `set` 值做集合运算符时的统一类型错误（不做隐式转换）。
fn set_operand_type_err(op: &str, a: &Value, b: &Value) -> RuntimeError {
    RuntimeError::type_err(format!(
        "unsupported operand type(s) for {op}: '{}' and '{}'",
        a.type_name(),
        b.type_name()
    ))
}

fn set_union(a: &SetMap, b: &SetMap) -> SetMap {
    let mut out = a.clone();
    for key in b.iter() {
        out.insert(key.clone());
    }
    out
}

fn set_intersection(a: &SetMap, b: &SetMap) -> SetMap {
    let mut out = SetMap::new();
    for key in a.iter() {
        if b.contains(key) {
            out.insert(key.clone());
        }
    }
    out
}

fn set_difference(a: &SetMap, b: &SetMap) -> SetMap {
    let mut out = SetMap::new();
    for key in a.iter() {
        if !b.contains(key) {
            out.insert(key.clone());
        }
    }
    out
}

fn set_symmetric_difference(a: &SetMap, b: &SetMap) -> SetMap {
    let mut out = SetMap::new();
    for key in a.iter() {
        if !b.contains(key) {
            out.insert(key.clone());
        }
    }
    for key in b.iter() {
        if !a.contains(key) {
            out.insert(key.clone());
        }
    }
    out
}
