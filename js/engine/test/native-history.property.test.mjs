// Stateful property tests for persistent on-disk `Dataset.open` stores, named snapshots,
// branches (create/rename/merge), conditional `ifHead` preconditions, independent backup
// & directory restore, close/reopen persistence, and retained streaming cursor rows.
//
// Targets: `js/engine/src/admin.ts`, `js/engine/src/results.ts`,
// `crates/sparkles-node/src/result_cursor.rs`, `crates/sparkles-node/src/backups.rs`.
//
// The seed is fixed, and `PBT_SEED`, `PBT_MAX_RUNS` and `PBT_REPLAY` change it.

import assert from 'node:assert/strict';
import { mkdtemp, realpath, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { gen, property, registerProfile } from '@anomaly/tear/pbt';
import { createNodePropTest } from '@anomaly/tear/pbt/node';
import {
  ConflictError,
  Dataset,
  NotFoundError,
  Repository,
  SparklesError,
  factory,
} from '../dist/index.js';

// Capture `node:test`'s per-test AbortSignal so outer timeouts stop further trial work
// and trigger resource cleanup promptly.
let activeTestSignal = null;
const propTest = createNodePropTest((name, optionsOrFn, maybeFn) => {
  const opts = typeof optionsOrFn === 'function' ? undefined : optionsOrFn;
  const fn = typeof optionsOrFn === 'function' ? optionsOrFn : maybeFn;
  const wrapped = async (t) => {
    const prev = activeTestSignal;
    activeTestSignal = t.signal ?? null;
    try {
      return await fn();
    } finally {
      activeTestSignal = prev;
    }
  };
  return opts === undefined ? test(name, wrapped) : test(name, opts, wrapped);
});

// A busy disk makes commits/backups/restores slower, which is no failure.
registerProfile('disk', { slowCaseMs: null, totalGenerationTimeoutMs: null });

const QUADS = 16;
const BRANCH_NAMES = ['dev', 'feat', 'stage', 'qa', 'hotfix', 'alt'];
const SNAP_NAMES = ['s1', 's2', 's3', 's4'];
const BACKUP_NAMES = ['b1', 'b2', 'b3'];
const SELECT = 'SELECT ?s ?p ?o { ?s ?p ?o }';
const CONSTRUCT = 'CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o }';

const XSD_STRING = 'http://www.w3.org/2001/XMLSchema#string';
const TRANSIENT_FS_CODES = new Set(['EBUSY', 'EPERM', 'ENOTEMPTY', 'EACCES']);

const turn = () => new Promise((resolve) => setImmediate(resolve));
const timers = () => process.getActiveResourcesInfo().filter((kind) => kind === 'Timeout').length;

function abortReason(signal, what) {
  return signal.reason ?? new assert.AssertionError({ message: `${what} cancelled` });
}

async function settled(promise, what, ms = 30_000, { signal = null, onLate = null } = {}) {
  if (signal?.aborted) {
    Promise.resolve(promise).then(
      (val) => onLate?.(val),
      () => {},
    );
    throw abortReason(signal, what);
  }
  let timer;
  let cancelled = false;
  let onAbort;
  const tracked = Promise.resolve(promise).then(
    (val) => {
      if (cancelled) {
        onLate?.(val);
        return undefined;
      }
      return val;
    },
    (err) => {
      if (cancelled) return undefined;
      throw err;
    },
  );
  const late = new Promise((_, reject) => {
    timer = setTimeout(() => {
      cancelled = true;
      reject(new assert.AssertionError({ message: `${what} hangs` }));
    }, ms);
    if (signal) {
      onAbort = () => {
        cancelled = true;
        reject(abortReason(signal, what));
      };
      signal.addEventListener('abort', onAbort, { once: true });
    }
  });
  try {
    return await Promise.race([tracked, late]);
  } finally {
    clearTimeout(timer);
    if (signal && onAbort) signal.removeEventListener('abort', onAbort);
  }
}

function throwIfErrors(errors, message) {
  if (errors.length === 1) throw errors[0];
  if (errors.length > 1) throw new AggregateError(errors, message);
}

async function rmWithRetry(dir, { attempts = 6, delayMs = 100 } = {}) {
  for (let i = 0; i < attempts; i++) {
    try {
      await rm(dir, { recursive: true, force: true, maxRetries: 3, retryDelay: 50 });
      return;
    } catch (err) {
      if (i + 1 === attempts || !TRANSIENT_FS_CODES.has(err?.code)) throw err;
      await new Promise((resolve) => setTimeout(resolve, delayMs * (i + 1)));
    }
  }
}

// 16 quads across 4 subjects x 2 predicates x 2 object variants.
// Variant pairs `(n, n ^ 8)` share `(subject, predicate)` so cell-scope merges can trigger
// real conflicts while quad-scope merges resolve cleanly. Every fourth quad has a >300-char
// literal so streaming cursors cross `PINNED_UNITS` (256 UTF-16 units) and dictionary resets.
function objectValue(n) {
  if (n % 4 === 3) return `${n}:long-☃-${'x'.repeat(300)}`;
  if (n % 2 === 1) return `${n}:unicode-é-未-😀`;
  return `${n}:val`;
}
function quad(n) {
  return factory.quad(
    factory.namedNode(`urn:s${n % 4}`),
    factory.namedNode(`urn:p${Math.floor(n / 4) % 2}`),
    factory.literal(objectValue(n)),
  );
}
function assertTermEquals(actual, expected, label) {
  assert.ok(actual, `${label}: missing term`);
  assert.equal(actual.termType, expected.termType, `${label}: termType mismatch`);
  assert.equal(actual.value, expected.value, `${label}: value mismatch`);
  if (expected.termType === 'Literal') {
    assert.equal(actual.language, expected.language, `${label}: language mismatch`);
    assert.equal(actual.direction ?? '', expected.direction ?? '', `${label}: direction mismatch`);
    assert.ok(actual.datatype, `${label}: missing datatype`);
    assert.equal(actual.datatype.termType, 'NamedNode', `${label}: datatype termType mismatch`);
    assert.equal(actual.datatype.value, expected.datatype.value, `${label}: datatype mismatch`);
  }
  assert.ok(actual.equals(expected), `${label}: term.equals() mismatch`);
}
function assertRowMatchesQuad(row, expectedQuad, label) {
  if (typeof row.get === 'function') {
    assertTermEquals(row.get('s'), expectedQuad.subject, `${label} subject`);
    assertTermEquals(row.get('p'), expectedQuad.predicate, `${label} predicate`);
    assertTermEquals(row.get('o'), expectedQuad.object, `${label} object`);
  } else {
    assertTermEquals(row.subject, expectedQuad.subject, `${label} subject`);
    assertTermEquals(row.predicate, expectedQuad.predicate, `${label} predicate`);
    assertTermEquals(row.object, expectedQuad.object, `${label} object`);
    assertTermEquals(row.graph, expectedQuad.graph, `${label} graph`);
    assert.ok(row.equals(expectedQuad), `${label}: quad.equals() mismatch`);
  }
}
function valueN(row, label = 'row') {
  const term = row.object ?? row.get('o');
  assert.ok(term, `${label}: expected bound object term`);
  assert.equal(term.termType, 'Literal', `${label}: expected Literal object`);
  assert.ok(term.datatype, `${label}: missing object datatype`);
  assert.equal(term.datatype.value, XSD_STRING, `${label}: expected xsd:string datatype`);
  const prefix = term.value.split(':')[0];
  const n = Number(prefix);
  assert.ok(
    Number.isInteger(n) && n >= 0 && n < QUADS,
    `${label}: unexpected quad index ${JSON.stringify(prefix)}`,
  );
  assertRowMatchesQuad(row, quad(n), label);
  return n;
}
function sorted(set) {
  return [...set].sort((a, b) => a - b);
}
function sameSet(a, b) {
  if (a.size !== b.size) return false;
  for (const x of a) if (!b.has(x)) return false;
  return true;
}

const numberGen = gen.int({ min: 0, max: QUADS - 1 });
const numbersGen = gen.array(numberGen, { minLength: 1, maxLength: 4 });
const pickGen = gen.int({ min: 0, max: 31 });

const actionGen = gen.record({
  op: gen.frequency([
    [5, gen.constant('writeValid')],
    [3, gen.constant('writeStale')],
    [3, gen.constant('createBranch')],
    [2, gen.constant('renameBranch')],
    [3, gen.constant('mergeBranch')],
    [3, gen.constant('createSnapshot')],
    [2, gen.constant('verifySnapshots')],
    [3, gen.constant('backupAndRestore')],
    [3, gen.constant('openCursor')],
    [3, gen.constant('pullCursor')],
    [2, gen.constant('closeAndReopen')],
  ]),
  branchIdx: pickGen,
  targetIdx: pickGen,
  cursorIdx: pickGen,
  n: numberGen,
  ns: numbersGen,
  writeKind: gen.constantFrom('addAll', 'deleteAll', 'updateInsert', 'updateDelete', 'tx'),
  staleDelta: gen.constantFrom('minus1', 'plus1', 'zero'),
  branchName: gen.constantFrom(...BRANCH_NAMES),
  snapName: gen.constantFrom(...SNAP_NAMES),
  backupName: gen.constantFrom(...BACKUP_NAMES),
  mergeScope: gen.constantFrom('quad', 'predicate'),
  cursorKind: gen.constantFrom('select', 'construct'),
  batchSize: gen.constantFrom(1, 2),
  batchBytes: gen.constantFrom(128, 512, 4096),
  customFactory: gen.bool(),
  useHistorical: gen.bool(),
  closeEarly: gen.bool(),
  extraHandle: gen.bool(),
});

// Most trials execute 15-20 actions, while shorter sequences remain reachable for shrinking.
const sequenceGen = gen.frequency([
  [1, gen.array(actionGen, { minLength: 3, maxLength: 14 })],
  [5, gen.array(actionGen, { minLength: 15, maxLength: 20 })],
]);

/** Find lowest common ancestor(s) in the recorded commit DAG. */
function findLcas(commits, aKey, bKey) {
  const ancestors = (start) => {
    const dist = new Map();
    const queue = [[start, 0]];
    while (queue.length) {
      const [key, d] = queue.shift();
      if (dist.has(key)) continue;
      dist.set(key, d);
      const node = commits.get(key);
      if (!node) continue;
      for (const p of node.parents) {
        if (!dist.has(p)) queue.push([p, d + 1]);
      }
    }
    return dist;
  };
  const da = ancestors(aKey);
  const db = ancestors(bKey);
  const common = [...da.keys()].filter((k) => db.has(k));
  // Keep maximal common ancestors (those not an ancestor of another common ancestor).
  const maximal = common.filter((cand) => {
    for (const other of common) {
      if (other === cand) continue;
      if (ancestors(other).has(cand)) return false;
    }
    return true;
  });
  return maximal;
}

/** Exact 3-way set merge for `scope: 'quad'` given a unique merge base `baseQuads`. */
function threeWayQuadMerge(baseQuads, oursQuads, theirsQuads) {
  const out = new Set();
  for (let n = 0; n < QUADS; n++) {
    const b = baseQuads.has(n);
    const o = oursQuads.has(n);
    const t = theirsQuads.has(n);
    const keep = o === t ? o : o === b ? t : o;
    if (keep) out.add(n);
  }
  return out;
}

function cellId(n) {
  return `${n % 4}:${Math.floor(n / 4) % 2}`;
}

function compareCells(a, b) {
  return (
    (a.graph ?? '').localeCompare(b.graph ?? '') ||
    a.subject.localeCompare(b.subject) ||
    (a.predicate ?? '').localeCompare(b.predicate ?? '')
  );
}

/**
 * Independent 3-way merge oracle matching `crates/sparkles-core/src/store/merge.rs`
 * for unique-base histories (non-squash merges).
 */
function predictMerge(baseKey, srcKey, baseQuads, oursQuads, theirsQuads, scope) {
  if (baseKey === srcKey) {
    return { kind: 'upToDate' };
  }
  if (scope === 'predicate') {
    const groups = new Map();
    for (let n = 0; n < QUADS; n++) {
      const b = baseQuads.has(n);
      const o = oursQuads.has(n);
      const t = theirsQuads.has(n);
      if (o === b && t === b) continue;
      const cid = cellId(n);
      let entry = groups.get(cid);
      if (!entry) {
        entry = { ours: [], theirs: [] };
        groups.set(cid, entry);
      }
      if (o !== b) entry.ours.push([n, o]);
      if (t !== b) entry.theirs.push([n, t]);
    }
    const conflicts = [];
    for (const [cid, { ours, theirs }] of groups) {
      if (ours.length === 0 || theirs.length === 0) continue;
      ours.sort((a, b) => a[0] - b[0]);
      theirs.sort((a, b) => a[0] - b[0]);
      const same =
        ours.length === theirs.length &&
        ours.every(([on, oa], idx) => on === theirs[idx][0] && oa === theirs[idx][1]);
      if (!same) {
        const [s, p] = cid.split(':');
        conflicts.push({ graph: null, subject: `<urn:s${s}>`, predicate: `<urn:p${p}>` });
      }
    }
    if (conflicts.length > 0) {
      conflicts.sort(compareCells);
      return { kind: 'conflict', cells: conflicts };
    }
  }
  // Non-squash merges pass `force: true` in `merge.rs`, so once `base !== src` and no
  // conflicts remain, the engine records a merge commit with a second parent even when
  // the net quad delta is empty.
  return { kind: 'merged', expected: threeWayQuadMerge(baseQuads, oursQuads, theirsQuads) };
}

class HistoryTrial {
  rootDir = null;
  storeDir = null;
  repoDir = null;
  restoreSeq = 0;
  repo = null;
  mainDs = null;
  mainId = null;
  signal = null;
  stopped = false;
  cleanupDir = null;
  cleanupDone = false;
  // Pending resource acquisitions and operations tracked from launch until settled & disposed.
  pendingAcquisitions = new Set();
  // Every live Dataset handle acquired during the trial (registered immediately on open).
  acquiredHandles = new Set();
  // branchId -> { branchId, seq } origin commit for normalizing inherited commits.
  branchOrigins = new Map();
  // branchId -> { id, name, head: bigint, quads: Set<number>, snapshots: Map<name, { seq, quads }> }
  branches = new Map();
  // branchId -> Dataset[] (open handles for that branch; mainDs is handles.get(mainId)[0])
  handles = new Map();
  // Normalized `${branchId}:${seq}` -> { branchId, seq, parents: string[], quads: Set<number> }
  commits = new Map();
  // backupName -> { isBranch, sourceId, head, quads }
  backups = new Map();
  // Open streaming cursors
  cursors = [];
  // Retained rows from earlier cursor batches (checked across batches, writes, closes & reopens)
  retainedRows = [];
  events = new Set();

  constructor(signal = null) {
    this.signal = signal;
  }

  seen(event) {
    this.events.add(event);
  }

  checkActive() {
    if (this.stopped) throw new assert.AssertionError({ message: 'trial already stopped' });
    if (this.signal?.aborted) throw abortReason(this.signal, 'history trial');
  }

  settled(promise, what, ms = 30_000, onLate = null) {
    return settled(promise, what, ms, { signal: this.signal, onLate });
  }

  trackDetached(promise, what) {
    const entry = { label: what, promise: null };
    entry.promise = Promise.resolve(promise)
      .catch((err) => {
        console.error(`detached disposal failed (${what}):`, err);
      })
      .finally(() => {
        this.pendingAcquisitions.delete(entry);
      });
    this.pendingAcquisitions.add(entry);
  }

  async trackPending(promise, what, { ms = 30_000, registerFn = null, disposeFn = null } = {}) {
    let hasValue = false;
    let hasError = false;
    let resolvedValue;
    let transferred = false;
    let cancelled = false;
    let entryRemoved = false;
    let disposalPromise = null;
    let finishEntry;
    const raw = Promise.resolve(promise);
    const entry = {
      label: what,
      promise: new Promise((resolve) => {
        finishEntry = resolve;
      }),
    };
    const removeEntry = () => {
      if (entryRemoved) return;
      entryRemoved = true;
      this.pendingAcquisitions.delete(entry);
      finishEntry();
    };

    const disposeLate = (value, hadError) => {
      if (!disposalPromise) {
        disposalPromise = (async () => {
          try {
            if (!hadError && disposeFn && value != null) {
              try {
                await settled(disposeFn(value), `dispose ${what}`, 30_000);
              } catch (err) {
                console.error(`late disposal failed (${what}):`, err);
              }
            }
            if (this.cleanupDone && this.cleanupDir) {
              try {
                await rmWithRetry(this.cleanupDir);
              } catch (err) {
                console.error(`late directory cleanup failed (${what}):`, err);
              }
            }
          } finally {
            removeEntry();
          }
        })();
      }
      return disposalPromise;
    };

    this.pendingAcquisitions.add(entry);
    raw.then(
      (val) => {
        hasValue = true;
        resolvedValue = val;
        if (!transferred && (cancelled || this.stopped || this.signal?.aborted)) {
          void disposeLate(val, false);
        }
      },
      () => {
        hasError = true;
        if (cancelled || this.stopped || this.signal?.aborted) {
          void disposeLate(undefined, true);
        } else {
          removeEntry();
        }
      },
    );

    try {
      const value = await this.settled(raw, what, ms, (lateVal) => {
        cancelled = true;
        hasValue = true;
        resolvedValue = lateVal;
        void disposeLate(lateVal, false);
      });
      if (this.stopped || this.signal?.aborted) {
        cancelled = true;
        await disposeLate(value, false);
        if (this.signal?.aborted) {
          throw abortReason(this.signal, what);
        }
        throw new assert.AssertionError({ message: `${what} completed after trial stopped` });
      }
      if (registerFn) registerFn(value);
      transferred = true;
      removeEntry();
      return value;
    } catch (err) {
      cancelled = true;
      if (!transferred) {
        if (hasValue) {
          await disposeLate(resolvedValue, false);
        } else if (hasError && (this.stopped || this.signal?.aborted)) {
          await disposeLate(undefined, true);
        }
      }
      throw err;
    }
  }

  async acquireDataset(promise, what) {
    return this.trackPending(promise, what, {
      registerFn: (ds) => {
        this.acquiredHandles.add(ds);
      },
      disposeFn: (ds) => ds.close(),
    });
  }

  async acquireRepo(promise, what) {
    return this.trackPending(promise, what, {
      registerFn: (repo) => {
        this.repo = repo;
      },
      disposeFn: (repo) => repo.close(),
    });
  }

  async acquireCursor(promise, what, metadata) {
    const cursor = { ...metadata, result: null, closed: false };
    await this.trackPending(promise, what, {
      registerFn: (res) => {
        cursor.result = res;
        this.cursors.push(cursor);
      },
      disposeFn: (res) => res?.close?.(),
    });
    return cursor;
  }

  async releaseDataset(h, what) {
    this.acquiredHandles.delete(h);
    await this.trackPending(h.close(), what);
  }

  async readQuads(ds, options = {}) {
    const res = await this.trackPending(ds.select(SELECT, options), 'readQuads.select', {
      disposeFn: (lateRes) => lateRes?.close?.(),
    });
    try {
      const rows = await this.settled(res.toArray(), 'readQuads.toArray');
      return sorted(rows.map((row, idx) => valueN(row, `readQuads[${idx}]`)));
    } catch (err) {
      const closePromise = Promise.resolve().then(() => res?.close?.());
      this.trackDetached(closePromise, 'readQuads.close');
      throw err;
    }
  }

  normalizeCommit(branchId, seq) {
    let curId = branchId;
    for (let i = 0; i < 1024; i++) {
      const from = this.branchOrigins.get(curId);
      if (from && seq <= from.seq) {
        curId = from.branchId;
      } else {
        break;
      }
    }
    return { branchId: curId, seq };
  }

  commitKey(branchId, seq) {
    const norm = this.normalizeCommit(branchId, seq);
    return `${norm.branchId}:${norm.seq.toString()}`;
  }

  recordCommit(branchId, seq, parents, quads) {
    const norm = this.normalizeCommit(branchId, seq);
    const key = `${norm.branchId}:${norm.seq.toString()}`;
    if (!this.commits.has(key)) {
      this.commits.set(key, {
        branchId: norm.branchId,
        seq: norm.seq,
        parents: [...new Set(parents)],
        quads: new Set(quads),
      });
    }
  }

  branchList() {
    return [...this.branches.values()];
  }

  pickBranch(idx, { excludeMain = false } = {}) {
    const list = excludeMain
      ? this.branchList().filter((b) => b.name !== 'main')
      : this.branchList();
    if (!list.length) return null;
    return list[idx % list.length];
  }

  handleFor(branchId, idx = 0) {
    const list = this.handles.get(branchId) ?? [];
    assert.ok(list.length > 0, `no open handle for branch ${branchId}`);
    return list[idx % list.length];
  }

  async openStore() {
    this.checkActive();
    const mainDs = await this.acquireDataset(Dataset.open(this.storeDir), 'Dataset.open');
    this.mainDs = mainDs;
    const info = await this.settled(mainDs.info(), 'mainDs.info');
    const list = await this.settled(mainDs.branches.list(), 'mainDs.branches.list');
    const mainInfo = list.find((b) => b.name === 'main');
    assert.ok(mainInfo, 'main branch must exist');

    if (this.mainId === null) {
      this.mainId = mainInfo.id;
      this.branches.set(mainInfo.id, {
        id: mainInfo.id,
        name: 'main',
        head: info.head.seq,
        quads: new Set(),
        snapshots: new Map(),
      });
      this.recordCommit(mainInfo.id, info.head.seq, [], new Set());
    }
    this.handles.set(this.mainId, [mainDs]);

    // Reopen handles for every modeled non-main branch, registering each immediately.
    for (const branch of this.branches.values()) {
      if (branch.id === this.mainId) continue;
      this.checkActive();
      const h = await this.acquireDataset(
        mainDs.branch(branch.name),
        `reopen branch ${branch.name}`,
      );
      this.handles.set(branch.id, [h]);
    }
  }

  async closeAllHandles({ signal = null } = {}) {
    const errors = [];
    const waitClose = (promise, label) =>
      signal ? this.trackPending(promise, label) : settled(promise, label, 30_000);

    while (this.cursors.length > 0) {
      if (signal?.aborted) {
        errors.push(abortReason(signal, 'close cursor before store close'));
        break;
      }
      const cursor = this.cursors.shift();
      if (!cursor.closed) {
        cursor.closed = true;
        try {
          await waitClose(cursor.result.close(), 'close cursor before store close');
        } catch (err) {
          errors.push(err);
        }
      }
    }

    if (signal?.aborted) {
      errors.push(abortReason(signal, 'close dataset handle'));
      return errors;
    }

    const toClose = new Set(this.acquiredHandles);
    for (const list of this.handles.values()) {
      for (const h of list) toClose.add(h);
    }
    if (this.mainDs) toClose.add(this.mainDs);
    this.acquiredHandles.clear();
    this.handles.clear();
    this.mainDs = null;

    const results = await Promise.allSettled(
      [...toClose].map((h) => waitClose(h.close(), 'close dataset handle')),
    );
    for (const r of results) {
      if (r.status === 'rejected') errors.push(r.reason);
    }
    return errors;
  }

  async closeAllHandlesOrThrow(
    label = 'close handles before reopen',
    { signal = this.signal } = {},
  ) {
    const errors = await this.closeAllHandles({ signal });
    throwIfErrors(errors, label);
  }

  /** Verify every retained cursor row still reads its exact captured RDF terms. */
  verifyRetainedRows() {
    for (let i = 0; i < this.retainedRows.length; i++) {
      const entry = this.retainedRows[i];
      assertRowMatchesQuad(entry.row, entry.expectedQuad, `retainedRow[${i}](${entry.kind})`);
    }
  }

  /** Verify all modeled branches match the persistent store across every open handle. */
  async verifyAllBranches() {
    const listed = await this.settled(
      this.mainDs.branches.list(),
      'verifyAllBranches branches.list',
    );
    assert.deepEqual(
      listed.map((b) => b.name).sort(),
      this.branchList()
        .map((b) => b.name)
        .sort(),
      'branches.list mismatch',
    );
    for (const branch of this.branches.values()) {
      const meta = await this.settled(
        this.mainDs.branches.get(branch.name),
        `verifyAllBranches get(${branch.name})`,
      );
      assert.equal(meta.id, branch.id, `branch ${branch.name} id mismatch`);
      for (const h of this.handles.get(branch.id) ?? []) {
        assert.equal(
          (await this.settled(h.info(), `verifyAllBranches info(${branch.name})`)).head.seq,
          branch.head,
          `branch ${branch.name} head mismatch`,
        );
        assert.deepEqual(
          await this.readQuads(h),
          sorted(branch.quads),
          `branch ${branch.name} quads mismatch`,
        );
      }
    }
  }

  async verifyBranchSnapshots(branch) {
    const h = this.handleFor(branch.id);
    const listed = await this.settled(
      h.snapshots.list(),
      `verifyBranchSnapshots list(${branch.name})`,
    );
    assert.deepEqual(
      listed.map((s) => s.name).sort(),
      [...branch.snapshots.keys()].sort(),
      `snapshots.list mismatch on ${branch.name}`,
    );
    for (const [snapName, snap] of branch.snapshots) {
      const got = await this.settled(
        h.snapshots.get(snapName),
        `verifyBranchSnapshots get(${branch.name}, ${snapName})`,
      );
      assert.ok(got, `snapshot ${snapName} missing on ${branch.name}`);
      assert.equal(got.seq, snap.seq, `snapshot ${snapName} seq drifted`);
      const rows = await this.readQuads(h, { at: `snapshot:${snapName}` });
      assert.deepEqual(rows, sorted(snap.quads), `snapshot ${snapName} mutated on ${branch.name}`);
      const byCommit = await this.readQuads(h, { at: snap.seq });
      assert.deepEqual(
        byCommit,
        sorted(snap.quads),
        `commit ${snap.seq} mutated on ${branch.name}`,
      );
    }
  }

  async executeWrite(ds, writeKind, ns, n, options) {
    const qs = ns.map(quad);
    switch (writeKind) {
      case 'addAll':
        return ds.addAll(qs, options);
      case 'deleteAll':
        return ds.transaction((tx) => tx.deleteAll(qs), options);
      case 'updateInsert': {
        const q = quad(n);
        return ds.update(
          `INSERT DATA { <${q.subject.value}> <${q.predicate.value}> ${JSON.stringify(q.object.value)} }`,
          options,
        );
      }
      case 'updateDelete': {
        const q = quad(n);
        return ds.update(
          `DELETE DATA { <${q.subject.value}> <${q.predicate.value}> ${JSON.stringify(q.object.value)} }`,
          options,
        );
      }
      case 'tx':
        return ds.transaction(async (tx) => {
          await tx.addAll(qs);
          if (n % 3 === 0) await tx.delete(quad(n));
        }, options);
    }
  }

  predictWrite(before, writeKind, ns, n) {
    const next = new Set(before);
    switch (writeKind) {
      case 'addAll':
        for (const x of ns) next.add(x);
        return next;
      case 'deleteAll':
        for (const x of ns) next.delete(x);
        return next;
      case 'updateInsert':
        next.add(n);
        return next;
      case 'updateDelete':
        next.delete(n);
        return next;
      case 'tx':
        for (const x of ns) next.add(x);
        if (n % 3 === 0) next.delete(n);
        return next;
    }
  }

  async step(a) {
    this.checkActive();
    switch (a.op) {
      case 'writeValid': {
        const branch = this.pickBranch(a.branchIdx);
        const h = this.handleFor(branch.id, a.targetIdx);
        const prevHead = branch.head;
        const prevKey = this.commitKey(branch.id, prevHead);
        const nextQuads = this.predictWrite(branch.quads, a.writeKind, a.ns, a.n);
        const changed = !sameSet(branch.quads, nextQuads);

        const res = await this.settled(
          this.executeWrite(h, a.writeKind, a.ns, a.n, { ifHead: prevHead }),
          `writeValid(${a.writeKind})`,
        );
        const info = await this.settled(h.info(), 'writeValid info');
        if (changed) {
          assert.ok(info.head.seq > prevHead, 'mutating write must advance head');
          if (res?.receipt) {
            assert.equal(res.receipt.committed, true);
            assert.equal(res.receipt.commit.seq, info.head.seq);
          }
          branch.head = info.head.seq;
          branch.quads = nextQuads;
          this.recordCommit(branch.id, branch.head, [prevKey], branch.quads);
          this.seen('writeValid');
        } else {
          assert.equal(info.head.seq, prevHead, 'no-op write should not advance head');
        }
        // Check branch isolation: another handle on this branch sees the new state,
        // and other branches did not change.
        assert.deepEqual(await this.readQuads(h), sorted(branch.quads));
        this.verifyRetainedRows();
        return;
      }

      case 'writeStale': {
        const branch = this.pickBranch(a.branchIdx);
        const h = this.handleFor(branch.id, a.targetIdx);
        const stale =
          a.staleDelta === 'minus1' && branch.head > 0n
            ? branch.head - 1n
            : a.staleDelta === 'zero' && branch.head > 0n
              ? 0n
              : branch.head + 1n;
        assert.notEqual(stale, branch.head);

        await this.settled(
          assert.rejects(
            this.executeWrite(h, a.writeKind, a.ns, a.n, { ifHead: stale }),
            ConflictError,
          ),
          'writeStale',
        );
        // Stale precondition must leave both head and quads completely untouched.
        const info = await this.settled(h.info(), 'writeStale info');
        assert.equal(info.head.seq, branch.head, 'stale ifHead advanced head');
        assert.deepEqual(
          await this.readQuads(h),
          sorted(branch.quads),
          'stale ifHead mutated quads',
        );
        this.seen('writeStale');
        return;
      }

      case 'createBranch': {
        const source = this.pickBranch(a.branchIdx);
        const existing = this.branchList().find((b) => b.name === a.branchName);
        if (existing) {
          await this.settled(
            assert.rejects(
              this.mainDs.branches.create(a.branchName, { from: source.name }),
              SparklesError,
            ),
            'duplicate createBranch',
          );
          return;
        }

        // Branch from either head or an existing snapshot on source.
        let atOpt = 'head';
        let baseSeq = source.head;
        let baseQuads = new Set(source.quads);
        const snapNames = [...source.snapshots.keys()];
        if (a.useHistorical && snapNames.length > 0) {
          const snapName = snapNames[a.targetIdx % snapNames.length];
          const snap = source.snapshots.get(snapName);
          atOpt = `snapshot:${snapName}`;
          baseSeq = snap.seq;
          baseQuads = new Set(snap.quads);
        }

        const created = await this.settled(
          this.mainDs.branches.create(a.branchName, { from: source.name, at: atOpt }),
          'createBranch',
        );
        assert.equal(created.name, a.branchName);
        this.branchOrigins.set(created.id, { branchId: source.id, seq: baseSeq });
        const handles = [];
        this.handles.set(created.id, handles);
        const h1 = await this.acquireDataset(this.mainDs.branch(a.branchName), 'open new branch');
        handles.push(h1);
        if (a.extraHandle) {
          // Multiple handles to the same branch.
          handles.push(
            await this.acquireDataset(this.mainDs.branch(a.branchName), 'open alias branch handle'),
          );
        }
        const branchHead = (await this.settled(h1.info(), 'new branch info')).head.seq;
        const model = {
          id: created.id,
          name: a.branchName,
          head: branchHead,
          quads: baseQuads,
          snapshots: new Map(),
        };
        this.branches.set(created.id, model);
        this.recordCommit(created.id, branchHead, [this.commitKey(source.id, baseSeq)], baseQuads);
        assert.deepEqual(await this.readQuads(h1), sorted(baseQuads));
        this.seen('createBranch');
        return;
      }

      case 'renameBranch': {
        const target = this.pickBranch(a.branchIdx, { excludeMain: true });
        if (!target) return;
        const desired = a.branchName;
        if (desired === target.name) return;
        const conflict = this.branchList().some((b) => b.name === desired);
        if (conflict) {
          await this.settled(
            assert.rejects(this.mainDs.branches.rename(target.name, desired), SparklesError),
            'conflicting renameBranch',
          );
          return;
        }
        const oldName = target.name;
        const renamed = await this.settled(
          this.mainDs.branches.rename(oldName, desired),
          'renameBranch',
        );
        assert.equal(renamed.id, target.id);
        assert.equal(renamed.name, desired);
        target.name = desired;

        // Old name is gone; new name resolves; existing handles & fresh handle agree.
        await this.settled(
          assert.rejects(this.mainDs.branches.get(oldName), NotFoundError),
          'renameBranch old name gone',
        );
        const fresh = await this.acquireDataset(this.mainDs.branch(desired), 'open renamed branch');
        try {
          assert.deepEqual(await this.readQuads(fresh), sorted(target.quads));
          assert.deepEqual(await this.readQuads(this.handleFor(target.id)), sorted(target.quads));
        } finally {
          await this.releaseDataset(fresh, 'close renamed branch');
        }
        this.seen('renameBranch');
        return;
      }

      case 'mergeBranch': {
        const all = this.branchList();
        if (all.length < 2) return;
        const source = all[a.branchIdx % all.length];
        const target = all[(a.branchIdx + 1 + (a.targetIdx % (all.length - 1))) % all.length];
        assert.notEqual(source.id, target.id);

        const srcBefore = new Set(source.quads);
        const tgtBefore = new Set(target.quads);
        const tgtHeadBefore = target.head;
        const srcKey = this.commitKey(source.id, source.head);
        const tgtKey = this.commitKey(target.id, target.head);
        const lcas = findLcas(this.commits, tgtKey, srcKey);
        const prediction =
          lcas.length === 1
            ? predictMerge(
                lcas[0],
                srcKey,
                this.commits.get(lcas[0]).quads,
                tgtBefore,
                srcBefore,
                a.mergeScope,
              )
            : null;

        const result = await this.settled(
          this.mainDs.branches.merge(source.name, target.name, { scope: a.mergeScope }),
          `merge(${source.name}->${target.name}, ${a.mergeScope})`,
        );

        const targetHandle = this.handleFor(target.id);
        const sourceHandle = this.handleFor(source.id);
        const afterTargetQuads = new Set(await this.readQuads(targetHandle));
        const afterTargetHead = (await this.settled(targetHandle.info(), 'target info after merge'))
          .head.seq;

        // Source branch must never be mutated by merging into target.
        assert.deepEqual(
          await this.readQuads(sourceHandle),
          sorted(srcBefore),
          'merge mutated source',
        );

        if (prediction) {
          if (prediction.kind === 'upToDate') {
            assert.equal(result.upToDate, true, 'expected upToDate merge');
            assert.equal(result.merged, false, 'upToDate merge must not set merged');
          } else if (prediction.kind === 'conflict') {
            assert.equal(result.merged, false, 'expected conflicting merge');
            assert.ok(!result.upToDate, 'conflicting merge must not report upToDate');
            assert.ok(result.conflicts, 'conflicting merge must return conflict report');
            assert.equal(
              Number(result.conflicts.conflicts),
              prediction.cells.length,
              'conflict count mismatch',
            );
            const gotCells = result.conflicts.cells
              .map((c) => ({ graph: c.graph, subject: c.subject, predicate: c.predicate }))
              .sort(compareCells);
            assert.deepEqual(gotCells, prediction.cells, 'conflicting cells mismatch');
          } else {
            assert.equal(result.merged, true, `expected merged outcome (${a.mergeScope})`);
            assert.ok(!result.upToDate, 'merged outcome must not report upToDate');
            assert.ok(!result.conflicts, 'merged outcome must not report conflicts');
            assert.ok(afterTargetHead > tgtHeadBefore, 'merge commit must advance target head');
            assert.deepEqual(
              sorted(afterTargetQuads),
              sorted(prediction.expected),
              `3-way merge mismatch (${a.mergeScope})`,
            );
          }
        }

        if (result.upToDate) {
          assert.equal(result.merged, false);
          assert.deepEqual(sorted(afterTargetQuads), sorted(tgtBefore), 'upToDate mutated target');
          assert.equal(afterTargetHead, tgtHeadBefore);
          this.seen('merge:upToDate');
        } else if (!result.merged) {
          // Conflict under predicate/cell scope: target must remain completely unchanged.
          assert.ok(result.conflicts, 'unmerged non-upToDate merge must report conflicts');
          assert.equal(a.mergeScope, 'predicate', 'quad-scope merge unexpectedly conflicted');
          assert.equal(afterTargetHead, tgtHeadBefore, 'conflicting merge advanced target head');
          assert.deepEqual(
            sorted(afterTargetQuads),
            sorted(tgtBefore),
            'conflicting merge mutated target',
          );
          this.seen('merge:conflict');
        } else {
          assert.equal(result.merged, true);
          assert.ok(afterTargetHead > tgtHeadBefore, 'merge commit must advance target head');
          target.head = afterTargetHead;
          target.quads = afterTargetQuads;
          this.recordCommit(target.id, target.head, [tgtKey, srcKey], target.quads);
          this.seen('merge:merged');
        }
        return;
      }

      case 'createSnapshot': {
        const branch = this.pickBranch(a.branchIdx);
        const h = this.handleFor(branch.id);
        const existing = branch.snapshots.get(a.snapName);
        if (existing) {
          if (existing.seq === branch.head) {
            const res = await this.settled(h.snapshots.create(a.snapName), 'idempotent snapshot');
            assert.equal(res.created, false);
            assert.equal(res.snapshot.seq, existing.seq);
          } else {
            await this.settled(
              assert.rejects(h.snapshots.create(a.snapName), ConflictError),
              'conflicting snapshot name',
            );
          }
          return;
        }
        const res = await this.settled(h.snapshots.create(a.snapName), 'createSnapshot');
        assert.equal(res.created, true);
        assert.equal(res.snapshot.seq, branch.head);
        branch.snapshots.set(a.snapName, { seq: branch.head, quads: new Set(branch.quads) });
        assert.deepEqual(
          await this.readQuads(h, { at: `snapshot:${a.snapName}` }),
          sorted(branch.quads),
        );
        this.seen('createSnapshot');
        return;
      }

      case 'verifySnapshots': {
        for (const branch of this.branches.values()) {
          await this.verifyBranchSnapshots(branch);
        }
        this.seen('verifySnapshots');
        return;
      }

      case 'backupAndRestore': {
        // Create a backup of main or a branch handle if this name hasn't been used yet.
        if (!this.backups.has(a.backupName)) {
          const branch = this.pickBranch(a.branchIdx);
          const h = this.handleFor(branch.id);
          const created = await this.trackPending(
            h.backups(this.repo).create(a.backupName, { datasetName: 'hist' }),
            `backup create (${branch.name})`,
          );
          assert.equal(created.dataset.id, h.id);
          this.backups.set(a.backupName, {
            isBranch: branch.name !== 'main',
            sourceId: h.id,
            head: branch.head,
            quads: new Set(branch.quads),
          });
          this.seen(branch.name === 'main' ? 'backup:main' : 'backup:branch');
        }

        // Restore a captured backup into a fresh directory and verify capture-time fidelity.
        const names = [...this.backups.keys()];
        const chosenName = names[a.targetIdx % names.length];
        const expected = this.backups.get(chosenName);
        const freshDir = join(this.rootDir, `restored-${++this.restoreSeq}`);
        const report = await this.trackPending(
          this.repo.restoreToDir(chosenName, freshDir),
          'restoreToDir',
        );
        const restored = await this.acquireDataset(Dataset.open(freshDir), 'open restored dataset');
        try {
          assert.equal(restored.id, report.datasetId, 'restored datasetId mismatch');
          if (expected.isBranch) {
            assert.notEqual(
              restored.id,
              expected.sourceId,
              'restored branch backup must fork a new datasetId',
            );
            assert.ok(report.forkedFrom, 'restored branch backup must record forkedFrom');
          } else {
            assert.equal(
              restored.id,
              expected.sourceId,
              'restoreToDir of main should preserve datasetId',
            );
            assert.equal(report.forkedFrom, null);
          }
          assert.equal(
            (await this.settled(restored.info(), 'restored info')).head.seq,
            expected.head,
            `restored backup ${chosenName} head seq mismatch`,
          );
          assert.deepEqual(
            await this.readQuads(restored),
            sorted(expected.quads),
            `restored backup ${chosenName} quads mismatch`,
          );
          // Mutating the restored directory must remain completely isolated from the live store.
          const probe = factory.quad(
            factory.namedNode('urn:restore-probe'),
            factory.namedNode('urn:p'),
            factory.literal('isolated'),
          );
          assert.equal(await this.settled(restored.add(probe), 'restored probe add'), true);
          assert.equal(
            await this.settled(this.mainDs.has(probe), 'mainDs probe has'),
            false,
            'restored write leaked to live store',
          );
        } finally {
          await this.releaseDataset(restored, 'close restored dataset');
        }
        this.seen('restore');
        return;
      }

      case 'openCursor': {
        const branch = this.pickBranch(a.branchIdx);
        const h = this.handleFor(branch.id, a.targetIdx);
        const customFactory = a.customFactory
          ? {
              namedNode: (v) => factory.namedNode(v),
              blankNode: (v) => factory.blankNode(v),
              literal: (...args) => factory.literal(...args),
              variable: (v) => factory.variable(v),
              defaultGraph: () => factory.defaultGraph(),
              quad: (...args) => factory.quad(...args),
            }
          : undefined;
        const queryOpts = {
          execution: 'streaming',
          batchSize: a.batchSize,
          batchBytes: a.batchBytes,
          ...(customFactory ? { factory: customFactory } : {}),
        };
        const cursor = await this.acquireCursor(
          a.cursorKind === 'select'
            ? h.select(SELECT, queryOpts)
            : h.construct(CONSTRUCT, queryOpts),
          `open ${a.cursorKind} cursor`,
          {
            kind: a.cursorKind,
            branchId: branch.id,
            expected: new Set(branch.quads),
            seen: new Set(),
          },
        );
        // Pull one row immediately to seed retained rows from the first batch.
        await this.pullOne(cursor);
        this.seen('openCursor');
        return;
      }

      case 'pullCursor': {
        const open = this.cursors.filter((c) => !c.closed);
        if (!open.length) return this.step({ ...a, op: 'openCursor' });
        const cursor = open[a.cursorIdx % open.length];
        if (a.closeEarly) {
          cursor.closed = true;
          const ret = await this.trackPending(cursor.result.return(), 'cursor early return');
          assert.equal(ret.done, true);
          this.seen('cursorEarlyClose');
        } else {
          await this.pullOne(cursor);
          if (!cursor.closed) await this.pullOne(cursor);
        }
        this.verifyRetainedRows();
        return;
      }

      case 'closeAndReopen': {
        await this.closeAllHandlesOrThrow('close handles before reopen');
        await this.openStore();
        await this.verifyAllBranches();
        for (const branch of this.branches.values()) {
          await this.verifyBranchSnapshots(branch);
        }
        this.verifyRetainedRows();
        this.seen('closeAndReopen');
        return;
      }
    }
  }

  async pullOne(cursor) {
    if (cursor.closed) return;
    const step = await this.settled(cursor.result.next(), `cursor(${cursor.kind}).next`);
    if (step.done) {
      cursor.closed = true;
      assert.deepEqual(
        sorted(cursor.seen),
        sorted(cursor.expected),
        'cursor ended without returning its full point-in-time snapshot',
      );
      this.seen('cursorDrained');
      return;
    }
    const row = step.value;
    const n = valueN(row, `cursor(${cursor.kind})`);
    assert.ok(cursor.expected.has(n), `cursor returned row ${n} outside its snapshot`);
    assert.ok(!cursor.seen.has(n), `cursor returned duplicate row ${n}`);
    cursor.seen.add(n);

    // Retain the raw Bindings/Quad row across subsequent batches, writes, closes & reopens.
    const expectedQuad = quad(n);
    assertRowMatchesQuad(row, expectedQuad, `cursor(${cursor.kind}) initial`);
    this.retainedRows.push({
      row,
      kind: cursor.kind,
      expectedQuad,
    });
    this.seen('retainedRow');
  }
}

async function cleanupTrial(trial, onUnhandled) {
  trial.stopped = true;
  if (trial.rootDir && !trial.cleanupDir) {
    trial.cleanupDir = trial.rootDir;
  }
  const errors = [];
  try {
    try {
      errors.push(...(await trial.closeAllHandles()));
    } catch (err) {
      errors.push(err);
    }
    if (trial.repo) {
      const repo = trial.repo;
      trial.repo = null;
      try {
        await settled(repo.close(), 'Repository.close');
      } catch (err) {
        errors.push(err);
      }
    }
    if (trial.pendingAcquisitions.size > 0) {
      const pending = [...trial.pendingAcquisitions];
      await Promise.allSettled(
        pending.map((entry) =>
          settled(entry.promise, `pending ${entry.label}`, 5_000).catch((err) => {
            console.error(`pending acquisition cleanup timed out (${entry.label}):`, err);
          }),
        ),
      );
    }
    if (trial.rootDir) {
      const dir = trial.rootDir;
      trial.rootDir = null;
      trial.cleanupDir = dir;
      trial.cleanupDone = true;
      try {
        await rmWithRetry(dir);
      } catch (err) {
        errors.push(err);
      }
    } else {
      trial.cleanupDone = true;
    }
    await turn();
    await turn();
  } finally {
    process.off('unhandledRejection', onUnhandled);
  }
  return errors;
}

propTest(
  'persistent store history, snapshots, branches, backups and retained cursors agree with model',
  {
    seed: 20261230,
    failureDir: 'none',
    maxRuns: 10,
    maxShrinkTrials: 100,
    profile: 'disk',
    timeout: 300_000,
  },
  property(sequenceGen, async (actions, cx) => {
    const unhandled = [];
    const onUnhandled = (e) => unhandled.push(e);
    process.on('unhandledRejection', onUnhandled);
    const beforeTimers = timers();

    const trial = new HistoryTrial(activeTestSignal);
    let bodyError = null;
    let cleanupErrors = [];

    try {
      trial.checkActive();
      const createdDir = await trial.trackPending(
        mkdtemp(join(tmpdir(), 'sparkles-history-')),
        'mkdtemp',
        { disposeFn: (dir) => rmWithRetry(dir) },
      );
      trial.rootDir = createdDir;
      trial.cleanupDir = createdDir;
      const resolvedDir = await trial.settled(realpath(createdDir), 'realpath');
      trial.rootDir = resolvedDir;
      trial.cleanupDir = resolvedDir;
      trial.storeDir = join(trial.rootDir, 'store');
      trial.repoDir = join(trial.rootDir, 'repo');

      await trial.acquireRepo(
        Repository.open({ name: 'hist-repo', type: 'fs', path: trial.repoDir }),
        'Repository.open',
      );
      await trial.openStore();

      for (const action of actions) {
        trial.checkActive();
        await trial.step(action);
      }

      // Final full verification: drain any remaining open cursors, verify all branches,
      // snapshots, retained rows, and one final close + reopen cycle.
      for (const cursor of trial.cursors) {
        while (!cursor.closed) {
          trial.checkActive();
          await trial.pullOne(cursor);
        }
      }
      await trial.verifyAllBranches();
      for (const branch of trial.branches.values()) {
        await trial.verifyBranchSnapshots(branch);
      }
      trial.verifyRetainedRows();

      await trial.closeAllHandlesOrThrow('close handles before final reopen');
      await trial.openStore();
      await trial.verifyAllBranches();
      for (const branch of trial.branches.values()) {
        await trial.verifyBranchSnapshots(branch);
      }
      trial.verifyRetainedRows();
    } catch (err) {
      bodyError = err;
      throw err;
    } finally {
      cleanupErrors = await cleanupTrial(trial, onUnhandled);
      if (bodyError && cleanupErrors.length > 0) {
        for (const err of cleanupErrors) console.error('trial cleanup error:', err);
      }
    }

    throwIfErrors(cleanupErrors, 'trial cleanup failed');
    assert.deepEqual(unhandled, [], 'unhandled rejection');
    assert.equal(timers(), beforeTimers, 'leaked timer');
    for (const event of trial.events) cx.collect(event);
  })
    .cover('writeValid', 50)
    .cover('writeStale', 30)
    .cover('createBranch', 30)
    .cover('createSnapshot', 30)
    .cover('restore', 30)
    .cover('closeAndReopen', 30)
    .cover('retainedRow', 30),
);

test('branch merge oracle regression covers clean merges, conflicts, up-to-date merges and inherited normalization', async (t) => {
  const unhandled = [];
  const onUnhandled = (e) => unhandled.push(e);
  process.on('unhandledRejection', onUnhandled);
  const beforeTimers = timers();

  const trial = new HistoryTrial(t.signal);
  let bodyError = null;
  let cleanupErrors = [];

  try {
    trial.checkActive();
    const createdDir = await trial.trackPending(
      mkdtemp(join(tmpdir(), 'sparkles-merge-reg-')),
      'mkdtemp',
      { disposeFn: (dir) => rmWithRetry(dir) },
    );
    trial.rootDir = createdDir;
    trial.cleanupDir = createdDir;
    const resolvedDir = await trial.settled(realpath(createdDir), 'realpath');
    trial.rootDir = resolvedDir;
    trial.cleanupDir = resolvedDir;
    trial.storeDir = join(trial.rootDir, 'store');
    trial.repoDir = join(trial.rootDir, 'repo');

    await trial.openStore();
    // Seed base quad 0 on main and snapshot it as `s1`.
    await trial.step({
      op: 'writeValid',
      branchIdx: 0,
      targetIdx: 0,
      writeKind: 'addAll',
      ns: [0],
      n: 0,
    });
    await trial.step({ op: 'createSnapshot', branchIdx: 0, snapName: 's1' });
    // Advance main with quad 1 (different cell) and quad 2 (different cell).
    await trial.step({
      op: 'writeValid',
      branchIdx: 0,
      targetIdx: 0,
      writeKind: 'addAll',
      ns: [1, 2],
      n: 1,
    });

    // Branch `dev` from historical snapshot `s1` (inherited commit normalization!).
    await trial.step({
      op: 'createBranch',
      branchIdx: 0,
      targetIdx: 0,
      branchName: 'dev',
      useHistorical: true,
      extraHandle: false,
    });
    // Merging `dev` (still at main's `s1`) into `main` must be predicted as upToDate.
    const mainBranch = trial.branches.get(trial.mainId);
    const devBranch = trial.branchList().find((b) => b.name === 'dev');
    assert.ok(devBranch);
    assert.equal(
      trial.commitKey(devBranch.id, devBranch.head),
      trial.commitKey(mainBranch.id, mainBranch.snapshots.get('s1').seq),
      'inherited branch head must normalize to upstream snapshot commit',
    );
    await trial.step({
      op: 'mergeBranch',
      branchIdx: trial.branchList().indexOf(devBranch),
      targetIdx: 0,
      mergeScope: 'predicate',
    });
    assert.ok(trial.events.has('merge:upToDate'));

    // Edit same cell `(urn:s0, urn:p1)` with variant pair `(4, 12)` to trigger a genuine conflict.
    await trial.step({
      op: 'writeValid',
      branchIdx: trial.branchList().indexOf(mainBranch),
      targetIdx: 0,
      writeKind: 'addAll',
      ns: [4],
      n: 4,
    });
    await trial.step({
      op: 'writeValid',
      branchIdx: trial.branchList().indexOf(devBranch),
      targetIdx: 0,
      writeKind: 'addAll',
      ns: [12],
      n: 12,
    });

    // Predicate-scope merge must predict and match the exact conflicting cell `<urn:s0>, <urn:p1>`.
    const srcKey = trial.commitKey(devBranch.id, devBranch.head);
    const tgtKey = trial.commitKey(mainBranch.id, mainBranch.head);
    const lcas = findLcas(trial.commits, tgtKey, srcKey);
    assert.equal(lcas.length, 1);
    const conflictPred = predictMerge(
      lcas[0],
      srcKey,
      trial.commits.get(lcas[0]).quads,
      mainBranch.quads,
      devBranch.quads,
      'predicate',
    );
    assert.equal(conflictPred.kind, 'conflict');
    assert.deepEqual(conflictPred.cells, [
      { graph: null, subject: '<urn:s0>', predicate: '<urn:p1>' },
    ]);
    await trial.step({
      op: 'mergeBranch',
      branchIdx: trial.branchList().indexOf(devBranch),
      targetIdx: 0,
      mergeScope: 'predicate',
    });

    // Quad-scope merge of the same branches resolves cleanly with both variants 4 and 12.
    await trial.step({
      op: 'mergeBranch',
      branchIdx: trial.branchList().indexOf(devBranch),
      targetIdx: 0,
      mergeScope: 'quad',
    });
    assert.ok(mainBranch.quads.has(4) && mainBranch.quads.has(12));

    // Equal non-ancestor edits on both sides (non-squash predicate merge records merge commit).
    await trial.step({
      op: 'createBranch',
      branchIdx: trial.branchList().indexOf(mainBranch),
      targetIdx: 0,
      branchName: 'alt',
      useHistorical: false,
      extraHandle: false,
    });
    const altBranch = trial.branchList().find((b) => b.name === 'alt');
    assert.ok(altBranch);
    await trial.step({
      op: 'writeValid',
      branchIdx: trial.branchList().indexOf(mainBranch),
      targetIdx: 0,
      writeKind: 'addAll',
      ns: [5],
      n: 5,
    });
    await trial.step({
      op: 'writeValid',
      branchIdx: trial.branchList().indexOf(altBranch),
      targetIdx: 0,
      writeKind: 'addAll',
      ns: [5],
      n: 5,
    });
    const altIdx = trial.branchList().indexOf(altBranch);
    const mainIdx = trial.branchList().indexOf(mainBranch);
    const targetOffset =
      (mainIdx - altIdx - 1 + trial.branchList().length) % trial.branchList().length;
    await trial.step({
      op: 'mergeBranch',
      branchIdx: altIdx,
      targetIdx: targetOffset,
      mergeScope: 'predicate',
    });

    assert.ok(trial.events.has('merge:upToDate'));
    assert.ok(trial.events.has('merge:conflict'));
    assert.ok(trial.events.has('merge:merged'));
  } catch (err) {
    bodyError = err;
    throw err;
  } finally {
    cleanupErrors = await cleanupTrial(trial, onUnhandled);
    if (bodyError && cleanupErrors.length > 0) {
      for (const err of cleanupErrors) console.error('regression cleanup error:', err);
    }
  }

  throwIfErrors(cleanupErrors, 'regression cleanup failed');
  assert.deepEqual(unhandled, [], 'unhandled rejection');
  assert.equal(timers(), beforeTimers, 'leaked timer');
});

test('trackPending disposes resource and stays tracked when abort and resolve occur in the same turn', async () => {
  const unhandled = [];
  const onUnhandled = (e) => unhandled.push(e);
  process.on('unhandledRejection', onUnhandled);
  const beforeTimers = timers();

  try {
    for (const order of ['abort-first', 'resolve-first']) {
      const controller = new AbortController();
      const trial = new HistoryTrial(controller.signal);
      let resolveAcq;
      const acquisition = new Promise((resolve) => {
        resolveAcq = resolve;
      });
      let finishDispose;
      let disposeCalls = 0;
      let registered = false;
      let pendingDuringDispose = 0;
      const fakeResource = { id: order, disposed: false };

      const wait = trial.trackPending(acquisition, `same-turn-${order}`, {
        registerFn: () => {
          registered = true;
        },
        disposeFn: async (res) => {
          disposeCalls += 1;
          pendingDuringDispose = trial.pendingAcquisitions.size;
          await new Promise((resolve) => {
            finishDispose = resolve;
          });
          res.disposed = true;
        },
      });

      const reason = new Error(`aborted ${order}`);
      if (order === 'abort-first') {
        controller.abort(reason);
        resolveAcq(fakeResource);
      } else {
        resolveAcq(fakeResource);
        controller.abort(reason);
      }

      // Let microtasks enter `disposeFn`, verifying the entry stays tracked until disposal finishes.
      await turn();
      assert.equal(registered, false, `${order}: resource ownership must not transfer`);
      assert.equal(disposeCalls, 1, `${order}: resource disposal must start exactly once`);
      assert.equal(
        pendingDuringDispose,
        1,
        `${order}: acquisition must remain in pendingAcquisitions while disposing`,
      );
      assert.equal(
        trial.pendingAcquisitions.size,
        1,
        `${order}: pendingAcquisitions must not drop entry before disposal completes`,
      );

      finishDispose();
      await assert.rejects(wait, (err) => err === reason);
      assert.equal(fakeResource.disposed, true, `${order}: resource must be disposed`);
      assert.equal(disposeCalls, 1, `${order}: resource must be disposed exactly once`);
      assert.equal(
        trial.pendingAcquisitions.size,
        0,
        `${order}: pendingAcquisitions must drain cleanly`,
      );
    }

    await turn();
    assert.deepEqual(unhandled, [], 'unhandled rejection');
    assert.equal(timers(), beforeTimers, 'leaked timer');
  } finally {
    process.off('unhandledRejection', onUnhandled);
  }
});
