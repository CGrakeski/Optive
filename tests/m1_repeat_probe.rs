//! 临时诊断：定位 M:1 下并行素数脚本的 WaitGroup 死锁条件。

use optive::run_source_in_vm;
use optive::vm::Vm;

fn src(to: u32, workers: u32) -> String {
    format!(
        r#"
const FROM = 2
const TO = {to}
const WORKERS = {workers}
func is_prime(n) {{
  if (n < 2) {{ return false }}
  if (n == 2) {{ return true }}
  if (n % 2 == 0) {{ return false }}
  var d = 3
  loop {{
    if (d * d > n) {{ break }}
    if (n % d == 0) {{ return false }}
    d = d + 2
  }}
  return true
}}
func worker(id, lo, hi, box, wg) {{
  var n = lo
  var local = 0
  loop {{
    if (n > hi) {{ break }}
    if (is_prime(n)) {{ local = local + 1 }}
    n = n + 1
  }}
  let g = box.lock()
  var rows = g.get()
  rows.append(local)
  g.set(rows)
  g.unlock()
  wg.done()
}}
func start_worker(id, lo, hi, box, wg) {{
  go do {{ worker(id, lo, hi, box, wg) }}
}}
let box = Mutex([])
let wg = WaitGroup(WORKERS)
let span = TO - FROM + 1
let chunk = span / WORKERS
var wid = 0
loop (WORKERS) {{
  let lo = FROM + wid * chunk
  let hi = lo + chunk - 1
  start_worker(wid, lo, hi, box, wg)
  wid = wid + 1
}}
wg.wait()
"ok"
"#
    )
}

#[test]
fn probe_combinations() {
    // 抑制 panic 回显，保持结果表清晰。
    std::panic::set_hook(Box::new(|_| {}));
    let cases = [
        (10001u32, 8u32),
        (10001, 4),
        (10001, 2),
        (10001, 1),
        (8001, 8),
        (7001, 8),
        (6001, 8),
        (5001, 8),
    ];
    for (to, workers) in cases {
        let code = src(to, workers);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut vm = Vm::with_workers(1);
            run_source_in_vm(&mut vm, &code, "<probe>")
        }));
        match result {
            Ok(Ok(v)) => println!("TO={to} W={workers} => ok ({})", v.display_string()),
            Ok(Err(e)) => println!(
                "TO={to} W={workers} => ERR {}",
                e.message().lines().last().unwrap_or("")
            ),
            Err(_) => println!("TO={to} W={workers} => PANIC/DEADLOCK"),
        }
    }
}
