#!/usr/bin/env python3
"""Compare explicit Axum registrations with the HTTP v1 binding catalog."""
import argparse
import collections
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[1]
CRATES = ROOT / "crates"
CATALOG = json.loads((CRATES / "sparkles-runtime/src/http/operations.json").read_text())
SETTINGS = "/api/v1/datasets/{ds}/settings/"
ROUTE = re.compile(r'\.route\(\s*"([^"]+)",')
METHODS = re.compile(r"\b(get|post|put|delete|patch|head|any)\(")


def registrations():
    for package in ("runtime", "http", "mcp", "assist", "server"):
        src = CRATES / f"sparkles-{package}" / "src"
        for file in src.rglob("*.rs"):
            path = file.relative_to(src).as_posix()
            # Separate metrics listener and in-process fixtures.
            if "test" in path or path in {"obs.rs", "state/residency.rs", "memory_cmd/sync.rs", "memory_cmd/transcripts.rs", "tls.rs", "shared_service.rs"}:
                continue
            source = file.read_text()
            for match in ROUTE.finditer(source):
                template = match[1]
                if template in {"/cert", "/small", "/sized", "/chunked", "/jwks"}:
                    continue
                if path == "auth/api.rs" and template == "/api/v1/auth/config":
                    continue  # Disabled-auth replacement of the same GET.
                pos, depth = match.end(), 1
                while depth:
                    depth += (source[pos] == "(") - (source[pos] == ")")
                    pos += 1
                methods = METHODS.findall(source[match.end():pos])
                if template == "/mcp":
                    text = (src / "mcp/http.rs").read_text()
                    methods = re.findall(r"MethodFilter::([A-Z]+)", text)
                assert methods and "any" not in methods, (file, template)
                for method in methods:
                    yield template, method.upper()


def published(bindings, actions):
    doc = json.loads((ROOT / "docs/openapi.json").read_text())
    assert doc["openapi"].startswith("3.1.")
    assert doc["info"]["version"] == "0.0.0"

    def resolve(node):
        if "$ref" not in node:
            return node
        result = doc
        for key in node["$ref"].split("/")[1:]:
            result = result[key]
        return result

    operations = {
        (path, method.upper()): operation
        for path, methods in doc["paths"].items()
        for method, operation in methods.items()
    }
    assert len(doc["paths"]) == 372 and len(operations) == 510
    assert len({op["operationId"] for op in operations.values()}) == 510
    for binding in bindings:
        path = binding["openapiPath"]
        if not path:
            continue
        op = operations[path, binding["method"]]
        name = binding["operationId"]
        assert op["operationId"] == name, name
        assert op["x-sparkles-action"] == binding["actionId"], name
        assert op["x-sparkles-feature"] == binding["featureGate"], name
        assert op["x-sparkles-permission"] == actions[binding["actionId"]]["auth"]["permission"], name
        marker = True if binding["tier"] == "experimental" else None
        assert op.get("x-sparkles-experimental") is marker, name
        request = sorted(resolve(op.get("requestBody", {})).get("content", {}))
        responses = {
            code: sorted(resolve(response).get("content", {}))
            for code, response in op["responses"].items()
            if code.startswith(("1", "2", "3"))
        }
        assert binding["media"] == {"request": request, "response": responses}, name
    review = [op for (path, _), op in operations.items()
              if "/change-requests" in path or "/merge-requests" in path]
    assert len(review) == 12 and all(op["x-sparkles-experimental"] for op in review)
    schemas = doc["components"]["schemas"]
    assert sum(s.get("x-sparkles-experimental", False) for s in schemas.values()) == 15
    # Follow component references transitively. A shared schema must stay
    # usable by a stable client even when the workflow that uses it changes.
    reached = set()

    def stable(value):
        if isinstance(value, list):
            for element in value:
                stable(element)
        elif isinstance(value, dict):
            assert not value.get("x-sparkles-experimental"), value.get("operationId")
            if "$ref" in value and value["$ref"] not in reached:
                reached.add(value["$ref"])
                stable(resolve(value))
            for element in value.values():
                stable(element)

    for binding in bindings:
        if binding["tier"].startswith("stable-"):
            stable(operations[binding["openapiPath"], binding["method"]])
    settings = doc["paths"][SETTINGS + "{kind}"]
    for kind, spec in CATALOG["datasetSettings"].items():
        for method, action_id in spec["methods"].items():
            op = settings[method.lower()]
            variant = op["x-sparkles-kinds"][kind]
            assert variant["action"] == action_id
            assert variant["feature"] == spec["featureGate"]
            assert variant["permission"] == actions[action_id]["auth"]["permission"]
            assert variant["media"] == spec["wire"][method]["media"]
            for key, node in (("requestVariant", op.get("requestBody", {})),
                              ("responseVariant", op["responses"]["200"])):
                if variant[key] is not None:
                    alternatives = node["content"]["application/json"]["schema"]["anyOf"]
                    assert 0 <= variant[key] < len(alternatives)
    print("Verified 510 published operations, their media types, grants and tiers.")
    print(f"Verified {len(reached)} stable references and {len(CATALOG['datasetSettings'])} settings kinds.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--contract", type=Path, help="Also compare the frozen input inventory.")
    args = parser.parse_args()
    bindings = CATALOG["bindings"]
    actions = CATALOG["actions"]
    expected = collections.Counter((b["template"], b["method"]) for b in bindings)
    assert len(expected) == len(bindings) == 514
    assert len({b["bindingId"] for b in bindings}) == len(bindings)
    assert len(actions) == 542
    assert {b["actionId"] for b in bindings} <= actions.keys()
    assert {a["resolve"] for a in actions.values() if "resolve" in a} <= CATALOG["resolvers"].keys() | {"datasetSettings"}
    compat = [b["template"] for b in bindings if b["family"] == "fuseki-compat"]
    assert len(compat) == 62
    assert len({t for t in compat if t.startswith("/$/")}) == 19
    assert len({t for t in compat if t.startswith("/{ds}")}) == 11
    assert collections.Counter(b["tier"] for b in bindings) == {
        "stable-compat": 62, "stable-core": 61, "experimental": 391
    }
    if args.contract:
        frozen = json.loads(args.contract.read_text())
        for src, dest in zip(frozen["bindings"], bindings, strict=True):
            assert src.items() <= dest.items(), src["bindingId"]
        assert frozen["datasetSettings"] == CATALOG["datasetSettings"]
        assert frozen["resolvers"] == CATALOG["resolvers"]
        assert frozen["actions"].keys() == actions.keys()
        for key, original in frozen["actions"].items():
            action = actions[key]
            for field, value in original.items():
                if value == "per-kind" and field == "minCommit":
                    value = False
                if field == "auth" and value["wholeDataset"] == "per-kind":
                    value = dict(value, wholeDataset=False)
                assert action[field] == value, (key, field)
        doc = json.loads((ROOT / "docs/openapi.json").read_text())
        for name in frozen["schemaMarkers"]:
            assert doc["components"]["schemas"][name]["x-sparkles-experimental"], name
    actual = collections.Counter(registrations())
    for kind, spec in CATALOG["datasetSettings"].items():
        assert set(spec["methods"].values()) <= actions.keys()
        if spec["layered"]:
            continue
        for method in spec["methods"]:
            expected[SETTINGS + kind, method] += 1
    assert actual == expected, (actual - expected, expected - actual)
    print(f"Verified {len(bindings)} bindings over {len(actual)} explicit registrations.")
    published(bindings, actions)


if __name__ == "__main__":
    main()
