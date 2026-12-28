"""Compare bounded searches and require the intended counterexamples from both tools."""

import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys


def run(command, log, expected):
    with log.open("w") as stream:
        result = subprocess.run(command, cwd="formal", stdout=stream, stderr=subprocess.STDOUT)
    output = log.read_text()
    if result.returncode != expected:
        sys.exit(f"{output}\n{log.name} expected exit {expected}, got {result.returncode}")
    return output


def check(model, counts, *faults):
    for config, invariant, actions in [(model, None, None), *faults]:
        code = 12 if invariant else 0
        args = ["-config", f"{config}.cfg", f"{model}.tla"]
        data = json.loads(run(["everystate", "-json", *args], out / f"{config}.json", code))
        log = run(
            ["java", "-Xmx1g", "-XX:+UseParallelGC", "-cp", jar, "tlc2.TLC",
             "-workers", "1", "-metadir", out / config, *args],
            out / f"{config}.log", code,
        )
        if code == 0:
            summary = re.search(r"(\d+) states generated, (\d+) distinct states found", log)
            depth = re.search(r"depth of the complete state graph search is (\d+)", log)
            if not summary or not depth or data["status"] != "ok" or data["queue"] != 0:
                sys.exit(f"{model} did not finish both searches")
            tlc = tuple(map(int, (*summary.groups(), depth[1])))
            actual = data["generated"], data["distinct"], data["depth"]
            if actual != counts or tlc != counts:
                sys.exit(f"{model} expected {counts}, everystate found {actual}, TLC found {tlc}")
            print(f"{model} passed both searches ({counts[0]} generated, "
                  f"{counts[1]} distinct, depth {counts[2]})", flush=True)
        else:
            trace = [step["action"] for step in data["trace"]]
            tlc_trace = re.findall(r"^State \d+: <(\w+) line ", log, re.MULTILINE)
            if (data["status"] != "invariant" or data["name"] != invariant
                    or f"Invariant {invariant} is violated" not in log
                    or trace != [None, *actions.split()] or tlc_trace != actions.split()):
                sys.exit(f"{config} unexpected counterexample, see {out}")
            print(f"{config} violated {invariant} in both tools via {actions}", flush=True)


out = Path(sys.argv[1]).resolve()
jar = Path(sys.argv[2]).resolve()
if not jar.is_file() or hashlib.sha256(jar.read_bytes()).hexdigest() != (
    "936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88"
):
    sys.exit("Set TLA2TOOLS to the TLC 2.19 jar described in formal/README.md")

check("CommitRecovery", (2825, 1380, 16),
      ("EarlyAck", "Acknowledged", "Write AckBeforeSync Crash Recover"))
check("BackupGC", (2575394, 505798, 57),
      ("StaleDelete", "LiveChunks", "Upload LoseWriter Mark Acquire Relist Break Upload Retire Admit Retry"),
      ("ReusePending", "LiveChunks", "Upload LoseWriter Mark Acquire Relist Retire Admit Break Upload Retry"),
      ("UnclaimedPublish", "LiveChunks",
       "Upload AdmitPublish LoseWriter Mark Acquire Relist Publish Retire Admit Retry"),
      ("RetriedPublish", "LiveChunks",
       "Upload AdmitPublish Mark RetryPublish Prune Acquire Relist Retire Admit Retry LatePublish"))
check("GroupCommit", (1920, 1161, 20),
      ("FailedTicket", "TicketSafety",
       "Enqueue Seal Enqueue Write Sync Handoff Seal Write Publish Ack SyncError AckFailed"))
