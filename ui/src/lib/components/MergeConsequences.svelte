<script lang="ts">
  // The merge page's reads as the consequence drawer takes them.
  import type { MergeDryRun, MergeOutcome } from '$lib/api';
  import { onBranch } from '$lib/branches';
  import type { ConsequenceReport, Failure } from '$lib/consequences';
  import type { GateVerdict } from '$lib/merge-gate';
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
  const verdict = $derived(dry?.merge?.gate ?? refused ?? preview?.gate ?? null);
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
    gate: verdict,
    overridden: dry ? gate : null,
    provisional: open
      ? `This preview keeps the values of ${target} for ${open} conflict${open === 1 ? '' : 's'} without a choice.`
      : null,
  }}
  heads={preview
    ? [
        { branch: preview.target.branch, seq: preview.target.seq, id: preview.target.branchId },
        { branch: preview.source.branch, seq: preview.source.seq, id: preview.source.branchId },
      ]
    : []}
  candidate={preview
    ? {
        ds: onBranch(name, source),
        commit: preview.source.seq,
        // a fast-forward makes the target the source's state
        exact: preview.fastForward === true,
        notice: preview.fastForward
          ? `This merge is a fast-forward, so the merged state is ${source} at commit ${preview.source.seq}.`
          : `This inspects ${source} at commit ${preview.source.seq} alone. It is not a proof of the merged state, whose justification is unavailable because no commit holds it. A result that also needs facts of ${target} has no support here.`,
      }
    : null}
  {prefixes}
  {profile}
  canWrite={canMerge}
  {opener}
  {oncompute}
  {onmore}
  {onrefresh}
  {onclose}
/>
