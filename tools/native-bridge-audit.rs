//! Standalone allocation/layout probe. Link against the before/after release
//! rlibs with the same rustc, `-L dependency`, and native search paths from
//! target/release/build/*/output. No Python API is used by this program.
extern crate optive;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use optive::vm::Vm;

struct Allocator;
static ENABLED: AtomicBool = AtomicBool::new(false);
static COUNT: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ENABLED.load(Relaxed) { COUNT.fetch_add(1,Relaxed); BYTES.fetch_add(layout.size(),Relaxed); }
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) { System.dealloc(ptr,layout); }
    unsafe fn realloc(&self, ptr: *mut u8, old: Layout, new: usize) -> *mut u8 {
        if ENABLED.load(Relaxed) { COUNT.fetch_add(1,Relaxed); BYTES.fetch_add(new,Relaxed); }
        System.realloc(ptr,old,new)
    }
}
#[global_allocator] static ALLOCATOR: Allocator = Allocator;

fn record<T>(name: &str, f: impl FnOnce()->T) -> T {
    COUNT.store(0,Relaxed); BYTES.store(0,Relaxed); ENABLED.store(true,Relaxed);
    let value=f();
    ENABLED.store(false,Relaxed);
    println!("{name}: allocations={} bytes={}",COUNT.load(Relaxed),BYTES.load(Relaxed));
    value
}

fn main() {
    println!("Value={}/{} Function={}/{} Vm={} Error={}",
        std::mem::size_of::<optive::value::Value>(),std::mem::align_of::<optive::value::Value>(),
        std::mem::size_of::<optive::opcode::FunctionObject>(),std::mem::align_of::<optive::opcode::FunctionObject>(),
        std::mem::size_of::<Vm>(),std::mem::size_of::<optive::RuntimeError>());
    drop(Vm::with_workers(1));
    let mut vm=record("VM creation",|| Vm::with_workers(1));
    let source="func add(x) { x+1 }\nvar x=0\nloop (10000) { x=add(x) }\nx";
    drop(optive::compile(source).unwrap());
    let program=record("compile",|| optive::compile(source).unwrap());
    vm.load_program(program).unwrap();
    assert_eq!(vm.run().unwrap().print_string(),"10000");
    vm.reset_script_bindings();
    let result=record("native calls",|| vm.run().unwrap());
    assert_eq!(result.print_string(),"10000");
}
