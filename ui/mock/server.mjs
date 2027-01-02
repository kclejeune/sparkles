#!/usr/bin/env node
// Sparkles mock backend — implements enough of docs/API.md for UI development.
// SPARQL is evaluated for real by oxigraph (WASM, dev dependency); query plans,
// timings split, cache stats and disk sizes are fabricated.
//
//   node mock/server.mjs            # listens on :3030 (PORT env to override)
//   MOCK_LATENCY=300 node mock/...  # add artificial latency (ms) to every request

import { randomUUID } from 'node:crypto';
import { handleShapePatch } from './shape-patch.mjs';
import http from 'node:http';
import { performance } from 'node:perf_hooks';
import ox from 'oxigraph';
import { handleBackups } from './backups.mjs';
import {
  decorate,
  handleHistoryChanges,
  handleSnapshots,
  handleSparqlDiff,
  pastView,
  readableFields,
  recordState,
  resolveAt,
  timeline,
} from './history.mjs';
import {
  allCommits,
  chooseBranch,
  createBranch,
  handleBranches,
  handleDiff,
  recordChanges,
  initBranches,
  overlayResults,
  overlaySummary,
  resolveBranch,
} from './branches.mjs';
import { handleDescribe } from './describe.mjs';
import { PathError, pathSearch } from './paths.mjs';
import { handleModels } from './models.mjs';
import { handleNetwork } from './network.mjs';
import { handleNotifications } from './notifications.mjs';
import { handleWatches, recordWatchMatches } from './watches.mjs';
import { handleAsk, isAdmin, ORG_MEMORY, ORG_PREFIXES, orgTrig, whoamiFor } from './memory.mjs';
import { handleAssistant } from './assistant.mjs';
import { handleMappings } from './mappings.mjs';
import { handleFacets } from './facets.mjs';
import { handleGraphql, install as installGraphql, WORLD_SDL } from './graphql.mjs';
import { handleGraphrag } from './graphrag.mjs';
import { handleAlgo, rewriteService } from './algo.mjs';
import { handleExplain, timedOutPlan } from './explain.mjs';
import { handleReview, INGEST_BRANCH } from './review.mjs';
import { handleReason } from './reason.mjs';
import { geoQuery, handleGeo } from './geo.mjs';
import { handleProjection } from './projection.mjs';
import { handleReplication } from './replication.mjs';
import { handleVector, seedVectors, touchPacked, vectorIndexFor } from './vector.mjs';
import { WORLD, worldTurtle } from './world.mjs';
import { handleForms } from './forms.mjs';
import {
  CELLS_PREFIXES,
  CELLS_TURTLE,
  DEEP_PREFIXES,
  deepTurtle,
  handleOntology,
  UNI_PREFIXES,
  UNI_TURTLE,
} from './ontology.mjs';
import { handleImports } from './imports.mjs';
import { handleSkos, isSkosShapes, skosReport, THES_PREFIXES, THES_TURTLE } from './skos.mjs';
import { PREFIXES, buildTurtle, provenanceTrig, scratchTurtle, vectorTurtle } from './data.mjs';

const PORT = Number(process.env.PORT ?? 3030);
const LATENCY = Number(process.env.MOCK_LATENCY ?? 0);
const VERSION = '0.1.0-mock';
const startedAt = new Date();
const INFERRED = ox.namedNode('urn:x-sparkles:inferred');

/** Which graphs a clone's `graph=` selection keeps (all when empty): `default`, an IRI,
 *  or a pattern with `*`, which never matches the inferred graph. */
function cloneGraphFilter(names) {
  if (!names.length) return () => true;
  const tests = names.map((n) => {
    if (n === 'default' || n === 'urn:x-arq:DefaultGraph')
      return (g) => g.termType === 'DefaultGraph';
    if (!n.includes('*')) return (g) => g.termType === 'NamedNode' && g.value === n;
    const re = new RegExp(
      `^${n
        .split('*')
        .map((s) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'))
        .join('.*')}$`,
    );
    return (g) => g.termType === 'NamedNode' && !g.equals(INFERRED) && re.test(g.value);
  });
  return (g) => tests.some((t) => t(g));
}

/** @type {Map<string, any>} */
const datasets = new Map();
const allDatasets = datasets;
/** @type {any[]} */
const tasks = [];
let taskSeq = 1;

function makeDataset(name, type) {
  const ds = {
    name,
    type,
    id: randomUUID(),
    store: new ox.Store(),
    prefixes: { ...PREFIXES },
    reasoning: null,
    baseQuads: 0,
    deltaInserts: 0,
    deltaDeletes: 0,
    cache: { entries: 0, bytes: 0, hits: 0, misses: 0 },
    /** Commit catalog, oldest first (docs/API.md "Commits"). */
    commits: [],
    firstRetained: 0,
    /** Full-text configuration (null: disabled) and whether a rebuild task runs. */
    text: null,
    textBuilding: false,
    textRebuilt: null,
  };
  initBranches(ds);
  addCommit(ds, 'create', 0, 0);
  datasets.set(name, ds);
  return ds;
}

// ---------------------------------------------------------------------------
// commits

function addCommit(ds, kind, inserted, deleted, opts = {}) {
  const head = headCommit(ds);
  const seq = head ? head.seq + 1 : 0;
  const ts = Math.max(opts.at ?? Date.now(), head ? Date.parse(head.timestamp) : 0);
  const c = {
    seq,
    parent: seq ? seq - 1 : null,
    ref: `commit:${seq}`,
    timestamp: new Date(ts).toISOString(),
    kind,
    inserted,
    deleted,
    quads: opts.quads ?? ds.store.size,
    generation: ds.type === 'mem' ? 'mem' : 'gen-0001',
    bulk: !!opts.bulk,
    exact: opts.exact ?? true,
    branch: ds.branchName,
    branchId: ds.branchId,
  };
  if (opts.message) c.message = opts.message;
  ds.commits.push(c);
  // the seeded history of the demo datasets has no states, so that its commits answer 410
  if (opts.state !== false) recordState(ds, c);
  return c;
}

/** The newest commit of a dataset or branch (inherited ones included). */
function headCommit(ds) {
  return allCommits(ds).at(-1);
}

/** Quads of the store as N-Quads lines, to diff a write. */
const quadSet = (ds) => new Set(ds.store.match().map(String));

/** Commit a write from the quad sets before and after it; the receipt. */
function commitWrite(ds, kind, before, opts = {}) {
  const after = quadSet(ds);
  let inserted = 0;
  let deleted = 0;
  for (const q of after) if (!before.has(q)) inserted++;
  for (const q of before) if (!after.has(q)) deleted++;
  const committed = inserted + deleted > 0;
  const commit = committed ? addCommit(ds, kind, inserted, deleted, opts) : headCommit(ds);
  if (committed) {
    const added = [...after].filter((q) => !before.has(q));
    const removed = [...before].filter((q) => !after.has(q));
    recordChanges(commit, added, removed);
    recordWatchMatches(ds, commit, added, removed, ox);
  }
  return { dataset: ds.name, datasetId: ds.id, committed, commit };
}

const wantsReceipt = (req, p) =>
  ['true', '1', 'yes'].includes(String(p.get('receipt') ?? '').toLowerCase()) ||
  String(req.headers.accept ?? '').includes('application/x-sparkles+json');

/** A plausible history for the demo dataset: a bulk load and many small updates. */
function seedHistory(ds) {
  const size = ds.store.size;
  const now = Date.now();
  const updates = Array.from({ length: 58 }, (_, i) => ({
    inserted: (i * 7) % 5,
    deleted: i % 6 === 0 ? 1 + (i % 3) : 0,
  }));
  const net = updates.reduce((n, u) => n + u.inserted - u.deleted, 0);
  let quads = size - net;
  ds.commits = [];
  const start = now - 12 * 86400_000;
  addCommit(ds, 'create', 0, 0, { at: start, quads: 0, state: false });
  addCommit(ds, 'load', quads, 0, { at: start + 60_000, quads, bulk: true, state: false });
  updates.forEach((u, i) => {
    quads += u.inserted - u.deleted;
    const kind = i === 20 ? 'gsp-put' : i === 33 ? 'upload' : 'update';
    const at = start + 3600_000 + ((now - 3600_000 - start) * i) / updates.length;
    addCommit(ds, kind, u.inserted, u.deleted, {
      at,
      state: false,
      quads,
      bulk: kind === 'upload',
      exact: !(kind === 'upload' && u.deleted > 0),
    });
  });
  // the oldest commits are no longer retained
  ds.firstRetained = 3;
  ds.commits = ds.commits.filter((c) => c.seq >= ds.firstRetained);
}

{
  const foaf = makeDataset('foaf', 'persistent');
  foaf.store.load(buildTurtle(), { format: 'text/turtle' });
  foaf.store.load(provenanceTrig, { format: 'application/trig' });
  foaf.store.load(vectorTurtle(), { format: 'text/turtle' });
  foaf.baseQuads = foaf.store.size;
  foaf.text = { predicates: 'all', graphs: { include: 'all', exclude: [] } };
  foaf.textRebuilt = { at: new Date().toISOString(), ms: 42.5 };
  seedHistory(foaf);
  const scratch = makeDataset('scratch', 'mem');
  scratch.store.load(scratchTurtle, { format: 'text/turtle' });
  scratch.baseQuads = scratch.store.size;
  addCommit(scratch, 'upload', scratch.store.size, 0, { bulk: true });
  // an organisation with agent memory (mock/memory.mjs), and a scratchpad branch to review
  const org = makeDataset('org', 'persistent');
  org.prefixes = { ...ORG_PREFIXES };
  org.store.load(orgTrig, { format: 'application/trig' });
  org.baseQuads = org.store.size;
  org.memory = ORG_MEMORY;
  addCommit(org, 'upload', org.store.size, 0, { bulk: true });
  createBranch(org, { name: 'scratch-s2', note: 'agent-7 scratchpad' });
  // an ingest branch with proposals to review (mock/review.mjs)
  createBranch(org, { name: INGEST_BRANCH, note: 'Stand-up notes of 2026-10-08' });
  // the showcase of the maps of relations and of the GraphRAG communities (mock/world.mjs)
  const world = makeDataset('world', 'persistent');
  world.prefixes = {
    ...world.prefixes,
    ex: WORLD,
    geo: 'http://www.opengis.net/ont/geosparql#',
  };
  world.store.load(worldTurtle(), { format: 'text/turtle' });
  world.baseQuads = world.store.size;
  addCommit(world, 'upload', world.store.size, 0, { bulk: true });
  // the GraphQL schema of the people, with mutations (mock/graphql.mjs)
  installGraphql(world, { sdl: WORLD_SDL, reasoning: null, mutations: {} }, 'People and cities');
  seedVectors(datasets);
  // the ontology editor's university ontology (mock/ontology.mjs)
  const uni = makeDataset('uni', 'persistent');
  uni.prefixes = { ...UNI_PREFIXES };
  uni.store.load(UNI_TURTLE, { format: 'text/turtle' });
  uni.baseQuads = uni.store.size;
  addCommit(uni, 'upload', uni.store.size, 0, { bulk: true });
  // a deep and a wide class tree for the Workbench's layout tests (mock/ontology.mjs)
  const deep = makeDataset('deep', 'persistent');
  deep.prefixes = { ...DEEP_PREFIXES };
  deep.store.load(deepTurtle(), { format: 'text/turtle' });
  deep.baseQuads = deep.store.size;
  addCommit(deep, 'upload', deep.store.size, 0, { bulk: true });
  // a rich OBO-style term for the Browse page's layout (mock/ontology.mjs)
  const cells = makeDataset('cells', 'persistent');
  cells.prefixes = { ...CELLS_PREFIXES };
  cells.store.load(CELLS_TURTLE, { format: 'text/turtle' });
  cells.baseQuads = cells.store.size;
  addCommit(cells, 'upload', cells.store.size, 0, { bulk: true });
  // the thesaurus editor's thesaurus (mock/skos.mjs)
  const thes = makeDataset('thes', 'persistent');
  thes.prefixes = { ...THES_PREFIXES };
  // no shapes of its own: its forms read the built-in SKOS shapes
  thes.noFormShapes = true;
  thes.store.load(THES_TURTLE, { format: 'text/turtle' });
  thes.baseQuads = thes.store.size;
  addCommit(thes, 'upload', thes.store.size, 0, { bulk: true });
  // a branch of foaf two commits ahead of main
  const dev = createBranch(foaf, { name: 'dev', note: 'schema migration' }).branch;
  for (const u of [
    'INSERT DATA { <http://example.org/ontology#Contractor> a <http://www.w3.org/2002/07/owl#Class> }',
    'INSERT DATA { <http://example.org/ontology#Contractor> <http://www.w3.org/2000/01/rdf-schema#label> "Contractor"@en }',
  ]) {
    const before = quadSet(dev);
    dev.store.update(u);
    commitWrite(dev, 'update', before);
  }
}

// ---------------------------------------------------------------------------
// helpers

function info(ds) {
  const base = `/${ds.name}`;
  return {
    name: ds.name,
    type: ds.type,
    endpoints: {
      query: `${base}/sparql`,
      update: `${base}/update`,
      gsp: `${base}/data`,
      upload: `${base}/upload`,
    },
    quads: ds.store.size,
    reasoning: ds.reasoning,
    id: ds.id,
    head: headCommit(ds).seq,
    modified: headCommit(ds).timestamp,
    text: ds.text ? { state: textState(ds), docs: textDocs(ds).length } : null,
    ...(ds.type === 'mem' ? {} : { branches: 1 + ds.branchSet.size }),
    ...(ds.origin ? { forkedFrom: ds.origin.forkedFrom, origin: ds.origin } : {}),
  };
}

function send(res, status, body, type = 'application/json', headers = {}) {
  const data = typeof body === 'string' || Buffer.isBuffer(body) ? body : JSON.stringify(body);
  res.writeHead(status, {
    'Content-Type': type,
    'Access-Control-Allow-Origin': '*',
    'Access-Control-Expose-Headers':
      'ETag, X-Request-Id, Sparkles-Commit, Sparkles-Dataset-Id, Sparkles-Branch, Sparkles-Branch-Id, Sparkles-At, Sparkles-Head, Memento-Datetime, Sparkles-Read-Receipt',
    'X-Request-Id': res.requestId ?? '',
    ...headers,
  });
  res.end(data);
}

/** The read receipt of a query that asks for one (spec C35). */
function readReceipt(ds, p, { seq, truncated = false }) {
  if (p.get('receipt') !== 'true') return undefined;
  const inferred = !!ds.reasoning && p.get('reasoning') !== 'false';
  return {
    version: 1,
    dataset: ds.name,
    datasetId: ds.id,
    branch: ds.branchName ?? 'main',
    branchId: ds.branchId ?? ds.id,
    commit: seq,
    evidenceSource: inferred ? 'materialized' : 'asserted',
    effectiveReasoning: inferred
      ? { profile: ds.reasoning.profile ?? 'unknown', freshness: p.has('at') ? 'unknown' : 'fresh' }
      : { profile: 'none', freshness: 'notApplicable' },
    completionStatus: truncated ? 'truncated' : 'complete',
    caps: { ...(p.has('send') ? { rows: Number(p.get('send')) } : {}), timeMs: 60_000 },
  };
}

const commitHeaders = (ds, seq = headCommit(ds).seq) => ({
  'Sparkles-Commit': String(seq),
  'Sparkles-Dataset-Id': ds.id,
});

// ---------------------------------------------------------------------------
// observability: request ids, readiness and a metrics registry fed by the mock's own
// traffic (health checks, metrics and the UI are not counted, as on the server)

const BOOT = Math.floor(Math.random() * 0xffffffff)
  .toString(16)
  .padStart(8, '0');
let requestSeq = 0;
const nextRequestId = () => `${BOOT}-${(++requestSeq).toString(16).padStart(12, '0')}`;

const BUCKETS = [
  0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2.5, 5, 10, 30, 60, 300,
];
const OUTCOMES = ['ok', 'client_error', 'error', 'timeout', 'cancelled', 'budget', 'rate_limited'];
const LIMITS = {
  timeoutSeconds: 60,
  maxTimeoutSeconds: 1800,
  queryMemoryBytes: 8 * 2 ** 30,
  maxResultBytes: 2 ** 30,
  maxExportBytes: 0,
  maxRows: 200_000_000,
  maxRowsProduced: 0,
  maxDatasetBytes: 0,
};
/** @type {Map<string, any>} */
const series = new Map();
const active = {
  query: 0,
  update: 0,
  gsp: 0,
  upload: 0,
  shacl: 0,
  explain: 0,
  admin: 0,
  other: 0,
};

function classify(seg, method, url) {
  if (seg[0] === 'api' && seg[1] === 'v1') {
    if (seg[2] === 'server' && ['live', 'ready', 'metrics'].includes(seg[3])) return null;
    if (seg[2] === 'datasets' && seg[3]) {
      const ds = datasets.has(seg[3]) ? seg[3] : '$none';
      const sub = seg[4] ?? '';
      if (sub === 'sparql' && seg[5] === 'plan') return { op: 'explain', ds };
      if (sub === 'sparql') return { op: 'query', ds };
      if (['update', 'upload'].includes(sub)) return { op: sub, ds };
      if (sub === 'validation' && seg[5] === 'shacl') return { op: 'shacl', ds };
      if (sub === 'data') return { op: 'gsp', ds };
      return { op: 'admin', ds };
    }
    return { op: 'admin', ds: '$none' };
  }
  if (seg[0] === '$') {
    if (['ping', 'ready', 'metrics'].includes(seg[1])) return null;
    return { op: 'admin', ds: datasets.has(seg[2]) ? seg[2] : '$none' };
  }
  if (!seg.length || seg[0] === 'ui') return null;
  const ds = datasets.has(seg[0]) ? seg[0] : '$none';
  const op = seg[1] ?? '';
  if (['sparql', 'query'].includes(op)) return { op: 'query', ds };
  if (['update', 'upload', 'shacl', 'explain'].includes(op)) return { op, ds };
  if (['data', 'get'].includes(op)) return { op: 'gsp', ds };
  if (op === '')
    return {
      op: url.searchParams.has('update') ? 'update' : method === 'GET' ? 'query' : 'gsp',
      ds,
    };
  return { op: 'other', ds };
}

function record(c, status, seconds) {
  const key = `${c.ds}\u0000${c.op}`;
  let s = series.get(key);
  if (!s) {
    s = {
      dataset: c.ds,
      operation: c.op,
      outcomes: Object.fromEntries(OUTCOMES.map((o) => [o, 0])),
      buckets: new Array(BUCKETS.length + 1).fill(0),
      sumSeconds: 0,
      responseBytes: 0,
    };
    series.set(key, s);
  }
  const outcome =
    status === 408
      ? 'timeout'
      : status === 507
        ? 'budget'
        : status >= 500
          ? 'error'
          : status >= 400
            ? 'client_error'
            : 'ok';
  s.outcomes[outcome]++;
  const i = BUCKETS.findIndex((b) => seconds <= b);
  s.buckets[i < 0 ? BUCKETS.length : i]++;
  s.sumSeconds += seconds;
}

function metricsSnapshot() {
  const requests = [...series.values()].map((s) => {
    let acc = 0;
    const buckets = s.buckets.map((n) => (acc += n));
    return { ...s, buckets, count: acc };
  });
  const perDataset = new Map();
  for (const r of requests) {
    if (r.operation === 'query')
      perDataset.set(r.dataset, (perDataset.get(r.dataset) ?? 0) + r.count * 42);
  }
  return {
    formatVersion: 1,
    version: VERSION,
    uptimeSeconds: (Date.now() - startedAt.getTime()) / 1000,
    ready: true,
    processResidentBytes: process.memoryUsage().rss,
    limits: LIMITS,
    bucketBounds: BUCKETS,
    active,
    requests,
    datasets: [...datasets.values()].map((ds) => {
      const st = stats(ds);
      const lookups = ds.cache.hits + ds.cache.misses;
      return {
        name: ds.name,
        quads: ds.store.size,
        deltaInserts: ds.deltaInserts,
        deltaDeletes: ds.deltaDeletes,
        walBytes: ds.type === 'mem' ? 0 : (ds.deltaInserts + ds.deltaDeletes) * 33,
        diskBytes: st.diskBytes,
        resultRows: perDataset.get(ds.name) ?? 0,
        budgetExceeded: {
          rows: 0,
          memory: 0,
          'result-bytes': 0,
          'decompressed-bytes': 0,
          'outbound-bytes': 0,
          'rows-produced': 0,
          'dataset-bytes': 0,
        },
        blockCache: {
          bytes: Math.min(2 ** 30, st.quads * 24),
          capacityBytes: 2 ** 30,
          entries: Math.ceil(st.quads / 32768) * 4,
          hits: lookups * 9,
          misses: lookups + 12,
        },
        resultCache: {
          enabled: true,
          bytes: ds.cache.bytes,
          capacityBytes: 512 * 2 ** 20,
          entries: ds.cache.entries,
          hits: ds.cache.hits,
          misses: ds.cache.misses,
        },
      };
    }),
  };
}

function readyInfo() {
  return {
    status: 'ready',
    ready: true,
    uptimeSeconds: Math.round((Date.now() - startedAt.getTime()) / 1000),
    datasets: [...datasets.values()].map((ds) => ({
      name: ds.name,
      type: ds.type,
      state: 'open',
      ready: true,
      ...(ds.type === 'persistent' ? { generation: 'gen-0001' } : {}),
      walBytes: ds.type === 'mem' ? 0 : (ds.deltaInserts + ds.deltaDeletes) * 33,
      deltaQuads: ds.deltaInserts + ds.deltaDeletes,
    })),
  };
}

/**
 * The mock's stand-in for the linter: one rule, `unused-prefix` (a PREFIX whose label no
 * prefixed name uses), with the endpoint's answer shape and its safe fix. With `fix`, the
 * declarations are removed.
 */
function mockLint(text) {
  const diagnostics = [];
  const decl = /^[ \t]*PREFIX\s+([A-Za-z][\w-]*)?:\s*<[^>]*>[ \t]*\n?/gim;
  for (const m of text.matchAll(decl)) {
    const label = m[1] ?? '';
    const rest = text.slice(0, m.index) + text.slice(m.index + m[0].length);
    const used = new RegExp(`(^|[\\s(,;/^|!{])${label}:`, 'm').test(
      rest.replace(/<[^>]*>|"[^"]*"|#.*$/gm, ''),
    );
    if (used) continue;
    const declText = m[0].replace(/\s+$/, '');
    const start = m.index + (m[0].length - m[0].trimStart().length);
    const lineNo = text.slice(0, m.index).split('\n').length;
    diagnostics.push({
      rule: 'unused-prefix',
      severity: 'warning',
      message: `the prefix ${label}: is declared but never used`,
      line: lineNo,
      column: 1 + start - m.index,
      endLine: lineNo,
      endColumn: 1 + start - m.index + declText.trimStart().length,
      from: start,
      to: start + declText.trimStart().length,
      fix: {
        title: `Remove the unused prefix ${label}:`,
        edits: [{ from: m.index, to: m.index + m[0].length, insert: '' }],
      },
    });
  }
  return diagnostics;
}

/**
 * The mock's stand-in for the formatter: runs of spaces and tabs become one space
 * (outside strings, IRIs and comments), lines lose their trailing whitespace, and the
 * text ends with one newline. The cursor (UTF-16 offset) maps through the same edits. A
 * bracket that does not match is a syntax error at the line and column where it is.
 */
function mockFormat(text, cursor) {
  const pairs = { ')': '(', '}': '{', ']': '[' };
  const stack = [];
  let out = '';
  // out offset for each input offset, to map the cursor
  const map = new Array(text.length + 1);
  let quote = null; // '"', "'", '<' or '#' while inside a string, an IRI or a comment
  let line = 1;
  let col = 1;
  for (let i = 0; i < text.length; i++) {
    map[i] = out.length;
    const c = text[i];
    if (quote) {
      out += c;
      if ((quote === '#' && c === '\n') || (quote !== '#' && c === quote && text[i - 1] !== '\\'))
        quote = null;
    } else if (c === ' ' || c === '\t') {
      const next = text[i + 1];
      // keep one space, none before a line break or another space
      if (next !== ' ' && next !== '\t' && next !== '\n' && next !== undefined) out += ' ';
    } else {
      if (c === '"' || c === "'" || c === '#') quote = c;
      else if (c === '<' && /^<[^\s<>"{}|^`\\]*>/.test(text.slice(i))) quote = '>';
      else if (c === '(' || c === '{' || c === '[') stack.push({ c, line, col });
      else if (pairs[c]) {
        const open = stack.pop();
        if (!open || open.c !== pairs[c])
          return { error: { message: `unexpected '${c}'`, line, column: col } };
      }
      out += c;
    }
    if (c === '\n') {
      line++;
      col = 1;
    } else col++;
  }
  map[text.length] = out.length;
  if (stack.length) {
    const open = stack[stack.length - 1];
    return { error: { message: `'${open.c}' is not closed`, line: open.line, column: open.col } };
  }
  const trimmed = out.replace(/\s+$/, '');
  const text2 = trimmed + '\n';
  const c =
    typeof cursor === 'number'
      ? Math.min(map[Math.min(cursor, text.length)], trimmed.length)
      : null;
  return { text: text2, cursor: c };
}

function fail(res, status, error, extra = {}) {
  send(res, status, { error, ...extra });
}

async function readBody(req) {
  const chunks = [];
  for await (const c of req) chunks.push(c);
  return Buffer.concat(chunks);
}

/** Collect protocol params from URL, form bodies and raw sparql bodies. */
async function params(req, url) {
  const p = new Map(url.searchParams);
  if (req.method === 'POST' || req.method === 'PUT') {
    const ct = (req.headers['content-type'] ?? '').split(';')[0].trim();
    const body = await readBody(req);
    if (ct === 'application/x-www-form-urlencoded') {
      for (const [k, v] of new URLSearchParams(body.toString('utf8'))) p.set(k, v);
    } else if (ct === 'application/sparql-query') {
      p.set('query', body.toString('utf8'));
    } else if (ct === 'application/sparql-update') {
      p.set('update', body.toString('utf8'));
    } else if (ct === 'application/json' && body.length) {
      try {
        for (const [k, v] of Object.entries(JSON.parse(body.toString('utf8')))) p.set(k, v);
      } catch {
        /* ignore */
      }
    }
    p.set('__body', body);
    p.set('__ct', req.headers['content-type'] ?? '');
  }
  return p;
}

function termJson(t) {
  switch (t.termType) {
    case 'NamedNode':
      return { type: 'uri', value: t.value };
    case 'BlankNode':
      return { type: 'bnode', value: t.value };
    case 'Literal': {
      const o = { type: 'literal', value: t.value };
      if (t.language) o['xml:lang'] = t.language;
      else if (t.datatype && t.datatype.value !== 'http://www.w3.org/2001/XMLSchema#string')
        o.datatype = t.datatype.value;
      return o;
    }
    case 'Quad':
      return {
        type: 'triple',
        value: {
          subject: termJson(t.subject),
          predicate: termJson(t.predicate),
          object: termJson(t.object),
        },
      };
    default:
      return { type: 'literal', value: String(t.value) };
  }
}

function parseErr(e) {
  const msg = String(e?.message ?? e);
  const m = /(?:at|line)\s+(\d+):(\d+)/.exec(msg);
  return m
    ? { error: 'Parse error', detail: msg, line: Number(m[1]), column: Number(m[2]) }
    : { error: 'Parse error', detail: msg };
}

function queryOptions(ds, p) {
  const reasoning = p.get('reasoning') !== 'false';
  if (!reasoning && ds.reasoning) {
    const graphs = ds.store
      .query('SELECT DISTINCT ?g WHERE { GRAPH ?g {} }')
      .map((b) => b.get('g'))
      .filter((g) => !g.equals(INFERRED));
    return { default_graph: [ox.defaultGraph(), ...graphs] };
  }
  return { use_default_graph_as_union: true };
}

// ---------------------------------------------------------------------------
// fake planner: turns the WHERE clause into a plausible operator tree

function stripNoise(q) {
  return q
    .replace(
      /("""[\s\S]*?"""|"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*')|(<[^<>"{}|^`\\\s]*>)|(#[^\n]*)/g,
      (m, str, iri) => (str ? '"…"' : iri ? iri : ''),
    )
    .replace(/\b(PREFIX\s+[\w-]*:\s*<[^>]*>|BASE\s+<[^>]*>)/gi, '')
    .trim();
}

function extractPatterns(q) {
  const body = stripNoise(q);
  const start = body.indexOf('{');
  if (start < 0) return [];
  const inner = body.slice(start + 1, body.lastIndexOf('}'));
  const cleaned = inner
    .replace(/\b(FILTER|BIND|VALUES)\s*\([^)]*\)/gi, ' . ')
    .replace(/\b(OPTIONAL|MINUS|UNION|GRAPH\s+\S+|SERVICE\s+\S+)\b/gi, ' . ')
    .replace(/[{}]/g, ' . ');
  const out = [];
  for (const stmt of cleaned.split(/\s\.(?=\s|$)/)) {
    const parts = stmt.trim().split(/\s*;\s*/);
    const subj = parts[0]?.trim().split(/\s+/)[0];
    if (!subj) continue;
    for (let i = 0; i < parts.length; i++) {
      const toks = parts[i].trim().split(/\s+/);
      const [p, ...os] = i === 0 ? toks.slice(1) : toks;
      if (!p) continue;
      for (const o of os.join(' ').split(/\s*,\s*/)) if (o) out.push([subj, p, o.trim()]);
    }
  }
  return out.slice(0, 12);
}

const isVar = (t) => /^[?$]/.test(t);

const MOCK_PREFIXES = {
  rdf: 'http://www.w3.org/1999/02/22-rdf-syntax-ns#',
  rdfs: 'http://www.w3.org/2000/01/rdf-schema#',
  xsd: 'http://www.w3.org/2001/XMLSchema#',
  foaf: 'http://xmlns.com/foaf/0.1/',
};

/**
 * A term of a pattern as the server's plans write it in `patterns` (U04 §11.3): a full
 * IRI in angle brackets, `?name` for a variable, `?_` for a blank node, a number as a typed
 * literal. A string literal reaches here as `"…"` (stripNoise hides its text), so its
 * pattern matches nothing on the canvas and is listed as not drawn.
 */
function ntTerm(t, prefixes) {
  if (t === 'a') return '<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>';
  if (/^[?$]/.test(t)) return `?${t.slice(1)}`;
  if (t.startsWith('<')) return t;
  if (t.startsWith('_:') || t === '[]') return '?_';
  if (/^[+-]?\d+$/.test(t)) return `"${t}"^^<http://www.w3.org/2001/XMLSchema#integer>`;
  const i = t.indexOf(':');
  if (i >= 0 && !t.startsWith('"')) {
    const base = prefixes[t.slice(0, i)];
    if (base) return `<${base}${t.slice(i + 1)}>`;
  }
  return t;
}

function queryPrefixes(query) {
  const out = { ...MOCK_PREFIXES };
  for (const m of query.matchAll(/PREFIX\s+([\w-]*):\s*<([^>]*)>/gi)) out[m[1]] = m[2];
  return out;
}

function plan(query, totalRows, execMs, executed) {
  const pats = extractPatterns(query);
  const prefixes = queryPrefixes(query);
  const seenPattern = new Map();
  const scale = executed ? 1 : -1;
  const n = (x) => (executed ? Math.max(0, Math.round(x)) : -1);
  let budget = Math.max(execMs, 0.05);
  const scans = pats.map(([s, p, o], i) => {
    const perm = !isVar(s)
      ? 'SPO'
      : !isVar(p) && !isVar(o)
        ? 'POS'
        : !isVar(p)
          ? 'PSO'
          : !isVar(o)
            ? 'OSP'
            : 'SPO';
    const est = !isVar(s) ? 8 : !isVar(o) ? 40 : !isVar(p) ? 400 : 5000;
    const rows = Math.max(totalRows, 1) * (1 + ((i * 37) % 5));
    const nt = [s, p, o].map((t) => ntTerm(t, prefixes));
    const key = nt.join(' ');
    const occurrence = seenPattern.get(key) ?? 0;
    seenPattern.set(key, occurrence + 1);
    // foaf:knows and ex:memberOf are the mock's misestimates: many more pairs than its
    // statistics expect
    const knows =
      nt[1] === '<http://xmlns.com/foaf/0.1/knows>' ||
      nt[1] === '<http://example.org/ontology#memberOf>';
    return {
      operator: 'IndexScan',
      description: `${perm} ${s} ${p} ${o}`,
      columns: [s, p, o].filter(isVar),
      sortedOn: [
        perm === 'SPO' ? s : perm === 'POS' || perm === 'PSO' ? (perm === 'POS' ? o : s) : o,
      ].filter(isVar),
      estimatedRows: est,
      estimatedCost: est,
      actualRows: n(knows ? est * 30 + i : Math.min(rows, est * 3)),
      timeMs: executed ? +(budget * 0.12 * (1 + (i % 3))).toFixed(3) : 0,
      cached: i === 1 && executed,
      children: [],
      patterns: [{ s: nt[0], p: nt[1], o: nt[2], occurrence }],
    };
  });
  let node =
    scans.length === 0
      ? {
          operator: 'Values',
          description: 'single empty row',
          columns: [],
          sortedOn: [],
          estimatedRows: 1,
          estimatedCost: 1,
          actualRows: n(1),
          timeMs: 0,
          cached: false,
          children: [],
        }
      : scans[0];
  for (let i = 1; i < scans.length; i++) {
    const right = scans[i];
    const shared = node.columns.filter((c) => right.columns.includes(c));
    const merge =
      shared.length && node.sortedOn[0] === shared[0] && right.sortedOn[0] === shared[0];
    node = {
      operator: shared.length ? (merge ? 'MergeJoin' : 'HashJoin') : 'CartesianProduct',
      description: shared.length ? `on ${shared.join(', ')}` : 'no shared variables',
      columns: [...new Set([...node.columns, ...right.columns])],
      sortedOn: merge ? [shared[0]] : [],
      estimatedRows: Math.max(1, Math.round(Math.sqrt(node.estimatedRows * right.estimatedRows))),
      estimatedCost: node.estimatedCost + right.estimatedCost,
      actualRows: n(totalRows * (1 + (scans.length - i) * 0.6)),
      timeMs: executed ? +(node.timeMs + right.timeMs + budget * 0.08).toFixed(3) : 0,
      cached: false,
      children: [node, right],
      ...(shared.length ? { joinVars: shared.map((c) => c.slice(1)) } : {}),
    };
  }
  const wrap = (operator, description, factor = 1) => {
    node = {
      operator,
      description,
      columns: node.columns,
      sortedOn: node.sortedOn,
      estimatedRows: node.estimatedRows,
      estimatedCost: node.estimatedCost + node.estimatedRows,
      actualRows: n(totalRows * factor),
      timeMs: executed ? +(node.timeMs + budget * 0.05).toFixed(3) : 0,
      cached: false,
      children: [node],
    };
  };
  const q = stripNoise(query);
  const filter = /FILTER\s*\(([^)]*)\)/i.exec(q);
  if (filter) {
    // the filter passes a tenth of the rows that reach it
    const reached = node.actualRows;
    wrap('Filter', filter[1].trim().slice(0, 80), 1);
    node.filterVars = [...new Set((filter[1].match(/[?$]\w+/g) ?? []).map((v) => v.slice(1)))];
    if (executed && reached > 0) node.actualRows = Math.max(1, Math.round(reached / 10));
  }
  if (/\bGROUP\s+BY\b/i.test(q)) wrap('GroupBy', /GROUP\s+BY\s+([^\n}]*)/i.exec(q)[1].trim(), 1);
  const order = /ORDER\s+BY\s+([^\n}]*?)(?:LIMIT|OFFSET|$)/i.exec(q);
  if (order) wrap('Sort', order[1].trim());
  if (/SELECT\s+DISTINCT/i.test(q)) wrap('Distinct', node.columns.join(' '));
  const limit = /\bLIMIT\s+(\d+)/i.exec(q);
  if (limit) wrap('Limit', `LIMIT ${limit[1]}`);
  if (/^\s*SELECT/im.test(q)) wrap('Project', node.columns.join(' '));
  if (/^\s*(CONSTRUCT|DESCRIBE)/im.test(q)) wrap('Construct', 'template instantiation');
  void scale;
  node.timeMs = executed ? +Math.max(node.timeMs, execMs).toFixed(3) : 0;
  node.actualRows = n(totalRows);
  return node;
}

function sse(query) {
  const pats = extractPatterns(query);
  const triples = pats.map(([s, p, o]) => `    (triple ${s} ${p} ${o})`).join('\n');
  let out = `(bgp\n${triples})`;
  const q = stripNoise(query);
  const filter = /FILTER\s*\(([^)]*)\)/i.exec(q);
  if (filter) out = `(filter (${filter[1].trim()})\n  ${out.replace(/\n/g, '\n  ')})`;
  const vars = /SELECT\s+(?:DISTINCT\s+)?(.*?)\s*(?:WHERE|FROM|\{)/is
    .exec(q)?.[1]
    ?.match(/[?$]\w+/g);
  if (vars) out = `(project (${vars.join(' ')})\n  ${out.replace(/\n/g, '\n  ')})`;
  const limit = /\bLIMIT\s+(\d+)/i.exec(q);
  if (limit) out = `(slice _ ${limit[1]}\n  ${out.replace(/\n/g, '\n  ')})`;
  return out;
}

// ---------------------------------------------------------------------------
// full-text search and vector similarity. oxigraph knows neither property function, so
// text, vector and hybrid searches are answered here from the call alone
// (the rest of the WHERE clause is ignored); the result has the subject-list variables.

const TEXT_QUERY_IRI = 'http://jena.apache.org/text#query';
const VECTOR_SEARCH_IRI = 'urn:x-sparkles:vectorSearch';
const VECTOR_DT = 'urn:x-sparkles:vector';
const XSD = 'http://www.w3.org/2001/XMLSchema#';
const RDF_LANGSTRING = 'http://www.w3.org/1999/02/22-rdf-syntax-ns#langString';
const DEFAULT_GRAPH_IRI = 'urn:x-arq:DefaultGraph';
/** Packed-vector budget in bytes (`MOCK_VECTOR_BUDGET=1000` to try the 507). */
const VECTOR_BUDGET = Number(process.env.MOCK_VECTOR_BUDGET ?? Infinity);

class QueryError extends Error {
  constructor(status, message, extra = {}) {
    super(message);
    this.status = status;
    this.extra = extra;
  }
}

function textDocs(ds) {
  const cfg = ds.text;
  if (!cfg) return [];
  const preds = cfg.predicates === 'all' ? null : new Set(cfg.predicates);
  const include = cfg.graphs?.include ?? 'all';
  const exclude = new Set(cfg.graphs?.exclude ?? []);
  return ds.store.match().filter((q) => {
    if (q.object.termType !== 'Literal') return false;
    const dt = q.object.datatype.value;
    if (dt !== XSD + 'string' && dt !== RDF_LANGSTRING) return false;
    if (preds && !preds.has(q.predicate.value)) return false;
    const g = q.graph.termType === 'DefaultGraph' ? DEFAULT_GRAPH_IRI : q.graph.value;
    if (g === INFERRED.value || exclude.has(g)) return false;
    return include === 'all' || include.includes(g);
  });
}

const textState = (ds) => (ds.textBuilding ? 'stale' : 'ready');

function textStatusJson(ds) {
  const docs = textDocs(ds).length;
  const head = headCommit(ds).seq;
  return {
    enabled: true,
    state: textState(ds),
    docs,
    seq: ds.textBuilding ? Math.max(0, head - 1) : head,
    storeSeq: head,
    epoch: 1,
    diskBytes: 4096 + docs * 180,
    segments: 1,
    config: { maxTextBytes: 262144, maxHits: 1000000, ...ds.text },
    formatVersion: 1,
    ...(ds.textRebuilt
      ? { lastRebuild: { at: ds.textRebuilt.at, ms: ds.textRebuilt.ms, docs } }
      : {}),
    ...(ds.textBuilding ? { message: 'rebuild in progress' } : {}),
  };
}

/** Find `(subjects) <fn> (args)` in a query; null when the function is not used. */
function propertyCall(query, prefixed, iri) {
  const fn = `(?:${prefixed.replace(':', '\\:')}|<${iri.replace(/[.#]/g, '\\$&')}>)`;
  const m = new RegExp(`\\(([^()]*)\\)\\s*${fn}\\s*\\(((?:"(?:[^"\\\\]|\\\\.)*"|[^()"])*)\\)`).exec(
    query,
  );
  if (!m) return null;
  return { subjects: m[1].trim().split(/\s+/).filter(Boolean), args: tokenizeArgs(m[2]) };
}

/** Argument list tokens: IRIs, prefixed names, string literals (with @lang / ^^type), numbers. */
function tokenizeArgs(src) {
  const pfx = { ...PREFIXES, spk: 'urn:x-sparkles:' };
  const out = [];
  const re =
    /\s*(?:<([^>]*)>|"((?:[^"\\]|\\.)*)"(?:@([\w-]+)|\^\^(?:<([^>]*)>|([\w-]*):([\w-]*)))?|(-?\d+(?:\.\d+)?)|([\w-]*):([\w.-]*))/y;
  let m;
  while (re.lastIndex < src.length && (m = re.exec(src))) {
    if (m[1] != null) out.push({ kind: 'iri', value: m[1] });
    else if (m[2] != null)
      out.push({
        kind: 'literal',
        value: JSON.parse(`"${m[2].replace(/\\([^"\\/bfnrtu])/g, '\\\\$1')}"`),
        lang: m[3],
        datatype: m[4] ?? (m[5] != null ? pfx[m[5]] + m[6] : undefined),
      });
    else if (m[7] != null) out.push({ kind: 'number', value: Number(m[7]) });
    else out.push({ kind: 'iri', value: (pfx[m[8]] ?? '') + m[9] });
    if (!src.slice(re.lastIndex).trim()) break;
  }
  return out;
}

const fold = (s) =>
  s
    .normalize('NFD')
    .replace(/[\u0300-\u036f]/g, '')
    .toLowerCase();
const tokens = (s) =>
  fold(s)
    .split(/[^a-z0-9]+/)
    .filter(Boolean);

/** A small subset of the query syntax: terms, "phrases"(*), +/-, AND/OR, \-escapes. */
function parseTextQuery(q) {
  const clauses = [];
  let i = 0;
  let pendingAnd = false;
  while (i < q.length) {
    const c = q[i];
    if (/[\s()]/.test(c)) {
      i++;
      continue;
    }
    let occur = 'should';
    if (c === '+' || c === '-') {
      occur = c === '+' ? 'must' : 'not';
      i++;
    }
    let words;
    let prefix = false;
    if (q[i] === '"') {
      const end = q.indexOf('"', i + 1);
      if (end < 0) throw new QueryError(400, `text:query: Syntax Error: ${q}`);
      words = tokens(q.slice(i + 1, end));
      i = end + 1;
      if (q[i] === '*') ((prefix = true), i++);
      const slop = /^~\d+/.exec(q.slice(i));
      if (slop) i += slop[0].length;
    } else {
      let w = '';
      while (i < q.length && !/[\s()"]/.test(q[i])) {
        if (q[i] === '\\' && i + 1 < q.length) {
          w += q[i + 1];
          i += 2;
          continue;
        }
        if (q[i] === ':') throw new QueryError(400, `text:query: Field does not exist: '${w}'`);
        w += q[i++];
      }
      if (w === 'AND' || w === 'OR') {
        if (!clauses.length) throw new QueryError(400, `text:query: Syntax Error: ${q}`);
        if (w === 'AND') {
          if (clauses[clauses.length - 1].occur === 'should')
            clauses[clauses.length - 1].occur = 'must';
          pendingAnd = true;
        }
        continue;
      }
      if (w.endsWith('*')) ((prefix = true), (w = w.slice(0, -1)));
      words = tokens(w);
    }
    if (!words.length) continue;
    if (pendingAnd && occur === 'should') occur = 'must';
    pendingAnd = false;
    clauses.push({ occur, words, prefix });
  }
  if (pendingAnd) throw new QueryError(400, `text:query: Syntax Error: ${q}`);
  return clauses;
}

function clauseMatches(clause, toks) {
  const { words, prefix } = clause;
  let n = 0;
  for (let i = 0; i + words.length <= toks.length; i++) {
    const ok = words.every((w, j) =>
      prefix && j === words.length - 1 ? toks[i + j].startsWith(w) : toks[i + j] === w,
    );
    if (ok) n++;
  }
  return n;
}

function runTextQuery(ds, call) {
  if (!ds.text)
    throw new QueryError(
      400,
      'dataset has no full-text index; enable it with `sparkles text-index` or --text',
    );
  if (ds.textBuilding) {
    const head = headCommit(ds).seq;
    throw new QueryError(
      503,
      `full-text index of 'dataset' is stale (index seq ${head - 1}, data seq ${head}); retry later or rebuild it`,
    );
  }
  const preds = call.args.filter((a) => a.kind === 'iri').map((a) => a.value);
  const query = call.args.find((a) => a.kind === 'literal' && !/^lang:/.test(a.value));
  if (!query) throw new QueryError(400, 'text:query: malformed argument list');
  const limit = call.args.find((a) => a.kind === 'number')?.value ?? Infinity;
  const lang =
    call.args.find((a) => a.kind === 'literal' && /^lang:/.test(a.value))?.value.slice(5) ??
    query.lang;
  for (const p of preds)
    if (ds.text.predicates !== 'all' && !ds.text.predicates.includes(p))
      throw new QueryError(400, `text:query: <${p}> is not text-indexed`);
  const clauses = parseTextQuery(query.value);
  const docs = textDocs(ds).filter(
    (q) =>
      (!preds.length || preds.includes(q.predicate.value)) &&
      (!lang || fold(q.object.language ?? '') === fold(lang)),
  );
  const hits = [];
  for (const q of docs) {
    const toks = tokens(q.object.value);
    let score = 0;
    let ok = true;
    let any = false;
    for (const c of clauses) {
      const n = clauseMatches(c, toks);
      if (c.occur === 'not' && n) ok = false;
      if (c.occur === 'must' && !n) ok = false;
      if (c.occur !== 'not' && n) {
        any = true;
        score += (n * (1 + c.words.length)) / Math.sqrt(toks.length);
      }
    }
    if (ok && any) hits.push({ q, score });
  }
  hits.sort((a, b) => b.score - a.score || String(a.q.subject).localeCompare(String(b.q.subject)));
  const slots = ['s', 'score', 'literal', 'graph', 'predicate'];
  const rows = hits.slice(0, limit).map(({ q, score }) => {
    const g = q.graph.termType === 'DefaultGraph' ? DEFAULT_GRAPH_IRI : q.graph.value;
    const all = [
      termJson(q.subject),
      { type: 'literal', value: String(Math.round(score * 1e6) / 1e6), datatype: XSD + 'float' },
      termJson(q.object),
      { type: 'uri', value: g },
      termJson(q.predicate),
    ];
    return call.subjects.map((_, i) => all[i] ?? null);
  });
  void slots;
  return rows;
}

function parseVec(s) {
  try {
    const v = JSON.parse(s);
    return Array.isArray(v) && v.length && v.every((x) => Number.isFinite(x)) ? v : null;
  } catch {
    return null;
  }
}

const METRIC_FNS = {
  cosine: (a, b) => {
    let d = 0;
    let na = 0;
    let nb = 0;
    for (let i = 0; i < a.length; i++) ((d += a[i] * b[i]), (na += a[i] ** 2), (nb += b[i] ** 2));
    return d / Math.sqrt(na * nb);
  },
  dot: (a, b) => a.reduce((s, x, i) => s + x * b[i], 0),
  euclidean: (a, b) => Math.sqrt(a.reduce((s, x, i) => s + (x - b[i]) ** 2, 0)),
};

function runVectorSearch(ds, call) {
  const [pred, q, ...opts] = call.args;
  if (pred?.kind !== 'iri' || !q)
    throw new QueryError(400, 'spk:vectorSearch: expected (predicate query [k] [options])');
  let k = 10;
  let metric = null;
  let ef = null;
  let exact = false;
  for (const o of opts) {
    if (o.kind === 'number') k = o.value;
    else if (o.kind === 'literal' && o.value.startsWith('metric:')) metric = o.value.slice(7);
    else if (o.kind === 'literal' && o.value.startsWith('ef:')) {
      ef = Number(o.value.slice(3));
      if (!Number.isInteger(ef) || ef < 1 || ef > 10000)
        throw new QueryError(400, 'spk:vectorSearch: ef must be 1..=10000');
    } else if (o.kind === 'literal' && o.value === 'exact:true') exact = true;
  }
  if (metric != null && !METRIC_FNS[metric])
    throw new QueryError(400, `spk:vectorSearch: unknown metric "${metric}"`);
  const rows = ds.store
    .match(null, ox.namedNode(pred.value), null, null)
    .filter((x) => x.object.termType === 'Literal' && x.object.datatype.value === VECTOR_DT);
  let query;
  if (q.kind === 'literal') {
    query = parseVec(q.value);
    if (!query) throw new QueryError(400, 'spk:vectorSearch: malformed vector literal');
  } else {
    const own = [
      ...new Set(rows.filter((x) => x.subject.value === q.value).map((x) => x.object.value)),
    ];
    if (!own.length) return [];
    if (own.length > 1)
      throw new QueryError(
        400,
        `entity <${q.value}> has ${own.length} vectors for the predicate; pass a vector literal`,
      );
    query = parseVec(own[0]);
    if (!query) throw new QueryError(400, "the entity's vector is not a valid spk:vector");
  }
  // an index decides the default metric, the accepted dimension and the plan counters
  const index = vectorIndexFor(ds, pred.value, query.length, { metric, ef, exact, k });
  if (index?.error) throw new QueryError(400, index.error);
  if (!index) touchPacked(ds, pred.value);
  metric ??= index?.metric ?? 'cosine';
  call.counters = index?.counters ?? {
    method: 'exact',
    rows: rows.length,
    scored: rows.length,
  };
  const vectors = rows.map((x) => ({ x, v: parseVec(x.object.value) })).filter((r) => r.v);
  const same = vectors.filter((r) => r.v.length === query.length);
  if (vectors.length && !same.length) {
    const dims = [...new Set(vectors.map((r) => r.v.length))].sort((a, b) => a - b);
    throw new QueryError(
      400,
      `dimension mismatch: the predicate has vectors of dimension ${dims.join(', ')}; query has ${query.length}`,
    );
  }
  const bytes = vectors.reduce((n, r) => n + r.v.length * 4 + 16, 0);
  if (bytes > VECTOR_BUDGET)
    throw new QueryError(
      507,
      `query exceeds its memory budget: packed vectors need ${bytes} bytes, limit ${VECTOR_BUDGET}`,
      { budget: 'memory', limit: VECTOR_BUDGET, requested: bytes },
    );
  const lower = metric === 'euclidean';
  const scored = same
    .map((r) => ({ x: r.x, score: METRIC_FNS[metric](query, r.v) }))
    .filter((r) => Number.isFinite(r.score))
    .sort(
      (a, b) =>
        (lower ? a.score - b.score : b.score - a.score) ||
        a.x.subject.value.localeCompare(b.x.subject.value),
    )
    .slice(0, k);
  return scored.map(({ x, score }) => {
    const all = [
      termJson(x.subject),
      { type: 'literal', value: String(score), datatype: XSD + 'double' },
      termJson(x.object),
    ];
    return call.subjects.map((_, i) => all[i] ?? null);
  });
}

/** The two ranked lists and default reciprocal rank fusion emitted by Similar. */
function hybridCall(query) {
  const match =
    /\((\?s \?score \?textRank \?vectorRank)\)\s*spk:hybridSearch\s*\(\s*\(((?:"(?:[^"\\]|\\.)*"|[^()"])*)\)\s*\(((?:"(?:[^"\\]|\\.)*"|[^()"])*)\)\s*(\d+) "rrf:60"\)/.exec(
      query,
    );
  if (!match) return null;
  return {
    subjects: match[1].split(' '),
    text: tokenizeArgs(match[2]),
    vector: tokenizeArgs(match[3]),
    limit: Number(match[4]),
  };
}

function runHybridSearch(ds, call) {
  const subjects = call.subjects.slice(0, 2);
  const vector = { subjects, args: call.vector };
  const textRows = runTextQuery(ds, { subjects, args: call.text });
  const vectorRows = runVectorSearch(ds, vector);
  call.counters = vector.counters;
  const hits = new Map();
  function add(rows, field) {
    const seen = new Set();
    let lastScore, rank;
    for (const [subject, score] of rows) {
      const id = JSON.stringify(subject);
      if (seen.has(id)) continue;
      seen.add(id);
      if (score.value !== lastScore) rank = seen.size;
      lastScore = score.value;
      const hit = hits.get(id) ?? { subject, score: 0 };
      hit[field] = { type: 'literal', value: String(rank), datatype: XSD + 'integer' };
      hit.score += 1 / (60 + rank);
      hits.set(id, hit);
    }
  }
  add(textRows, 'text');
  add(vectorRows, 'vector');
  return [...hits.values()]
    .sort((a, b) => b.score - a.score || a.subject.value.localeCompare(b.subject.value))
    .slice(0, call.limit)
    .map((h) => [
      h.subject,
      { type: 'literal', value: String(h.score), datatype: XSD + 'double' },
      h.text ?? null,
      h.vector ?? null,
    ]);
}

/** Answer a property-function query, returning false for other statements. */
function handleSearchQuery(req, res, ds, p, query, seq, headers) {
  const hybrid = hybridCall(query);
  const text = propertyCall(query, 'text:query', TEXT_QUERY_IRI);
  const vector = text ? null : propertyCall(query, 'spk:vectorSearch', VECTOR_SEARCH_IRI);
  if (!text && !vector && !hybrid) return false;
  const t0 = performance.now();
  const call = hybrid ?? text ?? vector;
  let rows;
  try {
    const graph = p.get('default-graph-uri');
    if (graph) {
      const store = new ox.Store(
        ds.store.match(
          null,
          null,
          null,
          graph === DEFAULT_GRAPH_IRI ? ox.defaultGraph() : ox.namedNode(graph),
        ),
      );
      ds = { ...ds, store };
    }
    rows = hybrid
      ? runHybridSearch(ds, call)
      : text
        ? runTextQuery(ds, call)
        : runVectorSearch(ds, call);
  } catch (e) {
    if (e instanceof QueryError) fail(res, e.status, e.message, e.extra);
    else fail(res, 400, String(e?.message ?? e));
    return true;
  }
  const execMs = performance.now() - t0;
  const vars = call.subjects.map((v) => v.replace(/^[?$]/, ''));
  if (!String(req.headers.accept ?? '').includes('application/x-sparkles+json')) {
    const bindings = rows.map((r) =>
      Object.fromEntries(vars.flatMap((v, i) => (r[i] ? [[v, r[i]]] : []))),
    );
    send(res, 200, { head: { vars }, results: { bindings } }, 'application/sparql-results+json');
    return true;
  }
  const cap = p.has('send') ? Math.max(0, Number(p.get('send'))) : Infinity;
  send(
    res,
    200,
    {
      queryType: 'SELECT',
      vars,
      rows: rows.slice(0, cap),
      meta: {
        totalRows: rows.length,
        sentRows: Math.min(rows.length, cap),
        timing: {
          parseMs: 0.08,
          planMs: 0.05,
          execMs: +execMs.toFixed(3),
          serializeMs: 0.02,
          totalMs: +(execMs + 0.15).toFixed(3),
        },
        plan: {
          operator: text ? 'TextSearch' : 'VectorSearch',
          description: hybrid ? 'spk:hybridSearch' : text ? 'text:query' : 'spk:vectorSearch',
          columns: call.subjects,
          sortedOn: [],
          estimatedRows: rows.length,
          estimatedCost: rows.length,
          actualRows: rows.length,
          timeMs: +execMs.toFixed(3),
          cached: false,
          children: [],
          ...(call.counters ? { counters: call.counters } : {}),
        },
        commit: seq,
        datasetId: ds.branchId ?? ds.id,
      },
    },
    'application/x-sparkles+json',
    { ...commitHeaders(ds, seq), ...headers },
  );
  return true;
}

/** Answer a `SERVICE path:search` query; false when the query has none. */
function handlePathSearch(req, res, ds, query, seq, headers) {
  const t0 = performance.now();
  let r;
  try {
    r = pathSearch(ds.store, query);
  } catch (e) {
    if (!(e instanceof PathError)) throw e;
    fail(res, 400, e.message);
    return true;
  }
  if (!r) return false;
  const execMs = performance.now() - t0;
  const rows = r.rows.map((row) => row.map((t) => (t ? termJson(t) : null)));
  if (!String(req.headers.accept ?? '').includes('application/x-sparkles+json')) {
    const bindings = rows.map((row) =>
      Object.fromEntries(r.vars.flatMap((v, i) => (row[i] ? [[v, row[i]]] : []))),
    );
    send(
      res,
      200,
      { head: { vars: r.vars }, results: { bindings } },
      'application/sparql-results+json',
    );
    return true;
  }
  send(
    res,
    200,
    {
      queryType: 'SELECT',
      vars: r.vars,
      rows,
      meta: {
        totalRows: rows.length,
        sentRows: rows.length,
        timing: {
          parseMs: 0.05,
          planMs: 0.04,
          execMs: +execMs.toFixed(3),
          serializeMs: 0.02,
          totalMs: +(execMs + 0.11).toFixed(3),
        },
        plan: {
          operator: 'PathSearch',
          description: 'path:search',
          columns: r.vars.map((v) => `?${v}`),
          sortedOn: [],
          estimatedRows: rows.length,
          estimatedCost: rows.length,
          actualRows: rows.length,
          timeMs: +execMs.toFixed(3),
          cached: false,
          children: [],
          counters: r.counters,
        },
        commit: seq,
        datasetId: ds.branchId ?? ds.id,
      },
    },
    'application/x-sparkles+json',
    { ...commitHeaders(ds, seq), ...headers },
  );
  return true;
}

// ---------------------------------------------------------------------------
// SPARQL query endpoint

const SELECT_FORMATS = {
  json: 'application/sparql-results+json',
  xml: 'application/sparql-results+xml',
  csv: 'text/csv',
  tsv: 'text/tab-separated-values',
};
const GRAPH_FORMATS = {
  ttl: 'text/turtle',
  turtle: 'text/turtle',
  nt: 'application/n-triples',
  nq: 'application/n-quads',
  trig: 'application/trig',
  jsonld: 'application/ld+json',
  rdfxml: 'application/rdf+xml',
  xml: 'application/rdf+xml',
};

function pickFormat(accept, candidates) {
  for (const part of (accept ?? '').split(',')) {
    const mt = part.split(';')[0].trim();
    if (candidates.includes(mt)) return mt;
  }
  return null;
}

async function handleQuery(req, res, ds, p) {
  let query = p.get('query');
  if (!query) return fail(res, 400, 'Missing query parameter');
  // a past state (`at=`): the same query over the store of that commit
  let readSeq = headCommit(ds).seq;
  let atHeaders = {};
  if (p.has('at')) {
    const at = resolveAt(ds, p.get('at'));
    if (at.error) return send(res, ...at.error);
    readSeq = at.seq;
    atHeaders = at.headers;
    if (at.store) ds = pastView(ds, at.store);
  }
  // Jena's name for the stored default graph, which the ontology editor's label reads use:
  // oxigraph would take it for a named graph, so the pattern reads the default graph
  // (a string literal that holds the same words is kept as it is)
  query = query.replace(
    /("(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*')|GRAPH\s*<urn:x-arq:DefaultGraph>/g,
    (m, lit) => lit ?? '',
  );
  // a `SERVICE algo:` call over the drawn nodes, answered from computed rows (mock/algo.mjs)
  try {
    query = rewriteService(ds.store, query, queryOptions(ds, p)) ?? query;
  } catch (e) {
    return fail(res, 400, String(e?.message ?? e));
  }
  if (handleSearchQuery(req, res, ds, p, query, readSeq, atHeaders)) return;
  if (handlePathSearch(req, res, ds, query, readSeq, atHeaders)) return;
  const near = geoQuery(ds, query, Number(p.get('send') ?? Infinity), headCommit(ds).seq);
  if (near) return send(res, 200, near, 'application/x-sparkles+json', commitHeaders(ds));
  const accept = String(req.headers.accept ?? '');
  // a query that a 2-second timeout stops, with its partial plan in the error body
  if (/#\s*mock:timeout/.test(query) && accept.includes('application/x-sparkles+json'))
    return fail(res, 408, 'the query did not finish within its 2 s timeout', {
      timeoutSeconds: 2,
      plan: timedOutPlan(plan(query, 1200, 2000, true)),
      commit: headCommit(ds).seq,
    });
  const t0 = performance.now();
  let result;
  try {
    result = ds.store.query(query, queryOptions(ds, p));
  } catch (e) {
    return send(res, 400, parseErr(e));
  }
  const execMs = performance.now() - t0;
  ds.cache.misses++;
  ds.cache.entries = Math.min(ds.cache.entries + 1, 256);
  ds.cache.bytes += 1024 + query.length * 3;

  const fmtParam = p.get('format');
  const sparkles = accept.includes('application/x-sparkles+json') || fmtParam === 'sparkles';
  if (!sparkles) {
    // Standard content negotiation.
    const isGraph =
      Array.isArray(result) &&
      (result.length === 0
        ? /^\s*(CONSTRUCT|DESCRIBE)/im.test(stripNoise(query))
        : !(result[0] instanceof Map));
    if (isGraph) {
      const fmt =
        GRAPH_FORMATS[fmtParam] ??
        pickFormat(accept, Object.values(GRAPH_FORMATS)) ??
        'text/turtle';
      const out = ds.store.query(query, { ...queryOptions(ds, p), results_format: fmt });
      return send(res, 200, out, fmt);
    }
    const fmt =
      SELECT_FORMATS[fmtParam] ??
      pickFormat(accept, Object.values(SELECT_FORMATS)) ??
      'application/sparql-results+json';
    const out = ds.store.query(query, { ...queryOptions(ds, p), results_format: fmt });
    return send(res, 200, out, fmt);
  }

  const cap = p.has('send') ? Math.max(0, Number(p.get('send'))) : Infinity;
  const t1 = performance.now();
  /** @type {any} */
  let body;
  if (typeof result === 'boolean') {
    body = { queryType: 'ASK', boolean: result, total: 1 };
  } else if (result.length && !(result[0] instanceof Map)) {
    const triples = result.map((q) => [
      termJson(q.subject),
      termJson(q.predicate),
      termJson(q.object),
    ]);
    body = {
      queryType: /^\s*DESCRIBE/im.test(stripNoise(query)) ? 'DESCRIBE' : 'CONSTRUCT',
      triples: triples.slice(0, cap),
      total: triples.length,
    };
  } else if (/^\s*(CONSTRUCT|DESCRIBE)/im.test(stripNoise(query))) {
    body = {
      queryType: /^\s*DESCRIBE/im.test(stripNoise(query)) ? 'DESCRIBE' : 'CONSTRUCT',
      triples: [],
      total: 0,
    };
  } else {
    // Use the JSON serializer for projection order, then reshape into rows.
    const json = JSON.parse(
      ds.store.query(query, {
        ...queryOptions(ds, p),
        results_format: 'application/sparql-results+json',
      }),
    );
    const vars = json.head.vars;
    const rows = json.results.bindings.map((b) => vars.map((v) => b[v] ?? null));
    body = { queryType: 'SELECT', vars, rows: rows.slice(0, cap), total: rows.length };
  }
  const serializeMs = performance.now() - t1;
  const { total, ...rest } = body;
  const sent = rest.rows?.length ?? rest.triples?.length ?? 1;
  const parseMs = 0.05 + query.length / 20000;
  const planMs = 0.1 + extractPatterns(query).length * 0.04;
  send(
    res,
    200,
    {
      ...rest,
      meta: {
        totalRows: total,
        sentRows: sent,
        timing: {
          parseMs: +parseMs.toFixed(3),
          planMs: +planMs.toFixed(3),
          execMs: +execMs.toFixed(3),
          serializeMs: +serializeMs.toFixed(3),
          totalMs: +(parseMs + planMs + execMs + serializeMs).toFixed(3),
        },
        plan: plan(query, total, execMs, true),
        commit: readSeq,
        datasetId: ds.branchId ?? ds.id,
        readReceipt: readReceipt(ds, p, { seq: readSeq, truncated: sent < total }),
      },
    },
    'application/x-sparkles+json',
    { ...commitHeaders(ds, readSeq), ...atHeaders },
  );
}

/** A query's result in the form of `application/x-sparkles+json`, for the asks. */
function sparklesResult(ds, query, cap = Infinity) {
  const opts = queryOptions(ds, new URLSearchParams());
  const t0 = performance.now();
  const result = ds.store.query(query, opts);
  const execMs = performance.now() - t0;
  let body;
  if (typeof result === 'boolean') body = { queryType: 'ASK', boolean: result, total: 1 };
  else if (result.length && !(result[0] instanceof Map)) {
    const triples = result.map((q) => [
      termJson(q.subject),
      termJson(q.predicate),
      termJson(q.object),
    ]);
    body = { queryType: 'CONSTRUCT', triples: triples.slice(0, cap), total: triples.length };
  } else {
    const json = JSON.parse(
      ds.store.query(query, { ...opts, results_format: 'application/sparql-results+json' }),
    );
    const vars = json.head.vars;
    const rows = json.results.bindings.map((b) => vars.map((v) => b[v] ?? null));
    body = { queryType: 'SELECT', vars, rows: rows.slice(0, cap), total: rows.length };
  }
  const { total, ...rest } = body;
  return {
    ...rest,
    meta: {
      totalRows: total,
      sentRows: rest.rows?.length ?? rest.triples?.length ?? 1,
      timing: {
        parseMs: 0.1,
        planMs: 0.2,
        execMs: +execMs.toFixed(3),
        serializeMs: 0.1,
        totalMs: +(execMs + 0.4).toFixed(3),
      },
      plan: plan(query, total, execMs, true),
      commit: headCommit(ds).seq,
      datasetId: ds.branchId ?? ds.id,
    },
  };
}

/**
 * `POST /{ds}/shacl?shapes=guard` with `target` nodes in a form body: the guard's results
 * for those nodes (the validation overlay of U07 §11). Other forms are not mocked.
 */
function handleOverlayShacl(res, ds, p) {
  if (p.get('shapes') !== 'guard') return fail(res, 501, 'Only shapes=guard is mocked');
  if (!ds.guard) return fail(res, 404, `/${ds.name} has no write-time validation`);
  const form = new URLSearchParams(
    String(p.get('__ct') ?? '').startsWith('application/x-www-form-urlencoded')
      ? p.get('__body').toString('utf8')
      : '',
  );
  const at = resolveAt(ds, p.get('at'));
  if (at.error) return send(res, ...at.error);
  const store = at.store ?? ds.store;
  const targets = form.getAll('target').map((t) => t.replace(/^<|>$/g, ''));
  // no target validates every node
  const results =
    (targets.length
      ? overlayResults(ds, store, targets)
      : overlayResults(ds, store, allSubjects(store))) ?? [];
  send(res, 200, { conforms: !results.length, results }, 'application/json', {
    ...commitHeaders(ds),
    ...at.headers,
  });
}

const allSubjects = (store) =>
  store
    .query('SELECT DISTINCT ?x WHERE { ?x ?p ?o FILTER(isIRI(?x)) }')
    .map((r) => r.get('x').value);

/**
 * `GET /$/reason/{ds}/diff`: the consequences of two commits under the recorded profile,
 * derived again in copies. A selector is a commit number or `branch@commit`. The profile is
 * that of the branch the request is bound to, whatever branch the selectors name.
 */
function entailmentDiff(ds, p) {
  if (!ds.reasoning)
    return [
      400,
      { error: 'entailment analysis needs an explicit program or a recorded materialization' },
    ];
  const rules = ds.reasoning.profile === 'owl-rl' ? [...RDFS_RULES, ...OWL_RULES] : RDFS_RULES;
  const side = (key) => {
    const selector = p.get(key) ?? 'head';
    const i = selector.lastIndexOf('@');
    const branch = i < 0 ? null : selector.slice(0, i);
    const main = datasets.get(ds.name);
    const { ds: of, error } =
      branch == null ? { ds } : resolveBranch(main, branch === 'main' ? null : branch);
    if (error) return { error };
    const at = resolveAt(of, selector.slice(i + 1));
    if (at.error) return at;
    const store = new ox.Store();
    for (const q of (at.store ?? of.store).match()) if (!q.graph.equals(INFERRED)) store.add(q);
    for (let pass = 0; pass < 3; pass++) for (const r of rules) store.update(r);
    const triples = new Map(
      store
        .match(null, null, null, INFERRED)
        .map((q) => [`${q.subject} ${q.predicate} ${q.object}`, q]),
    );
    return { selector, commit: at.seq, triples };
  };
  const from = side('from');
  const to = side('to');
  if (from.error ?? to.error) return from.error ?? to.error;
  const only = (a, b) => [...a.triples].filter(([k]) => !b.triples.has(k)).map(([, q]) => q);
  const added = only(to, from);
  const removed = only(from, to);
  const row = (q) => [q.subject, q.predicate, q.object].map(termJson);
  return [
    200,
    {
      entailmentDiffFormat: 1,
      from: { selector: from.selector, commit: from.commit },
      to: { selector: to.selector, commit: to.commit },
      added: added.length,
      removed: removed.length,
      sample: { added: added.slice(0, 100).map(row), removed: removed.slice(0, 100).map(row) },
      byPredicate: {},
      byClass: {},
      newFindings: [],
      sampleTruncated: added.length > 100 || removed.length > 100,
      findingsComplete: true,
      warnings: [],
    },
  ];
}

/**
 * The refusal of an `If-Match` that names another commit than the head, or null. A tag
 * names a commit as `W/"<datasetId>:<seq>:<format>"`, in any serialization.
 */
function ifMatchFails(req, ds) {
  const tag = req.headers['if-match'];
  if (!tag || tag === '*') return null;
  const want = `${ds.branchId ?? ds.id}:${headCommit(ds).seq}:`;
  const ok = String(tag)
    .split(',')
    .some((t) => t.trim().replace(/^W\//, '').replace(/^"/, '').startsWith(want));
  return ok ? null : `If-Match: the dataset is at commit ${headCommit(ds).seq} now`;
}

const PREVIEW_UPDATE = 'application/vnd.sparkles.update-preview+json';
const APPLY_UPDATE = 'application/vnd.sparkles.update-apply+json';

function reviewedUpdate(req, res, ds, p, preview) {
  let body;
  try {
    body = JSON.parse(p.get('__body').toString('utf8'));
  } catch {
    return fail(res, 400, 'Invalid update envelope');
  }
  const text = preview ? body?.previewUpdate : body?.applyUpdate;
  if (
    req.method !== 'POST' ||
    typeof text !== 'string' ||
    !text.trim() ||
    Object.keys(body).some(
      (k) =>
        !(
          preview ? ['previewUpdate', 'graph', 'focus'] : ['applyUpdate', 'datasetId', 'graph']
        ).includes(k),
    ) ||
    ['query', 'update', 'at', 'dryRun'].some((key) => p.has(key))
  )
    return fail(res, 400, 'Invalid update envelope');
  p.set('update', text);
  if (preview) return handleDryRun(req, res, ds, p, true);
  const tag = req.headers['if-match'];
  if (
    typeof body.datasetId !== 'string' ||
    req.headers['if-none-match'] !== undefined ||
    !/^W\/"[0-9a-f-]{36}:(0|[1-9]\d*):ttl"$/.test(tag)
  )
    return fail(res, 400, 'Expected one branch condition');
  if (body.datasetId !== ds.id || ifMatchFails(req, ds))
    return fail(res, 412, 'The reviewed revision changed', { code: 'precondition-failed' });
  return handleUpdate(req, res, ds, p);
}

/** A dry run of an update (C15): the changes and the guard's summary, then rolled back. */
function handleDryRun(req, res, ds, p, reviewed = false) {
  const update = p.get('update');
  if (!update) return fail(res, 400, 'Missing update parameter');
  const precondition = ifMatchFails(req, ds);
  if (precondition)
    return send(
      res,
      412,
      {
        dryRun: true,
        dataset: ds.name,
        committed: false,
        wouldCommit: false,
        outcome: 'precondition-failed',
        head: headCommit(ds).seq,
        error: precondition,
        code: 'precondition-failed',
      },
      'application/json',
      { 'Sparkles-Dry-Run': 'true' },
    );
  const before = ds.store.match();
  const dump = ds.store.dump({ format: 'application/n-quads' });
  try {
    ds.store.update(update);
  } catch (e) {
    return send(res, 400, parseErr(e));
  }
  const candidate = new ox.Store(ds.store.match());
  for (const q of ds.store.match()) ds.store.delete(q);
  ds.store.load(dump, { format: 'application/n-quads' });
  sendPreview(
    res,
    ds,
    before,
    candidate,
    Number(p.get('changes') ?? 0),
    reviewed ? { 'Accept-Post': APPLY_UPDATE } : {},
  );
}

/** Answer a dry run that would take the quads `before` to the store `candidate`. */
function sendPreview(res, ds, before, candidate, limit, headers = {}) {
  const after = candidate.match();
  const key = (q) => String(q);
  const had = new Set(before.map(key));
  const has = new Set(after.map(key));
  const quad = (op) => (q) => ({
    op,
    subject: q.subject.toString(),
    predicate: q.predicate.toString(),
    object: q.object.toString(),
    graph: q.graph.termType === 'DefaultGraph' ? null : q.graph.toString(),
  });
  const removed = before.filter((q) => !has.has(key(q))).map(quad('-'));
  const added = after.filter((q) => !had.has(key(q))).map(quad('+'));
  const validation = overlaySummary(ds, candidate);
  const head = headCommit(ds).seq;
  const changes = [...removed, ...added];
  const wouldCommit = changes.length > 0;
  const rejected = !!validation && ds.guard?.mode === 'reject' && validation.blocking > 0;
  const body = {
    dryRun: true,
    dataset: ds.name,
    datasetId: ds.id,
    committed: false,
    wouldCommit,
    ...(rejected ? { error: 'The validation guard rejected this update' } : {}),
    outcome: rejected ? 'rejected' : wouldCommit ? 'commit' : 'no-change',
    head,
    commit: {
      seq: wouldCommit ? head + 1 : head,
      parent: wouldCommit ? head : headCommit(ds).parent,
      inserted: added.length,
      deleted: removed.length,
    },
    ...(limit
      ? {
          changes: {
            total: changes.length,
            limit,
            truncated: changes.length > limit,
            quads: changes.slice(0, limit),
          },
        }
      : {}),
    ...(validation ? { validation } : {}),
  };
  send(res, rejected ? 422 : 200, body, 'application/json', {
    ...commitHeaders(ds, head),
    'Sparkles-Dry-Run': 'true',
    'Sparkles-Dry-Run-Outcome': body.outcome,
    ...headers,
  });
}

/** The `Sparkles-Commit-Message` of a request, decoded from `utf-8''` percent-encoding. */
function commitMessageOf(req) {
  const raw = req.headers['sparkles-commit-message'];
  if (!raw) return undefined;
  return /^utf-8''/i.test(raw) ? decodeURIComponent(raw.slice(7)) : raw;
}

function handleUpdate(req, res, ds, p) {
  const update = p.get('update');
  if (!update) return fail(res, 400, 'Missing update parameter');
  const precondition = ifMatchFails(req, ds);
  if (precondition) return fail(res, 412, precondition, { code: 'precondition-failed' });
  const t0 = performance.now();
  const before = quadSet(ds);
  try {
    ds.store.update(update);
  } catch (e) {
    return send(res, 400, parseErr(e));
  }
  const receipt = commitWrite(ds, 'update', before, {
    message: commitMessageOf(req) || undefined,
  });
  ds.deltaInserts += receipt.committed ? receipt.commit.inserted : 0;
  ds.deltaDeletes += receipt.committed ? receipt.commit.deleted : 0;
  ds.cache = { entries: 0, bytes: 0, hits: ds.cache.hits, misses: ds.cache.misses };
  const headers = commitHeaders(ds, receipt.commit.seq);
  if (!wantsReceipt(req, p))
    return send(
      res,
      200,
      `<html><body><p>Update succeeded</p></body></html>`,
      'text/html',
      headers,
    );
  const ms = performance.now() - t0;
  send(
    res,
    200,
    {
      inserted: receipt.committed ? receipt.commit.inserted : 0,
      deleted: receipt.committed ? receipt.commit.deleted : 0,
      operations: 1,
      timing: {
        parseMs: 0.05,
        planMs: 0,
        execMs: +ms.toFixed(3),
        serializeMs: 0,
        totalMs: +ms.toFixed(3),
      },
      memPeakBytes: 0,
      ...receipt,
    },
    'application/x-sparkles+json',
    headers,
  );
}

// ---------------------------------------------------------------------------
// multipart upload

function parseMultipart(body, contentType) {
  const m = /boundary=(?:"([^"]+)"|([^;]+))/i.exec(contentType);
  if (!m) return [];
  const boundary = Buffer.from('--' + (m[1] ?? m[2]));
  const parts = [];
  let idx = body.indexOf(boundary);
  while (idx >= 0) {
    const next = body.indexOf(boundary, idx + boundary.length);
    if (next < 0) break;
    const chunk = body.subarray(idx + boundary.length + 2, next - 2);
    const sep = chunk.indexOf('\r\n\r\n');
    if (sep >= 0) {
      const headers = chunk.subarray(0, sep).toString('utf8');
      const name = /name="([^"]*)"/i.exec(headers)?.[1];
      const filename = /filename="([^"]*)"/i.exec(headers)?.[1];
      const type = /content-type:\s*([^\r\n]+)/i.exec(headers)?.[1];
      parts.push({ name, filename, type, data: chunk.subarray(sep + 4) });
    }
    idx = next;
  }
  return parts;
}

const EXT_FORMATS = {
  ttl: 'text/turtle',
  nt: 'application/n-triples',
  nq: 'application/n-quads',
  trig: 'application/trig',
  rdf: 'application/rdf+xml',
  owl: 'application/rdf+xml',
  xml: 'application/rdf+xml',
  n3: 'text/n3',
};

// CSV and TSV tables (spec C05): the default mapping makes `<base{key or row}>
// <base{column}> "cell"` triples. A CSVW mapping or CONSTRUCT template is accepted but not
// run: the mock maps the table with the default mapping, under a stand-in base when none is
// given. The real server's tests cover the mappings.
const TABLE = /\.(csv|tsv|tab)(\.(gz|zst|br|lz4))?$/i;

function splitRow(line, sep) {
  if (sep === '\t') return line.split('\t');
  const cells = [];
  let cur = '';
  let quoted = false;
  for (let i = 0; i < line.length; i++) {
    const c = line[i];
    if (quoted && c === '"' && line[i + 1] === '"') {
      cur += '"';
      i++;
    } else if (c === '"') quoted = !quoted;
    else if (c === ',' && !quoted) {
      cells.push(cur);
      cur = '';
    } else cur += c;
  }
  cells.push(cur);
  return cells;
}

function tableToNTriples(text, sep, base, key) {
  const lines = text.split(/\r?\n/).filter((l) => l.length);
  const header = splitRow(lines.shift() ?? '', sep);
  if (key && !header.includes(key)) throw new Error(`key column '${key}' is not in the header`);
  const iri = (s) => `<${base}${encodeURIComponent(s)}>`;
  const lit = (s) => JSON.stringify(s);
  const out = [];
  lines.forEach((line, i) => {
    const cells = splitRow(line, sep);
    const subject = key ? iri(cells[header.indexOf(key)]) : `<${base}row=${i + 2}>`;
    header.forEach((col, j) => {
      if (cells[j] !== undefined && cells[j] !== '')
        out.push(`${subject} ${iri(col)} ${lit(cells[j])} .`);
    });
  });
  return { nt: out.join('\n'), rows: lines.length, triples: out.length };
}

/** Ensure layered prefix state is initialized on `ds` before reading or mutating it. */
function ensurePrefixLayers(ds) {
  ds.prefixDefaults ??= { ...ds.prefixes };
  ds.prefixRuntime ??= {};
  ds.prefixRev ??= 1;
}

async function handleUpload(req, res, ds, url) {
  const body = await readBody(req);
  const precondition = ifMatchFails(req, ds);
  if (precondition) return fail(res, 412, precondition, { code: 'precondition-failed' });
  const parts = parseMultipart(body, req.headers['content-type'] ?? '');
  if (asksDryRun(req, url.searchParams)) {
    // the files load into a copy, which is the state the write would leave
    const copy = {
      ...ds,
      store: new ox.Store(ds.store.match()),
      prefixes: { ...ds.prefixes },
      ...(ds.prefixDefaults ? { prefixDefaults: { ...ds.prefixDefaults } } : {}),
      ...(ds.prefixRuntime ? { prefixRuntime: { ...ds.prefixRuntime } } : {}),
    };
    if (!loadParts(res, copy, url, parts)) return;
    const limit = Number(url.searchParams.get('changes') ?? 50);
    return sendPreview(res, ds, ds.store.match(), copy.store, limit);
  }
  const before = quadSet(ds);
  const tables = loadParts(res, ds, url, parts);
  if (!tables) return;
  const receipt = commitWrite(ds, 'upload', before, { bulk: true });
  const count = receipt.committed ? receipt.commit.inserted : 0;
  ds.deltaInserts += count;
  const out = { count, tripleCount: count, quadCount: count, ...(tables.length ? { tables } : {}) };
  const headers = commitHeaders(ds, receipt.commit.seq);
  if (wantsReceipt(req, url.searchParams))
    return send(res, 200, { ...out, ...receipt }, 'application/x-sparkles+json', headers);
  send(res, 200, out, 'application/json', headers);
}

/** Load the files of an upload and report its tables, or answer the refusal and give null. */
function loadParts(res, ds, url, parts) {
  const refuse = (...args) => {
    fail(res, ...args);
    return null;
  };
  const graph = parts
    .find((x) => x.name === 'graph' && !x.filename)
    ?.data.toString('utf8')
    .trim();
  const mapped = parts.some((x) => x.name === 'mapping' || x.name === 'template');
  const base = url.searchParams.get('base');
  const key = url.searchParams.get('key');
  const files = parts.filter((x) => x.filename && x.name !== 'mapping' && x.name !== 'template');
  const tableFiles = files.filter((x) => TABLE.test(x.filename));
  if (!tableFiles.length && mapped)
    return refuse(400, 'a mapping or template was given, but no file named .csv or .tsv');
  if (tableFiles.length && key && mapped)
    return refuse(400, 'key applies to the default mapping only, not with a mapping or template');
  if (tableFiles.length && !mapped && !base)
    return refuse(400, `${tableFiles[0].filename}: the default mapping needs a base IRI (base=)`);
  const tables = [];
  const learned = [];
  for (const part of files) {
    if (TABLE.test(part.filename)) {
      const sep = /\.csv/i.test(part.filename) ? ',' : '\t';
      let t;
      try {
        t = tableToNTriples(
          part.data.toString('utf8'),
          sep,
          base ?? 'http://example.org/table/',
          key,
        );
      } catch (e) {
        return refuse(400, `${part.filename}: ${e.message}`);
      }
      ds.store.load(t.nt, {
        format: 'application/n-triples',
        ...(graph ? { to_graph_name: ox.namedNode(graph) } : {}),
      });
      tables.push({ file: part.filename, rows: t.rows, triples: t.triples, warnings: [] });
      continue;
    }
    const ext = part.filename.split('.').pop()?.toLowerCase() ?? '';
    const format = EXT_FORMATS[ext] ?? part.type;
    if (!format) return refuse(400, `Unknown RDF format for ${part.filename}`);
    const text = part.data.toString('utf8');
    try {
      ds.store.load(text, { format, ...(graph ? { to_graph_name: ox.namedNode(graph) } : {}) });
    } catch (e) {
      send(res, 400, { ...parseErr(e), error: `Failed to parse ${part.filename}` });
      return null;
    }
    for (const [, pfx, iri] of text.matchAll(/@prefix\s+([\w.-]*):\s*<([^>]+)>/gi)) {
      learned.push([pfx, iri]);
    }
  }
  if (learned.length) {
    ensurePrefixLayers(ds);
    let mutated = false;
    for (const [pfx, iri] of learned) {
      if (!Object.hasOwn(ds.prefixRuntime, pfx)) {
        ds.prefixRuntime[pfx] = iri;
        ds.prefixes[pfx] = iri;
        mutated = true;
      }
    }
    if (mutated) ds.prefixRev++;
  }
  return tables;
}

/**
 * Whether a write asks for a dry run, in the header or in any `dryRun` parameter. A value the
 * server would refuse counts too, so that it never becomes a real write.
 */
function asksDryRun(req, search) {
  const flags = search.getAll('dryRun');
  const header = req.headers['sparkles-dry-run'];
  if (header !== undefined) flags.push(header);
  return flags.some((v) => !['false', '0'].includes(v.trim().toLowerCase()));
}

/** `PUT /{ds}/data` without a graph: every graph is replaced in one commit. */
function handleReplace(req, res, ds, p, media) {
  const precondition = ifMatchFails(req, ds);
  if (precondition) return fail(res, 412, precondition, { code: 'precondition-failed' });
  const next = new ox.Store();
  try {
    next.load(p.get('__body').toString('utf8'), { format: media });
  } catch (e) {
    return send(res, 400, parseErr(e));
  }
  const before = quadSet(ds);
  for (const q of ds.store.match()) ds.store.delete(q);
  for (const q of next.match()) ds.store.add(q);
  const receipt = commitWrite(ds, 'gsp-put', before);
  const out = { count: next.size, tripleCount: next.size, quadCount: next.size };
  const headers = commitHeaders(ds, receipt.commit.seq);
  if (wantsReceipt(req, new URL(req.url, 'http://mock').searchParams))
    return send(res, 200, { ...out, ...receipt }, 'application/x-sparkles+json', headers);
  send(res, 200, out, 'application/json', headers);
}

// ---------------------------------------------------------------------------
// tasks

function startTask(kind, ds, work, durationMs = 2500) {
  const task = {
    id: String(taskSeq++),
    kind,
    dataset: ds.name,
    state: 'running',
    startedAt: new Date().toISOString(),
    progress: 0,
  };
  tasks.unshift(task);
  const steps = 10;
  let i = 0;
  const timer = setInterval(() => {
    i++;
    task.progress = i / steps;
    if (i >= steps) {
      clearInterval(timer);
      try {
        task.message = work() ?? 'ok';
        task.state = 'done';
      } catch (e) {
        task.state = 'failed';
        task.message = String(e?.message ?? e);
      }
      task.finishedAt = new Date().toISOString();
      delete task.progress;
    }
  }, durationMs / steps);
  return task;
}

const RDFS_RULES = [
  // rdfs9 — subclass membership (transitive via property path)
  `INSERT { GRAPH <urn:x-sparkles:inferred> { ?x a ?super } } WHERE { ?x a ?c . ?c <http://www.w3.org/2000/01/rdf-schema#subClassOf>+ ?super . FILTER NOT EXISTS { ?x a ?super } }`,
  // rdfs2 / rdfs3 — domain and range
  `INSERT { GRAPH <urn:x-sparkles:inferred> { ?x a ?c } } WHERE { ?p <http://www.w3.org/2000/01/rdf-schema#domain> ?c . ?x ?p ?y . FILTER NOT EXISTS { ?x a ?c } }`,
  `INSERT { GRAPH <urn:x-sparkles:inferred> { ?y a ?c } } WHERE { ?p <http://www.w3.org/2000/01/rdf-schema#range> ?c . ?x ?p ?y . FILTER(isIRI(?y)) FILTER NOT EXISTS { ?y a ?c } }`,
];
const OWL_RULES = [
  `INSERT { GRAPH <urn:x-sparkles:inferred> { ?y ?p ?x } } WHERE { ?p a <http://www.w3.org/2002/07/owl#SymmetricProperty> . ?x ?p ?y . FILTER NOT EXISTS { ?y ?p ?x } }`,
  `INSERT { GRAPH <urn:x-sparkles:inferred> { ?y ?q ?x } } WHERE { ?p <http://www.w3.org/2002/07/owl#inverseOf> ?q . ?x ?p ?y . FILTER NOT EXISTS { ?y ?q ?x } }`,
];

function inferredCount(ds) {
  return ds.store.match(null, null, null, INFERRED).length;
}

// ---------------------------------------------------------------------------
// stats

function stats(ds) {
  const q = (s) => ds.store.query(s, { use_default_graph_as_union: true });
  const num = (t) => Number(t?.value ?? 0);
  const graphs = [
    { name: null, quads: ds.store.match(null, null, null, ox.defaultGraph()).length },
  ];
  for (const b of ds.store.query(
    'SELECT ?g (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s ?p ?o } } GROUP BY ?g ORDER BY DESC(?n)',
  )) {
    graphs.push({ name: b.get('g').value, quads: num(b.get('n')) });
  }
  const predicates = q(
    'SELECT ?p (COUNT(*) AS ?n) (COUNT(DISTINCT ?s) AS ?ds) (COUNT(DISTINCT ?o) AS ?do) WHERE { ?s ?p ?o } GROUP BY ?p ORDER BY DESC(?n) LIMIT 100',
  ).map((b) => ({
    iri: b.get('p').value,
    count: num(b.get('n')),
    distinctSubjects: num(b.get('ds')),
    distinctObjects: num(b.get('do')),
  }));
  const classes = q(
    'SELECT ?c (COUNT(DISTINCT ?s) AS ?n) WHERE { ?s a ?c FILTER(isIRI(?c)) } GROUP BY ?c ORDER BY DESC(?n) LIMIT 100',
  ).map((b) => ({ iri: b.get('c').value, instances: num(b.get('n')) }));
  const terms = num(
    q(
      'SELECT (COUNT(DISTINCT ?t) AS ?n) WHERE { { ?t ?p ?o } UNION { ?s ?t ?o } UNION { ?s ?p ?t } }',
    )[0]?.get('n'),
  );
  return {
    name: ds.name,
    quads: ds.store.size,
    baseQuads: ds.baseQuads,
    deltaInserts: ds.deltaInserts,
    deltaDeletes: ds.deltaDeletes,
    terms,
    graphs,
    predicates,
    classes,
    diskBytes: ds.type === 'mem' ? 0 : ds.store.size * 38 + terms * 21 + 65536,
    cache: ds.cache,
    resultCache: { enabled: true, ...ds.cache },
  };
}

// ---------------------------------------------------------------------------
// schema discovery (/$/schema/{ds}[/classes|/predicates]), computed in JS over the quads

const NS = {
  rdf: 'http://www.w3.org/1999/02/22-rdf-syntax-ns#',
  rdfs: 'http://www.w3.org/2000/01/rdf-schema#',
  owl: 'http://www.w3.org/2002/07/owl#',
  xsd: 'http://www.w3.org/2001/XMLSchema#',
  sh: 'http://www.w3.org/ns/shacl#',
};
const CLASS_TYPES = ['rdfs:Class', 'owl:Class', 'rdfs:Datatype'].map(expand);
const PROPERTY_TYPES = [
  'rdf:Property',
  'owl:ObjectProperty',
  'owl:DatatypeProperty',
  'owl:AnnotationProperty',
  'owl:FunctionalProperty',
  'owl:InverseFunctionalProperty',
  'owl:TransitiveProperty',
  'owl:SymmetricProperty',
].map(expand);

function expand(pn) {
  const [p, l] = pn.split(':');
  return NS[p] + l;
}

const builtin = (iri) => Object.values(NS).some((ns) => iri.startsWith(ns));

/**
 * `/$/schema/{ds}/profiles`: for each class asked for, its instance count and the predicates
 * its instances use, over the default graph of `ds` (a store at a past commit for `at=`).
 * Literal values are counted by datatype, and the predicates that point at instances are
 * listed as `incoming`. The other kinds of value are left out.
 */
function classProfiles(ds, p) {
  const all = ds.store
    .match(null, null, null, null)
    .filter((q) => q.graph.termType === 'DefaultGraph');
  const typed = new Map();
  for (const q of all) {
    if (q.predicate.value !== RDF_TYPE_IRI || q.object.termType !== 'NamedNode') continue;
    const set = typed.get(q.object.value) ?? new Set();
    set.add(String(q.subject));
    typed.set(q.object.value, set);
  }
  const wanted = p.getAll('class');
  const profile = (iri) => {
    const members = typed.get(iri) ?? new Set();
    const used = new Map();
    // the datatypes of the literal values per predicate, and the predicates pointing in
    const literals = new Map();
    const incoming = new Map();
    for (const q of all) {
      if (q.predicate.value !== RDF_TYPE_IRI && members.has(String(q.object))) {
        const e = incoming.get(q.predicate.value) ?? { triples: 0, subjects: new Set() };
        e.triples++;
        e.subjects.add(String(q.object));
        incoming.set(q.predicate.value, e);
      }
      if (q.predicate.value === RDF_TYPE_IRI || !members.has(String(q.subject))) continue;
      const e = used.get(q.predicate.value) ?? new Map();
      e.set(String(q.subject), (e.get(String(q.subject)) ?? 0) + 1);
      used.set(q.predicate.value, e);
      if (q.object.termType === 'Literal') {
        const l = literals.get(q.predicate.value) ?? new Map();
        const dt = q.object.datatype.value;
        l.set(dt, (l.get(dt) ?? 0) + 1);
        literals.set(q.predicate.value, l);
      }
    }
    return {
      class: iri,
      builtin: false,
      instances: members.size,
      properties: [...used].map(([predicate, per]) => ({
        predicate,
        instances: per.size,
        triples: [...per.values()].reduce((a, b) => a + b, 0),
        minPerInstance: Math.min(...per.values()),
        maxPerInstance: Math.max(...per.values()),
        objects: literals.has(predicate)
          ? {
              literals: [...literals.get(predicate)].map(([datatype, triples]) => ({
                datatype,
                triples,
              })),
            }
          : {},
        objectClasses: [],
      })),
      incoming: [...incoming].map(([predicate, e]) => ({
        predicate,
        triples: e.triples,
        instances: e.subjects.size,
      })),
    };
  };
  return {
    profileFormat: 1,
    snapshot: { commit: headCommit(ds)?.seq ?? 0 },
    selection: { graph: p.get('graph') || 'default', reasoning: false },
    classes: (wanted.length ? wanted : [...typed.keys()]).map(profile),
  };
}

/** The schema report of a dataset (all items; the router paginates). */
function schemaReport(ds, p) {
  const graph = p.get('graph') || 'default';
  const reasoning = p.has('reasoning') ? p.get('reasoning') === 'true' : !!ds.reasoning;
  const declaredAll = p.get('declared') === 'all';
  const accepts = (q, withInferred) => {
    const g = q.graph;
    const inferred = g.termType === 'NamedNode' && g.value === INFERRED.value;
    if (graph === 'default') return g.termType === 'DefaultGraph' || (inferred && withInferred);
    if (graph === 'union') return !inferred || withInferred;
    return g.termType === 'NamedNode' && g.value === graph;
  };
  const all = ds.store.match(null, null, null, null);
  if (!['default', 'union'].includes(graph) && !all.some((q) => accepts(q, true)))
    return { status: 404, error: `no such graph: <${graph}>` };
  /** Distinct triples of the selection. */
  const triples = (withInferred) => {
    const seen = new Map();
    for (const q of all) {
      if (!accepts(q, withInferred)) continue;
      const k = `${q.subject} ${q.predicate} ${q.object}`;
      if (!seen.has(k)) seen.set(k, q);
    }
    return [...seen.values()];
  };
  const obs = triples(reasoning);
  const decl = triples(declaredAll);
  const lit = (t) => ({ value: t.value, ...(t.language ? { lang: t.language } : {}) });

  // observed
  const preds = new Map();
  const instances = new Map();
  const anonTypes = new Set();
  for (const q of obs) {
    const p = q.predicate.value;
    let e = preds.get(p);
    if (!e) preds.set(p, (e = { subjects: new Map(), objects: new Map(), triples: 0 }));
    e.triples++;
    const s = String(q.subject);
    e.subjects.set(s, (e.subjects.get(s) ?? 0) + 1);
    const o = String(q.object);
    const ob = e.objects.get(o) ?? { term: q.object, n: 0 };
    ob.n++;
    e.objects.set(o, ob);
    if (p === RDF_TYPE_IRI) {
      if (q.object.termType === 'NamedNode') {
        const set = instances.get(q.object.value) ?? new Set();
        set.add(s);
        instances.set(q.object.value, set);
      } else if (q.object.termType === 'BlankNode') anonTypes.add(o);
    }
  }

  // declared
  const classes = new Map();
  const props = new Map();
  const cls = (iri) => {
    let c = classes.get(iri);
    if (!c)
      classes.set(
        iri,
        (c = { types: [], superClasses: [], equivalentClasses: [], disjointWith: [] }),
      );
    return c;
  };
  const prop = (iri) => {
    let e = props.get(iri);
    if (!e)
      props.set(
        iri,
        (e = { types: [], domains: [], ranges: [], superProperties: [], inverseOf: [] }),
      );
    return e;
  };
  const add = (arr, v) => arr.includes(v) || arr.push(v);
  const bySubject = new Map();
  const anonExprs = new Set();
  for (const q of decl) {
    const s = q.subject.value;
    const p = q.predicate.value;
    const o = q.object;
    if (q.subject.termType === 'NamedNode') {
      const list = bySubject.get(s) ?? [];
      list.push(q);
      bySubject.set(s, list);
    }
    if (q.subject.termType !== 'NamedNode') continue;
    const oIri = o.termType === 'NamedNode';
    if (
      o.termType === 'BlankNode' &&
      /#(subClassOf|equivalentClass|disjointWith|domain|range)$/.test(p)
    )
      anonExprs.add(String(o));
    if (p === RDF_TYPE_IRI && oIri && CLASS_TYPES.includes(o.value)) add(cls(s).types, o.value);
    if (p === RDF_TYPE_IRI && oIri && PROPERTY_TYPES.includes(o.value)) add(prop(s).types, o.value);
    const classRel = {
      [NS.rdfs + 'subClassOf']: 'superClasses',
      [NS.owl + 'equivalentClass']: 'equivalentClasses',
      [NS.owl + 'disjointWith']: 'disjointWith',
    }[p];
    if (classRel) {
      const c = cls(s);
      if (oIri) {
        cls(o.value);
        if (!(classRel === 'superClasses' && o.value === s)) add(c[classRel], o.value);
      }
    }
    const propRel = {
      [NS.rdfs + 'domain']: 'domains',
      [NS.rdfs + 'range']: 'ranges',
      [NS.rdfs + 'subPropertyOf']: 'superProperties',
      [NS.owl + 'inverseOf']: 'inverseOf',
    }[p];
    if (propRel) {
      const e = prop(s);
      if (oIri) {
        if (propRel === 'superProperties' || propRel === 'inverseOf') prop(o.value);
        add(e[propRel], o.value);
      }
    }
  }
  for (const c of instances.keys()) cls(c);
  for (const p of preds.keys()) prop(p);
  const literals = (iri, p) =>
    (bySubject.get(iri) ?? [])
      .filter((q) => q.predicate.value === p && q.object.termType === 'Literal')
      .map((q) => lit(q.object));

  const classItems = [...classes.entries()]
    .map(([iri, d]) => ({
      iri,
      builtin: builtin(iri),
      observed: { instances: instances.get(iri)?.size ?? 0 },
      declared: {
        ...d,
        labels: literals(iri, NS.rdfs + 'label'),
        comments: literals(iri, NS.rdfs + 'comment'),
      },
    }))
    .sort((a, b) => (a.iri < b.iri ? -1 : 1));
  const predItems = [...props.entries()]
    .map(([iri, d]) => {
      const e = preds.get(iri);
      const perSubject = e ? [...e.subjects.values()] : [];
      const objects = { literals: [] };
      const groups = new Map();
      for (const { term, n } of e?.objects.values() ?? []) {
        const kind = { NamedNode: 'iri', BlankNode: 'blank', Quad: 'tripleTerm' }[term.termType];
        if (kind) {
          objects[kind] ??= { triples: 0, distinct: 0 };
          objects[kind].triples += n;
          objects[kind].distinct++;
          continue;
        }
        const dt = term.language ? NS.rdf + 'langString' : term.datatype.value;
        const g = groups.get(dt) ?? { datatype: dt, triples: 0, distinct: 0 };
        g.triples += n;
        g.distinct++;
        if (term.language) {
          g.languages ??= [];
          const l = g.languages.find((x) => x.lang === term.language);
          if (l) l.triples += n;
          else g.languages.push({ lang: term.language, triples: n });
        }
        groups.set(dt, g);
      }
      objects.literals = [...groups.values()].sort((a, b) => (a.datatype < b.datatype ? -1 : 1));
      return {
        iri,
        builtin: builtin(iri),
        observed: {
          triples: e?.triples ?? 0,
          distinctSubjects: perSubject.length,
          distinctObjects: e?.objects.size ?? 0,
          maxPerSubject: Math.max(0, ...perSubject),
          subjectsWithMultiple: perSubject.filter((n) => n >= 2).length,
          objects,
        },
        declared: {
          ...d,
          labels: literals(iri, NS.rdfs + 'label'),
          comments: literals(iri, NS.rdfs + 'comment'),
        },
      };
    })
    .sort((a, b) => (a.iri < b.iri ? -1 : 1));

  // hierarchy: components of mutually reachable classes (small data: plain DFS)
  const supers = (c) => classes.get(c)?.superClasses.filter((s) => classes.has(s)) ?? [];
  const reach = new Map();
  for (const c of classes.keys()) {
    const seen = new Set();
    const stack = [...supers(c)];
    while (stack.length) {
      const x = stack.pop();
      if (seen.has(x)) continue;
      seen.add(x);
      stack.push(...supers(x));
    }
    reach.set(c, seen);
  }
  const comp = (c) =>
    [...classes.keys()]
      .filter((x) => x === c || (reach.get(c).has(x) && reach.get(x).has(c)))
      .sort();
  const subCount = (c) =>
    classItems.filter((x) => x.declared.superClasses.includes(c) && x.iri !== c).length;
  const cycles = [];
  const roots = [];
  for (const c of classes.keys()) {
    const members = comp(c);
    if (members[0] !== c) continue;
    if (members.length > 1) cycles.push(members);
    if (members.every((m) => supers(m).every((s) => members.includes(s)))) roots.push(c);
  }
  roots.sort((a, b) => subCount(b) - subCount(a) || (a < b ? -1 : 1));
  cycles.sort((a, b) => (a[0] < b[0] ? -1 : 1));

  const ontologies = decl
    .filter(
      (q) =>
        q.predicate.value === RDF_TYPE_IRI &&
        q.object.value === NS.owl + 'Ontology' &&
        q.subject.termType === 'NamedNode',
    )
    .map((q) => q.subject.value);
  return {
    report: {
      schemaFormat: 1,
      dataset: ds.name,
      snapshot: {
        version: ds.baseQuads + ds.deltaInserts + ds.deltaDeletes,
        generation: 'mock',
        computedAt: new Date().toISOString(),
      },
      selection: {
        graph,
        declaredGraph: graph,
        reasoning,
        declared: declaredAll ? 'all' : 'asserted',
      },
      totals: {
        triples: obs.length,
        classes: classItems.length,
        predicates: predItems.length,
        anonymousTypeTargets: anonTypes.size,
        anonymousClassExpressions: anonExprs.size,
      },
      ontology: [...new Set(ontologies)].sort().map((iri) => ({
        iri,
        labels: literals(iri, NS.rdfs + 'label'),
        versionInfo: literals(iri, NS.owl + 'versionInfo'),
        comments: literals(iri, NS.rdfs + 'comment'),
      })),
      hierarchy: { roots, cycles },
      classes: classItems,
      predicates: predItems,
    },
  };
}
const RDF_TYPE_IRI = NS.rdf + 'type';

/** A page of an IRI-sorted list after the cursor (base64url JSON `{ a: lastIri }`). */
/** Stored queries per dataset name (`/$/queries`). */
const storedQueries = {};

/** A drafted-shapes answer (`/$/schema/{ds}/shapes`): one empty shape per class. */
function draftShapes(name, report, p) {
  const classes = report.classes.filter((c) => !c.builtin && c.observed.instances > 0);
  const local = (iri) => iri.replace(/^.*[#/:]/, '').replace(/[^A-Za-z0-9_-]/g, '_');
  const base = `urn:x-sparkles:shape:${name}:`;
  const shapes = classes.map((c) => ({
    shape: `${base}${local(c.iri)}Shape`,
    class: c.iri,
    instances: c.observed.instances,
    closed: p.get('closed') === 'true',
    properties: [],
  }));
  return {
    draftFormat: 1,
    dataset: name,
    snapshot: report.snapshot,
    selection: { graph: p.get('graph') ?? 'default', reasoning: false },
    options: {
      support: Number(p.get('support') ?? 1),
      minInstances: 1,
      maxIn: 10,
      maxCount: 1,
      closed: p.get('closed') === 'true',
      base,
      classes: [],
    },
    totals: {
      shapes: shapes.length,
      propertyShapes: 0,
      constraints: 0,
      rejected: 0,
      skippedClasses: 0,
    },
    shapes,
    shacl:
      '@prefix sh: <http://www.w3.org/ns/shacl#> .\n' +
      shapes
        .map((s) => `\n<${s.shape}>\n    a sh:NodeShape ;\n    sh:targetClass <${s.class}> .`)
        .join('\n'),
    shaclc: shapes.map((s) => `shape <${s.shape}> -> <${s.class}> {\n}`).join('\n'),
    shex: shapes.map((s) => `<${s.shape}> {\n}`).join('\n'),
    shapeMap: shapes
      .map(
        (s) =>
          `{FOCUS <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <${s.class}>}@<${s.shape}>`,
      )
      .join(',\n'),
  };
}

function schemaPage(items, limit, cursor) {
  let after = null;
  if (cursor) after = JSON.parse(Buffer.from(cursor, 'base64url').toString('utf8')).a;
  const start = after == null ? 0 : items.findIndex((x) => x.iri > after);
  const from = start < 0 ? items.length : start;
  const page = items.slice(from, from + limit);
  const more = from + page.length < items.length;
  return {
    items: page,
    total: items.length,
    next: more
      ? Buffer.from(JSON.stringify({ a: page[page.length - 1].iri })).toString('base64url')
      : null,
  };
}

// ---------------------------------------------------------------------------
// router

/** Requests whose client went away before the answer was written (`GET /$/mock/aborted`). */
const abortedRequests = [];

const server = http.createServer(async (req, res) => {
  if (LATENCY) await new Promise((r) => setTimeout(r, LATENCY));
  const url = new URL(req.url ?? '/', 'http://localhost');
  // test hooks: `mockDelay=MS` holds the answer, and the aborted requests are listed
  res.on('close', () => {
    if (!res.writableFinished) abortedRequests.push(`${req.method} ${req.url}`);
  });
  if (url.pathname === '/$/mock/aborted') {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    return res.end(JSON.stringify(abortedRequests));
  }
  const hold = Number(url.searchParams.get('mockDelay'));
  if (hold > 0) {
    await new Promise((r) => setTimeout(r, Math.min(hold, 10_000)));
    if (res.destroyed) return;
  }
  let path = decodeURIComponent(url.pathname);
  let seg = path.split('/').filter(Boolean);
  const incoming = String(req.headers['x-request-id'] ?? '');
  res.requestId = /^[A-Za-z0-9._:-]{1,128}$/.test(incoming) ? incoming : nextRequestId();
  const counted = req.method === 'OPTIONS' ? null : classify(seg, req.method, url);
  const t0 = performance.now();
  if (counted) active[counted.op]++;
  const log = () => {
    console.log(
      `${new Date().toISOString().slice(11, 19)} ${req.method} ${req.url?.slice(0, 120)} → ${res.statusCode}`,
    );
    if (counted) {
      active[counted.op]--;
      record(counted, res.statusCode, (performance.now() - t0) / 1000);
    }
  };
  res.on('finish', log);
  try {
    // the branch the request chose (mock/branches.mjs): `datasets` below answers the
    // dataset's name with that branch
    const chosen = chooseBranch(path, seg, url, req.method);
    if (chosen.error) return send(res, ...chosen.error);
    ({ path, seg } = chosen);
    let datasets = allDatasets;
    if (chosen.name) {
      const dsName = seg[0] === 'api' && seg[1] === 'v1' && seg[2] === 'datasets' ? seg[3] : seg[0];
      const r = resolveBranch(allDatasets.get(dsName ?? ''), chosen.name);
      if (r.error) return send(res, ...r.error);
      if (r.ds) {
        res.setHeader('Sparkles-Branch', chosen.name);
        res.setHeader('Sparkles-Branch-Id', r.ds.branchId);
        datasets = new Proxy(allDatasets, {
          get(target, prop) {
            if (prop === 'get') return (n) => (n === dsName ? r.ds : target.get(n));
            const v = Reflect.get(target, prop, target);
            return typeof v === 'function' ? v.bind(target) : v;
          },
        });
      }
    }
    // the review inbox, branch review and ingest settings (mock/review.mjs)
    if (await handleReview(req, res, seg, { datasets, send, fail, readBody, createBranch })) return;
    // questions, checks and agent memory (mock/memory.mjs)
    if (await handleAsk(req, res, url, seg, { datasets, send, fail, readBody })) return;
    if (await handleExplain(req, res, url, seg, { datasets, send, fail, readBody })) return;
    // why an inferred triple holds (mock/reason.mjs)
    if (
      await handleReason(req, res, seg, {
        datasets,
        send,
        fail,
        readBody,
        headSeq: (d) => headCommit(d).seq,
      })
    )
      return;
    // the model configuration, its keys and its runtime changes (mock/models.mjs)
    if (handleModels(req, res, seg, { send, fail })) return;
    // the offline switch and the source registries (mock/network.mjs)
    if (handleNetwork(req, res, seg, { send, fail })) return;
    // outbound notifications: the kind, the status and test sends (mock/notifications.mjs)
    if (handleNotifications(req, res, seg, { send, fail })) return;
    // watches on entities and their matched commits (mock/watches.mjs)
    if (
      await handleWatches(req, res, url, seg, {
        send,
        fail,
        readBody,
        datasets,
        headSeq: (d) => headCommit(d).seq,
      })
    )
      return;
    // stored mappings and their runs (mock/mappings.mjs)
    if (
      await handleMappings(req, res, url, seg, {
        ox,
        datasets,
        send,
        fail,
        readBody,
        isAdmin,
        parseMultipart,
        asksDryRun,
        ifMatchFails,
        quadSet,
        headCommit,
        commitHeaders,
        commitWrite,
      })
    )
      return;
    // GraphQL documents, schemas and configurations (mock/graphql.mjs)
    if (
      await handleGraphql(req, res, url, seg, {
        datasets,
        send,
        fail,
        readBody,
        headCommit,
        commitWrite,
        commitHeaders,
      })
    )
      return;
    // the facets of a set (mock/facets.mjs)
    if (await handleFacets(req, res, seg, { datasets, send, fail, readBody })) return;
    // GraphRAG community reports (mock/graphrag.mjs)
    if (await handleGraphrag(req, res, url, seg, { datasets, send, fail, readBody })) return;
    // graph algorithms and their view-only runs (mock/algo.mjs)
    if (
      await handleAlgo(req, res, url, seg, {
        datasets,
        send,
        fail,
        readBody,
        tasks,
        nextTaskId: () => String(taskSeq++),
        headSeq: (d) => headCommit(d).seq,
        queryOptions: (d) => queryOptions(d, new URLSearchParams()),
      })
    )
      return;
    // asking the server, the assistant settings and the history (mock/assistant.mjs)
    if (
      await handleAssistant(req, res, url, seg, {
        datasets,
        send,
        fail,
        readBody,
        sparklesResult,
      })
    )
      return;
    // the built-in SKOS shapes (mock/skos.mjs)
    if (handleSkos(req, res, seg, { send })) return;
    // the ontology editor's import map and import actions (mock/imports.mjs)
    if (
      await handleImports(req, res, url, seg, {
        datasets,
        send,
        fail,
        readBody,
        quadSet,
        commitWrite,
      })
    )
      return;
    // the ontology editor's routes and the change feed (mock/ontology.mjs)
    if (
      await handleOntology(req, res, url, seg, {
        datasets,
        send,
        fail,
        readBody,
        headCommit,
        quadSet,
        commitWrite,
        allCommits,
      })
    )
      return;
    // editing forms generated from shapes (mock/forms.mjs)
    if (
      await handleForms(req, res, url, seg, {
        datasets,
        send,
        fail,
        readBody,
        headCommit,
        quadSet,
        commitWrite,
        createBranch,
        mainOf: (n) => allDatasets.get(n),
      })
    )
      return;
    // replication, the compaction status and the segment tier (mock/replication.mjs)
    if (await handleReplication(req, res, url, seg, { datasets, send, fail, readBody })) return;
    // branches and merges (mock/branches.mjs)
    if (
      await handleBranches(req, res, url, seg, {
        datasets,
        send,
        fail,
        readBody,
        addCommit,
      })
    )
      return;
    if (handleDiff(req, res, url, seg, { datasets, send, fail })) return;
    if (handleHistoryChanges(req, res, url, seg, { datasets, send, fail })) return;
    if (await handleSparqlDiff(req, res, url, seg, { datasets, send, fail, readBody, termJson }))
      return;
    if (await handleSnapshots(req, res, url, seg, { datasets, send, fail, readBody })) return;
    if (req.method === 'OPTIONS') {
      res.writeHead(204, {
        'Access-Control-Allow-Origin': '*',
        'Access-Control-Allow-Headers': '*',
        'Access-Control-Allow-Methods': '*',
      });
      return res.end();
    }
    // the spatial index, the map box query and geometry conversion (mock/geo.mjs)
    if (
      await handleGeo(req, res, url, seg, {
        datasets,
        tasks,
        nextTaskId: () => String(taskSeq++),
        makeDataset,
        addCommit,
        headCommit,
        send,
        readBody,
      })
    )
      return;
    // the DESCRIBE setting of a dataset (mock/describe.mjs)
    if (await handleDescribe(req, res, url, seg, { datasets, send, readBody })) return;
    // projections of vector indexes and their tasks (mock/projection.mjs)
    if (
      await handleProjection(req, res, url, seg, {
        datasets,
        tasks,
        nextTaskId: () => String(taskSeq++),
        send,
        readBody,
      })
    )
      return;
    // vector indexes (mock/vector.mjs)
    if (
      await handleVector(req, res, url, seg, {
        datasets,
        tasks,
        nextTaskId: () => String(taskSeq++),
        send,
        readBody,
      })
    )
      return;
    // backup repositories, backups, policies and task cancellation (mock/backups.mjs)
    if (
      seg[0] === 'api' &&
      seg[1] === 'v1' &&
      (await handleBackups(req, res, url, seg, {
        datasets,
        tasks,
        nextTaskId: () => String(taskSeq++),
        makeDataset,
        addCommit,
        headCommit,
        send,
        readBody,
      }))
    )
      return;
    if (seg[0] === 'api' && seg[1] === 'v1') {
      const section = seg[2];
      if (section === 'auth') {
        if (seg[3] === 'me') {
          const identity = whoamiFor(req, [...datasets.keys()]) ?? {
            authEnabled: false,
            principal: { kind: 'local' },
            method: 'none',
            server: ['server-admin'],
            datasets: Object.fromEntries([...datasets.keys()].map((n) => [n, 'admin'])),
            canMintTokens: false,
            logout: false,
          };
          return send(res, 200, { ...identity, branch: chosen.name ?? 'main' });
        }
        if (seg[3] === 'config') return send(res, 200, { enabled: false });
        return fail(res, 404, 'not found');
      }
      if (section === 'tools') {
        if (seg[3] === 'format') {
          if (req.method !== 'POST') return fail(res, 405, 'method not allowed');
          let body;
          try {
            body = JSON.parse((await readBody(req)).toString('utf8'));
          } catch {
            return fail(res, 400, 'invalid JSON', { code: 'bad-request' });
          }
          if (typeof body?.text !== 'string')
            return fail(res, 400, 'expected `text`', { code: 'bad-request' });
          const out = mockFormat(body.text, body.cursorOffset);
          if (out.error) {
            return fail(res, 400, out.error.message, {
              code: 'syntax',
              line: out.error.line,
              column: out.error.column,
              language: 'sparql',
            });
          }
          return send(res, 200, {
            text: out.text,
            changed: out.text !== body.text,
            language: body.language ?? 'sparql',
            cursorOffset: out.cursor,
            warnings: [],
          });
        }
        if (seg[3] === 'lint') {
          if (req.method !== 'POST') return fail(res, 405, 'method not allowed');
          let body;
          try {
            body = JSON.parse((await readBody(req)).toString('utf8'));
          } catch {
            return fail(res, 400, 'invalid JSON', { code: 'bad-request' });
          }
          if (typeof body?.text !== 'string')
            return fail(res, 400, 'expected `text`', { code: 'bad-request' });
          const found = mockLint(body.text);
          if (!body.fix) return send(res, 200, { language: 'sparql', diagnostics: found });
          let text = body.text;
          for (const d of [...found].reverse())
            for (const e of d.fix.edits) text = text.slice(0, e.from) + e.insert + text.slice(e.to);
          return send(res, 200, {
            language: 'sparql',
            text,
            applied: found.length,
            diagnostics: mockLint(text),
          });
        }
        return fail(res, 404, `Unknown tool endpoint ${path}`);
      }
      if (section === 'server') {
        const sub = seg[3];
        if (!sub)
          return send(res, 200, {
            version: VERSION,
            startedAt: startedAt.toISOString(),
            uptimeSeconds: Math.round((Date.now() - startedAt.getTime()) / 1000),
            readOnly: false,
            locked: [],
            datasets: [...datasets.values()].map(info),
            limits: LIMITS,
            // the mock accepts changes of these kinds, and the UI edits them only when the
            // server says so
            capabilities: {
              config: {
                serverSettings: Object.fromEntries(
                  ['models', 'outbound', 'registries'].map((kind) => [
                    kind,
                    { methods: { PATCH: { writable: true, reason: null } } },
                  ]),
                ),
              },
            },
          });
        if (sub === 'live') return send(res, 200, new Date().toISOString(), 'text/plain');
        if (sub === 'ready') return send(res, 200, readyInfo());
        if (sub === 'metrics') {
          if (url.searchParams.get('format') === 'json') return send(res, 200, metricsSnapshot());
          return send(res, 200, '# metrics: see ?format=json in the mock\n', 'text/plain');
        }
        if (sub === 'tasks') {
          const id = seg[4];
          if (id) {
            const t = tasks.find((x) => x.id === id);
            return t ? send(res, 200, t) : fail(res, 404, `No such task: ${id}`);
          }
          return send(res, 200, tasks.slice(0, 50));
        }
        return fail(res, 404, `Unknown server endpoint ${path}`);
      }
      if (section === 'datasets') {
        const name = seg[3];
        const sub = seg[4];
        const extra = seg[5];
        if (!name) {
          if (req.method === 'GET')
            return send(res, 200, { datasets: [...datasets.values()].map(info) });
          if (req.method === 'POST') {
            const p = await params(req, url);
            const dbName = String(p.get('dbName') ?? '').replace(/^\//, '');
            const dbType = String(p.get('dbType') ?? 'mem');
            if (!/^[A-Za-z0-9_.-]+$/.test(dbName))
              return fail(res, 400, 'Invalid dataset name', {
                detail: 'Use letters, digits, "_", "-" or "."',
              });
            if (datasets.has(dbName)) return fail(res, 409, `Dataset "${dbName}" already exists`);
            if (!['mem', 'persistent'].includes(dbType))
              return fail(res, 400, 'dbType must be "mem" or "persistent"');
            // `text`: true, "true" (a form), a configuration, or absent
            let text = p.get('text') ?? null;
            if (text === 'true') text = true;
            if (text === 'false') text = null;
            let textCfg = null;
            if (text === true) textCfg = { predicates: 'all' };
            else if (text && typeof text === 'object') textCfg = text;
            else if (text !== null && text !== false)
              return fail(res, 400, 'text must be true, false or a configuration object');
            const preds = textCfg?.predicates ?? 'all';
            if (
              textCfg &&
              preds !== 'all' &&
              !(Array.isArray(preds) && preds.every((x) => typeof x === 'string'))
            )
              return fail(
                res,
                400,
                `invalid text configuration: predicates: expected "all" or a list of IRIs, got ${JSON.stringify(preds)}`,
              );
            const created = makeDataset(dbName, dbType);
            // mock only: the demo history (a bulk load and many updates whose states are
            // no longer retained), for tests of the slider's hatched stretch that must
            // not depend on what other tests did to the seeded `foaf` dataset
            if (p.get('seedHistory') === true || p.get('seedHistory') === 'true') {
              created.store.load(buildTurtle(), { format: 'text/turtle' });
              created.baseQuads = created.store.size;
              seedHistory(created);
            }
            if (textCfg)
              created.text = {
                predicates: preds,
                graphs: { include: 'all', exclude: [], ...(textCfg.graphs ?? {}) },
              };
            return send(res, 201, info(created));
          }
          return fail(res, 405, 'method not allowed');
        }
        if (sub === 'ready') {
          const r = readyInfo();
          const d = r.datasets.find((x) => x.name === name);
          return d
            ? send(res, 200, { ...r, datasets: [d] })
            : fail(res, 404, `No such dataset: ${name}`);
        }
        const ds = datasets.get(name);
        if (!ds) return fail(res, 404, `No such dataset: ${name}`);
        if (!sub) {
          if (req.method === 'GET') return send(res, 200, info(ds));
          if (req.method === 'DELETE') {
            datasets.delete(name);
            return send(res, 200, { ok: true });
          }
          return fail(res, 405, 'method not allowed');
        }
        if (sub === 'clone' && req.method === 'POST') {
          const p = await params(req, url);
          const target = String(p.get('name') ?? '');
          if (!/^[A-Za-z0-9_-][A-Za-z0-9_.-]*$/.test(target))
            return fail(res, 400, `invalid dataset name '${target}'`);
          if (datasets.has(target)) return fail(res, 409, `dataset /${target} already exists`);
          const type = String(p.get('type') ?? 'persistent');
          if (!['persistent', 'mem'].includes(type))
            return fail(res, 400, `type must be persistent or mem, not '${type}'`);
          const inferences = String(p.get('inferences') ?? 'copy');
          if (!['copy', 'drop'].includes(inferences))
            return fail(res, 400, `inferences must be copy or drop, not '${inferences}'`);
          const mode = String(p.get('mode') ?? 'auto');
          if (!['auto', 'link', 'rebuild'].includes(mode))
            return fail(res, 400, `mode must be auto, link or rebuild, not '${mode}'`);
          const jobs = String(p.get('jobs') ?? 'drop');
          if (!['copy', 'drop'].includes(jobs))
            return fail(res, 400, `jobs must be copy or drop, not '${jobs}'`);
          // `graphs` from a JSON body, `graph` (repeatable) from the query string
          const graphs = Array.isArray(p.get('graphs'))
            ? p.get('graphs').map(String)
            : url.searchParams.getAll('graph');
          if (jobs === 'copy' && (graphs.length || inferences === 'drop'))
            return fail(
              res,
              400,
              'a clone copies the job records only with every graph of the head of the main branch, the inferred one included',
            );
          const keep = cloneGraphFilter(graphs);
          const task = startTask('clone', ds, () => {
            const started = Date.now();
            const c = makeDataset(target, type);
            const names = new Set();
            for (const q of ds.store.match()) {
              if (!keep(q.graph)) continue;
              c.store.add(q);
              names.add(q.graph.termType === 'DefaultGraph' ? '' : q.graph.value);
            }
            const partial = graphs.length > 0;
            const copiesInferences =
              inferences === 'copy' && (!partial || graphs.includes(INFERRED.value));
            if (!copiesInferences)
              for (const q of c.store.match(null, null, null, INFERRED)) c.store.delete(q);
            c.baseQuads = c.store.size;
            c.text = ds.text ? structuredClone(ds.text) : null;
            c.textRebuilt = ds.text ? { at: new Date().toISOString(), ms: 12 } : null;
            c.commits = [];
            addCommit(c, 'create', 0, 0, { quads: c.store.size, bulk: true });
            c.reasoning =
              copiesInferences && ds.reasoning
                ? {
                    ...ds.reasoning,
                    ...(partial ? { stale: true } : {}),
                  }
                : null;
            const reason =
              mode === 'rebuild'
                ? 'a rebuild was asked for'
                : ds.type === 'mem'
                  ? 'the source is in memory'
                  : ds.deltaInserts || ds.deltaDeletes
                    ? 'the source has changes since its last compaction'
                    : partial
                      ? 'some graphs are left out'
                      : null;
            const method =
              reason || type === 'mem' ? 'rebuild' : mode === 'link' ? 'link' : 'reflink';
            c.origin = {
              originFormat: 1,
              clonedAt: new Date().toISOString(),
              source: { name: ds.name, version: 0, generation: 'gen-0001', quads: ds.store.size },
              forkedFrom: { id: ds.id, seq: headCommit(ds).seq },
              inferences,
              ...(partial ? { graphs } : {}),
              method,
            };
            task.detail = {
              method,
              rebuildReason: reason,
              type,
              quads: c.store.size,
              graphs: names.size,
              bytes: c.store.size * 48,
              millis: Date.now() - started,
              ...(jobs === 'copy'
                ? { jobs: { runs: 3, paused: 2, deliveries: 1, schedules: 1, skipped: 0 } }
                : {}),
            };
            return `cloned /${ds.name} at commit ${headCommit(ds).seq} (${c.store.size} quads) into /${target}`;
          });
          task.target = target;
          return send(res, 202, task);
        }
        if (sub === 'stats') {
          const at = resolveAt(ds, url.searchParams.get('at'));
          if (at.error) return send(res, ...at.error);
          const view = at.store ? pastView(ds, at.store) : ds;
          return send(res, 200, {
            ...stats(view),
            commit: at.seq,
            at: at.headers['Sparkles-At'] ?? null,
          });
        }
        if (sub === 'schema') {
          const limit = Number(url.searchParams.get('limit') ?? 1000);
          if (!Number.isInteger(limit) || limit < 1 || limit > 10000)
            return fail(res, 400, 'limit must be an integer from 1 to 10000');
          // a past state (`at=`): the report over the store of that commit
          let view = ds;
          if (url.searchParams.has('at')) {
            const at = resolveAt(ds, url.searchParams.get('at'));
            if (at.error) return send(res, ...at.error);
            if (at.store) view = pastView(ds, at.store);
          }
          if (extra === 'profiles') return send(res, 200, classProfiles(view, url.searchParams));
          const r = schemaReport(view, url.searchParams);
          if (r.error) return fail(res, r.status, r.error);
          const cursor = url.searchParams.get('cursor');
          if (extra === 'shapes')
            return send(res, 200, draftShapes(name, r.report, url.searchParams));
          if (extra === 'classes' || extra === 'predicates')
            return send(res, 200, schemaPage(r.report[extra], limit, cursor));
          return send(res, 200, {
            ...r.report,
            classes: schemaPage(r.report.classes, limit, null),
            predicates: schemaPage(r.report.predicates, limit, null),
          });
        }
        if (sub === 'stored-queries') {
          const store = (storedQueries[name] ??= new Map());
          if (!extra) return send(res, 200, { dataset: name, queries: [...store.values()] });
          if (req.method === 'GET') {
            const q = store.get(extra);
            return q ? send(res, 200, q) : fail(res, 404, `no stored query '${extra}' in /${name}`);
          }
          if (req.method !== 'GET' && !isAdmin(req))
            return fail(res, 403, `admin access to /${name} needed`);
          if (req.method === 'PUT') {
            const def = JSON.parse((await readBody(req)).toString() || '{}');
            const prev = store.get(extra);
            const version = (prev?.version.version ?? 0) + 1;
            const q = {
              ...def,
              name: extra,
              dataset: name,
              kind: /^\s*(?:PREFIX[^\n]*\n\s*)*ASK/i.test(def.query ?? '') ? 'ASK' : 'SELECT',
              mcp: def.mcp !== false,
              version: { version, created: new Date().toISOString(), digest: '0'.repeat(64) },
            };
            store.set(extra, q);
            return send(res, prev ? 200 : 201, { ...q, changed: true });
          }
          if (req.method === 'DELETE') {
            if (!store.delete(extra)) return fail(res, 404, `no stored query '${extra}'`);
            return send(res, 204, '');
          }
          return fail(res, 405, 'method not allowed');
        }
        if (sub === 'settings' && extra === 'prefixes') {
          ensurePrefixLayers(ds);
          const escapeFieldPath = (k) => k.replace(/\\/g, '\\\\').replace(/\./g, '\\.');
          const parseFieldPath = (s) => {
            const out = [];
            let cur = '';
            for (let i = 0; i < s.length; i++) {
              const c = s[i];
              if (c === '\\' && i + 1 < s.length) cur += s[++i];
              else if (c === '.') {
                out.push(cur);
                cur = '';
              } else cur += c;
            }
            out.push(cur);
            return out;
          };
          const etagMatches = (ifMatch, etag) =>
            String(ifMatch)
              .split(',')
              .map((t) => t.trim())
              .some((t) => t === '*' || t.replace(/^W\//, '') === etag);
          const currentEtag = () => `"mock-prefixes-${ds.name}-${ds.prefixRev}"`;
          const buildPrefixesKind = () => {
            const effective = { ...ds.prefixDefaults };
            const runtime = { ...ds.prefixRuntime };
            for (const [k, v] of Object.entries(runtime)) {
              if (v === null) delete effective[k];
              else effective[k] = v;
            }
            const sources = {};
            for (const k of Object.keys(effective)) {
              sources[escapeFieldPath(k)] = Object.hasOwn(runtime, k) ? 'runtime' : 'default';
            }
            return {
              dataset: ds.name,
              kind: 'prefixes',
              prefixes: effective,
              effective,
              declared: {},
              runtime,
              sources,
              locked: [],
              overridden: [],
              overrides: [],
              warnings: [],
              status: { valid: true },
              etag: currentEtag(),
            };
          };
          const sendPrefixes = (syncPrefixes = false) => {
            const payload = buildPrefixesKind();
            if (syncPrefixes) ds.prefixes = { ...payload.effective };
            return send(res, 200, payload, 'application/json', { ETag: payload.etag });
          };
          if (req.method === 'GET') return sendPrefixes(false);
          if (!isAdmin(req)) return fail(res, 403, `admin access to /${name} needed`);
          const ifMatch = req.headers['if-match'];
          if (req.method === 'PATCH') {
            const raw = (await readBody(req)).toString();
            if (ifMatch !== undefined && !etagMatches(ifMatch, currentEtag())) {
              return send(res, 412, {
                error: `the prefixes settings of ${ds.name} changed since ${ifMatch}; read them again`,
                code: 'precondition-failed',
              });
            }
            let patch;
            try {
              patch = JSON.parse(raw || '{}');
            } catch {
              return fail(res, 400, 'invalid JSON body');
            }
            if (!patch || typeof patch !== 'object' || Array.isArray(patch)) {
              return fail(res, 400, 'the body must be a JSON object');
            }
            for (const [k, v] of Object.entries(patch)) {
              if (v === null) {
                if (Object.hasOwn(ds.prefixDefaults, k)) ds.prefixRuntime[k] = null;
                else delete ds.prefixRuntime[k];
              } else if (typeof v === 'string') {
                ds.prefixRuntime[k] = v;
              }
            }
            ds.prefixRev++;
            return sendPrefixes(true);
          }
          if (req.method === 'DELETE') {
            if (ifMatch !== undefined && !etagMatches(ifMatch, currentEtag())) {
              return send(res, 412, {
                error: `the prefixes settings of ${ds.name} changed since ${ifMatch}; read them again`,
                code: 'precondition-failed',
              });
            }
            const field = url.searchParams.get('field');
            if (field !== null) {
              const parts = parseFieldPath(field);
              if (parts.length !== 1) return fail(res, 400, `unknown prefix field '${field}'`);
              delete ds.prefixRuntime[parts[0]];
            } else {
              ds.prefixRuntime = {};
            }
            ds.prefixRev++;
            return sendPrefixes(true);
          }
          return fail(res, 405, 'method not allowed');
        }
        if (sub === 'cache' && extra === 'evictions' && req.method === 'POST') {
          const cleared = ds.cache.entries;
          const bytes = ds.cache.bytes;
          ds.cache.entries = 0;
          ds.cache.bytes = 0;
          return send(res, 200, { cleared, bytes });
        }
        if (sub === 'compact') {
          return send(
            res,
            200,
            startTask('compact', ds, () => {
              // a branch no longer reads its upstream's index files
              ds.compacted = true;
              ds.baseQuads = ds.store.size;
              ds.deltaInserts = 0;
              ds.deltaDeletes = 0;
              return `Merged delta into base (${ds.baseQuads} quads)`;
            }),
          );
        }
        if (sub === 'dumps') {
          return send(
            res,
            200,
            startTask(
              'backup',
              ds,
              () => `Wrote backups/${ds.name}_${new Date().toISOString().slice(0, 10)}.nq.zst`,
              1500,
            ),
          );
        }
        if (sub === 'reasoning') {
          if (req.method === 'GET' && extra === 'diff')
            return send(res, ...entailmentDiff(ds, url.searchParams));
          if (req.method === 'GET' && extra === 'diagnostics')
            return send(res, 200, {
              diagnosticsFormat: 1,
              dataset: ds.name,
              commit: 0,
              computedAt: new Date().toISOString(),
              scope: {
                graph: 'default',
                inferences: { included: !!ds.reasoning, stale: false, commitsSince: 0 },
                closure: url.searchParams.get('closure') ?? 'subclass',
              },
              status: 'none-found',
              note: "Checks a fixed subset of OWL 2 RL inconsistency rules; 'none-found' does not establish OWL consistency.",
              checks: [],
              findings: [],
            });
          if (req.method === 'GET')
            return send(
              res,
              200,
              ds.reasoning
                ? {
                    ...ds.reasoning,
                    commit: 0,
                    head: 0,
                    stale: false,
                    commitsSince: 0,
                    auto: { enabled: false },
                    warnings: [],
                  }
                : { reasoning: null, head: 0 },
            );
          if (req.method === 'DELETE') {
            const before = quadSet(ds);
            ds.store.update('DROP SILENT GRAPH <urn:x-sparkles:inferred>');
            ds.reasoning = null;
            commitWrite(ds, 'reason-clear', before);
            return send(res, 200, { ok: true });
          }
          const p = await params(req, url);
          const profile = String(p.get('profile') ?? 'rdfs');
          if (!['rdfs', 'owl-rl', 'rules'].includes(profile))
            return fail(res, 400, `Unknown profile "${profile}"`);
          if (profile === 'rules' && !String(p.get('rules') ?? '').trim())
            return fail(res, 400, 'Custom rules are empty');
          return send(
            res,
            200,
            startTask(
              'reason',
              ds,
              () => {
                const rules =
                  profile === 'rules'
                    ? [String(p.get('rules'))]
                    : profile === 'owl-rl'
                      ? [...RDFS_RULES, ...OWL_RULES]
                      : RDFS_RULES;
                const before = quadSet(ds);
                for (let pass = 0; pass < 3; pass++) for (const r of rules) ds.store.update(r);
                const receipt = commitWrite(ds, 'reason', before);
                ds.reasoning = {
                  profile,
                  inferred: inferredCount(ds),
                  at: new Date().toISOString(),
                  commit: receipt.commit.seq,
                  stale: false,
                  commitsSince: 0,
                };
                return `Inferred ${ds.reasoning.inferred} triples (${profile})`;
              },
              3000,
            ),
          );
        }
        if (sub === 'commits') {
          const head = headCommit(ds);
          const num = (k) => (url.searchParams.has(k) ? Number(url.searchParams.get(k)) : null);
          if (extra === 'timeline') return send(res, 200, timeline(ds, url.searchParams));
          if (extra) {
            const m = /^(?:commit:)?(\d+)$/.exec(extra);
            const seq = extra === 'head' ? head.seq : m ? Number(m[1]) : NaN;
            if (Number.isNaN(seq)) return fail(res, 400, `invalid commit reference '${extra}'`);
            if (seq > head.seq)
              return fail(res, 404, `no commit ${seq} in dataset ${name} (head is ${head.seq})`);
            const c = allCommits(ds).find((x) => x.seq === seq);
            if (!c)
              return fail(res, 410, `commit metadata before ${seq + 1} is no longer retained`);
            return send(res, 200, { dataset: name, datasetId: ds.id, commit: c });
          }
          const limit = Math.min(num('limit') ?? 50, 1000);
          if (!(limit > 0)) return fail(res, 400, 'invalid commit range: limit=0');
          const before = num('before');
          const after = num('after');
          if (before != null && after != null)
            return fail(res, 400, 'invalid commit range: use either before or after');
          const list = (
            after != null
              ? allCommits(ds)
                  .filter((c) => c.seq > after)
                  .slice(0, limit)
              : allCommits(ds)
                  .filter((c) => before == null || c.seq < before)
                  .reverse()
                  .slice(0, limit)
          ).map((c) => decorate(ds, c));
          const last = list[list.length - 1];
          const next = !last
            ? null
            : after != null
              ? last.seq < head.seq
                ? `/api/v1/datasets/${name}/commits?after=${last.seq}&limit=${limit}`
                : null
              : last.seq > ds.firstRetained
                ? `/api/v1/datasets/${name}/commits?before=${last.seq}&limit=${limit}`
                : null;
          return send(
            res,
            200,
            {
              dataset: name,
              datasetId: ds.id,
              head: head.seq,
              firstRetained: ds.firstRetained,
              complete: true,
              ...readableFields(ds),
              commits: list,
              next,
            },
            'application/json',
            commitHeaders(ds),
          );
        }
        if (sub === 'indexes' && extra === 'text') {
          const action = seg[6];
          if (req.method === 'GET' && !action)
            return send(res, 200, ds.text ? textStatusJson(ds) : { enabled: false });
          if (req.method === 'DELETE' && !action) {
            ds.text = null;
            ds.textRebuilt = null;
            res.writeHead(204, { 'Access-Control-Allow-Origin': '*' });
            return res.end();
          }
          const building = () => {
            ds.textBuilding = true;
            const t0 = Date.now();
            return startTask(
              'text-rebuild',
              ds,
              () => {
                ds.textBuilding = false;
                ds.textRebuilt = { at: new Date().toISOString(), ms: Date.now() - t0 };
                return `full-text index: ${textDocs(ds).length} documents`;
              },
              4000,
            );
          };
          if (req.method === 'PUT' && !action) {
            const body = (await readBody(req)).toString('utf8').trim();
            let cfg = {};
            try {
              cfg = body ? JSON.parse(body) : {};
            } catch (e) {
              return fail(res, 400, `invalid text configuration: ${e.message}`);
            }
            const preds = cfg.predicates ?? 'all';
            if (
              preds !== 'all' &&
              !(Array.isArray(preds) && preds.every((x) => typeof x === 'string'))
            )
              return fail(
                res,
                400,
                `invalid text configuration: predicates: expected "all" or a list of IRIs, got ${JSON.stringify(preds)}`,
              );
            ds.text = {
              predicates: preds,
              graphs: { include: 'all', exclude: [], ...(cfg.graphs ?? {}) },
              ...(cfg.maxTextBytes ? { maxTextBytes: cfg.maxTextBytes } : {}),
              ...(cfg.maxHits ? { maxHits: cfg.maxHits } : {}),
            };
            return send(res, 202, building());
          }
          if (req.method === 'POST' && action === 'rebuild') {
            if (!ds.text) return fail(res, 400, 'full-text search is not enabled');
            if (ds.textBuilding) return fail(res, 409, 'text index rebuild already running');
            return send(res, 202, building());
          }
          return fail(res, 405, 'method not allowed');
        }
        if (sub === 'sparql' && extra === 'plan') {
          const p = await params(req, url);
          const query = p.get('query');
          if (!query) return fail(res, 400, 'Missing query parameter');
          try {
            ds.store.query(
              query.replace(/\bLIMIT\s+\d+/i, '') + (/\bLIMIT\b/i.test(query) ? '' : ''),
              {
                use_default_graph_as_union: true,
              },
            );
          } catch (e) {
            return send(res, 400, parseErr(e));
          }
          return send(res, 200, { algebra: sse(query), plan: plan(query, 0, 0, false) });
        }
      }
      return fail(res, 404, `Unknown API endpoint ${path}`);
    }

    // per-dataset protocol
    const ds = datasets.get(seg[0] ?? '');
    if (!ds) return fail(res, 404, `No such dataset: ${seg[0] ?? ''}`);
    const op = seg[1] ?? '';
    const writes =
      op === 'patch' ||
      (op === 'upload' && req.method === 'POST') ||
      op === 'update' ||
      (['data', 'get'].includes(op) && !['GET', 'HEAD'].includes(req.method ?? ''));
    if (
      ds.protected &&
      (writes || (['', 'sparql', 'query'].includes(op) && url.searchParams.has('update')))
    )
      return fail(res, 403, `branch ${ds.branchName} is protected`, { code: 'branch-protected' });
    if (op === 'upload' && req.method === 'POST') return handleUpload(req, res, ds, url);
    const p = await params(req, url);
    if (op === 'patch')
      return handleShapePatch(req, res, ds, p, {
        send,
        fail,
        headCommit,
        commitWrite,
        quadSet,
        overlaySummary,
        commitMessageOf,
        commitHeaders,
        ifMatchFails,
        sendPreview,
        dry: asksDryRun(req, url.searchParams),
      });
    if (['', 'sparql', 'query'].includes(op)) {
      if (p.has('update')) return handleUpdate(req, res, ds, p);
      return handleQuery(req, res, ds, p);
    }
    const media = p.get('__ct')?.split(';')[0].trim();
    if (op === 'update' && (media === PREVIEW_UPDATE || media === APPLY_UPDATE))
      return reviewedUpdate(req, res, ds, p, media === PREVIEW_UPDATE);
    if (op === 'update' && ['true', ''].includes(String(p.get('dryRun') ?? 'x')))
      return handleDryRun(req, res, ds, p);
    if (op === 'update') return handleUpdate(req, res, ds, p);
    if (op === 'shacl' && isSkosShapes(p.get('__body'))) return send(res, 200, skosReport(ds));
    if (op === 'shacl') return handleOverlayShacl(res, ds, p);
    if (op === 'explain') {
      const query = p.get('query');
      if (!query) return fail(res, 400, 'Missing query parameter');
      try {
        ds.store.query(query.replace(/\bLIMIT\s+\d+/i, '') + (/\bLIMIT\b/i.test(query) ? '' : ''), {
          use_default_graph_as_union: true,
        });
      } catch (e) {
        return send(res, 400, parseErr(e));
      }
      return send(res, 200, { algebra: sse(query), plan: plan(query, 0, 0, false) });
    }
    if (op === 'data' || op === 'get') {
      if (req.method === 'GET' || req.method === 'HEAD') {
        const graph = url.searchParams.get('graph');
        // the tag a write's If-Match names (mock: by commit, as the server does)
        const tagged = {
          ...commitHeaders(ds),
          ETag: `W/"${ds.branchId ?? ds.id}:${headCommit(ds).seq}:ttl"`,
        };
        if (req.method === 'HEAD' && (graph || url.searchParams.has('default')))
          return send(res, 200, '', 'text/turtle', tagged);
        if (graph || url.searchParams.has('default')) {
          const from = graph ? ox.namedNode(graph) : ox.defaultGraph();
          return send(
            res,
            200,
            ds.store.dump({ format: 'text/turtle', from_graph_name: from }),
            'text/turtle',
            tagged,
          );
        }
        return send(
          res,
          200,
          ds.store.dump({ format: 'application/n-quads' }),
          'application/n-quads',
        );
      }
      // a PUT without a graph replaces the whole dataset
      if (
        op === 'data' &&
        req.method === 'PUT' &&
        !url.searchParams.has('graph') &&
        !url.searchParams.has('default')
      ) {
        if (asksDryRun(req, url.searchParams))
          return fail(res, 501, 'A dry run of a PUT is not mocked');
        return handleReplace(req, res, ds, p, media);
      }
      return fail(res, 405, 'Only GET and a PUT of the dataset are mocked for the Graph Store');
    }
    return fail(res, 404, `Unknown endpoint ${path}`);
  } catch (e) {
    console.error(e);
    fail(res, 500, 'Internal mock error', { detail: String(e?.message ?? e) });
  }
});

server.listen(PORT, () => {
  console.log(
    `sparkles mock listening on http://localhost:${PORT}  (datasets: ${[...datasets.keys()].join(', ')})`,
  );
});
