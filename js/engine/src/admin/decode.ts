import { InvalidInputError, unsigned } from '@sparkles-rdf/common';
import type { Configuration } from './types.js';

// Native numeric strings avoid lossy JSON parsing. Convert only numeric schema fields,
// leaving user literals, prefixes, notes and stored query text untouched.
const counts = new Set([
  'seq',
  'parent',
  'quads',
  'rows',
  'inserted',
  'deleted',
  'head',
  'after',
  'next',
  'added',
  'removed',
  'commit',
  'servedBy',
  'nextCursor',
  'firstCommit',
  'classifiedCommit',
  'producerCommit',
  'staleCommit',
  'baseSeq',
  'endSeq',
  'bytes',
  'cacheBytes',
  'hits',
  'misses',
  'materializations',
  'maxBytes',
  'usedBytes',
  'inferred',
  'version',
  'ifVersion',
  'minDeltaQuads',
  'maxDeltaQuads',
  'maxDeltaMb',
  'maxWalMb',
  'idleSeconds',
  'maxAgeSeconds',
  'minIntervalSeconds',
  'keepCommits',
  'keepAgeMs',
  'segmentBytes',
  'defaultMaxBytes',
  'bulkMaxQuads',
]);
const numbers = new Set([
  'createdMs',
  'expiresMs',
  'snapshots',
  'cacheEntries',
  'format',
  'dimension',
  'iterations',
  'millis',
  'limit',
  'reportLimit',
  'maxDepth',
  'version',
  'ifVersion',
]);
const evidenceCounts = new Set([...counts, 'revision', 'number', 'start', 'end']);

export function jobVersion(value: number | bigint | undefined): string | undefined {
  return value === undefined ? undefined : unsigned(value, 'expectedVersion');
}
export function evAt(value: unknown): string {
  if (typeof value === 'string') return value;
  return 'commit:' + evU64(value, 'at');
}
export function evU64(value: unknown, name: string): string {
  if (typeof value !== 'number' && typeof value !== 'bigint')
    throw new InvalidInputError(`${name} must be a safe integer or bigint`);
  return unsigned(value, name);
}
export function evOptU64(value: unknown, name: string): string | undefined | null {
  if (value === undefined || value === null) return value;
  return evU64(value, name);
}
export function evU32(value: unknown, name: string): number {
  if (typeof value !== 'number' && typeof value !== 'bigint')
    throw new InvalidInputError(`${name} must be a safe integer or bigint`);
  const v = BigInt(unsigned(value, name));
  if (v > 0xffffffffn) throw new InvalidInputError(`${name} is outside u32`);
  return Number(v);
}
function validateStoredFact(sf: unknown, path: string): unknown {
  if (!sf || typeof sf !== 'object' || Array.isArray(sf)) return sf;
  const obj = sf as Configuration;
  if (!('commit' in obj)) return sf;
  return { ...obj, commit: evU64(obj.commit, `${path}.commit`) };
}
export function validateHoldCommits(
  commits: { commit: number | bigint; branch?: string; branchId?: string }[],
): unknown {
  if (!Array.isArray(commits)) return commits;
  return commits.map((c, i) => {
    if (!c || typeof c !== 'object' || !('commit' in c)) return c;
    return { ...c, commit: evU64(c.commit, `commits[${i}].commit`) };
  });
}
export function validateResolveRequest(req: Configuration): Configuration {
  if (!req || typeof req !== 'object' || Array.isArray(req)) return req;
  if (!Array.isArray(req.references)) return req;
  return {
    ...req,
    references: req.references.map((r, i) => {
      if (!r || typeof r !== 'object' || !('storedFact' in r)) return r;
      const obj = r as Configuration;
      return {
        ...obj,
        storedFact: validateStoredFact(obj.storedFact, `references[${i}].storedFact`),
      };
    }),
  };
}
export function validateProposeRequest(req: Configuration): Configuration {
  if (!req || typeof req !== 'object' || Array.isArray(req)) return req;
  const out: Configuration = { ...req };
  if ('ifHead' in out) out.ifHead = evOptU64(out.ifHead, 'ifHead');
  if (Array.isArray(out.passages)) {
    out.passages = out.passages.map((p, i) => {
      if (!p || typeof p !== 'object' || Array.isArray(p)) return p;
      const obj = { ...(p as Configuration) };
      if ('start' in obj) obj.start = evU64(obj.start, `passages[${i}].start`);
      if ('end' in obj) obj.end = evU64(obj.end, `passages[${i}].end`);
      return obj;
    });
  }
  if (Array.isArray(out.references)) {
    out.references = out.references.map((r, i) => {
      if (!r || typeof r !== 'object' || !('storedFact' in r)) return r;
      const obj = r as Configuration;
      return {
        ...obj,
        storedFact: validateStoredFact(obj.storedFact, `references[${i}].storedFact`),
      };
    });
  }
  return out;
}
export function validateReviewRequest(req: Configuration): Configuration {
  if (!req || typeof req !== 'object' || Array.isArray(req)) return req;
  const out: Configuration = { ...req };
  if ('ifHead' in out) out.ifHead = evU64(out.ifHead, 'ifHead');
  if ('policyVersion' in out) out.policyVersion = evU32(out.policyVersion, 'policyVersion');
  return out;
}
export function validateWithdrawRequest(req: Configuration): Configuration {
  if (!req || typeof req !== 'object' || Array.isArray(req)) return req;
  const out: Configuration = { ...req };
  if ('ifHead' in out) out.ifHead = evOptU64(out.ifHead, 'ifHead');
  return out;
}

function decodeAdmin(v: any, key: string, countKeys: Set<string>): any {
  if (
    ['definition', 'config', 'variables', 'data', 'default', 'settings', 'bindings'].includes(key)
  )
    return v;
  // A job's payload is the application's own JSON. An evidence payload is typed metadata.
  if (key === 'payload' && countKeys === counts) return v;
  if (typeof v === 'string' && /^\d+$/.test(v)) {
    if (countKeys.has(key)) return BigInt(v);
    if (numbers.has(key)) return Number(v);
  }
  if (Array.isArray(v) && key === 'reconstructable') return v.map((pair) => pair.map(BigInt));
  if (Array.isArray(v)) return v.map((item) => decodeAdmin(item, key, countKeys));
  if (v && typeof v === 'object') {
    const out: Record<string, unknown> = {};
    for (const [k, value] of Object.entries(v)) out[k] = decodeAdmin(value, k, countKeys);
    return out;
  }
  return v;
}
export function adminResult(v: any, key = ''): any {
  return decodeAdmin(v, key, counts);
}
export function evidenceResult(v: any, key = ''): any {
  return decodeAdmin(v, key, evidenceCounts);
}
