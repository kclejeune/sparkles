<script lang="ts" module>
  import type { Branch } from '$lib/api';
  import type { ReadHead } from '$lib/consequences';

  /**
   * The last branch list of each accepted preview and the heads it is held to, with the
   * identities learned for them. A drawer that is closed and opened again over the same
   * preview keeps them, so a branch replaced meanwhile is not taken for the one it read.
   */
  const seen = new WeakMap<object, { list: Branch[]; heads: ReadHead[] }>();

  /** The write a preview stands for, when the drawer can make it. */
  export type DrawerCommit = {
    label: string;
    /** Why this preview cannot be committed, or null. */
    blocked: string | null;
    /** The input changed, so only another preview can be committed. */
    outdated: boolean;
    run: () => void;
  };
</script>

<script lang="ts">
  // The consequences of a pending write in one non-modal drawer: facts, inferences, shapes
  // and answers. The page or dialog behind it stays usable. It is a manual popover, so it
  // sits over a dialog it is opened from, and a proof opens as a modal over it.
  import { untrack } from 'svelte';
  import * as api from '$lib/api';
  import { onBranch, splitTarget } from '$lib/branches';
  import {
    consequencesOf,
    movedHeads,
    outcomeText,
    proofOf,
    STATE_LABELS,
    tabCounts,
    type ConsequenceInput,
    type Section,
    type SupportState,
  } from '$lib/consequences';
  import { poll } from '$lib/poll';
  import type { PrefixMap } from '$lib/rdf';
  import ConsequenceFacts from './ConsequenceFacts.svelte';
  import ConsequenceImpact from './ConsequenceImpact.svelte';
  import ConsequenceShapes from './ConsequenceShapes.svelte';
  import ConsequenceStatus from './ConsequenceStatus.svelte';
  import EntailmentDiffView from './EntailmentDiffView.svelte';
  import Icon from './Icon.svelte';
  import SubTabs from './SubTabs.svelte';
  import WhyDrawer, { type WhyDrawerTarget } from './WhyDrawer.svelte';

  type Tab = 'facts' | 'inferences' | 'shapes' | 'impact';

  let {
    ds,
    subject,
    input,
    generation,
    heads,
    prefixes,
    profile = '',
    candidate = null,
    canWrite = false,
    opener = null,
    tab = 'facts',
    oncompute,
    onmore,
    onrefresh,
    refreshLabel = 'Refresh the preview',
    commit,
    onclose,
  }: {
    /** The write's target, as `name@branch` on a branch. */
    ds: string;
    /** What the write is, for the heading. */
    subject: string;
    input: ConsequenceInput;
    /**
     * The accepted preview itself, compared by identity. Another one starts the checks of
     * its branches anew, also when it read the same commit numbers.
     */
    generation: object | null;
    /** The branch heads the preview read. */
    heads: ReadHead[];
    prefixes: PrefixMap;
    /** The rule program of the inferences, or '' for the recorded one. */
    profile?: string;
    /** A commit that holds the added facts, to read the supports of new findings from. */
    candidate?: SupportState | null;
    canWrite?: boolean;
    /** The control that opened the drawer, which gets the focus back. */
    opener?: HTMLElement | null;
    tab?: Tab;
    /** Compute the inference changes under a program. */
    oncompute: (profile: string) => void;
    /** List more changes, when the preview can. */
    onmore?: () => void;
    /** Read the preview again. */
    onrefresh: () => void;
    refreshLabel?: string;
    commit?: DrawerCommit;
    onclose: () => void;
  } = $props();

  // svelte-ignore state_referenced_locally (the tab to start on)
  let shown = $state<Tab>(tab);
  const uid = $props.id();
  const titleId = `consequences-${uid}`;
  const where = $derived(splitTarget(ds));

  // --- the target: whether its heads moved, and its results before the write ---------

  let branches = $state.raw<{ of: object; list: Branch[]; heads: ReadHead[] } | null>(null);
  let guard = $state.raw<{
    of: object | null;
    ds: string;
    head: number;
    value: api.WriteValidation | null;
  } | null>(null);
  const head = $derived(input.facts.report?.head ?? null);

  $effect(() => {
    // every list is asked for after the preview it is held against
    const [of, name] = [generation, where.name];
    const read = untrack(() => heads);
    if (!of || !read.length) return;
    const ctl = new AbortController();
    const before = seen.get(of);
    if (before) branches = { of, ...before };
    let known = before?.heads ?? read;
    const p = poll(
      async () => {
        const { branches: list } = await api.branches(name, ctl.signal);
        if (ctl.signal.aborted) return;
        // a preview that names no branch identity is held to the first one seen
        known = known.map((h) => ({ ...h, id: h.id ?? list.find((b) => b.name === h.branch)?.id }));
        seen.set(of, { list, heads: known });
        branches = { of, list, heads: known };
      },
      { interval: 10_000 },
    );
    return () => {
      ctl.abort();
      p.stop();
    };
  });

  $effect(() => {
    const [of, target, at] = [generation, ds, head];
    if (at === null) return;
    const ctl = new AbortController();
    api.writeValidation(target, ctl.signal).then(
      (value) => {
        if (!ctl.signal.aborted) guard = { of, ds: target, head: at, value };
      },
      // without it, the results before the write stay unknown
      () => {},
    );
    return () => ctl.abort();
  });

  const view = $derived(
    consequencesOf(input, {
      moved:
        branches && branches.of === generation ? movedHeads(branches.list, branches.heads) : null,
      validation:
        guard && guard.of === generation && guard.ds === ds && guard.head === head
          ? guard.value
          : undefined,
    }),
  );
  const counts = $derived(tabCounts(view));

  const item = (id: Tab, label: string, s: Section<unknown>, count: number | null = null) => ({
    id: `consequence-${id}` as const,
    label,
    count,
    icon: ['ready', 'loading'].includes(s.state) ? undefined : 'alert',
    note: s.state === 'ready' ? null : STATE_LABELS[s.state],
  });
  const items = $derived([
    item('facts', 'Facts', view.facts, counts.facts),
    item('inferences', 'Inferences', view.inferences, counts.inferences),
    item('shapes', 'Shapes', view.shapes, counts.shapes),
    item('impact', 'Answers', view.impact),
  ]);

  // Only a preview that would commit and still describes the target can become a write.
  const committable = $derived(
    !!commit &&
      !commit.blocked &&
      view.outcome === 'commit' &&
      ['ready', 'incomplete'].includes(view.facts.state),
  );

  const INSPECTION = 'Source branch inspection';

  // --- proofs ------------------------------------------------------------------------

  let proof = $state.raw<{ ds: string; target: WhyDrawerTarget } | null>(null);
  $effect(() => {
    // a proof explains one preview
    void input.inferences.report;
    void ds;
    proof = null;
  });

  function prove(
    triple: [api.Term, api.Term, api.Term],
    change: 'gained' | 'lost',
    from: HTMLElement,
  ) {
    if (head === null) return;
    const p = proofOf(triple, change, candidate);
    const program = profile || undefined;
    if (p.kind === 'class') {
      proof = {
        ds: p.state?.ds ?? ds,
        target: {
          kind: 'class',
          classIri: p.classIri,
          commit: p.state?.commit ?? head,
          profile: program,
          scopeNotice: p.state?.notice,
          title: p.state && !p.state.exact ? INSPECTION : undefined,
          opener: from,
        },
      };
    } else if (p.kind === 'before') {
      proof = {
        ds,
        target: {
          kind: 'prior',
          triple: p.triple,
          commit: head,
          profile,
          opener: from,
        },
      };
    } else if (view.facts.data) {
      proof = {
        ds,
        target: {
          kind: 'candidate',
          triple: p.triple,
          commit: head,
          facts: view.facts.data,
          profile,
          opener: from,
        },
      };
    }
  }

  function support(finding: api.DiagnosticFinding, from: HTMLElement) {
    if (!candidate) return;
    proof = {
      ds: candidate.ds,
      target: {
        kind: 'class',
        classIri: finding.focus.type === 'uri' ? finding.focus.value : '',
        finding,
        commit: candidate.commit,
        profile: profile || undefined,
        scopeNotice: candidate.notice,
        title: candidate.exact ? 'New finding' : INSPECTION,
        opener: from,
      },
    };
  }

  // --- the drawer --------------------------------------------------------------------

  let title: HTMLHeadingElement | undefined = $state();
  let panel: HTMLElement | undefined = $state();

  /** Run a state's action, whose button goes away, and keep the focus in the drawer. */
  function act(action: () => void) {
    panel?.focus({ preventScroll: true });
    action();
  }

  function own(node: HTMLElement) {
    const doc = node.ownerDocument;
    const active = doc.activeElement;
    const back = opener ?? (active instanceof HTMLElement && active !== doc.body ? active : null);
    const home = node.closest<HTMLElement>('dialog, main[tabindex]');
    node.showPopover();
    title?.focus();
    return {
      destroy() {
        queueMicrotask(() => {
          // someone who moved on to the page keeps their place
          if (doc.activeElement && doc.activeElement !== doc.body) return;
          for (const el of [back, home]) {
            if (!el?.isConnected) continue;
            el.focus({ preventScroll: true });
            if (el.contains(doc.activeElement)) return;
          }
        });
      },
    };
  }

  function escape(e: KeyboardEvent) {
    if (e.key !== 'Escape' || e.defaultPrevented) return;
    // a dialog behind the drawer must not take the same key
    e.preventDefault();
    e.stopPropagation();
    onclose();
  }
</script>

<svelte:document
  onkeydown={(e) => {
    if (e.target === document.body && !document.querySelector('dialog:modal')) escape(e);
  }}
/>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions (Escape closes the drawer) -->
<div
  class="consequences"
  popover="manual"
  role="dialog"
  tabindex="-1"
  aria-labelledby={titleId}
  data-testid="consequence-drawer"
  use:own
  onkeydown={escape}
>
  <header>
    <div>
      <h2 id={titleId} tabindex="-1" bind:this={title}>Consequences</h2>
      <p class="faint">
        {subject}{#if view.head !== null}, previewed on {onBranch(where.name, where.branch)} at commit
          {view.head}{/if}
      </p>
      {#if view.outcome}<p data-outcome={view.outcome}>{outcomeText(view.outcome)}</p>{/if}
    </div>
    <button
      type="button"
      class="btn sm icon ghost"
      aria-label="Close consequences"
      title="Close (Escape)"
      onclick={onclose}><Icon name="x" size={14} /></button
    >
  </header>
  <SubTabs
    label="Consequences"
    {items}
    value="consequence-{shown}"
    onchange={(id) => (shown = id.slice('consequence-'.length) as Tab)}
  />
  <div
    class="content"
    role="tabpanel"
    id="panel-consequence-{shown}"
    aria-labelledby="tab-consequence-{shown}"
    tabindex="-1"
    bind:this={panel}
  >
    {#if shown === 'facts'}
      <ConsequenceStatus section={view.facts} loading="Computing the changes…">
        {#if onmore && view.facts.state === 'incomplete' && view.facts.data}
          <button type="button" class="btn sm" onclick={() => act(onmore)}>List more changes</button
          >
        {/if}
        {@render refresh(view.facts)}
      </ConsequenceStatus>
      {#if view.facts.data}<ConsequenceFacts facts={view.facts.data} />{/if}
    {:else if shown === 'inferences'}
      <label class="form-row"
        >Program <select
          class="select"
          aria-label="Program of the inferences"
          value={profile}
          disabled={view.inferences.state === 'loading'}
          onchange={(e) => oncompute(e.currentTarget.value)}
          ><option value="">Recorded program</option><option value="rdfs-simple">RDFS simple</option
          ><option value="rdfs">RDFS</option><option value="owl-rl">OWL 2 RL</option></select
        ></label
      >
      <ConsequenceStatus section={view.inferences} loading="Computing the inference changes…">
        {#if view.inferences.state === 'unavailable'}
          <button type="button" class="btn sm" onclick={() => act(() => oncompute(profile))}
            >{input.inferences.requested ? 'Compute again' : 'Compute inference changes'}</button
          >
        {/if}
        {#if view.inferences.state !== 'unavailable'}{@render refresh(view.inferences)}{/if}
      </ConsequenceStatus>
      {#if view.inferences.data}
        <EntailmentDiffView
          diff={view.inferences.data}
          {prefixes}
          onproof={view.facts.data ? prove : undefined}
          onfinding={candidate ? support : undefined}
          findingLabel={candidate && !candidate.exact ? 'Inspect on the source' : undefined}
        />
        {#if view.inferences.data.newFindings.length && !candidate?.exact}
          <p class="faint">
            {candidate
              ? candidate.limit
              : 'Supports for a new finding can be read once the change is on a branch.'}
          </p>
        {/if}
      {/if}
    {:else if shown === 'shapes'}
      <ConsequenceStatus section={view.shapes} loading="Validating the result…">
        {@render refresh(view.shapes)}
      </ConsequenceStatus>
      {#if view.shapes.data}<ConsequenceShapes deltas={view.shapes.data} {prefixes} />{/if}
    {:else}
      <ConsequenceStatus section={view.impact} loading="Computing the changes…">
        {@render refresh(view.impact)}
      </ConsequenceStatus>
      {#if view.impact.data}
        <ConsequenceImpact
          impact={view.impact.data}
          {ds}
          commit={head ?? 0}
          {prefixes}
          {profile}
          {canWrite}
        />
      {/if}
    {/if}
  </div>
  {#if commit}
    <footer>
      {#if commit.blocked && view.facts.state !== 'loading' && view.facts.data}
        <p class="warn" role="status">{commit.blocked}</p>
      {/if}
      <div class="row">
        <span class="spacer"></span>
        {#if commit.outdated}
          <button type="button" class="btn sm" onclick={() => act(onrefresh)}>{refreshLabel}</button
          >
        {/if}
        <button type="button" class="btn sm" onclick={onclose}>Cancel</button>
        <button type="button" class="btn sm primary" disabled={!committable} onclick={commit.run}
          >{commit.label}</button
        >
      </div>
    </footer>
  {/if}
  <WhyDrawer
    ds={proof?.ds ?? ds}
    target={proof?.target ?? null}
    {prefixes}
    allowRepair={canWrite}
    onclose={() => (proof = null)}
  />
</div>

{#snippet refresh(section: Section<unknown>)}
  {#if section.state === 'stale'}
    <button type="button" class="btn sm" onclick={() => act(onrefresh)}>{refreshLabel}</button>
  {:else if input.facts.failure && ['unauthorized', 'unavailable'].includes(section.state)}
    <button type="button" class="btn sm" onclick={() => act(onrefresh)}>Try again</button>
  {/if}
{/snippet}

<style>
  .consequences {
    position: fixed;
    inset: 0 0 0 auto;
    margin: 0;
    padding: 0;
    width: min(560px, 94vw);
    max-width: 100%;
    height: 100dvh;
    max-height: none;
    border: 0;
    border-left: 1px solid var(--border-strong);
    background: var(--surface);
    color: var(--text);
    box-shadow: var(--shadow-overlay);
    text-align: left;
  }
  .consequences:popover-open {
    display: flex;
    flex-direction: column;
  }
  @media (prefers-reduced-motion: no-preference) {
    .consequences:popover-open {
      animation: slide-in 0.16s ease-out;
    }
  }
  @keyframes slide-in {
    from {
      transform: translateX(28px);
      opacity: 0;
    }
  }
  @media (max-width: 760px) {
    .consequences {
      width: 100%;
      border: 0;
    }
  }
  header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--sp-3);
    padding: 14px 16px 10px;
  }
  header > div {
    min-width: 0;
    overflow-wrap: anywhere;
  }
  header h2 {
    margin: 0;
    font-size: var(--fs-md);
  }
  header p {
    margin: 2px 0 0;
    font-size: var(--fs-sm);
  }
  footer {
    padding: 10px 16px;
    border-top: 1px solid var(--border);
  }
  footer p {
    margin: 0 0 var(--sp-2);
    font-size: var(--fs-sm);
    overflow-wrap: anywhere;
  }
  .content {
    flex: 1 1 0;
    min-height: 0;
    overflow: auto;
    display: flex;
    flex-direction: column;
    gap: var(--sp-3);
    padding: 12px 16px;
  }
  .content:focus {
    outline: none;
  }
  .content > :global(*) {
    flex: none;
  }
  .content :global(h3) {
    margin: 0;
    font-size: var(--fs-sm);
    font-weight: 600;
  }
</style>
