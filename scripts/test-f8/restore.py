"""Exercise F05 recovery from a stopped catalog using only the installed CLI and HTTP."""

import argparse
import json
import secrets
import shutil
import socket
import tempfile
import time
import uuid
from http.server import BaseHTTPRequestHandler
from pathlib import Path

from local import Installation, digest, receiver, until

DATASETS = ("north", "south")
BRANCH = "?branch=review"
DELIVERIES = "/$/jobs/north/deliveries"
BRANCH_CONTENTS = """SELECT ?s ?p ?o ?g WHERE {
    { ?s ?p ?o } UNION { GRAPH ?g { ?s ?p ?o } }
} ORDER BY ?g ?s ?p ?o"""
SEARCH = (
    (
        "text",
        'PREFIX text: <http://jena.apache.org/text#> SELECT ?s { ?s text:query "Sentinel" }',
    ),
    (
        "geo",
        "PREFIX spatial: <http://jena.apache.org/spatial#> SELECT ?s { ?s spatial:withinBox (1 1 3 3) }",
    ),
    (
        "vector/nearest",
        """PREFIX v: <urn:x-sparkles:>
        SELECT ?s { (?s ?score) v:vectorSearch (<urn:vec> "[1,0]"^^v:vector 1) }""",
    ),
)


def searches(app, ds):
    for kind, query in SEARCH:
        resource, _, index = kind.partition("/")
        path = f"/$/{resource}/{ds}" + (f"/{index}" if index else "")
        status = until(
            lambda path=path: app.http("GET", path), lambda s: s.get("state") == "ready"
        )
        if index:
            assert status["hnsw"]["nodes"] > 0, status
        rows = app.query(ds, query, user="writer")["results"]["bindings"]
        assert [r["s"]["value"] for r in rows] == [f"urn:{ds}"], (kind, rows)


def seed(app, ds):
    app.http("POST", "/$/datasets", {"name": ds, "type": "persistent"})
    app.update(
        ds,
        f"""INSERT DATA {{
        <urn:{ds}> <urn:label> "Sentinel" ; <urn:vec> "[1,0]"^^<urn:x-sparkles:vector> ;
        <http://www.opengis.net/ont/geosparql#hasGeometry> <urn:geometry> .
        <urn:geometry> <http://www.opengis.net/ont/geosparql#asWKT>
        "POINT (2 2)"^^<http://www.opengis.net/ont/geosparql#wktLiteral> .
        <urn:other> <urn:vec> "[0,1]"^^<urn:x-sparkles:vector> }}""",
        user="former",
    )
    app.http(
        "PATCH",
        f"/$/settings/{ds}/evidence",
        {
            "format": 1,
            "profile": 1,
            "enabled": True,
            "sourceRecords": ["urn:source"],
            "proposals": ["urn:claims"],
        },
    )
    proposal = {
        "idempotencyKey": "bulletin",
        "revisions": [
            {
                "key": "rev",
                "sourceKey": ds,
                "source": f"urn:bulletin:{ds}",
                "content": {"text": f"Sentinel report for {ds}"},
            }
        ],
        "claims": [
            {
                "key": "claim",
                "occurrenceKey": "first",
                "revision": {"key": "rev"},
                "kind": "reported",
                "polarity": "positive",
                "author": "urn:desk",
                "proposition": f"<urn:{ds}> <urn:published> <urn:bulletin>",
            }
        ],
    }
    receipt = app.http("POST", f"/{ds}/claims", proposal)
    assert {r["key"] for r in receipt["records"]} >= {"rev", "claim"}
    pin = app.http("POST", f"/$/snapshots/{ds}", {"name": "bulletin"})
    app.http("POST", f"/$/branches/{ds}", {"name": "review"})
    app.update(ds, f'INSERT DATA {{ <urn:review> <urn:region> "{ds}" }}', BRANCH)
    app.update(ds, "INSERT DATA { <urn:phase> <urn:value> 1 }")
    app.compact(ds)
    for resource in ("text", "geo"):
        app.http("PUT", f"/$/{resource}/{ds}", {})
    app.http(
        "PUT",
        f"/$/vector/{ds}/nearest",
        {"predicate": "urn:vec", "dimension": 2, "exactThreshold": 0},
    )
    for n in (2, 3, 4):
        app.update(ds, f"INSERT DATA {{ <urn:phase> <urn:value> {n} }}")
    searches(app, ds)
    return pin["seq"], receipt["records"]


def enqueue(app, url):
    app.http("PUT", "/$/server/secrets/signing", {"value": secrets.token_urlsafe(32)})
    app.http(
        "PUT",
        "/$/server/settings/notifications",
        {
            "enabled": True,
            "channels": {
                "notify": {
                    "type": "webhook",
                    "url": url,
                    "signingSecret": {"secret": "signing"},
                }
            },
        },
    )
    jobs = "/$/jobs/north"
    app.http(
        "PUT",
        jobs + "/settings",
        {
            "format": 1,
            "profile": 2,
            "enabled": True,
            "definitions": {"send": {"kind": "quads", "graphs": ["urn:out"]}},
            "destinations": {
                "sink": {
                    "channel": "notify",
                    "definitions": ["send"],
                    "recipient": "urn:x-sparkles:principal:token:cfg-operator",
                }
            },
        },
    )
    app.http("POST", jobs, {"definition": "send", "idempotencyKey": "notify"})
    lease = app.http("POST", jobs + "/claim", {})
    app.http(
        "POST",
        jobs + "/" + lease["run"] + "/publish",
        {
            "operation": str(uuid.uuid4()),
            "deliveries": [
                {
                    "destination": "sink",
                    "eventType": "report.ready",
                    "schemaVersion": 1,
                    "payload": {"number": 1},
                }
            ],
        },
        headers={"Sparkles-Job-Lease": lease["token"]},
    )
    delivery = until(
        lambda: app.http("GET", jobs + "/deliveries")[0],
        lambda d: d["state"] in ("retry-wait", "paused", "dead-letter"),
    )
    assert delivery["state"] == "retry-wait", delivery
    runs = [
        app.http("POST", jobs, {"definition": "send", "idempotencyKey": key})["run"]
        for key in ("leased", "queued")
    ]
    assert app.http("POST", jobs + "/claim", {})["run"] == runs[0]
    return runs, delivery


def paused(app, runs, before):
    jobs = "/$/jobs/north"
    # The initial call may install the recovery epoch and return jobs-recovering.
    status = app.http("POST", jobs + "/recover", {"resume": []}, expect=(200, 409))
    if status.get("code") == "jobs-recovering":
        status = app.http("POST", jobs + "/recover", {"resume": []})
    recovery = status["recovery"]
    assert recovery["paused"] == len(runs), recovery
    for run in runs:
        assert app.http("GET", jobs + "/" + run)["state"] == "paused"
    app.http("POST", jobs + "/claim", {}, expect=(204,))
    deliveries = app.http("GET", jobs + "/deliveries")
    (event,) = deliveries
    assert event["state"] == "paused", event
    for field in ("id", "payloadDigest", "attempts"):
        assert event[field] == before[field], event
    return len(deliveries)


def verify_policy(app, ds):
    app.query(ds, "ASK { ?s ?p ?o }", user="former", expect=(403, 404))
    app.update(
        ds, "INSERT DATA { <urn:bad> <urn:p> 1 }", user="former", expect=(403, 404)
    )
    app.update(ds, "INSERT DATA { <urn:bad> <urn:p> 1 }", user="reader", expect=(403,))


def evidence(app, ds, seq, records):
    snapshot = app.http("GET", f"/$/snapshots/{ds}/bulletin")
    assert snapshot["seq"] == seq and snapshot["reconstructable"], snapshot
    for record in records:
        iri = record["iri"]
        query = f"ASK {{ GRAPH <{record['graph']}> {{ <{iri}> ?p ?o }} }}"
        assert app.query(ds, query, "?at=snapshot:bulletin", user="reader")["boolean"]
        resolved = app.http(
            "POST",
            f"/{ds}/claims/resolve",
            {"references": [{"key": record["key"], "record": {"iri": iri}}]},
            user="reader",
        )
        assert (
            resolved["resolved"][0]["record"]["recordDigest"] == record["recordDigest"]
        )
    assert not app.query(ds, "ASK { <urn:phase> ?p ?o }", "?at=snapshot:bulletin")[
        "boolean"
    ]


def branch_contents(app, ds, records):
    rows = app.query(ds, BRANCH_CONTENTS, BRANCH)["results"]["bindings"]
    assert any(
        row["s"]["value"] == f"urn:{ds}" and row["p"]["value"] == "urn:label"
        for row in rows
    )
    assert any(
        row["s"]["value"] == "urn:review" and row["o"]["value"] == ds for row in rows
    )
    assert not any(row["s"]["value"] == "urn:phase" for row in rows)
    for record in records:
        assert any(
            row["s"]["value"] == record["iri"]
            and row.get("g", {}).get("value") == record["graph"]
            for row in rows
        )
    return rows


def capture_branches(app, source, repo, cuts):
    for ds, (seq, _, _) in cuts.items():
        app.cli(
            "backup",
            "create",
            "--loc",
            source / "databases" / ds,
            "--branch",
            "review",
            "--repo",
            repo,
            "--name",
            ds,
        )
        manifest = json.loads(app.cli("backup", "show", ds, "--repo", repo, "--json"))
        assert manifest["commit"]["seq"] == seq + 1
        assert manifest["dataset"]["branch"]["name"] == "review"
        assert not {"jobs.json", "control.bin"} & {
            entry["path"] for entry in manifest["files"]
        }
        app.cli("backup", "verify", ds, "--repo", repo, "--level", "restore")


def recover(app, endpoint, events, capture_after_jobs):
    source, target = app.root / "source", app.root / "recovered"
    repo = (app.root / "repo").as_uri()
    grants = dict.fromkeys(DATASETS, "write")

    def policy(level):
        app.grants(writer=grants, former=grants if level == "write" else {})
        app.user("desk", dict.fromkeys(DATASETS, level))

    policy("write")
    with app.serve(source, "--outbound-allow-private"):
        pins = {ds: seed(app, ds) for ds in DATASETS}
        cuts = {}
        contents = {}
        minted = app.http(
            "POST",
            "/$/auth/tokens",
            {"name": "dashboard", "datasets": grants},
            user="desk",
        )
        app.tokens["reader"] = minted["token"]
        for ds in DATASETS:
            app.update(
                ds, "INSERT DATA { <urn:desk> <urn:tested> true }", user="reader"
            )
            cuts[ds] = (*pins[ds], app.history(ds))
            contents[ds] = branch_contents(app, ds, pins[ds][1])
    # Exercise both capture orders against the same frozen review heads.
    if not capture_after_jobs:
        capture_branches(app, source, repo, cuts)
    policy("read")
    with app.serve(source, "--outbound-allow-private"):
        for ds in DATASETS:
            verify_policy(app, ds)
        # Format 3 retains main only. Save the review commit as RDF Patch
        # relative to its named fork while the source is quiescent.
        for ds, (seq, _, _) in cuts.items():
            branch = app.http("GET", f"/$/branches/{ds}/review")
            assert branch["from"]["seq"] == seq and branch["head"] == seq + 1
            patch = app.http(
                "GET", f"/{ds}/diff?branch=review&from={seq}&to={seq + 1}&format=patch"
            )
            (app.root / f"{ds}.patch").write_bytes(patch)
        runs, first = enqueue(app, endpoint)
        (delivery,) = app.http("GET", DELIVERIES)
        assert delivery == first and delivery["attempts"] == 1
        assert 0 < delivery["nextEligibleMs"] - time.time_ns() // 1_000_000 <= 10000
    assert events == [delivery["id"]], events
    app.cli(
        "backup",
        "create",
        "--data",
        source,
        "--whole-server",
        "--include-history",
        "--repo",
        repo,
        "--name",
        "catalog",
    )
    manifest = json.loads(
        app.cli("backup", "show", "catalog", "--repo", repo, "--json")
    )
    members = {m["dataset"]["name"]: m for m in manifest["members"]}
    assert set(members) == set(DATASETS)
    for ds, member in members.items():
        assert member["retained"] and member["branchesOmitted"] == 1
        assert member["commit"]["seq"] == cuts[ds][2]["head"]
    if capture_after_jobs:
        capture_branches(app, source, repo, cuts)
    # Keep operator files separate and make the original catalog unavailable.
    key = app.root / "operator.key"
    shutil.copy2(source / "secrets.key", key)
    source.rename(app.root / "offline")
    started = time.monotonic()

    def elapsed():
        return round((time.monotonic() - started) * 1000, 3)

    app.cli("backup", "restore-server", "catalog", "--repo", repo, "--data", target)
    assert (target / "restore-paused/notifications.json").is_file()
    assert (
        not (target / "notifications.json").exists()
        and not (target / "secrets.key").exists()
    )
    shutil.copy2(key, target / "secrets.key")
    metrics = {"offline_restore_ms": elapsed(), "datasets": {}}
    for ds in DATASETS:
        copy = app.root / ds
        app.cli("backup", "restore", ds, "--repo", repo, "--to", copy)
        answer = app.cli(
            "query",
            "--loc",
            copy,
            "--results",
            "json",
            BRANCH_CONTENTS,
        )
        assert json.loads(answer)["results"]["bindings"] == contents[ds], ds
    metrics["standalone_checked_ms"] = elapsed()
    with app.serve(target, "--outbound-allow-private"):
        for ds in DATASETS:
            query = "ASK { <urn:phase> <urn:value> 1, 2, 3, 4 . <urn:desk> <urn:tested> true }"
            assert app.query(ds, query, user="reader")["boolean"]
            metrics["datasets"][ds] = {"authorized_read_ms": elapsed()}
        for ds, (_, _, original) in cuts.items():
            info = metrics["datasets"][ds]
            history = app.history(ds)
            base = next(g["baseSeq"] for g in history["generations"] if g["current"])
            info.update(
                head=history["head"],
                base=base,
                replay_depth=history["head"] - base,
                rpo_lost_commits=original["head"] - history["head"],
            )
            assert info["replay_depth"] >= 3 and info["rpo_lost_commits"] == 0, info
            assert history["datasetId"] == original["datasetId"]
            app.update(ds, "INSERT DATA { <urn:after> <urn:ok> true }", user="writer")
            info["authorized_write_ms"] = elapsed()
        for ds, (seq, records, _) in cuts.items():
            info = metrics["datasets"][ds]
            verify_policy(app, ds)
            # Replay the archived delta over the retained evidence cut.
            app.http(
                "POST", f"/$/branches/{ds}", {"name": "review", "at": f"commit:{seq}"}
            )
            app.http(
                "POST",
                f"/{ds}/patch{BRANCH}",
                (app.root / f"{ds}.patch").read_text(),
                mime="application/rdf-patch",
                user="writer",
            )
            region = f'ASK {{ <urn:review> <urn:region> "{ds}" }}'
            assert app.query(ds, region, BRANCH, user="reader")["boolean"]
            info["branch_replayed_commits"] = (
                app.http("GET", f"/$/branches/{ds}/review")["head"] - seq
            )
            assert info["branch_replayed_commits"] == 1
            searches(app, ds)
            info["searchable_ms"] = elapsed()
            evidence(app, ds, seq, records)
        metrics["paused_deliveries"] = paused(app, runs, delivery)
        lost = sum(d["rpo_lost_commits"] for d in metrics["datasets"].values())
        # A stopped cut loses no time if every acknowledged commit survived.
        # A nonzero commit gap alone cannot establish its duration.
        metrics["rpo_seconds_at_quiescent_cut"] = 0 if lost == 0 else None
        metrics["rto_ms"] = elapsed()
    assert events == [delivery["id"]], events
    # Restore the worker configuration without releasing any queued work.
    # Give the worker a full scheduling tick beyond the original retry deadline.
    shutil.copy2(
        target / "restore-paused/notifications.json", target / "notifications.json"
    )
    with app.serve(target, "--outbound-allow-private"):
        paused(app, runs, delivery)
        time.sleep(max(0, delivery["nextEligibleMs"] / 1000 - time.time()) + 1.25)
        paused(app, runs, delivery)
        assert events == [delivery["id"]], events
        for ds in DATASETS:
            verify_policy(app, ds)
            assert app.query(ds, "ASK { <urn:after> <urn:ok> true }", user="reader")[
                "boolean"
            ]
            review = f'ASK {{ <urn:review> <urn:region> "{ds}" }}'
            assert app.query(ds, review, BRANCH, user="reader")["boolean"]
            assert not app.query(ds, review)["boolean"]
            assert not app.query(ds, "ASK { <urn:phase> ?p ?o }", BRANCH)["boolean"]
        app.http("POST", DELIVERIES + "/" + delivery["id"], {"discard": False})
        (sent,) = until(
            lambda: app.http("GET", DELIVERIES),
            lambda deliveries: deliveries[0]["state"] == "delivered",
        )
        assert (
            sent["id"] == delivery["id"]
            and sent["payloadDigest"] == delivery["payloadDigest"]
        )
        assert sent["attempts"] == delivery["attempts"] + 1
        for run in runs:
            assert app.http("GET", "/$/jobs/north/" + run)["state"] == "paused"
    assert events == [delivery["id"], delivery["id"]], events
    metrics["released_retries"] = sent["attempts"] - delivery["attempts"]
    metrics["paused_runs"] = len(runs)
    return metrics


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument(
        "--capture-after-jobs",
        action="store_true",
        help="also require standalone capture to work with main-only jobs already configured",
    )
    args = parser.parse_args()
    events = []

    class Sink(BaseHTTPRequestHandler):
        def do_POST(self):
            self.rfile.read(int(self.headers["Content-Length"]))
            events.append(self.headers.get("webhook-id"))
            if len(events) == 1:
                self.send_response(503)
                self.send_header("Retry-After", "4")
            else:
                self.send_response(204)
            self.end_headers()

    with tempfile.TemporaryDirectory() as root, receiver(Sink) as endpoint:
        app = Installation(args.binary, Path(root))
        result = recover(app, endpoint, events, args.capture_after_jobs)
        build = json.loads(app.cli("version", "--format", "json"))
        result.update(
            build={k: build[k] for k in ("commit", "profile", "target")},
            host=socket.gethostname(),
            qualification="functional",
            sha256=digest(app.binary),
            webhook_attempts=len(events),
            capture_after_jobs=args.capture_after_jobs,
        )
        print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
