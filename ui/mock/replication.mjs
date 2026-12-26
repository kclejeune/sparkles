// The replication status and role changes of docs/API.md (Replication), and the automatic
// compaction status. The mock copies no data. `uni` is a primary with two replicas, `foaf`
// follows another server, and every other dataset stands alone. Role changes work on that
// state until the mock restarts.

import { randomUUID } from 'node:crypto';
import { allCommits } from './branches.mjs';

const states = new Map();

function stateOf(ds) {
  let s = states.get(ds.name);
  if (!s) {
    s =
      ds.name === 'foaf'
        ? { role: 'replica', state: 'following', behind: 0, id: ds.id, lineage: [] }
        : { role: 'primary', id: ds.id, lineage: [] };
    states.set(ds.name, s);
  }
  return s;
}

const PRIMARY = 'https://primary.example.org:3030';

function status(ds) {
  const s = stateOf(ds);
  const h = allCommits(ds).at(-1);
  const base = {
    dataset: ds.name,
    role: s.role,
    datasetId: s.id,
    lineage: s.lineage,
    head: { seq: h.seq, timestamp: h.timestamp, kind: h.kind, quads: ds.store.size },
    followers: [],
    captures: [],
  };
  if (s.role === 'demoted') return base;
  if (s.role === 'replica')
    return {
      ...base,
      holds: [],
      primary: { url: PRIMARY, dataset: ds.name },
      state: s.state,
      applied: h.seq,
      primaryHead: h.seq + s.behind,
      lagCommits: s.behind,
      lagMs: s.behind * 1000,
      lastContactAgeMs: 400,
      maxLagCommits: 100,
      maxLagSeconds: null,
      maxContactAgeMs: 15000,
      settingsTag: null,
      lastError: null,
      lastErrorCode: null,
    };
  const seen = new Date(Date.now() - 2000).toISOString();
  const follower = (name, address, behind) => ({
    name,
    address,
    applied: Math.max(0, h.seq - behind),
    appliedStreamPos: Math.max(0, h.seq - behind),
    lastRecordHash: null,
    lastSeen: seen,
    lagCommits: Math.min(h.seq, behind),
  });
  return {
    ...base,
    followers:
      ds.name === 'uni'
        ? [follower('replica-east', '10.0.0.12', 0), follower('replica-west', '10.0.1.12', 1)]
        : [],
    holds: [],
    settingsTag: null,
  };
}

const POLICY = {
  enabled: true,
  minDeltaQuads: 100000,
  deltaRatio: 0.1,
  maxDeltaQuads: 5000000,
  maxDeltaMb: 512,
  maxWalMb: 1024,
  idleSeconds: 300,
  maxAgeSeconds: 0,
  minIntervalSeconds: 600,
  partial: 'auto',
};

function compactionStatus(ds) {
  const delta = ds.deltaInserts + ds.deltaDeletes;
  return {
    dataset: ds.name,
    enabled: true,
    serverEnabled: true,
    policy: POLICY,
    own: {},
    state: 'idle',
    measures: {
      generation: ds.compacted ? 'gen-0002' : 'gen-0001',
      baseQuads: ds.baseQuads,
      deltaQuads: delta,
      deltaBytes: delta * 40,
      walBytes: delta * 120,
      idleSeconds: 30,
      oldestChangeSeconds: delta ? 60 : null,
      threshold: POLICY.minDeltaQuads,
    },
    automaticRuns: 0,
    failures: 0,
  };
}

/** A server without a segment tier. */
const tieringStatus = (ds) => ({
  dataset: ds.name,
  configured: false,
  state: 'off',
  tieredRanges: 0,
  tieredBytes: 0,
  pendingRanges: 0,
  pendingBytes: 0,
  oversizedRanges: 0,
  oversizedBytes: 0,
  failures: 0,
});

const STATUS = {
  replication: status,
  compaction: compactionStatus,
  tiering: tieringStatus,
};

/** Answers the routes above; false for any other. */
export async function handleReplication(req, res, url, seg, { datasets, send, fail, readBody }) {
  if (seg[0] !== '$' || !Object.hasOwn(STATUS, seg[1] ?? '')) return false;
  const ds = datasets.get(seg[2] ?? '');
  if (!ds) return (fail(res, 404, `no such dataset: /${seg[2] ?? ''}`), true);
  if (seg.length === 3 && req.method === 'GET') return (send(res, 200, STATUS[seg[1]](ds)), true);
  if (seg[1] !== 'replication' || seg.length !== 4 || req.method !== 'POST') return false;

  const s = stateOf(ds);
  const head = allCommits(ds).at(-1).seq;
  const follower = () => {
    if (s.role === 'replica') return true;
    fail(res, 404, `no active replication follower for /${ds.name}`);
    return false;
  };
  await readBody(req);
  switch (seg[3]) {
    case 'promote': {
      if (s.role !== 'replica')
        return (
          fail(res, 409, `dataset /${ds.name} has role '${s.role}', expected 'replica'`, {
            code: 'not-a-replica',
          }),
          true
        );
      const old = s.id;
      s.lineage = [...s.lineage, { id: old, end: head, promoted: new Date().toISOString() }];
      s.role = 'primary';
      s.id = randomUUID();
      send(res, 200, {
        dataset: ds.name,
        role: 'primary',
        datasetId: s.id,
        forkedFrom: { id: old, seq: head },
        lineage: s.lineage,
      });
      return true;
    }
    case 'demote':
      s.role = 'demoted';
      send(res, 200, { dataset: ds.name, role: 'demoted', datasetId: s.id });
      return true;
    case 'pause':
    case 'resume':
      if (!follower()) return true;
      s.state = seg[3] === 'pause' ? 'paused' : 'following';
      send(res, 200, {
        dataset: ds.name,
        state: seg[3] === 'pause' ? 'paused' : 'catching-up',
      });
      return true;
    case 'reseed':
      if (!follower()) return true;
      s.state = 'following';
      s.behind = 0;
      send(res, 200, { dataset: ds.name, state: 'following', head });
      return true;
    default:
      return false;
  }
}
