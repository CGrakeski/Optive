#!/usr/bin/env python3
"""Report process latency, throughput and peak child RSS; no timing pass/fail gate."""
import argparse
import json
import os
from pathlib import Path
import platform
import statistics
import subprocess
import time


ROOT = Path(__file__).resolve().parents[1]


def default_binary() -> Path:
    target = Path(os.environ.get("CARGO_TARGET_DIR", "target"))
    if not target.is_absolute():
        target = ROOT / target
    return target / "release" / ("Optive.exe" if os.name == "nt" else "Optive")


def percentile(values, quantile):
    values = sorted(values)
    position = (len(values) - 1) * quantile
    lo = int(position)
    hi = min(lo + 1, len(values) - 1)
    return values[lo] + (values[hi] - values[lo]) * (position - lo)


def windows_peak_rss(process):
    if os.name != "nt":
        return None
    import ctypes
    from ctypes import wintypes
    class Counters(ctypes.Structure):
        _fields_ = [("cb", wintypes.DWORD), ("faults", wintypes.DWORD)] + [
            (name, ctypes.c_size_t) for name in (
                "peak_working_set", "working_set", "peak_paged", "paged",
                "peak_nonpaged", "nonpaged", "pagefile", "peak_pagefile")]
    counters = Counters()
    counters.cb = ctypes.sizeof(counters)
    query = ctypes.WinDLL("psapi", use_last_error=True).GetProcessMemoryInfo
    query.argtypes = [wintypes.HANDLE, ctypes.POINTER(Counters), wintypes.DWORD]
    query.restype = wintypes.BOOL
    if query(wintypes.HANDLE(int(process._handle)), ctypes.byref(counters), counters.cb):
        return counters.peak_working_set
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=default_binary())
    parser.add_argument("--samples", type=int, default=20)
    parser.add_argument("--output", type=Path, default=Path("target/runtime-cost.json"))
    args = parser.parse_args()
    if args.samples < 2:
        parser.error("--samples must be at least 2")
    workloads = {
        "arithmetic": (10000, "var n = 0\nloop (10000) { n = n + 1 }\nn", "10000"),
        "sqlite": (100, 'let db = std.sqlite.open(":memory:")\ndb.execute("CREATE TABLE t(n)")\nloop (100) { db.execute("INSERT INTO t VALUES (1)") }\nlet rows = db.query("SELECT count(*) AS n FROM t")\ndb.close()\nrows[0]["n"]', "100"),
        "http": (16, 'let s = std.http.listen(0)\nlet runner = go s.serve(do(req) { return {"body":"ok"} })\nlet url = "http://" + s.address() + "/"\nlet tasks = [go std.http.get(url) for (i in std.math.range(16))]\nvar n = 0\nfor (task in tasks) { if ((await task)["body"] == "ok") { n = n + 1 } }\ns.close()\nawait runner\nn', "16"),
    }
    report = {"platform": platform.platform(), "cpu_count": os.cpu_count(), "samples": args.samples, "binary": str(args.binary.resolve()), "workers": 1,
              "latency_scope": "process creation through exit, including compilation and startup",
              "version": subprocess.check_output([str(args.binary.resolve()), "--version"], text=True).strip(), "workloads": {}}
    peaks = []
    for name, (operations, source, expected) in workloads.items():
        elapsed = []
        for _ in range(args.samples):
            started = time.perf_counter()
            with subprocess.Popen([str(args.binary.resolve()), "--quiet", "-c", source], env={**os.environ, "OPTIVE_WORKERS": "1"}, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as process:
                try:
                    stdout, stderr = process.communicate(timeout=30)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.communicate()
                    raise
                peak = windows_peak_rss(process)
                if peak is not None:
                    peaks.append(peak)
                if process.returncode:
                    raise subprocess.CalledProcessError(process.returncode, process.args, stdout, stderr)
            duration = time.perf_counter() - started
            if stdout.strip() != expected:
                raise RuntimeError(f"{name}: unexpected output {stdout!r}; stderr={stderr!r}")
            elapsed.append(duration)
        report["workloads"][name] = {
            "operations_per_run": operations, "operations_per_second": operations / statistics.mean(elapsed),
            "p50_ms": percentile(elapsed, .50) * 1000, "p95_ms": percentile(elapsed, .95) * 1000,
            "p99_ms": percentile(elapsed, .99) * 1000, "raw_seconds": elapsed,
        }
    try:
        import resource
        rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
        report["peak_child_rss_bytes"] = rss if platform.system() == "Darwin" else rss * 1024
        report["rss_scope"] = "maximum child RSS across the entire report, including version query"
    except ImportError:
        report["peak_child_rss_bytes"] = max(peaks) if peaks else None
        report["rss_scope"] = "maximum child peak working set across measured workloads" if peaks else "unavailable on this platform"
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(args.output)


if __name__ == "__main__":
    main()
