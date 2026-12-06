"""Three pure-Python execution models for the exact workloads.tive kernel."""
import asyncio


def simulate(seed, rounds):
    """Keep arithmetic, loop structure, and return value identical to Optive."""
    state = seed
    checksum = 0
    i = 0
    while i < rounds:
        state = (state * 48271) % 2147483647
        checksum = (checksum + state) % 1000000007
        i = i + 1
    return checksum


def simulate_job(job):
    # A module-level function is picklable with multiprocessing's spawn method.
    return simulate(*job)


async def simulate_async(seed, rounds):
    # This is CPU work with no I/O suspension points. asyncio alone does not
    # move it to another thread or process; the arithmetic stays identical.
    return simulate(seed, rounds)


async def run_async(jobs):
    return await asyncio.gather(*(simulate_async(*job) for job in jobs))


def run_threads(pool, jobs):
    return list(pool.map(simulate_job, jobs))


def run_multiprocessing(pool, jobs):
    return list(pool.map(simulate_job, jobs, chunksize=1))
