"""Linux process-cold Cell 12 and ontology checks. Run only with prebuilt artifacts."""

import argparse
import json
import os
import socket
import subprocess
import sys
import tempfile
import time
from importlib.metadata import distribution
from pathlib import Path
from urllib.parse import urlencode

from local import Installation, digest

SEED = "INSERT DATA { <urn:seed> <urn:p> 1 }"
ASK = "ASK { <urn:seed> <urn:p> 1 }"
WRITE = "INSERT DATA { <urn:durable> <urn:p> 2 }"
VERIFY = "ASK { <urn:durable> <urn:p> 2 }"


def elapsed(start):
    return round((time.monotonic_ns() - start) / 1e6, 3)


def memory(fields):
    return {
        line.split(":")[0] + "_KiB": int(line.split()[1])
        for line in fields
        if line.startswith(("VmRSS:", "VmHWM:"))
    }


def server_memory(pid):
    return memory(Path(f"/proc/{pid}/status").read_text().splitlines())


def embedded(path):
    # Start the clock in the parent to include interpreter and extension startup.
    code = """
import json, sys, time
from sparkles import Dataset
path, ask, write, verify = sys.argv[1:]
with Dataset(path) as ds:
    if not ds.ask(ask):
        raise RuntimeError("missing seed")
    read = time.monotonic_ns()
    ds.update(write)
    written = time.monotonic_ns()
    with open("/proc/self/status") as stream:
        status = stream.read().splitlines()
with Dataset.open(path) as ds:
    if not ds.ask(verify):
        raise RuntimeError("missing durable write")
print(json.dumps([read, written, status]))
"""
    from sparkles import Dataset

    with Dataset(path) as ds:
        ds.update(SEED)
    start = time.monotonic_ns()
    result = subprocess.check_output(
        [sys.executable, "-I", "-c", code, path, ASK, WRITE, VERIFY], timeout=120
    )
    read, written, status = json.loads(result)
    return {
        "first_checked_query_ms": (read - start) / 1e6,
        "durable_write_ms": (written - read) / 1e6,
        **memory(status),
    }


def server(app, data):
    with app.serve(data):
        app.http("POST", "/$/datasets", {"name": "bench", "type": "persistent"})
        app.update("bench", SEED)
    start = time.monotonic_ns()
    with app.serve(data):
        assert app.query("bench", ASK)["boolean"]
        result = {"first_checked_query_ms": elapsed(start)}
        start = time.monotonic_ns()
        app.update("bench", WRITE)
        result.update(durable_write_ms=elapsed(start), **server_memory(app.pid))
    with app.serve(data):
        assert app.query("bench", VERIFY)["boolean"]
    return result


def workbench(app, data, ontology, search, rounds):
    with app.serve(data):
        app.http("POST", "/$/datasets", {"name": "bench", "type": "persistent"})
    app.cli("load", "--loc", data / "databases/bench", ontology.resolve(), timeout=1800)
    with app.serve(data, timeout=600):
        app.http("POST", "/$/branches/bench", {"name": "review"}, timeout=600)
        head = app.history("bench")["head"]
    flags = ("--max-ontology-triples", "20000000", "--timeout", "600")
    route = "/$/ontology/bench"
    expected = None
    for n in range(rounds):
        start = time.monotonic_ns()
        with app.serve(data, *flags, timeout=600):
            row = {"round": n, "ready_ms": elapsed(start), "branches": {}}
            for branch in ("main", "review"):
                path = route + "/search?" + urlencode({"q": search, "branch": branch})
                samples = []
                for _ in range(2):
                    before = time.monotonic_ns()
                    response = app.http("GET", path, timeout=600)
                    samples.append(
                        {
                            "ms": elapsed(before),
                            "index": response["index"],
                            "commit": response["commit"],
                        }
                    )
                    assert response["commit"] == head, samples
                    assert response["index"] in ("built", "updated", "current"), samples
                    if len(samples) == 2:
                        assert response["index"] == "current", samples
                    hits = response["results"]
                    assert hits, path
                    iris = [hit["iri"] for hit in hits]
                    if expected is None:
                        expected = iris
                    assert iris == expected, (path, iris, expected)
                row["branches"][branch] = {
                    "search": samples,
                    "first": hits[0]["iri"],
                }
            row["after_search"] = server_memory(app.pid)
        # Each measurement starts with a new process so summary cannot warm
        # the cold preview. The second preview uses the same edit and head.
        for mode in ("mapping", "preview"):
            with app.serve(data, *flags, timeout=600):
                samples = []
                for _ in range(2):
                    before = time.monotonic_ns()
                    if mode == "mapping":
                        result = app.http("GET", route, timeout=600)
                        assert result["axioms"]["SubClassOf"] > 0, result.keys()
                    else:
                        result = app.http(
                            "POST",
                            route + "/axioms?dryRun=true",
                            {"add": ["Declaration(Class(<urn:f8:probe>))"]},
                            timeout=600,
                        )
                        assert result["dryRun"] and result["wouldCommit"], result
                        assert not result["committed"] and result["head"] == head
                        assert result["commit"]["inserted"] == 1, result
                    samples.append(elapsed(before))
                row[mode] = {"ms": samples, **server_memory(app.pid)}
                assert app.history("bench")["head"] == head
        yield row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("embedded", "server", "ontology"))
    parser.add_argument("--binary", type=Path)
    parser.add_argument(
        "--package", type=Path, help="wheel or server archive for size and digest"
    )
    parser.add_argument("--ontology", type=Path)
    parser.add_argument("--search")
    parser.add_argument("--rounds", type=int, default=5)
    args = parser.parse_args()
    if args.rounds < 1 or (args.mode != "embedded" and not args.binary):
        parser.error("use positive rounds and supply --binary for server or ontology")
    if args.mode == "ontology" and not (args.ontology and args.search):
        parser.error("supply --ontology and --search for the ontology workload")
    info = {
        "host": socket.gethostname(),
        "mode": args.mode,
        "cpu_set": sorted(os.sched_getaffinity(0)),
    }
    if args.package:
        info.update(
            package_bytes=args.package.stat().st_size,
            package_sha256=digest(args.package),
        )
    with tempfile.TemporaryDirectory() as root:
        if args.mode != "embedded":
            app = Installation(args.binary, Path(root))
            build = json.loads(app.cli("version", "--format", "json"))
            info.update(
                server_sha256=digest(app.binary),
                binary_bytes=app.binary.stat().st_size,
                build={k: build[k] for k in ("commit", "profile", "target")},
            )
        else:
            dist = distribution("sparkles-rdf")
            info.update(
                version=dist.version,
                installed_bytes=sum(
                    f.locate().stat().st_size
                    for f in dist.files
                    if f.locate().is_file()
                ),
            )
        if args.mode == "ontology":
            info.update(input_sha256=digest(args.ontology), search=args.search)
            samples = workbench(
                app, Path(root) / "catalog", args.ontology, args.search, args.rounds
            )
        else:

            def startup(i):
                data = Path(root) / str(i)
                result = (
                    embedded(data) if args.mode == "embedded" else server(app, data)
                )
                return {"round": i, **result}

            samples = map(startup, range(args.rounds))
        for sample in samples:
            print(json.dumps({**info, **sample}), flush=True)


if __name__ == "__main__":
    main()
