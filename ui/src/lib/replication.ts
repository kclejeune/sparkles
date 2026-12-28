// Replication of one dataset (`/$/replication/{ds}`, docs/API.md, Replication): the status
// read, the role changes, and what the Replication page says about them.

import { ApiError, errorMessage, json } from './api';
import { fmtCount, fmtDuration, fmtInt } from './format';
import type { PollRetry } from './poll';

const enc = encodeURIComponent;

export type ReplicationRole = 'primary' | 'replica' | 'demoted';
export type FollowerState =
  | 'bootstrapping'
  | 'catching-up'
  | 'following'
  | 'paused'
  | 'disconnected'
  | 'stalled'
  | 'diverged';

/** A replica that a primary knows, as of its last contact. */
export type ReplicationFollower = {
  name: string;
  applied: number;
  appliedStreamPos: number;
  lastRecordHash?: string | null;
  address?: string | null;
  lastSeen: string;
  lagCommits: number;
};

/** `GET /$/replication/{ds}`. Which members it has depends on the role. */
export type ReplicationStatus = {
  dataset: string;
  role: ReplicationRole;
  /** Absent while a new replica downloads its first copy. */
  datasetId?: string;
  lineage?: { id: string; end: number; promoted: string }[];
  head?: { seq: number; timestamp: string; kind: string; quads: number };
  /** Replicas: the upstream. */
  primary?: { url: string; dataset: string };
  state?: FollowerState;
  applied?: number;
  /** Null when the primary's head is unknown, which is not a lag of zero. */
  primaryHead?: number | null;
  lagCommits?: number | null;
  lagMs?: number | null;
  lastContactAgeMs?: number | null;
  maxLagCommits?: number | null;
  maxLagSeconds?: number | null;
  /** Null when this server runs no follower for the replica. */
  maxContactAgeMs?: number | null;
  settingsTag?: string | null;
  authPolicyDigest?: string;
  lastError?: string | null;
  lastErrorCode?: string | null;
  followers?: ReplicationFollower[];
  captures?: { id: string; commit: number; expires: string; files: number }[];
  holds?: string[];
};

export async function replicationStatus(
  ds: string,
  signal?: AbortSignal,
  retry?: PollRetry,
): Promise<ReplicationStatus> {
  const s = await json<ReplicationStatus | undefined>(`/api/v1/datasets/${enc(ds)}/replication`, {
    signal,
    retry,
    cache: 'no-store',
  });
  if (!s || !['primary', 'replica', 'demoted'].includes(s.role))
    throw new Error(`The server answered with an unknown replication role: ${s?.role ?? 'none'}.`);
  return s;
}

// --- role changes (each needs server-admin) ------------------------------------------

export type ReplicationAction = 'promote' | 'demote' | 'pause' | 'resume' | 'reseed';

/** The longest catch-up wait the server takes before a promotion, in seconds. */
export const MAX_CATCH_UP_SECONDS = 60;

/** `POST /api/v1/datasets/{ds}/replication/{action}`. */
export const runReplicationAction = (
  ds: string,
  action: ReplicationAction,
  catchUpSeconds?: number,
) =>
  json<{ dataset: string; role?: ReplicationRole; state?: FollowerState; head?: number }>(
    `/api/v1/datasets/${enc(ds)}/replication/${action}`,
    action === 'promote' && catchUpSeconds
      ? {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ catchUpSeconds }),
        }
      : { method: 'POST' },
  );

/** Which copy this is and what it follows. A role change is confirmed for one of these. */
export const replicationIdentity = (s: ReplicationStatus): string =>
  JSON.stringify([s.datasetId ?? null, s.primary?.url ?? null, s.primary?.dataset ?? null]);

/** Whether this server runs a follower for the replica. */
export const hasFollower = (s: ReplicationStatus) =>
  s.role === 'replica' && s.maxContactAgeMs != null;

/** The actions the server takes in this state, the usual one first. */
export function availableActions(s: ReplicationStatus): ReplicationAction[] {
  if (s.role === 'primary') return ['demote'];
  if (s.role !== 'replica') return [];
  const out: ReplicationAction[] = [];
  if (hasFollower(s)) {
    if (s.state === 'paused') out.push('resume');
    // a pause leaves a diverged replica diverged
    else if (s.state !== 'diverged') out.push('pause');
    out.push('reseed');
  }
  // a replica that has no copy yet has nothing to promote
  if (s.datasetId) out.push('promote');
  return out;
}

/** Why a role change failed. An attempt without a clear refusal may have taken effect. */
export function actionFailure(e: unknown): { message: string; uncertain: boolean } {
  const refused = e instanceof ApiError && e.status >= 400 && e.status < 500 && e.status !== 408;
  return { message: errorMessage(e), uncertain: !refused };
}

/** What a promotion would leave behind. */
export function promotionRisk(s: ReplicationStatus): string {
  if (s.lagCommits == null)
    return 'The primary’s head is unknown, so the commits missing here cannot be counted. Promotion loses them.';
  if (s.lagCommits > 0)
    return `This replica is ${fmtCount(s.lagCommits, 'commit')} behind the primary. Promotion loses the commits it has not applied.`;
  return 'This replica had every commit at its last contact. Promotion loses anything the primary accepted since then.';
}

// --- what the page says ----------------------------------------------------------------

export type Topology = 'primary' | 'follower' | 'standalone' | 'demoted';

/**
 * A dataset's place in replication. The server gives every dataset that never followed one
 * the role `primary`, so a primary that no replica reads from is shown as standalone.
 */
export function topology(s: ReplicationStatus): Topology {
  if (s.role === 'replica') return 'follower';
  if (s.role === 'demoted') return 'demoted';
  const read = s.followers?.length || s.captures?.length || s.holds?.length;
  return read ? 'primary' : 'standalone';
}

export const TOPOLOGY_TEXT: Record<Topology, { label: string; detail: string }> = {
  primary: { label: 'Primary', detail: 'Takes writes, and replicas read its commits.' },
  follower: { label: 'Follower', detail: 'A read-only replica of main on another server.' },
  standalone: {
    label: 'Standalone',
    detail: 'Takes writes. No replica has contacted it recently.',
  },
  demoted: {
    label: 'Demoted',
    detail:
      'Refuses writes and follows no primary. The replication follow command points it at one.',
  },
};

export type Health = { tone: 'ok' | 'warn' | 'danger' | ''; label: string; detail: string };

/** The replication health the status shows, by the rules of the server's readiness check. */
export function replicationHealth(s: ReplicationStatus): Health {
  if (s.role === 'demoted')
    return { tone: 'warn', label: 'Writes refused', detail: 'This dataset is demoted.' };
  if (s.role === 'primary') {
    const lags = (s.followers ?? []).map((f) => f.lagCommits);
    if (!lags.length)
      return { tone: '', label: 'No replicas', detail: 'No replica is known to this server.' };
    const known = fmtCount(lags.length, 'known replica');
    const most = Math.max(...lags);
    return most > 0
      ? {
          tone: 'warn',
          label: 'Replicas behind',
          detail: `${known}, the furthest ${fmtCount(most, 'commit')} behind at its last contact.`,
        }
      : { tone: 'ok', label: 'Caught up', detail: `${known}, each caught up at its last contact.` };
  }
  if (!hasFollower(s))
    return {
      tone: 'warn',
      label: 'Not following',
      detail: 'This server runs no follower for the replica, so it receives no commits.',
    };
  switch (s.state) {
    case 'bootstrapping':
      return {
        tone: 'warn',
        label: 'Bootstrapping',
        detail: 'Downloading its first copy from the primary.',
      };
    case 'paused':
      return { tone: 'warn', label: 'Paused', detail: 'It applies no commits until it resumes.' };
    case 'disconnected':
      return { tone: 'danger', label: 'Disconnected', detail: 'It cannot reach the primary.' };
    case 'stalled':
      return { tone: 'danger', label: 'Stalled', detail: 'It cannot apply the next commit.' };
    case 'diverged':
      return {
        tone: 'danger',
        label: 'Diverged',
        detail: 'Its history differs from the primary’s. It needs a reseed.',
      };
  }
  if (s.lastContactAgeMs == null || s.primaryHead == null)
    return {
      tone: 'warn',
      label: 'Lag unknown',
      detail: 'It has no verified contact with the primary.',
    };
  if (s.maxLagCommits != null && (s.lagCommits == null || s.lagCommits > s.maxLagCommits))
    return {
      tone: 'danger',
      label: 'Over its lag limit',
      detail: `The limit is ${fmtCount(s.maxLagCommits, 'commit')}.`,
    };
  if (s.maxLagSeconds != null && (s.lagMs == null || s.lagMs > s.maxLagSeconds * 1000))
    return {
      tone: 'danger',
      label: 'Over its lag limit',
      detail: `The limit is ${fmtDuration(s.maxLagSeconds)}.`,
    };
  if (s.state === 'following' && s.lagCommits === 0)
    return { tone: 'ok', label: 'Following', detail: 'It has every commit it knows of.' };
  return { tone: 'warn', label: 'Catching up', detail: 'It is applying the primary’s commits.' };
}

/** The lag in commits and time; `Unknown` when the server does not know it. */
export function lagText(s: Pick<ReplicationStatus, 'lagCommits' | 'lagMs'>): string {
  if (s.lagCommits == null) return 'Unknown';
  const commits = fmtCount(s.lagCommits, 'commit');
  return s.lagCommits > 0 && s.lagMs != null
    ? `${commits}, ${s.lagMs < 1000 ? `${fmtInt(s.lagMs)} ms` : fmtDuration(s.lagMs / 1000)}`
    : commits;
}

/** The status as text to paste into a ticket, with when it was read and whether it is stale. */
export const statusReport = (s: ReplicationStatus, at: number, stale: boolean) =>
  JSON.stringify({ observedAt: new Date(at).toISOString(), stale, ...s }, null, 2);
