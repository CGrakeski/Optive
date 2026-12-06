#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use optive::vm::{OutputSink, Vm};
use std::{sync::mpsc, time::Duration};

#[test]
fn sqlite_lock_wait_allows_other_tasks_and_gc() {
    for workers in [1, 4] {
        let path = std::env::temp_dir().join(format!(
            "optive-sqlite-wait-{}-{workers}.db",
            std::process::id()
        ));
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("DROP TABLE IF EXISTS t; CREATE TABLE t(n); BEGIN EXCLUSIVE;")
            .unwrap();
        let (signal, progress) = mpsc::channel();
        let host = std::thread::spawn(move || {
            let advanced = progress.recv_timeout(Duration::from_secs(3)).is_ok();
            db.execute_batch("COMMIT").unwrap();
            advanced
        });
        let mut vm = Vm::with_workers(workers).with_suspend_budget(64);
        vm.set_output_sink(OutputSink::new(move |_, text| {
            if text.contains("progress") {
                let _ = signal.send(());
            }
        }));
        let source = format!(
            r#"
let db = std.sqlite.open({path:?})
let write = go db.execute("INSERT INTO t VALUES (42)")
let other = go do {{ print("progress")
    gc()
    return 1 }}
await write
await other
let rows = db.query("SELECT n FROM t")
db.close()
db.close()
rows[0]["n"]
"#,
            path = path.to_string_lossy()
        );
        let result = optive::run_source_in_vm(&mut vm, &source, "<sqlite-native-wait>");
        assert!(host.join().unwrap(), "SQLite blocked a language worker");
        assert_eq!(result.unwrap().display_string(), "42");
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn sqlite_types_transactions_and_closed_handle_errors() {
    let source = r#"
let db = std.sqlite.open(":memory:")
db.execute_batch("CREATE TABLE t(n, s, b, z)")
db.begin()
db.execute("INSERT INTO t VALUES (?, ?, ?, ?)", [42, "text", b"abc", none])
let active = db.in_transaction()
db.commit()
let rows = db.query("SELECT * FROM t")
let inactive = not db.in_transaction()
db.close()
var rejected = false
try { db.query("SELECT 1") } catch (e: IOError) { rejected = true }
active and inactive and rejected and rows[0]["n"] == 42 and rows[0]["s"] == "text" and rows[0]["b"] == b"abc" and rows[0]["z"] is none
"#;
    assert_eq!(optive::run_source(source).unwrap().display_string(), "true");
}
