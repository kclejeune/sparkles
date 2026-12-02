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

function main() {
  const args = new Set(process.argv.slice(2));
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

  const shared = manifest.sharedIds;
  const steps = [
    ['runnable-today', `SparklesClient.select(Q01..Q05) against ${shared.datasetName} using @sparkles-rdf/client`],
    ['runnable-today', `SparklesClient.request('/${shared.datasetName}/claims', { method: 'POST', ... }) with idempotencyKey replay`],
    ['runnable-today', `SparklesClient.request('/${shared.datasetName}/claims/resolve', ...) verifying 422 WriteRejectedError (evidence-unavailable)`],
    ['runnable-today', `SparklesClient.commits() pinning historical reads for rollback audit (commit 12 vs 15)`],
    ['items-509/462', 'Typed evidence & Vercel AI SDK / LangChain.js adapters over @sparkles-rdf/client (items 509, 462)'],
    ['items-341/395', 'C27 temporal projection helper & C29 bounded permission preparation (items 341, 395)'],
  ];

  if (!args.has('--dry-run') && args.size > 0) {
    throw new Error(`Unsupported arguments: ${[...args].join(' ')} (supported: --dry-run)`);
  }

  console.log(
    `TypeScript offline metadata check OK (dataset=${shared.datasetName}, scenarios=${replay.scenarios.length})`,
  );
  for (const [tag, detail] of steps) {
    console.log(`  [${tag}] ${detail}`);
  }
}

main();
