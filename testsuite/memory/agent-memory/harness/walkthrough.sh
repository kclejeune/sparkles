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
TOKEN="${SPARKLES_TOKEN:-}"
SECURITY_TOKEN="${SPARKLES_SECURITY_TOKEN:-}"
PUBLIC_TOKEN="${SPARKLES_PUBLIC_TOKEN:-}"

usage() {
  cat << 'EOF'
Usage: walkthrough.sh [--dry-run | --live --server URL --dataset NAME]

Modes:
  --dry-run   Verify offline fixtures (and prebuilt sparkles CLI checks when
              available), print copyable cross-surface commands, and run Python
              and TypeScript offline metadata checks (default; no server needed).
  --live      Execute the runnable-today HTTP steps against a running Sparkles
              server: capability discovery, C25 evidence settings, proposal
              commit + identical replay + divergent-payload 409 conflict without
              advancing the head, and (when SPARKLES_SECURITY_TOKEN and
              SPARKLES_PUBLIC_TOKEN are set) authenticated hidden-vs-missing
              resolve equivalence.

Options:
  --server URL     Base URL of a running Sparkles server (default: http://127.0.0.1:3030)
  --dataset NAME   Target dataset name (default: ops-memory-demo)
  -h, --help       Show this help text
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

if [ "${SPARKLES_WALKTHROUGH_SKIP_VERIFY:-0}" != "1" ]; then
  echo "==> Step 0: Verify deterministic Demo 2.1 fixture pack"
  python3 -B "${DEMO_DIR}/harness/verify_fixtures.py" --check
fi

if [ "${MODE}" = "dry-run" ]; then
  echo ""
  echo "==> Step 1 [CLI, runnable today]: Check OWL 2 EL/RL profiles, load v1 assets, and validate entities graph"
  echo "    sparkles ontology check $(shell_quote "${DEMO_DIR}/ontology/v1/ops-memory.ttl") --profile el,rl"
  echo "    sparkles load --loc /tmp/ops-memory-demo --graph urn:x-sparkles:demo:agent-memory:graph:ontology $(shell_quote "${DEMO_DIR}/ontology/v1/ops-memory.ttl")"
  echo "    sparkles load --loc /tmp/ops-memory-demo --graph urn:x-sparkles:demo:agent-memory:graph:shapes $(shell_quote "${DEMO_DIR}/ontology/v1/shapes.ttl")"
  echo "    sparkles load --loc /tmp/ops-memory-demo --graph urn:x-sparkles:demo:agent-memory:graph:entities $(shell_quote "${DEMO_DIR}/data/entities.ttl")"
  echo "    sparkles shacl --loc /tmp/ops-memory-demo --graph urn:x-sparkles:demo:agent-memory:graph:entities --shapes $(shell_quote "${DEMO_DIR}/ontology/v1/shapes.ttl")"

  echo ""
  echo "==> Step 2 [HTTP / MCP, runnable today]: Configure C25 evidence settings and propose/review/withdraw claims"
  echo "    Note: Live MCP write tools require server update enablement (--allow-update / --mcp-allow-update) and caller write grants."
  echo "    PUT  ${SERVER_URL}/\$/evidence/${DATASET}/settings   (body: manifest.json#evidenceSettings)"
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

echo "    Checking server capability discovery at ${SERVER_URL}/\$/server"
curl -fsS "${AUTH_ARGS[@]}" "${SERVER_URL}/\$/server" | python3 -B -c '
import json, sys
info = json.load(sys.stdin)
ver = info.get("version")
claims = info.get("capabilities", {}).get("claims", {})
print(f"    Server version={ver} claims_capabilities={claims}")
'

echo "    Applying C25 evidence settings from manifest.json"
python3 -B -c '
import json, pathlib, sys
m = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
print(json.dumps(m["evidenceSettings"]))
' "${DEMO_DIR}/manifest.json" | curl -fsS "${AUTH_ARGS[@]}" \
  -X PUT \
  -H "Content-Type: application/json" \
  --data-binary @- \
  "${SERVER_URL}/\$/evidence/${DATASET}/settings" > /dev/null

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
