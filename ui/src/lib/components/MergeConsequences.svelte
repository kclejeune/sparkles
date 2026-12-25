<script lang="ts">
  // The merge page's reads as the consequence drawer takes them.
  import type { MergeDryRun, MergeOutcome } from '$lib/api';
  import { onBranch } from '$lib/branches';
  import type { ConsequenceReport, Failure, SupportState } from '$lib/consequences';
  import { gateOfPreview, type GateVerdict } from '$lib/merge-gate';
  import type { PrefixMap } from '$lib/rdf';
  import ConsequenceDrawer from './ConsequenceDrawer.svelte';

  let {
    name,
    source,
    target,
    preview,
    dry,
    busy,
    failure,
    gate = null,
    open,
    decided,
    includeReasoning,
    profile,
    canMerge,
    prefixes,
    opener,
    oncompute,
    onmore,
    onrefresh,
    onclose,
  }: {
    name: string;
    source: string;
    target: string;
    preview: MergeOutcome | null;
    dry: MergeDryRun | null;
    /** Whether either read is in flight or about to start. */
    busy: boolean;
    /** Why there is no preview or no dry run. */
    failure: Failure | null;
    gate?: GateVerdict | null;
    /** Conflicts without a choice, for which the dry run keeps the target's values. */
    open: number;
    /** Whether any choice or rule for conflicts was made, which the first read ignores. */
    decided: boolean;
    includeReasoning: boolean;
    profile: string;
    canMerge: boolean;
    prefixes: PrefixMap;
    opener: HTMLElement | null;
    oncompute: (profile: string) => void;
    onmore?: () => void;
    onrefresh: () => void;
    onclose: () => void;
  } = $props();

  /** A preview under an override answers, so the refusal before it is only its context. */
  const refused = $derived(dry ? null : gate);
  const verdict = $derived(gateOfPreview(dry, gate, preview?.gate ?? null));
  const why = $derived<Failure | null>(
    failure ??
      (refused
        ? {
            state: 'unavailable',
            message: 'The merge gate refused this candidate, so its changes are not listed',
          }
        : !canMerge && preview && !preview.upToDate
          ? {
              state: 'unauthorized',
              message: `Previewing the merge needs write access to ${target}`,
            }
          : null),
  );
  const upToDate = $derived<ConsequenceReport | null>(
    preview?.upToDate
      ? {
          outcome: 'no-change',
          head: preview.target.seq,
          entailments: preview.entailments,
          entailmentsUnavailable: preview.entailmentsUnavailable,
        }
      : null,
  );
  /** The first read's own comparison, which holds while no choice changes the result. */
  const plain = $derived<ConsequenceReport | null>(
    preview && !decided && preview.entailments !== undefined
      ? {
          outcome: 'commit',
          head: preview.target.seq,
          entailments: preview.entailments,
          entailmentsUnavailable: preview.entailmentsUnavailable,
        }
      : null,
  );
  const report = $derived(dry ?? upToDate);
  const inferred = $derived(dry?.entailments !== undefined ? dry : (upToDate ?? plain ?? dry));

  /**
   * Supports are read on the source, under the program that the source records or a named
   * one. The comparison uses the target's record, so only a named program is the same on
   * both, and only a fast-forward has the source's facts.
   */
  const candidate = $derived.by<SupportState | null>(() => {
    if (!preview) return null;
    const seq = preview.source.seq;
    const at = { ds: onBranch(name, source), commit: seq };
    if (!preview.fastForward)
      return {
        ...at,
        exact: false,
        notice: `This inspects ${source} at commit ${seq} alone. It is not a proof of the merged state, whose justification is unavailable because no commit holds it. A result that also needs facts of ${target} has no support here.`,
        limit:
          'No commit holds the merged state, so a justification of a new finding in it is unavailable. The source branch alone can be inspected.',
      };
    if (!profile)
      return {
        ...at,
        exact: false,
        notice: `This inspects ${source} at commit ${seq} under the rule program that ${source} records. It is not a proof of the merged state, because the preview uses the program that ${target} records, which can differ.`,
        limit: `The merged state has the facts of ${source}, but each branch records its own rule program, so a justification on ${source} can use other rules than this comparison. Choosing a named program uses the same rules for both.`,
      };
    return {
      ...at,
      exact: true,
      notice: `This merge is a fast-forward, so the merged state is ${source} at commit ${seq}.`,
    };
  });
</script>

<ConsequenceDrawer
  ds={onBranch(name, target)}
  subject="Merge of {source} into {target}"
  input={{
    facts: { busy, report, failure: why },
    inferences: {
      requested: includeReasoning,
      busy,
      report: inferred,
      failure: inferred ? null : why,
    },
    gate: verdict.gate,
    overridden: verdict.overridden,
    provisional: open
      ? `This preview keeps the values of ${target} for ${open} conflict${open === 1 ? '' : 's'} without a choice.`
      : null,
  }}
  generation={preview}
  heads={preview
    ? [
        { branch: preview.target.branch, seq: preview.target.seq, id: preview.target.branchId },
        { branch: preview.source.branch, seq: preview.source.seq, id: preview.source.branchId },
      ]
    : []}
  {candidate}
  {prefixes}
  {profile}
  canWrite={canMerge}
  {opener}
  {oncompute}
  {onmore}
  {onrefresh}
  {onclose}
/>
