#!/usr/bin/env python3
"""Python client walkthrough for Flagship Demo 2.1 (item 462).

Demonstrates how embedded Python bindings (`sparkles`: Dataset, Ontologies,
Validation, Branches, Snapshots, History) share dataset/branch/graph IDs,
error semantics, and fixture assets with the HTTP/MCP evidence APIs.

Run offline metadata and error-mapping checks without installing the native wheel:
  python3 -B testsuite/memory/agent-memory/harness/clients/python_walkthrough.py --dry-run

Run embedded local checks when `sparkles` is installed in the environment:
  python3 -B testsuite/memory/agent-memory/harness/clients/python_walkthrough.py --embedded
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import sys
from typing import Any
import urllib.error
import urllib.request

DEMO_DIR = Path(__file__).resolve().parent.parent.parent

SHARED_ERROR_MAPPING: dict[str, tuple[int, str]] = {
    "profile-managed-graph": (409, "ConflictError"),
    "head-changed": (409, "ConflictError"),
    "idempotency-conflict": (409, "ConflictError"),
    "evidence-conflict": (409, "ConflictError"),
    "target-withdrawn": (409, "ConflictError"),
    "evidence-unavailable": (422, "WriteRejectedError"),
    "incomplete-evidence": (422, "WriteRejectedError"),
    "span-mismatch": (422, "WriteRejectedError"),
    "write-rejected": (422, "WriteRejectedError"),
    "permission-denied": (403, "PermissionDeniedError"),
    "not-found": (404, "NotFoundError"),
}


def load_manifest() -> dict[str, Any]:
    return json.loads((DEMO_DIR / "manifest.json").read_text(encoding="utf-8"))


def run_dry(manifest: dict[str, Any]) -> None:
    shared = manifest["sharedIds"]
    for code, (status, py_exc) in SHARED_ERROR_MAPPING.items():
        if code in manifest["sharedErrors"]:
            spec = manifest["sharedErrors"][code]
            assert spec["httpStatus"] == status, f"HTTP status mismatch for {code}"
            assert spec["pythonException"] == py_exc, f"Python exception mismatch for {code}"

    steps = [
        ("runnable-today", "Dataset() -> ds.load(..., to_graph=...) for v1 ontology, shapes, entities, and claims-dataset.trig"),
        ("runnable-today", "ds.validation.shacl(shapes_v1, data_graph=graphs['entities']) -> conforms=True on base entities"),
        ("runnable-today", "ds.ontology.check(graphs['ontology'], profiles=['el', 'rl']) -> valid OWL 2 EL and RL on v1 and v2"),
        ("runnable-today", "ds.branches.create('ontology-v2-migration') -> stage remediation & validate v2 shapes on entities graph"),
        ("runnable-today", "ds.query(Q01..Q05) -> verify accepted projections, outer-VALUES temporal verdicts, citations, conflicts"),
        ("items-509/462", "Typed evidence settings/propose/review/withdraw/resolve handles in sparkles-py (items 509, 462)"),
        ("items-341/395", "C27 temporal projection helper & C29 bounded permission masks for Q06 (items 341, 395)"),
    ]
    print(f"Python offline metadata check OK (dataset={shared['datasetName']}, datasetId={shared['datasetId']})")
    for status_tag, desc in steps:
        print(f"  [{status_tag}] {desc}")


def run_embedded(manifest: dict[str, Any]) -> None:
    try:
        from sparkles import Dataset  # type: ignore[import-not-found]
    except ImportError as exc:
        raise SystemExit(
            "sparkles Python wheel is not installed in this interpreter; run with --dry-run "
            "or install sparkles-py first."
        ) from exc

    ds = Dataset()
    graphs = manifest["sharedIds"]["graphs"]
    v1_shapes = (DEMO_DIR / "ontology/v1/shapes.ttl").read_text(encoding="utf-8")
    ds.load((DEMO_DIR / "ontology/v1/ops-memory.ttl").read_text(encoding="utf-8"), "ttl", to_graph=graphs["ontology"])
    ds.load(v1_shapes, "ttl", to_graph=graphs["shapes"])
    ds.load((DEMO_DIR / "data/entities.ttl").read_text(encoding="utf-8"), "ttl", to_graph=graphs["entities"])
    ds.load((DEMO_DIR / "data/claims-dataset.trig").read_text(encoding="utf-8"), "trig")

    report = ds.validation.shacl(v1_shapes, data_graph=graphs["entities"])
    assert report.conforms, f"Expected v1 entity SHACL conformance, got {report}"

    profile_check = ds.ontology.check(graphs["ontology"], profiles=["el", "rl"])
    assert profile_check.get("conforms") is True, f"Expected v1 ontology profile conformance, got {profile_check}"

    q01_sql = (DEMO_DIR / "queries/Q01-memory-accepted-retrieval.rq").read_text(encoding="utf-8")
    rows = list(ds.query(q01_sql))
    expected = json.loads((DEMO_DIR / "expected/Q01-memory-accepted-retrieval.json").read_text(encoding="utf-8"))
    assert len(rows) == len(expected["rows"]), f"Q01 row count mismatch: {len(rows)} != {len(expected['rows'])}"
    print(f"Python embedded walkthrough OK: SHACL conforms, ontology checked, Q01 returned {len(rows)} accepted memory rows.")


def _http_call(
    server_url: str,
    method: str,
    path: str,
    *,
    body: bytes | None = None,
    content_type: str | None = None,
    token: str | None = None,
) -> tuple[int, dict[str, Any]]:
    headers: dict[str, str] = {"Accept": "application/json, application/sparql-results+json"}
    if content_type:
        headers["Content-Type"] = content_type
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(
        server_url.rstrip("/") + path,
        data=body,
        headers=headers,
        method=method,
    )
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            raw = resp.read().decode("utf-8")
            return resp.status, json.loads(raw) if raw.strip() else {}
    except urllib.error.HTTPError as err:
        raw = err.read().decode("utf-8")
        return err.code, json.loads(raw) if raw.strip() else {}


def run_live(
    manifest: dict[str, Any],
    server_url: str,
    dataset: str,
    *,
    create_dataset: bool = False,
    allow_mutate: bool = False,
) -> None:
    if not create_dataset and not allow_mutate:
        print(
            f"Refusing to mutate dataset {dataset!r} in --live mode without --create-dataset "
            "or --allow-mutate. Live mode overwrites C25 evidence settings and writes claim "
            "proposals; pass --create-dataset to provision a fresh disposable dataset or "
            "--allow-mutate to target an existing disposable dataset.",
            file=sys.stderr,
        )
        raise SystemExit(2)
    token = os.environ.get("SPARKLES_TOKEN") or None
    st, info = _http_call(server_url, "GET", "/$/server", token=token)
    assert st == 200, f"GET /$/server failed: {st} {info}"

    if create_dataset:
        st_c, created = _http_call(
            server_url,
            "POST",
            "/$/datasets",
            body=json.dumps({"dbName": dataset, "dbType": "mem"}).encode("utf-8"),
            content_type="application/json",
            token=token,
        )
        assert st_c in (200, 201), f"POST /$/datasets failed for {dataset!r}: {st_c} {created}"

    st, settings_resp = _http_call(
        server_url,
        "PATCH",
        f"/$/settings/{dataset}/evidence",
        body=json.dumps(manifest["evidenceSettings"]).encode("utf-8"),
        content_type="application/json",
        token=token,
    )
    assert st == 200, f"PATCH evidence settings failed: {st} {settings_resp}"

    # Direct write refusal -> 409 profile-managed-graph (ConflictError)
    direct = (
        "INSERT DATA { GRAPH <urn:x-sparkles:demo:agent-memory:graph:accepted> "
        "{ <urn:x-sparkles:demo:agent-memory:data:svc-ledger> "
        "<urn:x-sparkles:demo:agent-memory:vocab#ownedBy> "
        "<urn:x-sparkles:demo:agent-memory:data:team-platform> } }"
    )
    st, err_body = _http_call(
        server_url,
        "POST",
        f"/{dataset}/update",
        body=direct.encode("utf-8"),
        content_type="application/sparql-update",
        token=token,
    )
    assert st == 409 and err_body.get("code") == "profile-managed-graph", f"Expected 409 profile-managed-graph, got {st} {err_body}"

    replay_doc = json.loads((DEMO_DIR / "data/replay-fixture.json").read_text(encoding="utf-8"))
    scenario = next(s for s in replay_doc["scenarios"] if s["id"] == "propose-and-replay")
    req_bytes = json.dumps(scenario["request"]).encode("utf-8")
    div_bytes = json.dumps(scenario["divergentPayloadRequest"]).encode("utf-8")

    st1, r1 = _http_call(server_url, "POST", f"/{dataset}/claims", body=req_bytes, content_type="application/json", token=token)
    st2, r2 = _http_call(server_url, "POST", f"/{dataset}/claims", body=req_bytes, content_type="application/json", token=token)
    st3, r3 = _http_call(server_url, "POST", f"/{dataset}/claims", body=div_bytes, content_type="application/json", token=token)
    assert st1 == 200 and st2 == 200, f"Proposal/replay failed: {st1} {r1} / {st2} {r2}"
    assert r2.get("replayed") is True and r2.get("operation") == r1.get("operation")
    assert st3 == 409 and r3.get("code") == "idempotency-conflict", f"Expected 409 idempotency-conflict, got {st3} {r3}"

    q01 = (DEMO_DIR / "queries/Q01-memory-accepted-retrieval.rq").read_text(encoding="utf-8")
    st_q, q_res = _http_call(
        server_url,
        "POST",
        f"/{dataset}/sparql",
        body=q01.encode("utf-8"),
        content_type="application/sparql-query",
        token=token,
    )
    assert st_q == 200 and "results" in q_res, f"Q01 live query failed: {st_q} {q_res}"
    print(
        f"Python live walkthrough OK (server={server_url}, dataset={dataset}, "
        f"operation={r1.get('operation')}, commit={r1.get('commit')})."
    )


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Demo 2.1 Python walkthrough")
    parser.add_argument("--dry-run", action="store_true", help="Run offline metadata and error-mapping checks without the sparkles wheel.")
    parser.add_argument("--embedded", action="store_true", help="Run against an installed sparkles Python binding.")
    parser.add_argument("--live", action="store_true", help="Run live HTTP contract checks against a disposable dataset on a running Sparkles server.")
    parser.add_argument("--server", default="http://127.0.0.1:3030", help="Base URL for --live mode.")
    parser.add_argument("--dataset", default="ops-memory-demo", help="Disposable dataset name for --live mode.")
    parser.add_argument("--create-dataset", action="store_true", help="Provision a fresh disposable in-memory dataset via POST /$/datasets before running --live.")
    parser.add_argument("--allow-mutate", action="store_true", help="Explicitly permit overwriting evidence settings and writing fixture claims to an existing dataset in --live mode.")
    args = parser.parse_args(argv)

    manifest = load_manifest()
    if args.live:
        run_live(
            manifest,
            args.server,
            args.dataset,
            create_dataset=args.create_dataset,
            allow_mutate=args.allow_mutate,
        )
    elif args.embedded:
        run_embedded(manifest)
    else:
        run_dry(manifest)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
