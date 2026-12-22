#!/usr/bin/env bash
# Flagship Demo 2.1 (Agent Memory & Reviewed Ontology Evolution, item 462)
# Deterministic end-to-end contract walkthrough across CLI, MCP, HTTP, Python, and TypeScript.
#
# Usage:
#   testsuite/memory/agent-memory/harness/walkthrough.sh --dry-run
#   testsuite/memory/agent-memory/harness/walkthrough.sh --live --server http://127.0.0.1:3030 --dataset ops-memory-demo
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
DEMO_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
MODE="dry-run"
SERVER_URL="http://127.0.0.1:3030"
DATASET="ops-memory-demo"
CREATE_DATASET=0
ALLOW_MUTATE=0
TOKEN="${SPARKLES_TOKEN:-}"
SECURITY_TOKEN="${SPARKLES_SECURITY_TOKEN:-}"
PUBLIC_TOKEN="${SPARKLES_PUBLIC_TOKEN:-}"

usage() {
  cat << 'EOF'
Usage: walkthrough.sh [--dry-run | --live --server URL --dataset NAME (--create-dataset | --allow-mutate)]

Modes:
  --dry-run   Verify offline fixtures (and prebuilt sparkles CLI checks when
              available), print copyable cross-surface commands, and run Python
              and TypeScript offline metadata checks (default; no server needed).
  --live      Execute live HTTP/MCP contract checks against a fresh empty
              disposable dataset on a running Sparkles server. Refuses already
              populated datasets (head > 0) before writing evidence settings.
              Writes C25 evidence settings, proposes and replays claims, accepts
              and withdraws a claim, and verifies stateless MCP templates (and
              authenticated resolve equivalence when SPARKLES_SECURITY_TOKEN and
              SPARKLES_PUBLIC_TOKEN are set).

Options:
  --server URL       Base URL of a running Sparkles server (default: http://127.0.0.1:3030)
  --dataset NAME     Disposable target dataset name (default: ops-memory-demo)
  --create-dataset   Provision a fresh in-memory dataset via POST /$/datasets
                     (fails if the dataset already exists)
  --allow-mutate     Explicitly permit mutating an existing empty disposable
                     dataset (head == 0)
  -h, --help         Show this help text
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --dry-run)
      MODE="dry-run"
      ;;
    --live)
      MODE="live"
      ;;
    --server)
      SERVER_URL="${2:?--server requires a URL}"
      shift
      ;;
    --dataset)
      DATASET="${2:?--dataset requires a dataset name}"
      shift
      ;;
    --create-dataset)
      CREATE_DATASET=1
      ;;
    --allow-mutate)
      ALLOW_MUTATE=1
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
  shift
done

shell_quote() {
  printf '%q' "$1"
}

if [ "${MODE}" = "live" ] && [ "${CREATE_DATASET}" != "1" ] && [ "${ALLOW_MUTATE}" != "1" ]; then
  echo "Refusing to mutate dataset '${DATASET}' in --live mode without --create-dataset or --allow-mutate." >&2
  echo "Live mode updates evidence settings via PATCH /$/settings/${DATASET}/evidence and writes claim proposals, reviews, and withdrawals." >&2
  echo "Pass --create-dataset to provision a fresh disposable dataset, or --allow-mutate to target an existing empty disposable dataset." >&2
  exit 2
fi

if [ "${SPARKLES_WALKTHROUGH_SKIP_VERIFY:-0}" != "1" ]; then
  echo "==> Step 0: Verify deterministic Demo 2.1 fixture pack"
  python3 -B "${DEMO_DIR}/harness/verify_fixtures.py" --check
fi

if [ "${MODE}" = "dry-run" ]; then
  echo ""
  echo "==> Step 1 [CLI, runnable today]: Check OWL 2 EL/RL profiles, load v1 assets, and validate entities graph"
  echo "    sparkles ontology check $(shell_quote "${DEMO_DIR}/ontology/v1/ops-memory.ttl") --profile el,rl"
  echo "    sparkles load --create --loc /tmp/ops-memory-demo --graph urn:x-sparkles:demo:agent-memory:graph:ontology $(shell_quote "${DEMO_DIR}/ontology/v1/ops-memory.ttl")"
  echo "    sparkles load --loc /tmp/ops-memory-demo --graph urn:x-sparkles:demo:agent-memory:graph:shapes $(shell_quote "${DEMO_DIR}/ontology/v1/shapes.ttl")"
  echo "    sparkles load --loc /tmp/ops-memory-demo --graph urn:x-sparkles:demo:agent-memory:graph:entities $(shell_quote "${DEMO_DIR}/data/entities.ttl")"
  echo "    sparkles shacl --loc /tmp/ops-memory-demo --graph urn:x-sparkles:demo:agent-memory:graph:entities --shapes $(shell_quote "${DEMO_DIR}/ontology/v1/shapes.ttl")"

  echo ""
  echo "==> Step 2 [HTTP / MCP, runnable today]: Configure C25 evidence settings and propose/review/withdraw claims"
  echo "    Note: Live MCP write tools require server update enablement (--allow-update / --mcp-allow-update) and caller write grants."
  echo "    PATCH ${SERVER_URL}/\$/settings/${DATASET}/evidence  (body: manifest.json#evidenceSettings)"
  echo "    POST ${SERVER_URL}/${DATASET}/claims               (idempotencyKey: demo-2.1-ingest-handover-2026-01)"
  echo "    MCP  propose_claims                                (--profile memory)"
  echo "    POST ${SERVER_URL}/${DATASET}/claims/review        (policy: ops-memory, policyVersion: 1, ifHead: <head>, supersedes: <prior>)"
  echo "    MCP  review_claims                                 (--profile admin)"
  echo "    POST ${SERVER_URL}/${DATASET}/claims/withdraw      (idempotencyKey: demo-2.1-withdraw-ledger-q1)"
  echo "    MCP  withdraw_claims                               (--profile memory)"

  echo ""
  echo "==> Step 3 [SPARQL / MCP, runnable today + Wave B items 81, 341, 395]: Competency queries Q01..Q06"
  echo "    Q01-memory-accepted-retrieval.rq     -> accepted projections with live supports (runnable today)"
  echo "    Q02-temporal-point-in-time.rq        -> offline asOf + validAt model via outer VALUES (C27 projection helper: item 341)"
  echo "    Q03-temporal-interval-overlap.rq     -> half-open [validFrom, validTo) overlap via outer VALUES (item 341)"
  echo "    Q04-citation-and-lineage-accuracy.rq -> Unicode passage & RFC 6901 (~1 and ~0) JSON Pointer citations (item 81)"
  echo "    Q05-conflict-and-lifecycle-audit.rq  -> conflicts, supersession, open queue, withdrawal (item 81)"
  echo "    Q06-auth-hidden-vs-missing.rq        -> offline FROM NAMED view & live 422 evidence-unavailable equivalence (items 81, 395)"

  echo ""
  echo "==> Step 4 [CLI / Branch, runnable today + Wave C item 459 / Wave B item 462]: Protected ontology v2 migration & rollback"
  echo "    sparkles branch create --loc /tmp/ops-memory-demo ontology-v2-migration --note \"Ontology v2.0.0 migration\""
  echo "    sparkles ontology check $(shell_quote "${DEMO_DIR}/ontology/v2/ops-memory.ttl") --profile el,rl"
  echo "    sparkles update --loc /tmp/ops-memory-demo --branch ontology-v2-migration \"CLEAR SILENT GRAPH <urn:x-sparkles:demo:agent-memory:graph:ontology> ; CLEAR SILENT GRAPH <urn:x-sparkles:demo:agent-memory:graph:shapes>\""
  echo "    sparkles load --loc /tmp/ops-memory-demo --branch ontology-v2-migration --graph urn:x-sparkles:demo:agent-memory:graph:ontology $(shell_quote "${DEMO_DIR}/ontology/v2/ops-memory.ttl")"
  echo "    sparkles load --loc /tmp/ops-memory-demo --branch ontology-v2-migration --graph urn:x-sparkles:demo:agent-memory:graph:shapes $(shell_quote "${DEMO_DIR}/ontology/v2/shapes.ttl")"
  echo "    sparkles load --loc /tmp/ops-memory-demo --branch ontology-v2-migration --graph urn:x-sparkles:demo:agent-memory:graph:entities $(shell_quote "${DEMO_DIR}/migration/remediation-patch.ttl")"
  echo "    sparkles dump --loc /tmp/ops-memory-demo --branch ontology-v2-migration --graph urn:x-sparkles:demo:agent-memory:graph:entities --format nt > /tmp/entities-v2.nt"
  echo "    sparkles shacl --data /tmp/entities-v2.nt --shapes $(shell_quote "${DEMO_DIR}/ontology/v2/shapes.ttl")"
  echo "    sparkles diff --loc /tmp/ops-memory-demo --branch ontology-v2-migration commit:3 head --format patch"
  echo "    (Static receipt/rollback fixtures illustrate post-evidence commits 12 and 15; on this fresh DB main head is commit:3.)"

  if [ "${SPARKLES_WALKTHROUGH_SKIP_CLIENTS:-0}" != "1" ]; then
    echo ""
    echo "==> Step 5 [Python & TypeScript offline metadata and error-mapping checks]"
    python3 -B "${DEMO_DIR}/harness/clients/python_walkthrough.py" --dry-run
    if command -v node > /dev/null 2>&1; then
      node "${DEMO_DIR}/harness/clients/ts_walkthrough.mjs" --dry-run
    else
      echo "    [SKIP] node not in PATH; skipped ts_walkthrough.mjs metadata check"
    fi
  fi
  exit 0
fi

echo "==> Live mode against ${SERVER_URL} (dataset: ${DATASET})"
AUTH_ARGS=()
if [ -n "${TOKEN}" ]; then
  AUTH_ARGS=(-H "Authorization: Bearer ${TOKEN}")
fi

if [ "${CREATE_DATASET}" = "1" ]; then
  echo "    Provisioning fresh disposable dataset ${DATASET} via POST /$/datasets"
  CREATE_TMP="$(mktemp)"
  CREATE_STATUS="$(printf '{"dbName":"%s","dbType":"mem"}' "${DATASET}" | curl -sS -o "${CREATE_TMP}" -w '%{http_code}' "${AUTH_ARGS[@]}" \
    -X POST -H "Content-Type: application/json" --data-binary @- \
    "${SERVER_URL}/\$/datasets")"
  if [ "${CREATE_STATUS}" != "200" ] && [ "${CREATE_STATUS}" != "201" ]; then
    echo "Failed to create disposable dataset '${DATASET}' (HTTP ${CREATE_STATUS}): $(cat "${CREATE_TMP}")" >&2
    rm -f "${CREATE_TMP}"
    exit 1
  fi
  rm -f "${CREATE_TMP}"
fi

echo "    Checking server capability discovery at ${SERVER_URL}/\$/server"
curl -fsS "${AUTH_ARGS[@]}" "${SERVER_URL}/\$/server" | python3 -B -c '
import json, sys
info = json.load(sys.stdin)
ver = info.get("version")
claims = info.get("capabilities", {}).get("claims", {})
print(f"    Server version={ver} claims_capabilities={claims}")
'

echo "    Verifying target dataset '${DATASET}' is empty (head == 0) before writing settings"
INIT_COMMITS="$(curl -fsS "${AUTH_ARGS[@]}" "${SERVER_URL}/\$/commits/${DATASET}?limit=1")"
if ! python3 -B -c '
import json, sys
head = json.loads(sys.argv[1]).get("head")
if head != 0:
    print(
        f"Refusing to run walkthrough.sh --live against already-populated dataset "
        f"(head={head}). The full propose/review/withdraw lifecycle requires a fresh "
        f"empty disposable dataset (head == 0); pass --create-dataset with a fresh name "
        f"or target an empty dataset before writing settings.",
        file=sys.stderr,
    )
    sys.exit(2)
' "${INIT_COMMITS}"; then
  exit 2
fi

echo "    Applying C25 evidence settings from manifest.json"
python3 -B -c '
import json, pathlib, sys
m = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
print(json.dumps(m["evidenceSettings"]))
' "${DEMO_DIR}/manifest.json" | curl -fsS "${AUTH_ARGS[@]}" \
  -X PATCH \
  -H "Content-Type: application/json" \
  --data-binary @- \
  "${SERVER_URL}/\$/settings/${DATASET}/evidence" > /dev/null

echo "    Executing propose-and-replay contract scenario via POST /${DATASET}/claims"
PROPOSAL_JSON="$(python3 -B -c '
import json, pathlib, sys
r = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
s = next(x for x in r["scenarios"] if x["id"] == "propose-and-replay")
print(json.dumps(s["request"]))
' "${DEMO_DIR}/data/replay-fixture.json")"

DIVERGENT_JSON="$(python3 -B -c '
import json, pathlib, sys
r = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
s = next(x for x in r["scenarios"] if x["id"] == "propose-and-replay")
print(json.dumps(s["divergentPayloadRequest"]))
' "${DEMO_DIR}/data/replay-fixture.json")"

FIRST_RESP="$(printf '%s' "${PROPOSAL_JSON}" | curl -fsS "${AUTH_ARGS[@]}" \
  -X POST -H "Content-Type: application/json" --data-binary @- \
  "${SERVER_URL}/${DATASET}/claims")"

REPLAY_RESP="$(printf '%s' "${PROPOSAL_JSON}" | curl -fsS "${AUTH_ARGS[@]}" \
  -X POST -H "Content-Type: application/json" --data-binary @- \
  "${SERVER_URL}/${DATASET}/claims")"

HEAD_BEFORE="$(curl -fsS "${AUTH_ARGS[@]}" "${SERVER_URL}/\$/commits/${DATASET}?limit=1")"

DIV_TMP="$(mktemp)"
trap 'rm -f "${DIV_TMP}"' EXIT
DIV_STATUS="$(printf '%s' "${DIVERGENT_JSON}" | curl -sS -o "${DIV_TMP}" -w '%{http_code}' "${AUTH_ARGS[@]}" \
  -X POST -H "Content-Type: application/json" --data-binary @- \
  "${SERVER_URL}/${DATASET}/claims")"
DIV_BODY="$(cat "${DIV_TMP}")"

HEAD_AFTER="$(curl -fsS "${AUTH_ARGS[@]}" "${SERVER_URL}/\$/commits/${DATASET}?limit=1")"

python3 -B -c '
import json, sys
first = json.loads(sys.argv[1])
replay = json.loads(sys.argv[2])
div_status = int(sys.argv[3])
div_body = json.loads(sys.argv[4])
head_before = json.loads(sys.argv[5]).get("head")
head_after = json.loads(sys.argv[6]).get("head")

assert first.get("operation"), f"First response missing operation IRI: {first}"
assert first.get("committed") is True and first.get("replayed") is False, f"Unexpected first receipt: {first}"
assert "changed" not in first and "changed" not in replay, "Proposal receipts must not invent a changed field"
first_recs = {r["key"]: r for r in first.get("records", [])}
replay_recs = {r["key"]: r for r in replay.get("records", [])}
assert {"rev-handover", "c-billing-oncall"}.issubset(first_recs.keys()), f"Missing minted records in first receipt: {first_recs}"
for k in ("rev-handover", "c-billing-oncall"):
    assert first_recs[k].get("iri") and first_recs[k].get("recordDigest", "").startswith("sha256:")
    assert first_recs[k].get("existing") is False, f"Expected freshly minted record {k}: {first_recs[k]}"
assert set(first_recs.keys()) == set(replay_recs.keys()), "Replay changed record key set"
for k, r1 in first_recs.items():
    r2 = replay_recs[k]
    for field in ("key", "kind", "iri", "graph", "recordDigest"):
        assert r1.get(field) == r2.get(field), f"Replay record {k} field {field} drifted: {r1} vs {r2}"
for field in ("operation", "commit", "branchId", "firstAvailableAt", "hold"):
    assert replay.get(field) == first.get(field), f"Replay field {field} mismatch: {replay} vs {first}"
assert replay.get("committed") is False and replay.get("replayed") is True, f"Unexpected replay receipt: {replay}"
assert div_status == 409 and div_body.get("code") == "idempotency-conflict", (
    f"Expected 409 idempotency-conflict for divergent payload, got {div_status} {div_body}"
)
op = replay["operation"]
commit = replay["commit"]
assert head_before == head_after == commit, (
    f"Divergent replay advanced head: before={head_before} after={head_after} commit={commit}"
)
print(f"    [PASS] Proposal commit, exact replay, and 409 idempotency-conflict verified (operation={op}, commit={commit}).")
' "${FIRST_RESP}" "${REPLAY_RESP}" "${DIV_STATUS}" "${DIV_BODY}" "${HEAD_BEFORE}" "${HEAD_AFTER}"

echo "    Verifying direct-write refusal (409 profile-managed-graph) on POST /${DATASET}/update"
DIRECT_TMP="$(mktemp)"
DIRECT_STATUS="$(curl -sS -o "${DIRECT_TMP}" -w '%{http_code}' "${AUTH_ARGS[@]}" \
  -X POST -H "Content-Type: application/sparql-update" \
  --data-binary 'INSERT DATA { GRAPH <urn:x-sparkles:demo:agent-memory:graph:accepted> { <urn:x-sparkles:demo:agent-memory:data:svc-ledger> <urn:x-sparkles:demo:agent-memory:vocab#ownedBy> <urn:x-sparkles:demo:agent-memory:data:team-platform> } }' \
  "${SERVER_URL}/${DATASET}/update")"
python3 -B -c '
import json, pathlib, sys
st = int(sys.argv[1])
body = json.loads(pathlib.Path(sys.argv[2]).read_text(encoding="utf-8"))
assert st == 409 and body.get("code") == "profile-managed-graph", f"Expected 409 profile-managed-graph, got {st} {body}"
print("    [PASS] Direct write to protected C25 graph refused with 409 profile-managed-graph.")
' "${DIRECT_STATUS}" "${DIRECT_TMP}"
rm -f "${DIRECT_TMP}"

echo "    Executing live review, withdrawal, replay, and 409 target-withdrawn checks"
REVIEW_BODY="$(python3 -B -c '
import json, sys
first = json.loads(sys.argv[1])
head = json.loads(sys.argv[2]).get("head")
rec = next(r for r in first["records"] if r["key"] == "c-billing-oncall")
print(json.dumps({
    "policy": "ops-memory",
    "policyVersion": 1,
    "ifHead": head,
    "idempotencyKey": "demo-2.1-live-accept-billing",
    "decisions": [{
        "key": "d-billing",
        "target": rec["iri"],
        "targetDigest": rec["recordDigest"],
        "disposition": "accepted",
    }],
}))
' "${FIRST_RESP}" "${HEAD_AFTER}")"

REVIEW_RESP="$(printf '%s' "${REVIEW_BODY}" | curl -fsS "${AUTH_ARGS[@]}" \
  -X POST -H "Content-Type: application/json" --data-binary @- \
  "${SERVER_URL}/${DATASET}/claims/review")"

HEAD_AFTER_REVIEW="$(curl -fsS "${AUTH_ARGS[@]}" "${SERVER_URL}/\$/commits/${DATASET}?limit=1")"
WITHDRAW_BODY="$(python3 -B -c '
import json, sys
first = json.loads(sys.argv[1])
head = json.loads(sys.argv[2]).get("head")
rec = next(r for r in first["records"] if r["key"] == "c-billing-oncall")
print(json.dumps({
    "ifHead": head,
    "idempotencyKey": "demo-2.1-live-withdraw-billing",
    "withdrawals": [{
        "key": "w-billing",
        "target": rec["iri"],
        "targetDigest": rec["recordDigest"],
    }],
}))
' "${FIRST_RESP}" "${HEAD_AFTER_REVIEW}")"

WITHDRAW_RESP="$(printf '%s' "${WITHDRAW_BODY}" | curl -fsS "${AUTH_ARGS[@]}" \
  -X POST -H "Content-Type: application/json" --data-binary @- \
  "${SERVER_URL}/${DATASET}/claims/withdraw")"
WITHDRAW_REPLAY="$(printf '%s' "${WITHDRAW_BODY}" | curl -fsS "${AUTH_ARGS[@]}" \
  -X POST -H "Content-Type: application/json" --data-binary @- \
  "${SERVER_URL}/${DATASET}/claims/withdraw")"

HEAD_AFTER_WITHDRAW="$(curl -fsS "${AUTH_ARGS[@]}" "${SERVER_URL}/\$/commits/${DATASET}?limit=1")"
REACCEPT_BODY="$(python3 -B -c '
import json, sys
first = json.loads(sys.argv[1])
review = json.loads(sys.argv[2])
head = json.loads(sys.argv[3]).get("head")
rec = next(r for r in first["records"] if r["key"] == "c-billing-oncall")
dec = review["decisions"][0]["iri"]
print(json.dumps({
    "policy": "ops-memory",
    "policyVersion": 1,
    "ifHead": head,
    "decisions": [{
        "key": "d-reaccept",
        "target": rec["iri"],
        "targetDigest": rec["recordDigest"],
        "supersedes": dec,
        "disposition": "accepted",
    }],
}))
' "${FIRST_RESP}" "${REVIEW_RESP}" "${HEAD_AFTER_WITHDRAW}")"

REACC_TMP="$(mktemp)"
REACC_STATUS="$(printf '%s' "${REACCEPT_BODY}" | curl -sS -o "${REACC_TMP}" -w '%{http_code}' "${AUTH_ARGS[@]}" \
  -X POST -H "Content-Type: application/json" --data-binary @- \
  "${SERVER_URL}/${DATASET}/claims/review")"
python3 -B -c '
import json, pathlib, sys
review = json.loads(sys.argv[1])
w1 = json.loads(sys.argv[2])
w2 = json.loads(sys.argv[3])
ra_st = int(sys.argv[4])
ra_body = json.loads(pathlib.Path(sys.argv[5]).read_text(encoding="utf-8"))
assert review.get("committed") is True and len(review.get("changed", {}).get("inserted", [])) == 1, f"Unexpected review: {review}"
assert w1.get("committed") is True and len(w1.get("changed", {}).get("removed", [])) == 1, f"Unexpected withdraw: {w1}"
assert w2.get("committed") is False and w2.get("replayed") is True and not w2.get("changed", {}).get("removed"), f"Unexpected withdraw replay: {w2}"
assert ra_st == 409 and ra_body.get("code") == "target-withdrawn", f"Expected 409 target-withdrawn, got {ra_st} {ra_body}"
print("    [PASS] Review acceptance, withdrawal, empty-changed replay, and 409 target-withdrawn verified.")
' "${REVIEW_RESP}" "${WITHDRAW_RESP}" "${WITHDRAW_REPLAY}" "${REACC_STATUS}" "${REACC_TMP}"
rm -f "${REACC_TMP}"

echo "    Checking live stateless MCP /$/mcp resource templates (when MCP is enabled)"
MCP_TMP="$(mktemp)"
MCP_STATUS="$(curl -sS -o "${MCP_TMP}" -w '%{http_code}' "${AUTH_ARGS[@]}" \
  -X POST -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" \
  -H "MCP-Protocol-Version: 2026-07-28" -H "MCP-Method: resources/templates/list" \
  --data-binary '{"jsonrpc":"2.0","id":1,"method":"resources/templates/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}' \
  "${SERVER_URL}/\$/mcp")"
if [ "${MCP_STATUS}" = "200" ]; then
  python3 -B -c '
import json, pathlib, sys
raw = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
body = None
if raw.lstrip().startswith("{"):
    body = json.loads(raw)
else:
    for line in raw.splitlines():
        if line.startswith("data:"):
            candidate = line[5:].strip()
            if candidate.startswith("{"):
                body = json.loads(candidate)
                break
assert body is not None, f"Unparseable MCP response: {raw!r}"
assert "error" not in body, f"MCP probe returned JSON-RPC error: {body}"
templates = {t["uriTemplate"] for t in body.get("result", {}).get("resourceTemplates", [])}
for req in (
    "sparkles://{dataset}/graphs/{graph}",
    "sparkles://{dataset}/entities/{iri}",
    "sparkles://{dataset}/queries/{query}/results",
):
    assert req in templates, f"Missing C33 MCP template {req} in {sorted(templates)}"
print("    [PASS] Stateless MCP /$/mcp advertises C33 data-change resource templates.")
' "${MCP_TMP}"
elif [ "${MCP_STATUS}" = "404" ] || [ "${MCP_STATUS}" = "405" ] || [ "${MCP_STATUS}" = "501" ]; then
  echo "    [INFO] /$/mcp is not enabled (HTTP ${MCP_STATUS}); start server with --mcp --mcp-allow-update to run live MCP checks."
else
  echo "    [FAIL] /$/mcp probe failed with HTTP ${MCP_STATUS}: $(cat "${MCP_TMP}")" >&2
  rm -f "${MCP_TMP}"
  exit 1
fi
rm -f "${MCP_TMP}"

if [ -n "${SECURITY_TOKEN}" ] && [ -n "${PUBLIC_TOKEN}" ]; then
  echo "    Executing authenticated live hidden-vs-missing resolve equivalence scenario"
  SEC_SETUP_JSON="$(python3 -B -c '
import json, pathlib, sys
r = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
s = next(x for x in r["scenarios"] if x["id"] == "auth-hidden-vs-missing-equivalence")
print(json.dumps(s["liveAuthenticatedSetup"]["request"]))
' "${DEMO_DIR}/data/replay-fixture.json")"

  SEC_MINT_RESP="$(printf '%s' "${SEC_SETUP_JSON}" | curl -fsS \
    -H "Authorization: Bearer ${SECURITY_TOKEN}" \
    -X POST -H "Content-Type: application/json" --data-binary @- \
    "${SERVER_URL}/${DATASET}/claims")"

  MINTED_CLAIM_IRI="$(python3 -B -c '
import json, sys
resp = json.loads(sys.argv[1])
rec = next(r for r in resp["records"] if r["key"] == "c-security-escalation")
print(rec["iri"])
' "${SEC_MINT_RESP}")"

  HIDDEN_PROBE="$(python3 -B -c '
import json, sys
print(json.dumps({"references": [{"key": "probe", "record": {"iri": sys.argv[1], "kinds": ["Claim"]}}]}))
' "${MINTED_CLAIM_IRI}")"
  MISSING_PROBE='{"references":[{"key":"probe","record":{"iri":"urn:uuid:00000000-2100-4a10-8000-999999999999","kinds":["Claim"]}}]}'

  SEC_POS_RESP="$(printf '%s' "${HIDDEN_PROBE}" | curl -fsS \
    -H "Authorization: Bearer ${SECURITY_TOKEN}" \
    -X POST -H "Content-Type: application/json" --data-binary @- \
    "${SERVER_URL}/${DATASET}/claims/resolve")"

  PUB_H_TMP="$(mktemp)"
  PUB_M_TMP="$(mktemp)"
  trap 'rm -f "${DIV_TMP}" "${PUB_H_TMP}" "${PUB_M_TMP}"' EXIT
  PUB_H_STATUS="$(printf '%s' "${HIDDEN_PROBE}" | curl -sS -o "${PUB_H_TMP}" -w '%{http_code}' \
    -H "Authorization: Bearer ${PUBLIC_TOKEN}" \
    -X POST -H "Content-Type: application/json" --data-binary @- \
    "${SERVER_URL}/${DATASET}/claims/resolve")"
  PUB_M_STATUS="$(printf '%s' "${MISSING_PROBE}" | curl -sS -o "${PUB_M_TMP}" -w '%{http_code}' \
    -H "Authorization: Bearer ${PUBLIC_TOKEN}" \
    -X POST -H "Content-Type: application/json" --data-binary @- \
    "${SERVER_URL}/${DATASET}/claims/resolve")"

  python3 -B -c '
import json, pathlib, sys
sec_pos = json.loads(sys.argv[1])
h_status, h_body = int(sys.argv[2]), json.loads(pathlib.Path(sys.argv[3]).read_text(encoding="utf-8"))
m_status, m_body = int(sys.argv[4]), json.loads(pathlib.Path(sys.argv[5]).read_text(encoding="utf-8"))
minted_iri = sys.argv[6]

assert sec_pos["resolved"][0]["key"] == "probe", f"Authorized positive control failed: {sec_pos}"
assert sec_pos["resolved"][0]["record"]["iri"] == minted_iri
h_norm = {k: v for k, v in h_body.items() if k != "requestId"}
m_norm = {k: v for k, v in m_body.items() if k != "requestId"}
expected = {
    "code": "evidence-unavailable",
    "reference": "probe",
    "error": "evidence reference " + chr(96) + "probe" + chr(96) + " is unavailable",
}
assert h_status == 422 and m_status == 422, f"Expected 422 statuses, got {h_status}, {m_status}"
assert h_norm == m_norm == expected, f"Hidden vs missing mismatch: hidden={h_norm} missing={m_norm}"
print(f"    [PASS] Authenticated resolve positive control and normalized 422 equivalence verified (iri={minted_iri}).")
' "${SEC_POS_RESP}" "${PUB_H_STATUS}" "${PUB_H_TMP}" "${PUB_M_STATUS}" "${PUB_M_TMP}" "${MINTED_CLAIM_IRI}"
else
  echo "    [INFO] Set SPARKLES_SECURITY_TOKEN and SPARKLES_PUBLIC_TOKEN to also run the live authenticated hidden-vs-missing resolve check."
fi
