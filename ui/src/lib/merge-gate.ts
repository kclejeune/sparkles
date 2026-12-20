import { ApiError } from './api';
type Head = { branch: string; branchId: string; seq: number };
export type GateVerdict = {
  passed: boolean;
  source: Head;
  target: Head;
  suites: { suite: string; blocked: string[]; error?: string; passed: boolean }[];
};
export function gateFailure(e: unknown): GateVerdict | undefined {
  return e instanceof ApiError && e.code === 'gate-failed'
    ? (e.body?.gate as GateVerdict)
    : undefined;
}
export function overrideRequest(
  g: GateVerdict,
  reason: string,
  source: string,
  target: string,
  heads?: { source: number; target: number },
) {
  if (
    !reason.trim() ||
    g.passed ||
    !g.source?.branchId ||
    !g.target?.branchId ||
    g.source.branch !== source ||
    g.target.branch !== target ||
    g.source.seq !== heads?.source ||
    g.target.seq !== heads?.target ||
    g.suites.some((s) => s.error || (!s.passed && !s.blocked?.length))
  )
    return;
  const checks = [...new Set(g.suites.flatMap((s) => s.blocked))];
  if (!checks.length) return;
  return {
    expect: { ...heads, sourceId: g.source.branchId, targetId: g.target.branchId },
    gateOverride: { checks, reason: reason.trim() },
  };
}
