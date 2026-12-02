#!/usr/bin/env python3
"""Python client walkthrough for Flagship Demo 2.1 (item 462).

Demonstrates how embedded Python bindings (`sparkles`: Dataset, Ontologies,
Validation, Branches, Snapshots, History) share dataset/branch/graph IDs,
error semantics, and fixture assets with the HTTP/MCP evidence APIs.

Run offline without compiling or installing the native extension:
  python3 demos/agent-memory/harness/clients/python_walkthrough.py --dry-run

Run embedded local checks when `sparkles` is installed in the environment:
  python3 demos/agent-memory/harness/clients/python_walkthrough.py --embedded
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import sys
from typing import Any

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
        ("runnable-today", "Dataset() -> ds.load(v1 ontology, shapes, entities, claims-dataset.trig)"),
        ("runnable-today", "ds.validation().shacl(shapes_v1) -> conforms=True on base entities"),
        ("runnable-today", "ds.ontologies().check(profile='el') -> valid OWL 2 EL on v1 and v2"),
        ("runnable-today", "ds.branches().create('ontology-v2-migration') -> stage remediation & validate v2 shapes"),
        ("runnable-today", "ds.query(Q01..Q05) -> verify accepted projections, temporal verdicts, citations, conflicts"),
        ("item-509/462", "Typed evidence settings/propose/review/withdraw/resolve handles in sparkles-py (items 509, 462)"),
        ("item-341/395", "C27 temporal projection helper & C29 bounded permission masks for Q06 (items 341, 395)"),
    ]
    print(f"Python walkthrough dry-run OK (dataset={shared['datasetName']}, datasetId={shared['datasetId']})")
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
    ds.load((DEMO_DIR / "ontology/v1/ops-memory.ttl").read_text(encoding="utf-8"), "ttl", graph=graphs["ontology"])
    ds.load((DEMO_DIR / "ontology/v1/shapes.ttl").read_text(encoding="utf-8"), "ttl", graph=graphs["shapes"])
    ds.load((DEMO_DIR / "data/entities.ttl").read_text(encoding="utf-8"), "ttl", graph=graphs["entities"])
    ds.load((DEMO_DIR / "data/claims-dataset.trig").read_text(encoding="utf-8"), "trig")

    q01_sql = (DEMO_DIR / "queries/Q01-memory-accepted-retrieval.rq").read_text(encoding="utf-8")
    rows = list(ds.query(q01_sql))
    expected = json.loads((DEMO_DIR / "expected/Q01-memory-accepted-retrieval.json").read_text(encoding="utf-8"))
    assert len(rows) == len(expected["rows"]), f"Q01 row count mismatch: {len(rows)} != {len(expected['rows'])}"
    print(f"Python embedded walkthrough OK: Q01 returned {len(rows)} accepted memory rows.")


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Demo 2.1 Python walkthrough")
    parser.add_argument("--dry-run", action="store_true", help="Validate contract metadata offline without sparkles wheel.")
    parser.add_argument("--embedded", action="store_true", help="Run against an installed sparkles Python binding.")
    args = parser.parse_args(argv)

    manifest = load_manifest()
    if args.embedded:
        run_embedded(manifest)
    else:
        run_dry(manifest)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
