"""Python entry point: Python -> Optive -> Python, then Python -> Optive."""
from pathlib import Path
from concurrent.futures import ThreadPoolExecutor
from time import perf_counter
import argparse
import os

import optive
import sales_io


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--workers", type=int, default=min(4, os.cpu_count() or 1))
    parser.add_argument("--jobs", type=int, default=8)
    parser.add_argument("--rounds", type=int, default=500_000)
    args = parser.parse_args()
    if min(args.workers, args.jobs, args.rounds) < 1:
        parser.error("workers, jobs, and rounds must be positive")
    orders = sales_io.read_orders()
    with optive.Engine() as engine:
        pricing = engine.load(str(Path(__file__).with_name("pricing.tive")))
        total = pricing.checkout(orders, sales_io.bulk_discount)
        assert total == 210450, total
        sales_io.print_receipt(orders, total)

        # Python retains an Optive function and calls it after checkout returns.
        subtotal = pricing.subtotal
        assert subtotal(orders[0]) == 59800
        # Shared object: changing the original Python dict is visible to Optive.
        orders[0]["quantity"] = 1
        assert subtotal(orders[0]) == 29900
        print("Shared update: Keyboard x 1 = 299.00")

        workloads = engine.load(str(Path(__file__).with_name("workloads.tive")))
        simulate = workloads.simulate
        simulate(1, 1000)  # Warm up module/function dispatch before timing.
        seeds = range(1, args.jobs + 1)
        started = perf_counter()
        serial = [simulate(seed, args.rounds) for seed in seeds]
        serial_seconds = perf_counter() - started
        # Threads only dispatch. All expensive arithmetic runs in Optive,
        # and the bridge releases the GIL while each call executes.
        with ThreadPoolExecutor(max_workers=args.workers) as pool:
            list(pool.map(lambda _: None, range(args.workers)))
            started = perf_counter()
            parallel = list(pool.map(lambda seed: simulate(seed, args.rounds), seeds))
            parallel_seconds = perf_counter() - started
        assert parallel == serial, (parallel, serial)
        print(f"CPU jobs: {args.jobs}, rounds/job: {args.rounds}, workers: {args.workers}")
        print(f"Optive serial:   {serial_seconds:.3f}s")
        print(f"Optive parallel: {parallel_seconds:.3f}s")
        print(f"Measured speedup: {serial_seconds / parallel_seconds:.2f}x")
        print(f"Checksums match: {parallel == serial}")


if __name__ == "__main__":
    main()
