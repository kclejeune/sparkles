import { ApiError } from './api';
type Head = { branch: string; branchId: string; seq: number };
export type GateVerdict = {
  passed: boolean;
  source: Head;
  target: Head;
  suites: { suite: string; blocked: string[]; error?: string; passed: boolean }[];
  /** The override that admits a verdict which did not pass. `passed` stays false. */
  overridden?: { principal: string; reason: string; checks: string[] } | null;
};
export function gateFailure(e: unknown): GateVerdict | undefined {
  return e instanceof ApiError && e.code === 'gate-failed'
    ? (e.body?.gate as GateVerdict)
    : undefined;
}
/**
 * The verdict that stands for a preview, and the refusal that the preview overrides. A dry
 * run under an override answers with the failed verdict and the override that admits it.
 * `refusal` is the refusal before the dry run, which stands when no dry run answered.
 */
export function gateOfPreview(
  dry: { merge?: { gate?: GateVerdict | null } | null } | null,
  refusal: GateVerdict | null,
  first: GateVerdict | null,
): { gate: GateVerdict | null; overridden: GateVerdict | null } {
  const judged = dry?.merge?.gate;
  if (judged?.overridden) return { gate: null, overridden: judged };
  if (judged) return { gate: judged, overridden: null };
  if (dry) return { gate: refusal ? null : first, overridden: refusal };
  return { gate: refusal ?? first, overridden: null };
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
