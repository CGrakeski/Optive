#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use optive::vm::Vm;

#[test]
fn managed_http_runs_suspending_handlers_and_releases_listener() {
    for workers in [1, 4] {
        let mut vm = Vm::with_workers(workers).with_suspend_budget(64);
        let source = r#"
let server = std.http.listen(0)
let addr = server.address()
func handler(req) {
    std.time.sleep_ms(2)
    gc()
    return { "body": req["path"] }
}
let service = go server.serve(handler)
let first = go std.http.get("http://" + addr + "/first")
let second = go std.http.get("http://" + addr + "/second")
let a = await first
let b = await second
server.close()
server.close()
await service
a["body"] == "/first" and b["body"] == "/second"
"#;
        assert_eq!(
            optive::run_source_in_vm(&mut vm, source, "<managed-http>")
                .unwrap()
                .display_string(),
            "true"
        );
    }
}

#[test]
fn managed_http_reports_private_errors_and_cancels_idle_service() {
    let mut vm = Vm::with_workers(1);
    let source = r#"
let server = std.http.listen("127.0.0.1", 0)
let service = go server.serve(do(req) { throw ValueError("private server detail") })
let response = std.http.get("http://" + server.address() + "/")
service.cancel()
var cancelled = false
try { await service } catch (e: Cancelled) { cancelled = true }
server.close()
cancelled and response["status"] == 500 and response["body"] == "Internal Server Error"
"#;
    assert_eq!(
        optive::run_source_in_vm(&mut vm, source, "<managed-http-error>")
            .unwrap()
            .display_string(),
        "true"
    );
}

#[test]
fn managed_http_checks_permissions_and_lifecycle() {
    let mut vm = Vm::with_workers(1);
    vm.caps = optive::caps::Capabilities::sandbox(Vec::new());
    assert!(
        optive::run_source_in_vm(&mut vm, "std.http.listen(0)", "<http-caps>")
            .unwrap_err()
            .to_string()
            .contains("sandbox")
    );
    assert_eq!(optive::run_source("let server = std.http.listen(0)\nserver.close()\nvar rejected = false\ntry { server.serve(do(req) { 42 }) } catch (e: IOError) { rejected = true }\nrejected").unwrap().display_string(), "true");
}

#[test]
fn more_clients_than_io_threads_do_not_starve_server_reads() {
    let source = r#"
let server = std.http.listen(0)
let service = go server.serve(do(req) { return {"body": "ok"} })
let url = "http://" + server.address() + "/"
let tasks = [go std.http.get(url) for (i in std.math.range(16))]
var count = 0
for (task in tasks) { if ((await task)["body"] == "ok") { count = count + 1 } }
server.close()
await service
count
"#;
    let mut vm = Vm::with_workers(1);
    assert_eq!(
        optive::run_source_in_vm(&mut vm, source, "<http-pool-starvation>")
            .unwrap()
            .display_string(),
        "16"
    );
}

#[test]
fn dropping_vm_releases_an_idle_listener() {
    let mut vm = Vm::with_workers(1);
    let optive::value::Value::Text(address) = optive::run_source_in_vm(
        &mut vm,
        "let server = std.http.listen(0)\nserver.address()",
        "<http-drop>",
    )
    .unwrap() else {
        panic!("expected address text")
    };
    drop(vm);
    let listener = std::net::TcpListener::bind(&address).unwrap();
    drop(listener);
}
