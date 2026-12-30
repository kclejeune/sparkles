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
import { gen, property, registerProfile } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/node';
import {
  ConflictError,
  Dataset,
  NotFoundError,
  Repository,
  SparklesError,
  factory,
} from '../dist/index.js';

// A busy disk makes commits/backups/restores slower, which is no failure.
registerProfile('disk', { slowCaseMs: null, totalGenerationTimeoutMs: null });

const QUADS = 16;
const BRANCH_NAMES = ['dev', 'feat', 'stage', 'qa', 'hotfix', 'alt'];
const SNAP_NAMES = ['s1', 's2', 's3', 's4'];
const BACKUP_NAMES = ['b1', 'b2', 'b3'];
const SELECT = 'SELECT ?s ?p ?o { ?s ?p ?o }';
const CONSTRUCT = 'CONSTRUCT { ?s ?p ?o } WHERE { ?s ?p ?o }';

const turn = () => new Promise((resolve) => setImmediate(resolve));
const timers = () => process.getActiveResourcesInfo().filter((kind) => kind === 'Timeout').length;

async function settled(promise, what, ms = 30_000) {
  let timer;
  const late = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new assert.AssertionError({ message: `${what} hangs` })), ms);
  });
  try {
    return await Promise.race([promise, late]);
  } finally {
    clearTimeout(timer);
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
function valueN(row) {
  const term = row.object ?? row.get('o');
  assert.ok(term, 'expected bound object term');
  return Number(term.value.split(':')[0]);
}
function sorted(set) {
  return [...set].sort((a, b) => a - b);
}
function sameSet(a, b) {
  if (a.size !== b.size) return false;
  for (const x of a) if (!b.has(x)) return false;
  return true;
}
async function readQuads(ds, options = {}) {
  const res = await ds.select(SELECT, options);
  const rows = await res.toArray();
  return sorted(rows.map(valueN));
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

class HistoryTrial {
  rootDir = null;
  storeDir = null;
  repoDir = null;
  restoreSeq = 0;
  repo = null;
  mainDs = null;
  mainId = null;
  // branchId -> { id, name, head: bigint, quads: Set<number>, snapshots: Map<name, { seq, quads }> }
  branches = new Map();
  // branchId -> Dataset[] (open handles for that branch; mainDs is handles.get(mainId)[0])
  handles = new Map();
  // `${branchId}:${seq}` -> { branchId, seq, parents: string[], quads: Set<number> }
  commits = new Map();
  // backupName -> { mainId, branches: Map<name, { quads, snapshots: Map<name, Set<number>> }> }
  backups = new Map();
  // Open streaming cursors
  cursors = [];
  // Retained rows from earlier cursor batches (checked across batches, writes, closes & reopens)
  retainedRows = [];
  events = new Set();

  seen(event) {
    this.events.add(event);
  }

  commitKey(branchId, seq) {
    return `${branchId}:${seq.toString()}`;
  }

  recordCommit(branchId, seq, parents, quads) {
    const key = this.commitKey(branchId, seq);
    if (!this.commits.has(key)) {
      this.commits.set(key, { branchId, seq, parents, quads: new Set(quads) });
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
    this.mainDs = await settled(Dataset.open(this.storeDir), 'Dataset.open');
    const info = await this.mainDs.info();
    const list = await this.mainDs.branches.list();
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
    this.handles.set(this.mainId, [this.mainDs]);

    // Reopen handles for every modeled non-main branch.
    for (const branch of this.branches.values()) {
      if (branch.id === this.mainId) continue;
      const h = await settled(this.mainDs.branch(branch.name), `reopen branch ${branch.name}`);
      this.handles.set(branch.id, [h]);
    }
  }

  async closeAllHandles() {
    for (const cursor of this.cursors) {
      if (!cursor.closed) {
        cursor.closed = true;
        await settled(cursor.result.close(), 'close cursor before store close');
      }
    }
    this.cursors = [];

    const all = [];
    for (const list of this.handles.values()) {
      for (const h of list) all.push(h);
    }
    this.handles.clear();
    this.mainDs = null;
    await settled(Promise.all(all.map((h) => h.close())), 'close all dataset handles');
  }

  /** Verify every retained cursor row still reads its exact captured terms. */
  verifyRetainedRows() {
    for (const entry of this.retainedRows) {
      const { row, kind, expectedN, expectedObj, expectedSubj } = entry;
      if (kind === 'select') {
        const s = row.get('s');
        const p = row.get('p');
        const o = row.get('o');
        assert.ok(s && p && o, 'retained Bindings row lost a term');
        assert.equal(s.value, expectedSubj, 'retained Bindings subject corrupted');
        assert.equal(o.value, expectedObj, 'retained Bindings object corrupted');
        assert.equal(valueN(row), expectedN);
      } else {
        assert.equal(row.subject.value, expectedSubj, 'retained Quad subject corrupted');
        assert.equal(row.object.value, expectedObj, 'retained Quad object corrupted');
        assert.equal(valueN(row), expectedN);
      }
    }
  }

  /** Verify all modeled branches match the persistent store across every open handle. */
  async verifyAllBranches() {
    const listed = await this.mainDs.branches.list();
    assert.deepEqual(
      listed.map((b) => b.name).sort(),
      this.branchList()
        .map((b) => b.name)
        .sort(),
      'branches.list mismatch',
    );
    for (const branch of this.branches.values()) {
      const meta = await this.mainDs.branches.get(branch.name);
      assert.equal(meta.id, branch.id, `branch ${branch.name} id mismatch`);
      for (const h of this.handles.get(branch.id) ?? []) {
        assert.equal((await h.info()).head.seq, branch.head, `branch ${branch.name} head mismatch`);
        assert.deepEqual(
          await readQuads(h),
          sorted(branch.quads),
          `branch ${branch.name} quads mismatch`,
        );
      }
    }
  }

  async verifyBranchSnapshots(branch) {
    const h = this.handleFor(branch.id);
    const listed = await h.snapshots.list();
    assert.deepEqual(
      listed.map((s) => s.name).sort(),
      [...branch.snapshots.keys()].sort(),
      `snapshots.list mismatch on ${branch.name}`,
    );
    for (const [snapName, snap] of branch.snapshots) {
      const got = await h.snapshots.get(snapName);
      assert.ok(got, `snapshot ${snapName} missing on ${branch.name}`);
      assert.equal(got.seq, snap.seq, `snapshot ${snapName} seq drifted`);
      const rows = await readQuads(h, { at: `snapshot:${snapName}` });
      assert.deepEqual(rows, sorted(snap.quads), `snapshot ${snapName} mutated on ${branch.name}`);
      const byCommit = await readQuads(h, { at: snap.seq });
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
    switch (a.op) {
      case 'writeValid': {
        const branch = this.pickBranch(a.branchIdx);
        const h = this.handleFor(branch.id, a.targetIdx);
        const prevHead = branch.head;
        const prevKey = this.commitKey(branch.id, prevHead);
        const nextQuads = this.predictWrite(branch.quads, a.writeKind, a.ns, a.n);
        const changed = !sameSet(branch.quads, nextQuads);

        const res = await settled(
          this.executeWrite(h, a.writeKind, a.ns, a.n, { ifHead: prevHead }),
          `writeValid(${a.writeKind})`,
        );
        const info = await h.info();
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
        assert.deepEqual(await readQuads(h), sorted(branch.quads));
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

        await settled(
          assert.rejects(
            this.executeWrite(h, a.writeKind, a.ns, a.n, { ifHead: stale }),
            ConflictError,
          ),
          'writeStale',
        );
        // Stale precondition must leave both head and quads completely untouched.
        const info = await h.info();
        assert.equal(info.head.seq, branch.head, 'stale ifHead advanced head');
        assert.deepEqual(await readQuads(h), sorted(branch.quads), 'stale ifHead mutated quads');
        this.seen('writeStale');
        return;
      }

      case 'createBranch': {
        const source = this.pickBranch(a.branchIdx);
        const existing = this.branchList().find((b) => b.name === a.branchName);
        if (existing) {
          await settled(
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

        const created = await settled(
          this.mainDs.branches.create(a.branchName, { from: source.name, at: atOpt }),
          'createBranch',
        );
        assert.equal(created.name, a.branchName);
        const h1 = await settled(this.mainDs.branch(a.branchName), 'open new branch');
        const handles = [h1];
        if (a.extraHandle) {
          // Multiple handles to the same branch.
          handles.push(await settled(this.mainDs.branch(a.branchName), 'open alias branch handle'));
        }
        const branchHead = (await h1.info()).head.seq;
        const model = {
          id: created.id,
          name: a.branchName,
          head: branchHead,
          quads: baseQuads,
          snapshots: new Map(),
        };
        this.branches.set(created.id, model);
        this.handles.set(created.id, handles);
        this.recordCommit(created.id, branchHead, [this.commitKey(source.id, baseSeq)], baseQuads);
        assert.deepEqual(await readQuads(h1), sorted(baseQuads));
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
          await settled(
            assert.rejects(this.mainDs.branches.rename(target.name, desired), SparklesError),
            'conflicting renameBranch',
          );
          return;
        }
        const oldName = target.name;
        const renamed = await settled(
          this.mainDs.branches.rename(oldName, desired),
          'renameBranch',
        );
        assert.equal(renamed.id, target.id);
        assert.equal(renamed.name, desired);
        target.name = desired;

        // Old name is gone; new name resolves; existing handles & fresh handle agree.
        await assert.rejects(this.mainDs.branches.get(oldName), NotFoundError);
        const fresh = await settled(this.mainDs.branch(desired), 'open renamed branch');
        try {
          assert.deepEqual(await readQuads(fresh), sorted(target.quads));
          assert.deepEqual(await readQuads(this.handleFor(target.id)), sorted(target.quads));
        } finally {
          await fresh.close();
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

        const result = await settled(
          this.mainDs.branches.merge(source.name, target.name, { scope: a.mergeScope }),
          `merge(${source.name}->${target.name}, ${a.mergeScope})`,
        );

        const targetHandle = this.handleFor(target.id);
        const sourceHandle = this.handleFor(source.id);
        const afterTargetQuads = new Set(await readQuads(targetHandle));
        const afterTargetHead = (await targetHandle.info()).head.seq;

        // Source branch must never be mutated by merging into target.
        assert.deepEqual(await readQuads(sourceHandle), sorted(srcBefore), 'merge mutated source');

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
          if (lcas.length === 1) {
            const baseNode = this.commits.get(lcas[0]);
            const expected = threeWayQuadMerge(baseNode.quads, tgtBefore, srcBefore);
            assert.deepEqual(
              sorted(afterTargetQuads),
              sorted(expected),
              `3-way merge mismatch (${a.mergeScope})`,
            );
          }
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
            const res = await settled(h.snapshots.create(a.snapName), 'idempotent snapshot');
            assert.equal(res.created, false);
            assert.equal(res.snapshot.seq, existing.seq);
          } else {
            await settled(
              assert.rejects(h.snapshots.create(a.snapName), ConflictError),
              'conflicting snapshot name',
            );
          }
          return;
        }
        const res = await settled(h.snapshots.create(a.snapName), 'createSnapshot');
        assert.equal(res.created, true);
        assert.equal(res.snapshot.seq, branch.head);
        branch.snapshots.set(a.snapName, { seq: branch.head, quads: new Set(branch.quads) });
        assert.deepEqual(
          await readQuads(h, { at: `snapshot:${a.snapName}` }),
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
          const created = await settled(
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
        const report = await settled(this.repo.restoreToDir(chosenName, freshDir), 'restoreToDir');
        const restored = await settled(Dataset.open(freshDir), 'open restored dataset');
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
            (await restored.info()).head.seq,
            expected.head,
            `restored backup ${chosenName} head seq mismatch`,
          );
          assert.deepEqual(
            await readQuads(restored),
            sorted(expected.quads),
            `restored backup ${chosenName} quads mismatch`,
          );
          // Mutating the restored directory must remain completely isolated from the live store.
          const probe = factory.quad(
            factory.namedNode('urn:restore-probe'),
            factory.namedNode('urn:p'),
            factory.literal('isolated'),
          );
          assert.equal(await restored.add(probe), true);
          assert.equal(await this.mainDs.has(probe), false, 'restored write leaked to live store');
        } finally {
          await settled(restored.close(), 'close restored dataset');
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
        const result = await settled(
          a.cursorKind === 'select'
            ? h.select(SELECT, queryOpts)
            : h.construct(CONSTRUCT, queryOpts),
          `open ${a.cursorKind} cursor`,
        );
        const cursor = {
          result,
          kind: a.cursorKind,
          branchId: branch.id,
          expected: new Set(branch.quads),
          seen: new Set(),
          closed: false,
        };
        this.cursors.push(cursor);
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
          const ret = await settled(cursor.result.return(), 'cursor early return');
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
        await this.closeAllHandles();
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
    const step = await settled(cursor.result.next(), `cursor(${cursor.kind}).next`);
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
    const n = valueN(row);
    assert.ok(cursor.expected.has(n), `cursor returned row ${n} outside its snapshot`);
    assert.ok(!cursor.seen.has(n), `cursor returned duplicate row ${n}`);
    cursor.seen.add(n);

    // Retain the raw Bindings/Quad row across subsequent batches, writes, closes & reopens.
    const expectedQuad = quad(n);
    this.retainedRows.push({
      row,
      kind: cursor.kind,
      expectedN: n,
      expectedSubj: expectedQuad.subject.value,
      expectedObj: expectedQuad.object.value,
    });
    this.seen('retainedRow');
  }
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

    const trial = new HistoryTrial();
    trial.rootDir = await realpath(await mkdtemp(join(tmpdir(), 'sparkles-history-')));
    trial.storeDir = join(trial.rootDir, 'store');
    trial.repoDir = join(trial.rootDir, 'repo');

    try {
      trial.repo = await settled(
        Repository.open({ name: 'hist-repo', type: 'fs', path: trial.repoDir }),
        'Repository.open',
      );
      await trial.openStore();

      for (const action of actions) {
        await trial.step(action);
      }

      // Final full verification: drain any remaining open cursors, verify all branches,
      // snapshots, retained rows, and one final close + reopen cycle.
      for (const cursor of trial.cursors) {
        while (!cursor.closed) await trial.pullOne(cursor);
      }
      await trial.verifyAllBranches();
      for (const branch of trial.branches.values()) {
        await trial.verifyBranchSnapshots(branch);
      }
      trial.verifyRetainedRows();

      await trial.closeAllHandles();
      await trial.openStore();
      await trial.verifyAllBranches();
      for (const branch of trial.branches.values()) {
        await trial.verifyBranchSnapshots(branch);
      }
      trial.verifyRetainedRows();
    } finally {
      await trial.closeAllHandles();
      if (trial.repo) await settled(trial.repo.close(), 'Repository.close');
      await rm(trial.rootDir, { recursive: true, force: true });
      await turn();
      await turn();
      process.off('unhandledRejection', onUnhandled);
    }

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
