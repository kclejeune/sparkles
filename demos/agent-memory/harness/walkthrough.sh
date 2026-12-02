#!/usr/bin/env bash
# Flagship Demo 2.1 (Agent Memory & Reviewed Ontology Evolution, item 462)
# Deterministic end-to-end contract walkthrough across CLI, MCP, HTTP, Python, and TypeScript.
#
# Usage:
#   demos/agent-memory/harness/walkthrough.sh --dry-run
#   demos/agent-memory/harness/walkthrough.sh --live --server http://127.0.0.1:3030 --dataset ops-memory-demo
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
DEMO_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
MODE="dry-run"
SERVER_URL="http://127.0.0.1:3030"
DATASET="ops-memory-demo"
TOKEN="${SPARKLES_TOKEN:-}"

usage() {
  cat << 'EOF'
Usage: walkthrough.sh [--dry-run | --live --server URL --dataset NAME]

Modes:
  --dry-run   Verify offline fixtures, print shared IDs and cross-surface commands,
              and run offline client contract checks (default; requires no server).
  --live      Execute the runnable-today HTTP steps against a running Sparkles server
              and print the Wave D Track B (81/341/395) / item 462 integration hooks.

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

echo "==> Step 0: Verify deterministic Demo 2.1 fixture pack"
python3 "${DEMO_DIR}/harness/verify_fixtures.py" --check

if [ "${MODE}" = "dry-run" ]; then
  echo ""
  echo "==> Step 1 [CLI, runnable today]: Load v1 ontology, SHACL shapes, and entities"
  echo "    sparkles ontology check ${DEMO_DIR}/ontology/v1/ops-memory.ttl --profile el"
  echo "    sparkles load --loc /tmp/ops-memory-demo --graph urn:x-sparkles:demo:agent-memory:graph:ontology ${DEMO_DIR}/ontology/v1/ops-memory.ttl"
  echo "    sparkles load --loc /tmp/ops-memory-demo --graph urn:x-sparkles:demo:agent-memory:graph:shapes ${DEMO_DIR}/ontology/v1/shapes.ttl"
  echo "    sparkles load --loc /tmp/ops-memory-demo --graph urn:x-sparkles:demo:agent-memory:graph:entities ${DEMO_DIR}/data/entities.ttl"
  echo "    sparkles validate --loc /tmp/ops-memory-demo --shapes ${DEMO_DIR}/ontology/v1/shapes.ttl"

  echo ""
  echo "==> Step 2 [HTTP / MCP, runnable today]: Configure C25 evidence settings and propose claims with replay"
  echo "    PUT  ${SERVER_URL}/\$/evidence/${DATASET}/settings   (body: manifest.json#evidenceSettings)"
  echo "    POST ${SERVER_URL}/${DATASET}/claims               (idempotencyKey: demo-2.1-ingest-handover-2026-01)"
  echo "    MCP  propose_claims                                (--profile memory)"
  echo "    POST ${SERVER_URL}/${DATASET}/claims/review        (policy: ops-memory, policyVersion: 1, ifHead: 8)"
  echo "    MCP  review_claims                                 (--profile admin)"
  echo "    POST ${SERVER_URL}/${DATASET}/claims/withdraw      (idempotencyKey: demo-2.1-withdraw-ledger-q1)"
  echo "    MCP  withdraw_claims                               (--profile memory)"

  echo ""
  echo "==> Step 3 [SPARQL / MCP, runnable today + Wave D Track B 81/341/395]: Competency queries Q01..Q06"
  echo "    Q01-memory-accepted-retrieval.rq     -> accepted projections with live supports (runnable today)"
  echo "    Q02-temporal-point-in-time.rq        -> bitemporal asOf + validAt verdicts (C27 projection helper: item 341)"
  echo "    Q03-temporal-interval-overlap.rq     -> half-open [validFrom, validTo) overlap (C27: item 341)"
  echo "    Q04-citation-and-lineage-accuracy.rq -> Unicode passage & RFC 6901 JSON Pointer citations (item 81)"
  echo "    Q05-conflict-and-lifecycle-audit.rq  -> conflicts, supersession, open queue, withdrawal (item 81)"
  echo "    Q06-auth-hidden-vs-missing.rq        -> bounded disclosure & 422 evidence-unavailable equivalence (items 81, 395)"

  echo ""
  echo "==> Step 4 [CLI / Branch, runnable today + C31 item 459 / C33 item 462]: Protected ontology v2 migration & rollback"
  echo "    sparkles branch create --loc /tmp/ops-memory-demo ontology-v2-migration --note \"Ontology v2.0.0 migration\""
  echo "    sparkles ontology check ${DEMO_DIR}/ontology/v2/ops-memory.ttl --profile el"
  echo "    sparkles validate --loc /tmp/ops-memory-demo --branch ontology-v2-migration --shapes ${DEMO_DIR}/ontology/v2/shapes.ttl"
  echo "    sparkles diff --loc /tmp/ops-memory-demo --from commit:12 --to commit:15 --format rdf-patch"

  echo ""
  echo "==> Step 5 [Python & TypeScript client contract dry-runs]"
  python3 "${DEMO_DIR}/harness/clients/python_walkthrough.py" --dry-run
  if command -v node > /dev/null 2>&1; then
    node "${DEMO_DIR}/harness/clients/ts_walkthrough.mjs" --dry-run
  else
    echo "    [SKIP] node not in PATH; skipped ts_walkthrough.mjs runtime check"
  fi
  exit 0
fi

echo "==> Live mode against ${SERVER_URL} (dataset: ${DATASET})"
AUTH_ARGS=()
if [ -n "${TOKEN}" ]; then
  AUTH_ARGS=(-H "Authorization: Bearer ${TOKEN}")
fi

echo "    Checking server capability discovery at ${SERVER_URL}/\$/server"
curl -fsS "${AUTH_ARGS[@]}" "${SERVER_URL}/\$/server" | python3 -c '
import json, sys
info = json.load(sys.stdin)
claims = info.get("capabilities", {}).get("claims", {})
print(f"    Server version={info.get(\"version\")} claims_capabilities={claims}")
'

echo "    Applying C25 evidence settings from manifest.json"
python3 -c '
import json, pathlib, sys
m = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
print(json.dumps(m["evidenceSettings"]))
' "${DEMO_DIR}/manifest.json" | curl -fsS "${AUTH_ARGS[@]}" \
  -X PUT \
  -H "Content-Type: application/json" \
  --data-binary @- \
  "${SERVER_URL}/\$/evidence/${DATASET}/settings" > /dev/null

echo "    Executing propose-and-replay contract scenario via POST /${DATASET}/claims"
PROPOSAL_JSON="$(python3 -c '
import json, pathlib, sys
r = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
s = next(x for x in r["scenarios"] if x["id"] == "propose-and-replay")
print(json.dumps(s["request"]))
' "${DEMO_DIR}/data/replay-fixture.json")"

FIRST_RESP="$(printf '%s' "${PROPOSAL_JSON}" | curl -fsS "${AUTH_ARGS[@]}" \
  -X POST -H "Content-Type: application/json" --data-binary @- \
  "${SERVER_URL}/${DATASET}/claims")"
REPLAY_RESP="$(printf '%s' "${PROPOSAL_JSON}" | curl -fsS "${AUTH_ARGS[@]}" \
  -X POST -H "Content-Type: application/json" --data-binary @- \
  "${SERVER_URL}/${DATASET}/claims")"

python3 -c '
import json, sys
a, b = json.loads(sys.argv[1]), json.loads(sys.argv[2])
assert a.get("operation") == b.get("operation"), "Replay returned a different operation IRI"
assert b.get("replayed") is True, f"Expected replayed=true, got {b}"
print(f"    [PASS] Idempotent replay verified: operation={b[\"operation\"]} commit={b[\"commit\"]}")
' "${FIRST_RESP}" "${REPLAY_RESP}"
