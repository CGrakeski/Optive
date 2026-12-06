"""Measure four execution models in fresh randomized sessions and plot CIs.

Run this file, not an interactive notebook: multiprocessing uses spawn.
Matplotlib and SciPy are imported only by the parent after measurement.
"""
import argparse
import asyncio
from concurrent.futures import ProcessPoolExecutor, ThreadPoolExecutor
from contextlib import ExitStack
import csv
from datetime import datetime, timezone
import hashlib
import json
import math
import multiprocessing
import os
from pathlib import Path
import platform
import random
import statistics
import subprocess
import sys
import threading
from time import perf_counter_ns

from python_workloads import run_async, run_multiprocessing, run_threads, simulate

HERE = Path(__file__).resolve().parent
METHODS = ("optive", "asyncio", "thread", "multiprocessing")
LABELS = {
    "optive": "Optive + Python threads",
    "asyncio": "Pure Python / asyncio",
    "thread": "Pure Python / threads",
    "multiprocessing": "Pure Python / multiprocessing",
}


def _process_ready(barrier):
    simulate(1, 1000)
    barrier.wait(timeout=60)


def _thread_ready(barrier, compute):
    compute(1, 1000)
    barrier.wait(timeout=60)


def _session(config):
    """One independent process owns fresh, warmed pools and one Optive engine."""
    import optive

    rng = random.Random(config["seed"])
    workers = config["workers"]
    context = multiprocessing.get_context("spawn")
    with ExitStack() as stack:
        engine = stack.enter_context(optive.Engine())
        compute = engine.load(str(HERE / "workloads.tive")).simulate
        mixed_pool = stack.enter_context(ThreadPoolExecutor(workers))
        pure_pool = stack.enter_context(ThreadPoolExecutor(workers))
        processes = stack.enter_context(ProcessPoolExecutor(
            workers, mp_context=context, initializer=_process_ready,
            initargs=(context.Barrier(workers),),
        ))
        loop = asyncio.new_event_loop()
        stack.callback(loop.close)
        # A barrier forces every worker to start before timing. This also warms
        # the bridge and the pure-Python kernel on every worker.
        for pool, kernel in ((mixed_pool, compute), (pure_pool, simulate)):
            barrier = threading.Barrier(workers)
            futures = [pool.submit(_thread_ready, barrier, kernel) for _ in range(workers)]
            for future in futures:
                future.result(timeout=60)
        list(processes.map(simulate_job_for_warmup, range(workers), chunksize=1))
        runners = {
            "optive": lambda jobs: list(mixed_pool.map(lambda job: compute(*job), jobs)),
            "asyncio": lambda jobs: loop.run_until_complete(run_async(jobs)),
            "thread": lambda jobs: run_threads(pure_pool, jobs),
            "multiprocessing": lambda jobs: run_multiprocessing(processes, jobs),
        }
        warm_jobs = [(seed, 1000) for seed in range(1, config["jobs"] + 1)]
        expected_warm = [simulate(*job) for job in warm_jobs]
        for run in runners.values():
            if run(warm_jobs) != expected_warm:
                raise AssertionError("warmup checksums differ")
        sizes = list(config["rounds"])
        rng.shuffle(sizes)
        measurements = []
        for rounds in sizes:
            jobs = [(seed, rounds) for seed in range(1, config["jobs"] + 1)]
            expected = config["expected"][str(rounds)]
            order = list(METHODS)
            rng.shuffle(order)
            batch = config["batches"].get(str(rounds), 1)
            for position, method in enumerate(order):
                started = perf_counter_ns()
                results = [runners[method](jobs) for _ in range(batch)]
                elapsed = (perf_counter_ns() - started) / 1e9
                # Check every result outside the timed region; no discarded runs.
                if any(result != expected for result in results):
                    raise AssertionError(f"checksum mismatch: {method}, {rounds}")
                measurements.append({
                    "block": config["block"], "method": method,
                    "rounds_per_job": rounds, "total_scenarios": rounds * config["jobs"],
                    "position": position, "batch_size": batch,
                    "batch_seconds": elapsed, "seconds": elapsed / batch,
                })
        native = getattr(optive, "_native", None)
        return {"measurements": measurements,
                "backend": str(getattr(native, "__file__", "unknown"))}


def simulate_job_for_warmup(seed):
    return simulate(seed + 1, 1000)


def _launch(config):
    result = subprocess.run(
        [sys.executable, str(Path(__file__).resolve()), "--session"],
        input=json.dumps(config), text=True, encoding="utf-8", errors="replace",
        capture_output=True, timeout=600,
    )
    if result.returncode:
        raise RuntimeError(f"measurement session failed ({result.returncode}):\n{result.stderr}")
    return json.loads(result.stdout)


def summarize(records, rounds, looks, confidence):
    from scipy.stats import t

    # Bonferroni covers all plotted means AND every predeclared precision look.
    # A single CI per independent session, never one CI per inner batch repeat.
    family = len(METHODS) * len(rounds) * len(looks)
    alpha = (1 - confidence) / family
    summaries = []
    for size in rounds:
        for method in METHODS:
            group = [r for r in records if r["rounds_per_job"] == size and r["method"] == method]
            values = [r["seconds"] for r in group]
            mean = statistics.mean(values)
            sd = statistics.stdev(values)
            critical = float(t.isf(alpha / 2, len(values) - 1))
            half = critical * sd / math.sqrt(len(values))
            summaries.append({
                "method": method, "rounds_per_job": size,
                "total_scenarios": group[0]["total_scenarios"], "samples": len(values),
                "mean_seconds": mean, "stdev_seconds": sd,
                "ci_low_seconds": mean - half, "ci_high_seconds": mean + half,
                "ci_half_seconds": half, "relative_half_width": half / mean,
                "batch_size": group[0]["batch_size"],
            })
    return summaries


def save_results(output, report):
    output.mkdir(parents=True, exist_ok=True)
    temporary = output / "results.json.tmp"
    temporary.write_text(json.dumps(report, indent=2), encoding="utf-8")
    temporary.replace(output / "results.json")
    for filename, rows in (("raw.csv", report["measurements"]),
                           ("summary.csv", report.get("summary", []))):
        if rows:
            with (output / filename).open("w", newline="", encoding="utf-8") as stream:
                writer = csv.DictWriter(stream, fieldnames=list(rows[0]))
                writer.writeheader()
                writer.writerows(rows)


def plot_results(output, report, show=False):
    import matplotlib
    if not show:
        matplotlib.use("Agg")
    import matplotlib.pyplot as plt
    from matplotlib.ticker import FuncFormatter

    plt.rcParams.update({"font.family": "DejaVu Sans", "font.size": 11,
                         "axes.spines.top": False, "axes.spines.right": False})
    fig, ax = plt.subplots(figsize=(12, 7.6), layout="constrained")
    colors = ("#087f76", "#c87813", "#9454ad", "#3677b5")
    for method, color, marker, style in zip(
        METHODS, colors, ("o", "s", "^", "D"), ("-", "--", ":", "-.")
    ):
        rows = [r for r in report["summary"] if r["method"] == method]
        x = [r["total_scenarios"] for r in rows]
        y = [r["mean_seconds"] for r in rows]
        half = [r["ci_half_seconds"] for r in rows]
        ax.errorbar(x, y, yerr=half, label=LABELS[method], color=color,
                    marker=marker, linestyle=style, linewidth=2, markersize=5, capsize=4)
        ax.fill_between(x, [r["ci_low_seconds"] for r in rows],
                        [r["ci_high_seconds"] for r in rows], color=color, alpha=0.10)
    metadata = report["metadata"]
    ax.set_title("CPU workloads: Optive + Python vs. pure Python\n"
                 f"{metadata['jobs']} jobs | {metadata['workers']} workers | "
                 f"CPython {metadata['python'].split()[0]} (GIL enabled)", loc="left", pad=16)
    ax.set_xlabel("Data size: total simulated scenarios (millions)", labelpad=10)
    ax.xaxis.set_major_formatter(FuncFormatter(lambda x, _: f"{x / 1e6:g}"))
    ax.set_ylabel("Mean wall time per workload (seconds)")
    ax.set_ylim(bottom=0)
    ax.grid(axis="y", alpha=0.22)
    ax.legend(loc="upper left", frameon=False)
    worst = max(r["relative_half_width"] for r in report["summary"])
    session_description = metadata.get("session_description", f"{report['blocks']} independent sessions")
    caption = (
        f"{session_description}; {metadata['confidence']:.0%} simultaneous "
        "mean CIs (Bonferroni across sizes, methods and planned looks).\n"
        f"Largest CI half-width: {worst:.1%} of mean; target: "
        f"{metadata['relative_ci_target']:.0%}. "
        "Warmed runtimes/pools; submission, bridge/IPC and result collection included."
    )
    if metadata.get("measurement_note"):
        caption += "\n" + metadata["measurement_note"]
    fig.supxlabel(caption, fontsize=9, color="#475569")
    for suffix in ("png", "svg", "pdf"):
        fig.savefig(output / f"comparison.{suffix}", dpi=180)
    if show:
        plt.show()
    plt.close(fig)


def main():
    if "--session" in sys.argv:
        print(json.dumps(_session(json.load(sys.stdin))))
        return
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--workers", type=int, default=min(4, os.cpu_count() or 1))
    parser.add_argument("--jobs", type=int, default=8)
    parser.add_argument("--rounds", default="10000,25000,50000,100000,250000,500000")
    parser.add_argument("--looks", default="30,60,120", help="predeclared independent-session counts")
    parser.add_argument("--relative-ci", type=float, default=0.05)
    parser.add_argument("--confidence", type=float, default=0.95)
    parser.add_argument("--min-sample-seconds", type=float, default=0.1)
    parser.add_argument("--seed", type=int, default=20261019)
    parser.add_argument("--output", type=Path, default=HERE / "benchmark_results")
    parser.add_argument("--show", action="store_true")
    parser.add_argument("--plot-only", type=Path, help="redraw an existing results.json without remeasurement")
    args = parser.parse_args()
    output = args.output.resolve()
    if args.plot_only:
        report = json.loads(args.plot_only.read_text(encoding="utf-8"))
        output.mkdir(parents=True, exist_ok=True)
        plot_results(output, report, args.show)
        return
    try:
        rounds = sorted(set(int(x) for x in args.rounds.split(",")))
        looks = sorted(set(int(x) for x in args.looks.split(",")))
    except ValueError:
        parser.error("rounds and looks must be comma-separated integers")
    if min(args.workers, args.jobs, *rounds) < 1 or min(looks) < 3:
        parser.error("positive workers/jobs/rounds and at least 3 sessions are required")
    if not (0 < args.relative_ci < 1 and 0 < args.confidence < 1 and args.min_sample_seconds > 0):
        parser.error("invalid confidence, precision target, or sample duration")
    if sys.implementation.name != "cpython" or not getattr(sys, "_is_gil_enabled", lambda: True)():
        parser.error("this comparison requires regular GIL-enabled CPython")
    # Fail before expensive measurements if plotting/statistical dependencies are missing.
    import matplotlib
    import scipy
    config = {
        "workers": args.workers, "jobs": args.jobs, "rounds": rounds,
        "batches": {}, "seed": args.seed, "block": 0,
        "expected": {str(n): [simulate(seed, n) for seed in range(1, args.jobs + 1)] for n in rounds},
    }
    print("Calibrating identical batch sizes for all four methods...", flush=True)
    pilot = _launch(config)
    for n in rounds:
        fastest = min(r["seconds"] for r in pilot["measurements"] if r["rounds_per_job"] == n)
        config["batches"][str(n)] = max(1, math.ceil(args.min_sample_seconds / fastest))
    report = {
        "metadata": {
            "created_utc": datetime.now(timezone.utc).isoformat(),
            "python": sys.version, "python_executable": sys.executable,
            "platform": platform.platform(), "cpu": platform.processor(),
            "logical_cpus": os.cpu_count(), "workers": args.workers, "jobs": args.jobs,
            "backend": pilot["backend"], "multiprocessing_start_method": "spawn",
            "rounds": rounds, "batches": config["batches"], "seed": args.seed,
            "planned_looks": looks, "confidence": args.confidence,
            "relative_ci_target": args.relative_ci, "min_sample_seconds": args.min_sample_seconds,
            "timing": "steady-state wall clock; setup/warmup/checking excluded; submission/bridge/IPC/results included",
            "ci_method": "Student t over independent sessions; Bonferroni across every mean and planned look",
            "matplotlib_version": matplotlib.__version__, "scipy_version": scipy.__version__,
            "kernel_sha256": {name: hashlib.sha256((HERE / name).read_bytes()).hexdigest()
                              for name in ("workloads.tive", "python_workloads.py")},
        },
        "pilot": pilot["measurements"], "measurements": [], "blocks": 0,
        "precision_target_met": False, "status": "running",
    }
    save_results(output, report)
    for block in range(1, max(looks) + 1):
        config.update(block=block, seed=args.seed + block)
        measured = _launch(config)
        report["measurements"].extend(measured["measurements"])
        report["blocks"] = block
        print(f"Session {block}/{max(looks)} complete", flush=True)
        if block in looks:
            report["summary"] = summarize(report["measurements"], rounds, looks, args.confidence)
            worst = max(r["relative_half_width"] for r in report["summary"])
            report["precision_target_met"] = worst <= args.relative_ci
            print(f"  largest simultaneous CI half-width: {worst:.2%}; target {args.relative_ci:.2%}", flush=True)
        save_results(output, report)
        if report["precision_target_met"]:
            break
    report["status"] = "complete"
    save_results(output, report)
    plot_results(output, report, args.show)
    print(f"Saved chart and raw measurements to {output}", flush=True)
    if not report["precision_target_met"]:
        print("Precision target was NOT met; the chart retains the measured uncertainty.", file=sys.stderr)
        raise SystemExit(2)


if __name__ == "__main__":
    multiprocessing.freeze_support()
    main()
