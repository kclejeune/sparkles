<script lang="ts">
  // The preview of a write with its Commit and Cancel: it reads the branch head, runs the
  // write up to its commit there and shows the consequences. Commit hands back the same
  // input and head, so the write goes through only for the state that was reviewed.
  import { onDestroy } from 'svelte';
  import { failureOf, outcomeText, type Failure } from '$lib/consequences';
  import { changed, type Revision } from '$lib/reviewed-revision';
  import type { PrefixMap } from '$lib/rdf';
  import type { WritePreview } from '$lib/validation-overlay';
  import { PREVIEW_LIST, type PreviewExtra } from '$lib/write-preview';
  import EditConsequences from './EditConsequences.svelte';

  let {
    ds,
    subject,
    input,
    problem = null,
    review,
    read,
    label,
    oncommit,
    canWrite = false,
    prefixes,
    opener,
    onclose,
  }: {
    /** The write's target, as `name@branch` on a branch. */
    ds: string;
    subject: string;
    /** A key of what the write would send now. */
    input: string;
    /** Why the present input cannot be sent at all, such as files that do not go together. */
    problem?: string | null;
    /** Get the input ready and read the head to preview it on. */
    review: (signal: AbortSignal) => Promise<Revision>;
    /** The dry run of the present input at that head. */
    read: (
      revision: Revision,
      extra: PreviewExtra,
    ) => Promise<{ report: WritePreview; canApply: boolean }>;
    label: string;
    /** Make the previewed write, on the condition that the head has not moved. */
    oncommit: (revision: Revision) => void;
    canWrite?: boolean;
    prefixes: PrefixMap;
    opener: HTMLElement | null;
    onclose: () => void;
  } = $props();

  type Shown = { input: string; revision: Revision; report: WritePreview; canApply: boolean };
  let shown = $state.raw<Shown | null>(null);
  let failure = $state.raw<Failure | null>(null);
  let busy = $state(false);
  let reading: AbortController | undefined;
  onDestroy(() => reading?.abort());

  // an identity that changed under the read is a moved target, whichever check found it
  const failed = (e: unknown): Failure =>
    e instanceof Error && e.message === changed
      ? { state: 'stale', message: 'The target changed while the preview was made.' }
      : failureOf(e);

  async function load() {
    reading?.abort();
    const { signal } = (reading = new AbortController());
    busy = true;
    failure = null;
    // checked again after the wait, in which the input can change
    const check = () => {
      if (problem) throw new Error(problem);
    };
    try {
      check();
      const revision = await review(signal);
      signal.throwIfAborted();
      check();
      const sent = input;
      const answer = await read(revision, { changes: PREVIEW_LIST, signal });
      signal.throwIfAborted();
      shown = { input: sent, revision, ...answer };
    } catch (e) {
      if (signal.aborted) return;
      shown = null;
      failure = failed(e);
    }
    busy = false;
  }
  // svelte-ignore state_referenced_locally (the drawer opens with its first preview)
  void load();

  const OUTDATED = 'The input changed after this preview.';
  const outdated = $derived(!!shown && shown.input !== input);
  const blocked = $derived.by(() => {
    if (problem) return problem;
    if (!shown) return 'There is no preview to commit.';
    if (outdated) return OUTDATED;
    const { report, canApply } = shown;
    if (report.outcome !== 'commit') return report.error ?? outcomeText(report.outcome);
    if (!canWrite) return `Requires write access to ${ds}.`;
    return canApply ? null : 'This server cannot commit a reviewed write.';
  });

  async function again(extra: PreviewExtra) {
    if (problem) throw new Error(problem);
    if (!shown || outdated) throw new Error(OUTDATED);
    return (await read(shown.revision, extra)).report;
  }
</script>

<EditConsequences
  {ds}
  {subject}
  branchId={shown?.revision.branchId}
  preview={shown?.report ?? null}
  {busy}
  {failure}
  run={again}
  {canWrite}
  {prefixes}
  {opener}
  onrefresh={() => void load()}
  commit={{
    label,
    blocked,
    outdated,
    run: () => {
      if (shown && !blocked) oncommit(shown.revision);
    },
  }}
  {onclose}
/>
