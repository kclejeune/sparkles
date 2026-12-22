#!/usr/bin/env node
/**
 * TypeScript / JavaScript client walkthrough for Flagship Demo 2.1 (item 462).
 *
 * Uses the exact shared dataset/branch/graph IDs, HTTP routes, idempotency
 * replay semantics, and `@sparkles-rdf/client` error hierarchy (`ConflictError`,
 * `WriteRejectedError`, `PermissionDeniedError`, `NotFoundError`).
 *
 * Run offline metadata and error-mapping checks (no server or build required):
 *   node testsuite/memory/agent-memory/harness/clients/ts_walkthrough.mjs --dry-run
 */

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DEMO_DIR = path.resolve(__dirname, '..', '..');

const TS_ERROR_MAPPING = {
  'profile-managed-graph': { httpStatus: 409, tsErrorClass: 'ConflictError' },
  'head-changed': { httpStatus: 409, tsErrorClass: 'ConflictError' },
  'idempotency-conflict': { httpStatus: 409, tsErrorClass: 'ConflictError' },
  'evidence-conflict': { httpStatus: 409, tsErrorClass: 'ConflictError' },
  'target-withdrawn': { httpStatus: 409, tsErrorClass: 'ConflictError' },
  'evidence-unavailable': { httpStatus: 422, tsErrorClass: 'WriteRejectedError' },
  'incomplete-evidence': { httpStatus: 422, tsErrorClass: 'WriteRejectedError' },
  'span-mismatch': { httpStatus: 422, tsErrorClass: 'WriteRejectedError' },
  'write-rejected': { httpStatus: 422, tsErrorClass: 'WriteRejectedError' },
  'permission-denied': { httpStatus: 403, tsErrorClass: 'PermissionDeniedError' },
  'not-found': { httpStatus: 404, tsErrorClass: 'NotFoundError' },
};

async function runLive(manifest, replay, serverUrl, dataset, { createDataset, allowMutate }) {
  if (!createDataset && !allowMutate) {
    console.error(
      `Refusing to mutate dataset '${dataset}' in --live mode without --create-dataset or --allow-mutate. ` +
        `Live mode overwrites C25 evidence settings and writes claim proposals; pass --create-dataset to ` +
        `provision a fresh disposable dataset or --allow-mutate to target an existing disposable dataset.`,
    );
    process.exit(2);
  }
  const token = process.env.SPARKLES_TOKEN || '';
  const base = serverUrl.replace(/\/+$/, '');
  const authHeaders = token ? { Authorization: `Bearer ${token}` } : {};

  const srvRes = await fetch(`${base}/$/server`, { headers: authHeaders });
  if (srvRes.status !== 200) {
    throw new Error(`GET /$/server failed: ${srvRes.status}`);
  }

  if (createDataset) {
    const createRes = await fetch(`${base}/$/datasets`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', ...authHeaders },
      body: JSON.stringify({ dbName: dataset, dbType: 'mem' }),
    });
    if (createRes.status !== 200 && createRes.status !== 201) {
      throw new Error(`POST /$/datasets failed for '${dataset}': ${createRes.status} ${await createRes.text()}`);
    }
  }

  const setRes = await fetch(`${base}/$/settings/${dataset}/evidence`, {
    method: 'PATCH',
    headers: { 'Content-Type': 'application/json', ...authHeaders },
    body: JSON.stringify(manifest.evidenceSettings),
  });
  if (setRes.status !== 200) {
    throw new Error(`PATCH evidence settings failed: ${setRes.status} ${await setRes.text()}`);
  }

  const directRes = await fetch(`${base}/${dataset}/update`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/sparql-update', ...authHeaders },
    body: 'INSERT DATA { GRAPH <urn:x-sparkles:demo:agent-memory:graph:accepted> { <urn:x-sparkles:demo:agent-memory:data:svc-ledger> <urn:x-sparkles:demo:agent-memory:vocab#ownedBy> <urn:x-sparkles:demo:agent-memory:data:team-platform> } }',
  });
  const directBody = await directRes.json();
  if (directRes.status !== 409 || directBody.code !== 'profile-managed-graph') {
    throw new Error(`Expected 409 profile-managed-graph, got ${directRes.status} ${JSON.stringify(directBody)}`);
  }

  const scenario = replay.scenarios.find((s) => s.id === 'propose-and-replay');
  const postClaims = async (payload) => {
    const res = await fetch(`${base}/${dataset}/claims`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', ...authHeaders },
      body: JSON.stringify(payload),
    });
    return { status: res.status, body: await res.json() };
  };

  const first = await postClaims(scenario.request);
  const second = await postClaims(scenario.request);
  const divergent = await postClaims(scenario.divergentPayloadRequest);
  if (first.status !== 200 || second.status !== 200 || !second.body.replayed || second.body.operation !== first.body.operation) {
    throw new Error(`Proposal/replay mismatch: ${JSON.stringify({ first, second })}`);
  }
  if (divergent.status !== 409 || divergent.body.code !== 'idempotency-conflict') {
    throw new Error(`Expected 409 idempotency-conflict, got ${JSON.stringify(divergent)}`);
  }

  const q01 = fs.readFileSync(path.join(DEMO_DIR, 'queries', 'Q01-memory-accepted-retrieval.rq'), 'utf8');
  const qRes = await fetch(`${base}/${dataset}/sparql`, {
    method: 'POST',
    headers: {
      'Content-Type': 'application/sparql-query',
      Accept: 'application/sparql-results+json',
      ...authHeaders,
    },
    body: q01,
  });
  if (qRes.status !== 200) {
    throw new Error(`Live Q01 query failed: ${qRes.status} ${await qRes.text()}`);
  }
  console.log(
    `TypeScript live walkthrough OK (server=${base}, dataset=${dataset}, operation=${first.body.operation}, commit=${first.body.commit}).`,
  );
}

async function main() {
  const argv = process.argv.slice(2);
  let live = false;
  let createDataset = false;
  let allowMutate = false;
  let serverUrl = 'http://127.0.0.1:3030';
  let dataset = 'ops-memory-demo';
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--dry-run') {
      live = false;
    } else if (arg === '--live') {
      live = true;
    } else if (arg === '--create-dataset') {
      createDataset = true;
    } else if (arg === '--allow-mutate') {
      allowMutate = true;
    } else if (arg === '--server') {
      serverUrl = argv[++i];
    } else if (arg === '--dataset') {
      dataset = argv[++i];
    } else {
      throw new Error(
        `Unsupported argument: ${arg} (supported: --dry-run, --live, --create-dataset, --allow-mutate, --server, --dataset)`,
      );
    }
  }

  const manifest = JSON.parse(fs.readFileSync(path.join(DEMO_DIR, 'manifest.json'), 'utf8'));
  const replay = JSON.parse(
    fs.readFileSync(path.join(DEMO_DIR, 'data', 'replay-fixture.json'), 'utf8'),
  );

  for (const [code, expected] of Object.entries(TS_ERROR_MAPPING)) {
    const entry = manifest.sharedErrors[code];
    if (!entry) {
      throw new Error(`manifest.json missing sharedErrors entry for ${code}`);
    }
    if (entry.httpStatus !== expected.httpStatus || entry.tsErrorClass !== expected.tsErrorClass) {
      throw new Error(`Error mapping drift for ${code}: ${JSON.stringify(entry)}`);
    }
  }

  if (live) {
    await runLive(manifest, replay, serverUrl, dataset, { createDataset, allowMutate });
    return;
  }

  const shared = manifest.sharedIds;
  const steps = [
    ['runnable-today', `SparklesClient.select(Q01..Q05) against ${shared.datasetName} using @sparkles-rdf/client`],
    ['runnable-today', `SparklesClient.request('/${shared.datasetName}/claims', { method: 'POST', ... }) with idempotencyKey replay`],
    ['runnable-today', `SparklesClient.request('/${shared.datasetName}/claims/resolve', ...) verifying 422 WriteRejectedError (evidence-unavailable)`],
    ['runnable-today', `SparklesClient.commits() pinning historical reads for rollback audit (commit 12 vs 15)`],
    ['items-509/462', 'Typed evidence & Vercel AI SDK / LangChain.js adapters over @sparkles-rdf/client (items 509, 462)'],
    ['items-341/395', 'C27 temporal projection helper & C29 bounded permission preparation (items 341, 395)'],
  ];

  console.log(
    `TypeScript offline metadata check OK (dataset=${shared.datasetName}, scenarios=${replay.scenarios.length})`,
  );
  for (const [tag, detail] of steps) {
    console.log(`  [${tag}] ${detail}`);
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
