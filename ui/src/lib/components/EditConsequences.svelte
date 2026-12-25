<script lang="ts">
  // The consequence drawer of an editor's dry run. The editor's own preview gives the facts
  // and the shape results. A longer change list and the inferences are dry runs of their
  // own, so that a refused comparison does not take the preview with it.
  import type { WritePreview } from '$lib/validation-overlay';
  import type { WriteOpts } from '$lib/ontology';
  import {
    failureOf,
    type ConsequenceReport,
    type Failure,
    type PreviewRead,
  } from '$lib/consequences';
  import { splitTarget } from '$lib/branches';
  import type { PrefixMap } from '$lib/rdf';
  import { onDestroy } from 'svelte';
  import ConsequenceDrawer, { type DrawerCommit } from './ConsequenceDrawer.svelte';

  type Extra = Pick<WriteOpts, 'changes' | 'entailments' | 'profile' | 'signal'>;

  let {
    ds,
    subject,
    branchId,
    preview,
    busy,
    failure = null,
    run,
    canWrite = false,
    prefixes,
    opener,
    onrefresh,
    refreshLabel = 'Refresh the preview',
    commit,
    onclose,
  }: {
    ds: string;
    subject: string;
    /** The identity of the branch the edit names, when the editor read it. */
    branchId?: string;
    preview: WritePreview | null;
    busy: boolean;
    /** Why there is no preview, for an editor that does not show it. */
    failure?: Failure | null;
    /** The same dry run again with other listing or analysis options. */
    run: (extra: Extra) => Promise<WritePreview>;
    canWrite?: boolean;
    prefixes: PrefixMap;
    opener: HTMLElement | null;
    onrefresh: () => void;
    refreshLabel?: string;
    commit?: DrawerCommit;
    onclose: () => void;
  } = $props();

  const IDLE: PreviewRead = { busy: false, report: null };
  /** The most changes the longer list asks for, which is the server's limit. */
  const MORE = 10_000;

  let more = $state.raw<PreviewRead>(IDLE);
  let inferred = $state.raw<PreviewRead>(IDLE);
  let requested = $state(false);
  let profile = $state('');
  const reads: Record<'more' | 'inferred', AbortController | null> = { more: null, inferred: null };

  function stop() {
    reads.more?.abort();
    reads.inferred?.abort();
  }
  onDestroy(stop);

  $effect(() => {
    // the reads belong to one preview
    void preview;
    stop();
    more = IDLE;
    inferred = IDLE;
    requested = false;
  });

  async function read(which: 'more' | 'inferred', extra: Extra) {
    reads[which]?.abort();
    const ctl = (reads[which] = new AbortController());
    const set = (r: PreviewRead) => {
      if (ctl.signal.aborted) return;
      if (which === 'more') more = r;
      else inferred = r;
    };
    const head = preview?.head;
    set({ busy: true, report: null });
    try {
      const report = await run({ ...extra, signal: ctl.signal });
      set(
        report.head === head
          ? { busy: false, report }
          : {
              busy: false,
              report: null,
              failure: {
                state: 'stale',
                message: `The target is at commit ${report.head} now. This preview read commit ${head}`,
              },
            },
      );
    } catch (e) {
      set({ busy: false, report: null, failure: failureOf(e) });
    }
  }

  function compute(p: string) {
    profile = p;
    requested = true;
    void read('inferred', { changes: 0, entailments: true, profile: p || undefined });
  }

  const facts = $derived.by<PreviewRead>(() => {
    if (busy || more.busy) return { busy: true, report: null };
    if (failure) return { busy: false, report: null, failure };
    if (more.failure) return more;
    const report: ConsequenceReport | null = more.report ?? preview;
    return { busy: false, report };
  });
</script>

<ConsequenceDrawer
  {ds}
  {subject}
  input={{ facts, inferences: { ...inferred, requested } }}
  generation={preview}
  heads={preview ? [{ branch: splitTarget(ds).branch, seq: preview.head, id: branchId }] : []}
  {prefixes}
  {profile}
  {canWrite}
  {opener}
  oncompute={compute}
  onmore={(facts.report?.changes?.quads.length ?? MORE) < MORE
    ? () => void read('more', { changes: MORE })
    : undefined}
  {onrefresh}
  {refreshLabel}
  {commit}
  {onclose}
/>
