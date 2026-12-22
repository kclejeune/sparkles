"""Deterministic Public Health Outbreak Surveillance replay, with a local source."""

import argparse
import hashlib
import json
import secrets
import tempfile
import time
from http.server import BaseHTTPRequestHandler
from pathlib import Path

from local import Installation, digest, receiver, until

RUN = "/$/jobs/cases"
OWNER = "urn:x-sparkles:principal:token:cfg-analyst"
GRAPH = "urn:cases"
IDO = "http://purl.obolibrary.org/obo/IDO_0000511"
WKT = "http://www.opengis.net/ont/geosparql#wktLiteral"
FLAGS = ("--license-policy", "enforce", "--outbound-allow-private")
COUNTIES = {"Alder": (0, 10), "Birch": (10, 20)}


def source_bytes():
    # Small synthetic FHIR Condition records in the shape of a Synthea export.
    # The adapter maps the fictional county extension to an interior point.
    lines = [
        "<urn:Restricted> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://www.w3.org/2002/07/owl#Class> .",
        '<urn:Restricted> <http://www.w3.org/2000/01/rdf-schema#label> "Quarantine" .',
    ]
    for i, county in enumerate(
        ("Alder", "Alder", "Alder", "Birch", "Birch", "Alder"), 1
    ):
        condition = {
            "resourceType": "Condition",
            "id": f"case-{i}",
            "subject": {"reference": f"Patient/{i}"},
            "onsetDateTime": "2026-01-01T12:00:00Z",
            "verificationStatus": {
                "coding": [{"code": "provisional" if i == 6 else "confirmed"}]
            },
            "extension": [{"url": "urn:county", "valueString": county}],
        }
        subject = f"<urn:{condition['id']}>"
        status = condition["verificationStatus"]["coding"][0]["code"]
        x = COUNTIES[condition["extension"][0]["valueString"]][0] + 1
        lines.extend(
            [
                f'{subject} <urn:onset> "{condition["onsetDateTime"]}"^^<http://www.w3.org/2001/XMLSchema#dateTime> .',
                f'{subject} <urn:point> "POINT ({x} 1)"^^<{WKT}> .',
                f"{subject} <urn:status> <urn:{status}> .",
            ]
        )
        if status == "confirmed":
            lines.append(f"{subject} <urn:included> <{IDO}> .")
    return ("\n".join(lines) + "\n").encode()


def ingest(app, data, url, token, requests):
    body = source_bytes()
    sha = hashlib.sha256(body).hexdigest()
    app.http(
        "POST",
        "/$/resources",
        {
            "id": "surveillance",
            "kind": "source",
            "title": "Synthetic cases",
            "license": "CC-BY-NC-4.0",
            "versions": [
                {
                    "version": "1",
                    "distributions": [
                        {"url": url, "sha256": sha, "byteSize": len(body)}
                    ],
                }
            ],
        },
    )
    recipe = {
        "kind": "recipe",
        "format": 1,
        "inputs": [
            {"source": {"resource": "surveillance", "version": "1"}, "graph": GRAPH}
        ],
    }
    load = "/$/sources/cases/load"
    head = app.history("cases")["head"]
    refusal = app.http("POST", load, recipe, expect=(403,))
    assert refusal["code"] == "license-unaccepted" and not requests
    app.http("POST", "/$/resources/surveillance/acceptance")
    refusal = app.http("POST", load, recipe, expect=(403,))
    assert refusal["code"] == "source-credential-required" and not requests
    credentials = data / ".source-credentials"
    credentials.mkdir(exist_ok=True)
    bearer = credentials / (hashlib.sha256(url.encode()).hexdigest() + ".bearer")
    bearer.touch(mode=0o600)
    bearer.write_text(token)
    failure = app.http("POST", load, recipe, expect=(502,))
    assert failure["code"] == "source-fetch-failed" and token not in str(failure)
    assert app.history("cases")["head"] == head
    result = app.http("POST", load, recipe)
    assert requests == [None, f"bytes={len(body) // 2}-"], requests
    commit = app.history("cases")["head"]
    assert commit == head + 1
    manifest = app.http("GET", f"/$/sources/cases/manifests/{commit}")
    check_manifest(app, manifest, url)
    assert token not in str(manifest) and token not in str(result)
    assert result["manifest"] == manifest
    bearer.unlink()
    return commit, manifest


def check_manifest(app, manifest, url):
    assert manifest["datasetId"] == app.history("cases")["datasetId"]
    pin = {"resource": "surveillance", "version": "1"}
    (input_spec,) = manifest["recipe"]["inputs"]
    assert input_spec["graph"] == GRAPH and input_spec["source"] == pin
    (file,) = manifest["plan"]["files"]
    body = source_bytes()
    assert file["graph"] == GRAPH and file["source"] == pin
    assert file["url"] == url and file["byteSize"] == len(body)
    assert file["sha256"] == hashlib.sha256(body).hexdigest()


def discovery(app):
    for name, graph, license_id in [
        ("private", GRAPH, "CC-BY-NC-4.0"),
        ("ido", "urn:terms", "CC0-1.0"),
    ]:
        app.http(
            "POST",
            "/$/resources",
            {
                "id": name,
                "kind": "vocabulary",
                "title": name,
                "license": license_id,
                "graphs": [{"dataset": "cases", "graph": graph}],
                "versions": [{"version": "1"}, {"version": "2"}],
            },
        )
    for path in ("/$/ld/search?mode=lexical&q=", "/ols4/api/search?q="):
        refusal = app.http("GET", path + "Quarantine", expect=(403,))
        assert refusal[
            "code"
        ] == "license-policy-refused" and "urn:Restricted" not in str(refusal)
        public = app.http("GET", path + "Infection")
        assert IDO in str(public) and "urn:Restricted" not in str(public), public


def check_proposal(app, receipt, suffix):
    rows = app.query(
        "cases",
        f"""SELECT ?proposal WHERE {{
        GRAPH <urn:sparkles-vocabulary-locks:definition> {{
          <{receipt["id"]}> <urn:sparkles:vocabularyLockProposal> ?proposal
        }} }}""",
        suffix,
    )["results"]["bindings"]
    (row,) = rows
    assert json.loads(row["proposal"]["value"]) == receipt["proposal"]


def reviewed_definition(app):
    resources = "/$/resources"
    app.http(
        "POST",
        resources,
        {
            "id": "definition",
            "kind": "vocabulary",
            "title": "Case definition",
            "license": "CC0-1.0",
            "versions": [
                {"version": v, "imports": [{"resource": "ido", "version": v}]}
                for v in ("1", "2")
            ],
        },
    )
    base = resources + "/definition/versions/"
    lock = app.http("GET", base + "1/lock")
    main = "/$/branches/cases/main"
    app.http("PATCH", main, {"protected": True})
    app.http("POST", "/$/branches/cases", {"name": "review"})
    proposed = app.http("POST", base + "2/lock/propose/cases?branch=review", lock)
    proposal = proposed["proposal"]
    assert (
        proposed["branch"] == "review"
        and proposed["graph"] == "urn:sparkles-vocabulary-locks:definition"
    )
    for field, diff, version in [("base", "removed", "1"), ("proposed", "added", "2")]:
        root = proposal[field]["root"]
        (ido,) = proposal[field]["imports"]
        assert root["pin"] == {"resource": "definition", "version": version}
        assert ido["pin"] == {"resource": "ido", "version": version}
        assert proposal[diff] == [root, ido]
    check_proposal(app, proposed, "?branch=review")
    assert not app.query(
        "cases", "ASK { GRAPH <urn:sparkles-vocabulary-locks:definition> { ?s ?p ?o } }"
    )["boolean"]
    assert proposal["base"] == lock and proposal["proposed"] == app.http(
        "GET", base + "2/lock"
    )
    assert proposal["gates"]["lockVerified"] and proposal["gates"]["termsAccepted"]
    change = f"""INSERT DATA {{
        GRAPH <urn:terms> {{ <urn:provisional> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <{IDO}> }}
        GRAPH <urn:cases> {{ <urn:case-6> <urn:included> <{IDO}> }} }}"""
    app.update("cases", change, expect=(403,))
    app.update("cases", change, "?branch=review")
    path = "/$/merge-requests/cases"
    request = app.http(
        "POST",
        path,
        {"source": "review", "title": "Include provisional cases", "review": True},
        user="editor",
    )
    path += "/" + request["id"]
    approve = {"revision": request["revision"], "verdict": "approve"}
    app.http("POST", path + "/reviews", approve, user="editor", expect=(403,))
    approved = app.http("POST", path + "/reviews", approve, user="reviewer")
    assert approved["status"] == "approved"
    app.http(
        "POST", path + "/merge", {"revision": approved["revision"]}, user="reviewer"
    )
    receipt = app.http("GET", path, user="reviewer")
    assert (
        receipt["status"] == "merged"
        and receipt["commit"] == app.history("cases")["head"]
    )
    check_proposal(app, proposed, "")
    app.http("PATCH", main, {"protected": False})
    classification = app.http(
        "POST",
        "/$/ontology/cases/classify",
        {
            "graph": "urn:terms",
            "elOnly": True,
            "assertions": False,
            "about": "urn:provisional",
        },
    )
    assert (
        classification["complete"] and IDO in classification["class"]["superClasses"]
    ), classification


def define_analysis(app):
    app.http(
        "PUT",
        "/$/views/cases/active",
        {
            "query": "SELECT (COUNT(?s) AS ?n) WHERE { GRAPH <urn:cases> { ?s <urn:included> ?d } }"
        },
    )
    app.http(
        "PUT",
        RUN + "/settings",
        {
            "format": 1,
            "profile": 1,
            "enabled": True,
            "definitions": {
                "incidence": {
                    "kind": "analysis",
                    "graphs": [GRAPH],
                    "submitters": [OWNER],
                    "workers": [OWNER],
                }
            },
        },
    )
    submit(app, "initial")


def submit(app, key, expect=range(200, 300)):
    return app.http(
        "POST",
        RUN,
        {
            "definition": "incidence",
            "idempotencyKey": key,
            "payload": {
                "automatic": True,
                "executor": {"kind": "count", "predicate": "urn:included"},
            },
        },
        user="analyst",
        expect=expect,
    )


def current(app, expected, last=None):
    def newest():
        runs = app.http("GET", RUN, user="analyst")["runs"]
        if not runs or runs[0]["id"] == last:
            return None
        run = app.http("GET", RUN + "/" + runs[0]["id"], user="analyst")
        assert run["state"] not in ("failed", "cancelled"), run
        return run["analysis"]

    status = until(
        newest, lambda s: s and s["freshness"] == "current" and s["assessment"]
    )
    manifest = status["manifest"]
    assert manifest["principal"] == OWNER and manifest["previous"] == last, manifest
    assert status["assessment"]["conclusion"] == {"kind": "count", "value": expected}, (
        status
    )
    assert manifest["commit"] == app.history("cases")["head"]
    app.http("GET", RUN + "/" + manifest["run"], user="reviewer", expect=(404,))
    rows = app.query(
        "cases",
        """PREFIX view: <urn:x-sparkles:view#>
        SELECT ?n ?c WHERE { SERVICE view:read { [] view:name "active" ; view:bind ?n ; view:commit ?c } }""",
        user="analyst",
    )["results"]["bindings"]
    (row,) = rows
    assert (
        int(row["n"]["value"]) == expected
        and int(row["c"]["value"]) == manifest["commit"]
    ), rows
    return manifest, int(row["n"]["value"])


def reporting_day(app):
    """Attach a valid day to the original case definition before the late edit."""
    app.http(
        "PATCH",
        "/$/settings/cases/evidence",
        {
            "format": 1,
            "profile": 1,
            "enabled": True,
            "sourceRecords": ["urn:source"],
            "proposals": ["urn:claims"],
        },
    )

    def boundary(day):
        instant = f"2026-01-0{day}T00:00:00Z"
        return {
            "kind": "known",
            "earliest": instant,
            "latest": instant,
            "precision": "urn:x-sparkles:valid-time:Day",
            "sourceValue": instant[:10],
        }

    receipt = app.http(
        "POST",
        "/cases/claims",
        {
            "idempotencyKey": "report",
            "revisions": [
                {
                    "key": "rev",
                    "sourceKey": "desk",
                    "source": "urn:bulletin",
                    "content": {"text": "Count confirmed cases on January 1"},
                }
            ],
            "claims": [
                {
                    "key": "rule",
                    "occurrenceKey": "day",
                    "revision": {"key": "rev"},
                    "kind": "reported",
                    "polarity": "positive",
                    "author": "urn:desk",
                    "proposition": "<urn:definition> <urn:includes> <urn:confirmed>",
                    "validity": {
                        "start": boundary(1),
                        "end": boundary(2),
                        "normalization": {
                            "status": "normalized",
                            "method": "urn:calendar",
                            "methodVersion": "1",
                            "calendar": "urn:x-sparkles:valid-time:Gregorian",
                        },
                    },
                }
            ],
        },
    )
    (iri,) = [r["iri"] for r in receipt["records"] if r["key"] == "rule"]
    query = "SELECT ?claim { GRAPH <urn:claims> { ?claim a <urn:x-sparkles:evidence:Claim> } }"
    saved = app.http("PUT", "/$/queries/cases/rule", {"query": query})
    candidate = {"name": "rule", "version": 1, "digest": saved["version"]["digest"]}
    app.http(
        "PUT",
        "/$/settings/cases/temporal",
        {
            "enabled": True,
            "candidates": [candidate],
            "maxSpanMs": 86400000,
            "profileDigests": [
                "sha256:32d4d68c0d7938883cb2d03eab0957940ee678fa8baa3c88d6f9f98f781fa0e8"
            ],
            "claimGraphs": ["urn:source", "urn:claims"],
        },
    )
    return candidate, iri


def check_cutoff(app, cutoff, candidate, iri):
    dataset = app.history("cases")["datasetId"]
    for day, verdict in [(1, "definite"), (2, "outside")]:
        request = {
            "datasetId": dataset,
            "branchId": dataset,
            "at": f"commit:{cutoff}",
            "profile": 1,
            "candidate": candidate,
            "validAt": f"2026-01-0{day}T00:00:00Z",
        }
        raw = app.http("POST", "/cases/temporal/select", request, user="analyst")
        header, row = map(json.loads, raw.splitlines())
        assert (
            header["commit"] == cutoff
            and header["candidateDigest"] == candidate["digest"]
        )
        assert (
            row["bindings"]["claim"] == f"<{iri}>" and row["temporalVerdict"] == verdict
        ), row
        app.http(
            "POST", "/cases/temporal/select", request, user="public", expect=(403, 404)
        )


def county_query(version):
    rule = "<urn:confirmed>" if version == 1 else "<urn:confirmed> <urn:provisional>"
    return f"""PREFIX geof: <http://www.opengis.net/def/function/geosparql/>
        SELECT ?county (COUNT(DISTINCT ?case) AS ?n) WHERE {{
          GRAPH <urn:cases> {{ ?case <urn:point> ?p ; <urn:onset> ?onset ; <urn:status> ?status }}
          VALUES ?status {{ {rule} }}
          GRAPH <urn:areas> {{ ?county <urn:polygon> ?shape }}
          FILTER(?onset >= "2026-01-01T00:00:00Z"^^<http://www.w3.org/2001/XMLSchema#dateTime>)
          FILTER(?onset < "2026-01-02T00:00:00Z"^^<http://www.w3.org/2001/XMLSchema#dateTime>)
          FILTER(geof:sfWithin(?p, ?shape))
        }} GROUP BY ?county ORDER BY ?county"""


def counts(app, version, expected, at="head"):
    rows = app.http(
        "GET",
        f"/cases/queries/incidence?version={version}&at={at}",
        user="analyst",
        headers={"Accept": "application/sparql-results+json"},
    )
    got = [
        (r["county"]["value"], int(r["n"]["value"]))
        for r in rows["results"]["bindings"]
    ]
    assert got == list(zip(["urn:Alder", "urn:Birch"], expected)), got
    return got


def publish(app, aggregates):
    # The application publishes only county cells meeting its minimum of three.
    visible = [(iri, n) for iri, n in aggregates if n >= 3]
    rows = " ".join(f"<{iri}> <urn:count> {n} ." for iri, n in visible)
    app.update("bulletin", f"CLEAR DEFAULT; INSERT DATA {{ {rows} }}")
    query = "SELECT ?county ?n { ?county <urn:count> ?n } ORDER BY ?county"
    public = app.query("bulletin", query, user="public")["results"]["bindings"]
    answer = [(r["county"]["value"], int(r["n"]["value"])) for r in public]
    assert answer == visible
    app.query("cases", county_query(2), user="public", expect=(403, 404))
    app.http(
        "POST",
        "/cases/explain",
        county_query(2),
        mime="application/sparql-query",
        user="public",
        expect=(403, 404),
    )
    explanation = app.http(
        "POST",
        "/bulletin/explain",
        query,
        mime="application/sparql-query",
        user="public",
    )
    assert "plan" in explanation and "urn:case-" not in str(explanation)
    return ", ".join(f"{iri[4:]} {n}" for iri, n in answer)


def replay(app, source, token, requests):
    data = app.root / "catalog"
    checked_counts = []

    def observe(expected, previous=None):
        manifest, count = current(app, expected, previous)
        checked_counts.append(count)
        return manifest

    def policy(level):
        app.grants(
            analyst={"cases": level},
            public={"bulletin": "read"},
        )

        app.user("reviewer", {"cases": "admin"})
        app.user("editor", {"cases": "write"})

    policy("admin")
    with app.serve(data, *FLAGS):
        for name in ("cases", "bulletin"):
            app.http("POST", "/$/datasets", {"name": name, "type": "persistent"})
        commit, manifest = ingest(app, data, source, token, requests)
        areas = " ".join(
            f'<urn:{name}> <urn:polygon> "POLYGON (({x} 0,{y} 0,{y} 10,{x} 10,{x} 0))"^^<{WKT}> .'
            for name, (x, y) in COUNTIES.items()
        )
        app.update(
            "cases",
            f"""PREFIX owl: <http://www.w3.org/2002/07/owl#>
            INSERT DATA {{ GRAPH <urn:areas> {{ {areas} }}
            GRAPH <urn:terms> {{ <{IDO}> a owl:Class ;
              <http://www.w3.org/2000/01/rdf-schema#label> "Infection" .
              <urn:provisional> a owl:Class }} }}""",
        )
        discovery(app)
        app.http(
            "POST", "/$/snapshots/cases", {"name": "reported", "at": f"commit:{commit}"}
        )
        app.compact("cases")
    with app.serve(data, *FLAGS):
        retained = app.http("GET", f"/$/sources/cases/manifests/{commit}")
        check_manifest(app, retained, source)
        assert retained == manifest
        stored = "/$/queries/cases/incidence"
        app.http("PUT", stored, {"query": county_query(1)})
        rule = reporting_day(app)
        define_analysis(app)
        first = observe(5)["run"]
        cutoff = app.history("cases")["head"]
        assert publish(app, counts(app, 1, (3, 2))) == "Alder 3"
        app.update(
            "cases",
            f"""DELETE WHERE {{ GRAPH <urn:cases> {{ <urn:case-3> <urn:point> ?p }} }};
            INSERT DATA {{ GRAPH <urn:cases> {{ <urn:case-3> <urn:point> "POINT (11 1)"^^<{WKT}> }} }}""",
        )
        corrected = observe(5, first)["run"]
        assert publish(app, counts(app, 1, (2, 3))) == "Birch 3"
        reviewed_definition(app)
        app.http(
            "PUT", stored, {"query": county_query(2)}, headers={"If-Match": '"v1"'}
        )
        revised = observe(6, corrected)["run"]
        assert publish(app, counts(app, 2, (3, 3))) == "Alder 3, Birch 3"
        app.update("cases", "DELETE WHERE { GRAPH <urn:cases> { <urn:case-4> ?p ?o } }")
        withdrawn = observe(5, revised)["run"]
        assert publish(app, counts(app, 2, (3, 2))) == "Alder 3"
        check_cutoff(app, cutoff, *rule)
        counts(app, 1, (3, 2), cutoff)
    policy("read")
    with app.serve(data, *FLAGS):
        app.http("GET", RUN + "/" + withdrawn, user="analyst", expect=(404,))
        assert app.http("GET", RUN, user="analyst")["runs"] == []
        submit(app, "blocked", expect=(403, 404))
        # Invalidate the automatic target while its owner lacks authority.
        # Leave two scheduler ticks for a faulty worker to publish.
        app.update("cases", "DELETE WHERE { GRAPH <urn:cases> { <urn:case-5> ?p ?o } }")
        invalidated = app.history("cases")["head"]
        time.sleep(2.1)
        assert app.http("GET", RUN, user="analyst")["runs"] == []
    regrant_ms = time.time_ns() // 1_000_000
    policy("admin")
    with app.serve(data, *FLAGS):
        # The first successor has to be evaluated after reauthorization.
        # No new submission or RDF edit may help the reconciler.
        renewed = observe(4, withdrawn)
        assert renewed["evaluatedMs"] >= regrant_ms, renewed
        assert renewed["commit"] == invalidated
        assert publish(app, counts(app, 2, (3, 1))) == "Alder 3"
        retained = app.http("GET", f"/$/sources/cases/manifests/{commit}")
        check_manifest(app, retained, source)
        assert retained == manifest
    return {
        "demo": "2.4",
        "checked_counts": checked_counts,
        "ranges": requests,
        "source_sha256": hashlib.sha256(source_bytes()).hexdigest(),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    requests = []
    token = secrets.token_urlsafe(32)

    class Source(BaseHTTPRequestHandler):
        def do_GET(self):
            if (
                self.path != "/cases.nt"
                or self.headers.get("Authorization") != "Bearer " + token
            ):
                self.send_error(403)
                return
            requests.append(self.headers.get("Range"))
            body = source_bytes()
            split = len(body) // 2
            self.send_response(200 if len(requests) == 1 else 206)
            if len(requests) > 1:
                self.send_header(
                    "Content-Range", f"bytes {split}-{len(body) - 1}/{len(body)}"
                )
                body = body[split:]
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body[:split] if len(requests) == 1 else body)

    with tempfile.TemporaryDirectory() as root, receiver(Source) as url:
        app = Installation(args.binary, Path(root))
        result = replay(app, url + "/cases.nt", token, requests)
        result["server_sha256"] = digest(app.binary)
        print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
