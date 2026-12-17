"""Measure one embedded stream in a fresh process with a prebuilt fixture."""

import argparse
import asyncio
import json
import platform
import resource
import sys
import time

from sparkles import Dataset, Literal, NamedNode, Quad, aio

P = NamedNode("urn:p")


def items(count):
    value = Literal("x" * 256)
    for i in range(count):
        yield Quad(NamedNode(f"urn:s{i}"), P, value)


async def measure(args):
    async with aio.Dataset(args.path) as ds:
        assert await ds.count() == args.count
        limits = {"batch_rows": args.batch_rows, "batch_bytes": args.batch_bytes}
        start = time.perf_counter_ns()
        if args.operation == "scan":
            cursor = await ds.quad_cursor(**limits)
        else:
            cursor = await ds.probe_cursor(items(args.count), **limits)
        async with cursor:
            first = await anext(cursor)
            elapsed = time.perf_counter_ns() - start
            assert first
            count = 1
            async for item in cursor:
                assert item
                count += 1
        assert count == args.count
    rss = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    print(
        json.dumps(
            {
                "host": platform.node(),
                "python": platform.python_version(),
                "operation": args.operation,
                "rows": count,
                **limits,
                "first_batch_ms": elapsed / 1e6,
                "process_peak_bytes": rss if sys.platform == "darwin" else rss * 1024,
            }
        )
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("operation", choices=["prepare", "scan", "probe"])
    parser.add_argument("path")
    parser.add_argument("--count", type=int, default=50_000)
    parser.add_argument("--batch-rows", type=int, default=1024)
    parser.add_argument("--batch-bytes", type=int, default=64 << 10)
    args = parser.parse_args()
    if args.operation == "prepare":
        with Dataset(args.path) as ds:
            if len(ds):
                parser.error("preparation needs an empty dataset")
            ds.extend(items(args.count))
    else:
        asyncio.run(measure(args))
