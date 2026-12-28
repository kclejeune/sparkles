import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiError } from './api';
import {
  actionFailure,
  availableActions,
  lagText,
  promotionRisk,
  replicationHealth,
  replicationIdentity,
  replicationStatus,
  runReplicationAction,
  statusReport,
  topology,
  type ReplicationFollower,
  type ReplicationStatus,
} from './replication';

const primary = (over: Partial<ReplicationStatus> = {}): ReplicationStatus => ({
  dataset: 'org',
  role: 'primary',
  datasetId: 'id-1',
  followers: [],
  captures: [],
  holds: [],
  ...over,
});
const replica = (over: Partial<ReplicationStatus> = {}): ReplicationStatus => ({
  dataset: 'org',
  role: 'replica',
  datasetId: 'id-1',
  primary: { url: 'https://p.example.org', dataset: 'org' },
  state: 'following',
  applied: 42,
  primaryHead: 42,
  lagCommits: 0,
  lagMs: 0,
  lastContactAgeMs: 100,
  maxLagCommits: null,
  maxLagSeconds: null,
  maxContactAgeMs: 15_000,
  ...over,
});
const follower = (lagCommits: number): ReplicationFollower => ({
  name: `r${lagCommits}`,
  applied: 42 - lagCommits,
  appliedStreamPos: 1,
  lastSeen: '2026-10-01T10:00:00.000Z',
  lagCommits,
});

describe('topology', () => {
  it.each([
    ['a primary that nothing reads from', primary(), 'standalone'],
    ['a primary with a replica', primary({ followers: [follower(0)] }), 'primary'],
    [
      'a primary with a replica that bootstraps',
      primary({ captures: [{ id: 'c', commit: 1, expires: '', files: 2 }] }),
      'primary',
    ],
    ['a primary that holds history', primary({ holds: ['replica:east'] }), 'primary'],
    ['a replica', replica(), 'follower'],
    ['a demoted dataset', { dataset: 'org', role: 'demoted' } as const, 'demoted'],
  ])('%s is %s', (_, s, want) => expect(topology(s)).toBe(want));
});

describe('replicationHealth', () => {
  const label = (s: ReplicationStatus) => replicationHealth(s).label;

  it('follows the state of the follower', () => {
    expect(replicationHealth(replica())).toMatchObject({ tone: 'ok', label: 'Following' });
    expect(label(replica({ lagCommits: 3 }))).toBe('Catching up');
    expect(label(replica({ state: 'catching-up' }))).toBe('Catching up');
    expect(label(replica({ state: 'bootstrapping' }))).toBe('Bootstrapping');
    // these can still carry the lag of the last contact
    for (const state of ['paused', 'stalled', 'diverged', 'disconnected'] as const)
      expect(replicationHealth(replica({ state })).tone).not.toBe('ok');
  });

  it('never calls an unknown lag healthy', () => {
    expect(label(replica({ primaryHead: null, lagCommits: null }))).toBe('Lag unknown');
    expect(label(replica({ lastContactAgeMs: null }))).toBe('Lag unknown');
  });

  it('reads the limits as the readiness check does', () => {
    expect(label(replica({ maxLagCommits: 5, lagCommits: 5 }))).toBe('Catching up');
    expect(label(replica({ maxLagCommits: 5, lagCommits: 6 }))).toBe('Over its lag limit');
    expect(label(replica({ maxLagSeconds: 2, lagCommits: 1, lagMs: 2000 }))).toBe('Catching up');
    expect(label(replica({ maxLagSeconds: 2, lagCommits: 1, lagMs: 2001 }))).toBe(
      'Over its lag limit',
    );
    expect(label(replica({ maxLagSeconds: 2, lagMs: null }))).toBe('Over its lag limit');
  });

  it('says when the server runs no follower', () => {
    expect(label(replica({ state: 'paused', maxContactAgeMs: null }))).toBe('Not following');
  });

  it('reports the furthest replica of a primary', () => {
    expect(label(primary())).toBe('No replicas');
    expect(label(primary({ followers: [follower(0)] }))).toBe('Caught up');
    const h = replicationHealth(primary({ followers: [follower(0), follower(7), follower(2)] }));
    expect(h).toMatchObject({ tone: 'warn', label: 'Replicas behind' });
    expect(h.detail).toContain('3 known replicas, the furthest 7 commits behind');
  });
});

describe('availableActions', () => {
  it.each([
    [primary(), ['demote']],
    [{ dataset: 'org', role: 'demoted' } as const, []],
    [replica(), ['pause', 'reseed', 'promote']],
    [replica({ state: 'paused' }), ['resume', 'reseed', 'promote']],
    [replica({ state: 'diverged' }), ['reseed', 'promote']],
    // no follower to pause, resume or reseed
    [replica({ state: 'paused', maxContactAgeMs: null }), ['promote']],
    // no local copy to promote
    [replica({ state: 'bootstrapping', datasetId: undefined }), ['pause', 'reseed']],
  ])('case %#', (s, want) => expect(availableActions(s)).toEqual(want));
});

it('names what a promotion loses', () => {
  expect(promotionRisk(replica({ lagCommits: null }))).toContain('unknown');
  expect(promotionRisk(replica({ lagCommits: 1 }))).toContain('1 commit behind');
  expect(promotionRisk(replica())).toContain('since then');
});

it('tells a refusal from a change that may have happened', () => {
  expect(actionFailure(new ApiError(409, 'not a replica')).uncertain).toBe(false);
  expect(actionFailure(new ApiError(403, 'forbidden')).uncertain).toBe(false);
  expect(actionFailure(new ApiError(408, 'timeout')).uncertain).toBe(true);
  expect(actionFailure(new ApiError(0, 'cannot reach')).uncertain).toBe(true);
  expect(actionFailure(new ApiError(502, 'bad gateway')).uncertain).toBe(true);
});

it('shows an unknown lag as unknown', () => {
  expect(lagText({ lagCommits: null, lagMs: null })).toBe('Unknown');
  expect(lagText({ lagCommits: 0, lagMs: 0 })).toBe('0 commits');
  expect(lagText({ lagCommits: 1, lagMs: 250 })).toBe('1 commit, 250 ms');
  expect(lagText({ lagCommits: 1200, lagMs: 61_000 })).toBe('1,200 commits, 1m 1s');
});

it('copies the status with its time and staleness', () => {
  const out = JSON.parse(statusReport(primary(), Date.UTC(2026, 9, 1), true));
  expect(out).toMatchObject({
    observedAt: '2026-10-01T00:00:00.000Z',
    stale: true,
    role: 'primary',
  });
});

describe('replicationIdentity', () => {
  const s = {
    dataset: 'org',
    role: 'replica',
    datasetId: 'a',
    primary: { url: 'https://p', dataset: 'org' },
  } as ReplicationStatus;

  it('holds while the replica moves on', () => {
    expect(replicationIdentity({ ...s, applied: 9, state: 'paused' })).toBe(replicationIdentity(s));
  });

  it('changes with the dataset ID, the primary and its dataset', () => {
    const others = [
      { ...s, datasetId: 'b' },
      { ...s, primary: { url: 'https://q', dataset: 'org' } },
      { ...s, primary: { url: 'https://p', dataset: 'other' } },
      { ...s, primary: undefined },
    ];
    expect(new Set([s, ...others].map(replicationIdentity)).size).toBe(5);
  });
});

describe('requests', () => {
  afterEach(() => vi.unstubAllGlobals());
  const stub = (body: unknown) => {
    const f = vi.fn<typeof fetch>(async () => new Response(body ? JSON.stringify(body) : ''));
    vi.stubGlobal('fetch', f);
    return f;
  };

  it('refuses an answer without a role it knows', async () => {
    stub({ dataset: 'org', role: 'witness' });
    await expect(replicationStatus('org')).rejects.toThrow('witness');
    stub(null);
    await expect(replicationStatus('org')).rejects.toThrow('none');
  });

  it('sends the catch-up wait with a promotion only', async () => {
    const f = stub({ dataset: 'a b', role: 'primary' });
    await runReplicationAction('a b', 'promote', 10);
    expect(f.mock.calls[0][0]).toBe('/api/v1/datasets/a%20b/replication/promote');
    expect(f.mock.calls[0][1]).toMatchObject({ method: 'POST', body: '{"catchUpSeconds":10}' });
    await runReplicationAction('a b', 'pause', 10);
    expect(f.mock.calls[1][0]).toBe('/api/v1/datasets/a%20b/replication/pause');
    expect(f.mock.calls[1][1]?.body).toBeUndefined();
  });
});
