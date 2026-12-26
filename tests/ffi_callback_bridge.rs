#![cfg(not(target_os = "android"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use optive::{value::Value, vm::Vm};
use std::{path::PathBuf, sync::OnceLock};

fn library() -> PathBuf {
    static LIB: OnceLock<PathBuf> = OnceLock::new();
    LIB.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("thread_callbacks");
        std::fs::create_dir_all(&dir).unwrap();
        let source =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/thread_callbacks.c");
        let output = dir.join(if cfg!(windows) {
            "callbacks.dll"
        } else if cfg!(target_os = "macos") {
            "libcallbacks.dylib"
        } else {
            "libcallbacks.so"
        });
        let mut build = cc::Build::new();
        let rustc = std::process::Command::new("rustc")
            .arg("-vV")
            .output()
            .unwrap();
        let version = String::from_utf8(rustc.stdout).unwrap();
        let host = version
            .lines()
            .find_map(|line| line.strip_prefix("host: "))
            .unwrap();
        build
            .cargo_metadata(false)
            .target(host)
            .host(host)
            .opt_level(1)
            .out_dir(&dir);
        let compiler = build.get_compiler();
        let mut command = compiler.to_command();
        if compiler.is_like_msvc() {
            command
                .arg("/LD")
                .arg(&source)
                .arg(format!("/Fo{}", dir.join("callbacks.obj").display()))
                .arg("/link")
                .arg(format!("/IMPLIB:{}", dir.join("callbacks.lib").display()))
                .arg(format!("/OUT:{}", output.display()));
        } else {
            command
                .arg(if cfg!(target_os = "macos") {
                    "-dynamiclib"
                } else {
                    "-shared"
                })
                .args(["-fPIC", "-pthread"])
                .arg(source)
                .arg("-o")
                .arg(&output);
        }
        let result = command.output().unwrap();
        assert!(
            result.status.success(),
            "C compiler: {}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        output
    })
    .clone()
}

fn header() -> String {
    format!(
        r#"
import std.language.{{ C }}
let lib = C.frompath({path:?})
extern(lib, "call_thread") func call_thread(implicit cb: C.types.void_ptr, implicit n: C.types.int32_t) -> C.types.int32_t : num.(i32.(_)) ...
extern(lib, "call_inline") func call_inline(implicit cb: C.types.void_ptr, implicit n: C.types.int32_t) -> C.types.int32_t : num.(i32.(_)) ...
extern(lib, "call_many") func call_many(implicit cb: C.types.void_ptr, implicit n: C.types.int32_t) -> C.types.int32_t : num.(i32.(_)) ...
extern(lib, "call_double") func call_double(implicit cb: C.types.void_ptr, implicit n: C.types.double) -> C.types.double : num.(f64.(_)) ...
extern(lib, "call_float") func call_float(implicit cb: C.types.void_ptr, implicit n: C.types.float) -> C.types.float : num.(f32.(_)) ...
extern(lib, "call_bytes") func call_bytes(implicit cb: C.types.void_ptr) ...
extern(lib, "start_later") func start_later(implicit cb: C.types.void_ptr) ...
extern(lib, "release_later") func release_later() ...
extern(lib, "join_later") func join_later() ...
"#,
        path = library().to_string_lossy().replace('\\', "/")
    )
}

fn run(workers: usize, body: &str) -> Value {
    let mut vm = Vm::with_workers(workers).with_ffi_threads(4);
    optive::run_source_in_vm(&mut vm, &(header() + body), "<callback-bridge>").unwrap()
}

#[test]
fn cross_thread_requests_can_suspend_allocate_and_return() {
    for workers in [1, 4] {
        let result = run(
            workers,
            r#"
let bridge = C.callback_bridge()
func handler(n) { std.time.sleep_ms(1)
    gc()
    return n + 1 }
let cb = bridge.callback(handler, [C.types.int32_t], C.types.int32_t, {"mode":"request", "default":-1})
let runner = go bridge.run()
while (not bridge.running()) { suspend }
let work = go call_many(cb[0], 41)
let result = await work
C.callback_free(cb[1])
bridge.close()
await runner
result
"#,
        );
        assert_eq!(result.display_string(), "336");
    }
}

#[test]
fn registered_closure_keeps_its_local_capture_alive_through_gc() {
    assert_eq!(run(1, r#"
let bridge = C.callback_bridge()
func register_closure(owner) {
    let captured = [41]
    return owner.callback(do(n) { gc()
        return captured[0] + n }, [C.types.int32_t], C.types.int32_t, {"mode":"request", "default":-1})
}
let cb = register_closure(bridge)
gc()
let runner = go bridge.run()
while (not bridge.running()) { suspend }
let work = go call_thread(cb[0], 1)
let result = await work
C.callback_free(cb[1])
bridge.close()
await runner
result
"#).display_string(), "42");
}

#[test]
fn inline_request_and_float_return_abis() {
    assert_eq!(run(1,r#"
let bridge = C.callback_bridge()
let i = bridge.callback(do(n) { n + 2 }, [C.types.int32_t], C.types.int32_t, {"mode":"request", "default":-1})
let d = bridge.callback(do(n) { f64.(num.(n) * 2) }, [C.types.double], C.types.double, {"mode":"request", "default":f64.(0)})
let f = bridge.callback(do(n) { f32.(num.(n) * 3) }, [C.types.float], C.types.float, {"mode":"request", "default":f32.(0)})
let result = call_inline(i[0], 40) == 42 and call_double(d[0], 3) == 6 and call_float(f[0], 3) == 9
let runner = go bridge.run()
while (not bridge.running()) { suspend }
let queued = go call_double(d[0], 3)
let queued_result = await queued
bridge.close()
await runner
result and queued_result == 6
"#).display_string(), "true");
}

#[test]
fn asynchronous_notifications_copy_buffers_before_c_returns() {
    assert_eq!(run(1,r#"
let bridge = C.callback_bridge()
let result = Channel(1)
let cb = bridge.callback(do(data, size) { gc()
    result.send(data) }, [C.types.void_ptr, C.types.size_t], C.types.void, {"mode":"notify", "buffers":{"0":1}})
let runner = go bridge.run()
while (not bridge.running()) { suspend }
let work = go call_bytes(cb[0])
await work
let copied = result.recv()
bridge.close()
await runner
copied == b"abc"
"#).display_string(), "true");
}

#[test]
fn handler_errors_and_absent_runner_return_default_with_diagnostics() {
    assert_eq!(run(1,r#"
let bridge = C.callback_bridge()
let cb = bridge.callback(do(n) { throw ValueError("callback failure") }, [C.types.int32_t], C.types.int32_t, {"mode":"request", "default":-7})
let absent = go call_thread(cb[0], 1)
let first = await absent
let runner = go bridge.run()
while (not bridge.running()) { suspend }
let failure = go call_thread(cb[0], 1)
let second = await failure
bridge.close()
await runner
first == -7 and second == -7 and len(bridge.errors()) >= 2
"#).display_string(), "true");
}

#[test]
fn late_callback_after_vm_destruction_uses_tombstone() {
    let mut vm = Vm::with_workers(1);
    let value = optive::run_source_in_vm(&mut vm, r#"
import std.language.{ C }
let bridge = C.callback_bridge()
let cb = bridge.callback(do(n) { n + 1 }, [C.types.int32_t], C.types.int32_t, {"mode":"request", "default":-9})
cb[0]
"#, "<callback-drop>").unwrap();
    let Value::Ptr(pointer) = value else {
        panic!("expected callback pointer")
    };
    drop(vm);
    let callback: unsafe extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(pointer) };
    assert_eq!(unsafe { callback(41) }, -9);
}

#[test]
fn timeout_and_close_wake_native_waiters() {
    assert_eq!(run(1,r#"
let bridge = C.callback_bridge()
let cb = bridge.callback(do(n) { std.time.sleep_ms(100)
    return n }, [C.types.int32_t], C.types.int32_t, {"mode":"request", "default":-3, "timeout_ms":5})
let runner = go bridge.run()
while (not bridge.running()) { suspend }
let work = go call_thread(cb[0], 42)
let result = await work
bridge.close()
await runner
result == -3 and len(bridge.errors()) > 0
"#).display_string(), "true");
}

#[test]
fn queue_overflow_is_bounded_and_freed_pointer_stays_callable() {
    assert_eq!(
        run(
            1,
            r#"
let bridge = C.callback_bridge({"capacity":1})
let cb = bridge.callback(do(n) { std.time.sleep_ms(10)
    return n }, [C.types.int32_t], C.types.int32_t, {"mode":"request", "default":-1})
let runner = go bridge.run()
while (not bridge.running()) { suspend }
let work = go call_many(cb[0], 42)
let result = await work
C.callback_free(cb[1])
let late = call_inline(cb[0], 42)
bridge.close()
await runner
result <= 336 and late == -1 and len(bridge.errors()) > 0
"#
        )
        .display_string(),
        "true"
    );
}

#[test]
fn nested_ffi_rejects_outer_serial_lock_instead_of_deadlocking() {
    let source = header()
        + r#"
let bridge = C.callback_bridge()
var pointer = none
func handler(n) { return call_inline(pointer, n) }
let cb = bridge.callback(handler, [C.types.int32_t], C.types.int32_t, {"mode":"request", "default":-11})
pointer = cb[0]
let runner = go bridge.run()
while (not bridge.running()) { suspend }
let work = go call_thread(pointer, 42)
let result = await work
bridge.close()
await runner
result == -11 and len(bridge.errors()) > 0
"#;
    let mut vm = Vm::with_workers(1)
        .with_ffi_threads(2)
        .with_ffi_serial(true);
    assert_eq!(
        optive::run_source_in_vm(&mut vm, &source, "<nested-callback>")
            .unwrap()
            .display_string(),
        "true"
    );
}

#[test]
fn notification_arrives_after_the_registration_call_returned() {
    assert_eq!(run(1, r#"
let bridge = C.callback_bridge()
let channel = Channel(1)
let cb = bridge.callback(do(n) { channel.send(n) }, [C.types.int32_t], C.types.void, {"mode":"notify"})
start_later(cb[0])
let runner = go bridge.run()
while (not bridge.running()) { suspend }
release_later()
let received = channel.recv()
let joined = go join_later()
await joined
bridge.close()
await runner
received
"#).display_string(), "42");
}

#[test]
fn close_cancels_active_handler_and_releases_waiting_c_thread() {
    assert_eq!(
        run(
            1,
            r#"
let bridge = C.callback_bridge()
let entered = Channel(1)
let cb = bridge.callback(do(n) { entered.send(true)
    std.time.sleep_ms(60000)
    return n }, [C.types.int32_t], C.types.int32_t, {"mode":"request", "default":-13})
let runner = go bridge.run()
while (not bridge.running()) { suspend }
let work = go call_thread(cb[0], 42)
entered.recv()
bridge.close()
let result = await work
await runner
result
"#
        )
        .display_string(),
        "-13"
    );
}

#[test]
fn inline_handler_failure_does_not_corrupt_callers_frames() {
    assert_eq!(run(1, r#"
let bridge = C.callback_bridge()
let bad = bridge.callback(do(n) { throw ValueError("failed inline") }, [C.types.int32_t], C.types.int32_t, {"mode":"request", "default":-17})
let suspending = bridge.callback(do(n) { suspend
    return n }, [C.types.int32_t], C.types.int32_t, {"mode":"request", "default":-19})
let first = call_inline(bad[0], 1)
let second = call_inline(suspending[0], 1)
func ordinary(n) { return n + 1 }
let normal = ordinary(41)
bridge.close()
first == -17 and second == -19 and normal == 42
"#).display_string(), "true");
}
