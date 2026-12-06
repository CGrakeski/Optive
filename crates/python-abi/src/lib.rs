//! Private, allocator-independent C boundary between Optive and its Python backend.
//! All borrowed slices last through a call. Results must be freed by their owner.
use std::ffi::c_void;

pub const ABI_VERSION: u32 = 1;
pub const NONE: u32 = 0;
pub const BOOL: u32 = 1;
pub const INT: u32 = 2;
pub const FLOAT: u32 = 3;
pub const TEXT: u32 = 4;
pub const BYTES: u32 = 5;
pub const BIGINT: u32 = 6;
pub const RATIONAL: u32 = 7;
pub const HOST: u32 = 8;
pub const PYTHON: u32 = 9;
pub const STOP: u32 = 10;
pub const ERROR: u32 = 11;

pub const IMPORT: u32 = 1;
pub const GET: u32 = 2;
pub const SET: u32 = 3;
pub const CALL: u32 = 4;
pub const INDEX: u32 = 5;
pub const INDEX_SET: u32 = 6;
pub const ITER: u32 = 7;
pub const NEXT: u32 = 8;
pub const LENGTH: u32 = 9;
pub const TRUTH: u32 = 10;
pub const REPR: u32 = 11;
pub const STR: u32 = 12;
pub const DELETE: u32 = 13;
pub const EVAL: u32 = 14;
pub const LOAD: u32 = 15;
pub const CLOSE: u32 = 16;
pub const GRAPH: u32 = 17;
pub const COLLECT: u32 = 18;
pub const SLICE_GET: u32 = 19;
pub const SLICE_SET: u32 = 20;
pub const MAGIC: u32 = 21;
pub const DEL_ATTR: u32 = 22;
pub const CONTEXT_EXIT: u32 = 23;
pub const NOT_IMPLEMENTED: u32 = 12;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Wire {
    pub tag: u32,
    pub status: u32,
    pub integer: i64,
    pub real: f64,
    pub handle: u64,
    pub data: *const u8,
    pub len: usize,
}

impl Wire {
    pub const fn empty() -> Self {
        Self {
            tag: NONE,
            status: 0,
            integer: 0,
            real: 0.0,
            handle: 0,
            data: std::ptr::null(),
            len: 0,
        }
    }
    pub fn text(tag: u32, text: &[u8]) -> Self {
        Self {
            tag,
            data: text.as_ptr(),
            len: text.len(),
            ..Self::empty()
        }
    }
    /// # Safety
    /// The wire must have been supplied by a live ABI call with a valid byte slice.
    pub unsafe fn bytes<'a>(&self) -> &'a [u8] {
        if self.len == 0 {
            &[]
        } else {
            std::slice::from_raw_parts(self.data, self.len)
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Reply {
    pub value: Wire,
    pub owner: *mut c_void,
}

pub type Invoke = unsafe extern "C" fn(Host, u32, u64, *const Wire, usize) -> Reply;

/// An owned runtime context. Copies are borrowed unless `retain_context` is called.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Host {
    pub context: *const c_void,
    pub invoke: Invoke,
    pub retain: unsafe extern "C" fn(*const c_void, u64),
    pub release: unsafe extern "C" fn(*const c_void, u64),
    pub retain_context: unsafe extern "C" fn(*const c_void),
    pub release_context: unsafe extern "C" fn(*const c_void),
    pub free_reply: unsafe extern "C" fn(Reply),
}
// Contexts and handles are synchronized by their owning runtime. No VM pointer crosses the ABI.
unsafe impl Send for Host {}
unsafe impl Sync for Host {}

#[repr(C)]
pub struct Backend {
    pub version: u32,
    pub size: usize,
    pub python_minor: u32,
    pub invoke: Invoke,
    pub retain: unsafe extern "C" fn(u64),
    pub release: unsafe extern "C" fn(u64),
    pub free_reply: unsafe extern "C" fn(Reply),
}

// Reply payloads are owned by the issuing runtime and remain valid until free_reply.
unsafe impl Send for Reply {}
