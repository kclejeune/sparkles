<script lang="ts">
  // "What stops being true if this source is removed?" for a source, a named graph or a
  // claim. A preview writes nothing. Comparing registered answers writes a draft branch, and
  // confirming writes the branch being viewed, so each is an explicit action of its own.
  import { onDestroy, tick, untrack } from 'svelte';
  import { resolve } from '$app/paths';
  import type { PrefixMap } from '$lib/rdf';
  import { displayIri } from '$lib/rdf';
  import { principalKey } from '$lib/auth';
  import { auth } from '$lib/auth.svelte';
  import { splitTarget } from '$lib/branches';
  import { fmtInt } from '$lib/format';
  import { isAbort, LatestRun } from '$lib/supersede';
  import {
    bucket,
    compareAnswers,
    COMPARISON_ENDED,
    confirmWithdrawal,
    failureOf,
    isIncomplete,
    previewStands,
    previewWithdrawal,
    targetProblem,
    VERDICTS,
    type Failure,
    type TargetKind,
    type Verdict,
    type WithdrawalItem,
    type WithdrawalPreview,
    type WithdrawalTarget,
  } from '$lib/source-withdrawal';
  import Modal from './Modal.svelte';
  import TermView from './TermView.svelte';
  import WhyDrawer, { type WhyDrawerTarget } from './WhyDrawer.svelte';

  let {
    ds,
    target,
    suggestions = {},
    prefixes = {},
    canWrite = false,
    needs = 'write access to this dataset',
    onapplied,
    onclose,
  }: {
    /** The dataset or `dataset@branch` to withdraw from, at its head. */
    ds: string;
    /** The target the caller chose. Its preview starts at once when it names an IRI. */
    target: WithdrawalTarget;
    /** Known IRIs to offer for each kind of target. */
    suggestions?: Partial<Record<TargetKind, string[]>>;
    prefixes?: PrefixMap;
    /** Whether the caller may change the dataset, or may for the target in the form. */
    canWrite?: boolean | ((target: WithdrawalTarget) => boolean);
    /** What a caller who may only preview lacks. */
    needs?: string;
    onapplied?: (commit: number) => void;
    onclose: () => void;
  } = $props();

  const LABEL = {
    lost: 'Lost',
    survives: 'Survives via other support',
    unknown: 'Unknown / capped',
  } as const satisfies Record<Verdict, string>;
  const HINT = {
    lost: 'No longer holds after the withdrawal.',
    survives: 'Still holds without the target.',
    unknown: 'Not proven either way. Do not read these as surviving.',
  } as const satisfies Record<Verdict, string>;
  const KIND = {
    fact: 'Fact',
    inference: 'Inference',
    answer: 'Registered answer',
    assessment: 'Assessment',
    report: 'Report',
  } as const;
  const SHOWN = 20;
  const uid = $props.id();

  let open = $state(true);
  let kind = $state<TargetKind>(untrack(() => target.kind));
  let iri = $state(untrack(() => target.iri));
  let preview = $state.raw<WithdrawalPreview | null>(null);
  let failure = $state.raw<Failure | null>(null);
  let busy = $state<'' | 'preview' | 'answers' | 'confirm'>('');
  let problem = $state('');
  let answersError = $state('');
  /** The branch of the last comparison, and the caller it was created for. */
  let draft = $state.raw<{ name: string; by: string } | null>(null);
  /** The last comparison of this preview. It still names its branch after it has ended. */
  let latest: object | null = null;
  /** The caller who consented to the withdrawal. */
  let consent = $state<string | null>(null);
  let uncertain = $state(false);
  let applied = $state<number | null>(null);
  let expanded = $state<Partial<Record<Verdict, boolean>>>({});
  let why = $state.raw<WhyDrawerTarget | null>(null);
  let previewButton = $state<HTMLButtonElement>();
  let receipt = $state<HTMLElement>();

  const runs = new LatestRun();
  const opener = document.activeElement;
  onDestroy(() => {
    runs.abortAll();
    queueMicrotask(() => {
      const active = document.activeElement;
      if (active && active !== document.body && active.isConnected) return;
      const back =
        opener instanceof HTMLElement && opener.isConnected && opener !== document.body
          ? opener
          : document.querySelector<HTMLElement>('main[tabindex]');
      back?.focus({ preventScroll: true });
    });
  });

  const incomplete = $derived(!!preview && isIncomplete(preview));
  const unknown = $derived(preview ? bucket(preview, 'unknown') : null);
  const phase = $derived(
    busy === 'preview'
      ? 'loading'
      : (failure?.state ?? (preview ? (incomplete ? 'incomplete' : 'ready') : 'idle')),
  );
  const branch = $derived(splitTarget(ds));
  /** Without this the dialog only previews, and offers neither a draft branch nor a write. */
  const may = (t: WithdrawalTarget) => (typeof canWrite === 'function' ? canWrite(t) : canWrite);
  const writable = $derived(may({ kind, iri: iri.trim() }));
  /** The confirmed caller. While the caller is read again, nobody is confirmed. */
  const caller = $derived(!auth.rechecking && auth.error === null ? principalKey(auth.who) : null);
  /** The confirmed caller who may write. */
  const writer = $derived(writable ? caller : null);
  // a branch outlives the grant that created it, but is named to no other caller
  const ownDraft = $derived(draft?.by === caller ? draft?.name : undefined);
  const agreed = $derived(consent !== null && consent === writer);
  // Consent does not pass to another caller, or return with a later grant, and a comparison
  // does not go on.
  $effect(() => {
    void writer;
    consent = null;
    untrack(() => {
      if (busy !== 'answers') return;
      runs.claim('work');
      busy = '';
      answersError = COMPARISON_ENDED;
    });
  });
  const canConfirm = $derived(
    writer !== null &&
      !!preview?.canApply &&
      !preview.blocked &&
      !failure &&
      !busy &&
      applied === null,
  );

  /** Drop what describes the previous target or state, and stop the reads behind it. */
  function reset() {
    runs.abortAll();
    busy = '';
    preview = null;
    failure = null;
    problem = '';
    answersError = '';
    draft = null;
    latest = null;
    consent = null;
    uncertain = false;
    expanded = {};
    why = null;
  }

  async function run() {
    const chosen = { kind, iri: iri.trim() };
    reset();
    problem = targetProblem(chosen);
    if (problem) return;
    const owns = runs.claim('work');
    busy = 'preview';
    try {
      const result = await previewWithdrawal(ds, chosen, runs.signal('work')!);
      if (owns()) preview = result;
    } catch (e) {
      if (owns() && !isAbort(e)) failure = failureOf(e);
    } finally {
      if (owns()) busy = '';
    }
  }

  /** The preview no longer describes the head: take the consent back with it. */
  async function invalidate(f: Failure) {
    failure = f;
    consent = null;
    await tick();
    previewButton?.focus();
  }

  async function answers() {
    if (writer === null || !preview || busy || failure) return;
    const from = preview;
    const by = writer;
    const run = (latest = {});
    const owns = runs.claim('work');
    // `tenure` ends at once with the caller, and the run with the target or the page
    const signal = AbortSignal.any([auth.tenure, runs.signal('work')!]);
    // the effect above runs too late to stop what a lost grant leaves on its way
    const stands = () => !signal.aborted && writer === by && may(from.target);
    busy = 'answers';
    answersError = '';
    consent = null;
    try {
      const result = await compareAnswers(ds, from, signal, stands, (name) => {
        if (latest === run) draft = { name, by };
      });
      if (!owns()) return;
      if (stands()) preview = result;
      else answersError = COMPARISON_ENDED;
    } catch (e) {
      if (!owns()) return;
      if (isAbort(e) || !stands()) {
        answersError = COMPARISON_ENDED;
        return;
      }
      const f = failureOf(e);
      if (f.state === 'stale') await invalidate(f);
      else answersError = f.message;
    } finally {
      if (owns()) busy = '';
    }
  }

  /** Check the head as the person consents or returns to the page, before any write. */
  async function recheck() {
    if (!preview || busy || failure || applied !== null) return;
    const current = preview;
    const owns = runs.claim('head');
    try {
      await previewStands(ds, current, runs.signal('head')!);
    } catch (e) {
      if (!owns() || isAbort(e) || busy || preview !== current) return;
      const f = failureOf(e);
      if (f.state === 'stale') await invalidate(f);
    }
  }

  async function confirm() {
    if (!canConfirm || !agreed || !preview) return;
    const from = preview;
    const owns = runs.claim('work');
    busy = 'confirm';
    try {
      const result = await confirmWithdrawal(
        ds,
        from,
        runs.signal('work')!,
        // the consent can end during the read of the head, though the access is back by now
        () => agreed && may(from.target),
      );
      if (!owns()) return;
      busy = '';
      if (result.ok) {
        applied = result.commit;
        consent = null;
        onapplied?.(result.commit);
        await tick();
        receipt?.focus();
      } else {
        uncertain = result.uncertain;
        await invalidate(result.failure);
      }
    } catch (e) {
      if (owns() && !isAbort(e)) await invalidate(failureOf(e));
    } finally {
      if (owns()) busy = '';
    }
  }

  function close() {
    open = false;
    onclose();
  }

  // A new dataset or target starts over, so no late answer describes the wrong one.
  $effect(() => {
    void ds;
    const next = target;
    untrack(() => {
      kind = next.kind;
      iri = next.iri;
      applied = null;
      reset();
      if (iri) void run();
    });
    return () => runs.abortAll();
  });

  const countText = (total: number, atLeast: boolean) =>
    atLeast ? (total ? `${fmtInt(total)}+` : 'Not counted') : fmtInt(total);
</script>

<svelte:window onfocus={() => void recheck()} />

{#snippet row(item: WithdrawalItem)}
  <li>
    <div class="what">
      <span class="badge">{KIND[item.kind]}</span>
      {#if item.triple}
        <span class="mono"
          ><TermView term={item.triple.s} {prefixes} />{' '}<TermView
            term={item.triple.p}
            {prefixes}
          />{' '}<TermView term={item.triple.o} {prefixes} /></span
        >
      {:else}<span class="mono">{item.name}</span>{/if}
      {#if item.kind === 'inference' && item.triple}
        {@const triple = item.triple}
        <button
          type="button"
          class="btn sm"
          aria-label={`Show proof of ${[triple.s, triple.p, triple.o]
            .map((t) => (t.type === 'uri' ? displayIri(t.value, prefixes) : String(t.value)))
            .join(' ')}`}
          onclick={(e) =>
            (why = {
              kind: 'triple',
              triple,
              context: { source: 'materialized' },
              opener: e.currentTarget,
            })}>Show proof</button
        >
      {/if}
    </div>
    <p class="faint small">
      {item.reason}{#if item.graph}{' '}Graph
        <span class="mono">{displayIri(item.graph, prefixes)}</span>.{/if}
    </p>
    {#if item.lostRows?.length}
      <details>
        <summary>Rows that are lost</summary>
        <ul class="rows">
          {#each item.lostRows.slice(0, SHOWN) as cells, i (i)}
            <li class="mono small">
              {#each cells as term, j (j)}<TermView {term} {prefixes} />{' '}{/each}
            </li>
          {/each}
        </ul>
        {#if item.lostRows.length > SHOWN}<p class="faint small">
            Showing {SHOWN} of {fmtInt(item.lostRows.length)} rows.
          </p>{/if}
      </details>
    {/if}
  </li>
{/snippet}

<Modal bind:open title="Withdraw a source" width={860} closeDisabled={busy === 'confirm'} {onclose}>
  <div class="explorer" data-testid="withdrawal-explorer" data-state={phase}>
    <p>
      What stops being true if this source is removed from <span class="mono">{branch.name}</span>
      on branch <span class="mono">{branch.branch}</span>?
    </p>
    {#if applied === null}
      <form
        class="pick"
        onsubmit={(e) => {
          e.preventDefault();
          void run();
        }}
      >
        <label class="field"
          >Target
          <select
            class="select"
            bind:value={kind}
            disabled={busy === 'confirm'}
            onchange={() => reset()}
          >
            <option value="source">Source</option>
            <option value="graph">Named graph</option>
            <option value="claim">Claim</option>
          </select>
        </label>
        <label class="field iri"
          >IRI
          <input
            class="input mono"
            bind:value={iri}
            list={`withdrawal-iris-${uid}`}
            disabled={busy === 'confirm'}
            aria-invalid={!!problem}
            aria-describedby={problem ? `withdrawal-problem-${uid}` : undefined}
            oninput={() => reset()}
          />
          <datalist id={`withdrawal-iris-${uid}`}>
            {#each suggestions[kind] ?? [] as value (value)}<option {value}></option>{/each}
          </datalist>
        </label>
        <button class="btn" bind:this={previewButton} disabled={busy === 'confirm'}
          >{preview || failure ? 'Preview again' : 'Preview withdrawal'}</button
        >
      </form>
      {#if problem}<p id={`withdrawal-problem-${uid}`} class="error-box" role="alert">
          {problem}
        </p>{/if}
    {/if}

    <p class="status" role="status">
      {#if busy === 'preview'}<span class="spinner"></span> Previewing the withdrawal…
      {:else if busy === 'answers'}<span class="spinner"></span> Comparing registered answers…
      {:else if busy === 'confirm'}<span class="spinner"></span> Withdrawing…
      {:else if preview && !failure && applied === null}
        {incomplete
          ? 'Incomplete preview. Some dependent results are unknown.'
          : 'Preview ready. Every dependent result that was found has a verdict.'}
      {/if}
    </p>

    {#if failure}
      <div class="error-box" role="alert">
        <strong
          >{uncertain
            ? 'Withdrawal not confirmed'
            : {
                stale: 'Preview out of date',
                unauthorized: 'Not authorized',
                unsupported: 'Not supported by this server',
                unavailable: 'Withdrawal unavailable',
              }[failure.state]}</strong
        >
        <p>
          {uncertain
            ? 'The server did not confirm the result, so the withdrawal may have been published. Check the dataset history before trying again.'
            : failure.message}
        </p>
      </div>
    {/if}

    {#if applied !== null}
      <p class="receipt" role="status" tabindex="-1" bind:this={receipt}>
        Withdrew <span class="mono">{iri}</span> in commit {applied}.
      </p>
    {/if}

    {#if preview && applied === null}
      <div class="outcome">
        <p>
          At commit {preview.revision.commit}, the withdrawal deletes
          <strong>{fmtInt(preview.removed)}</strong>
          quad{preview.removed === 1 ? '' : 's'} and adds {fmtInt(preview.recorded)}.
        </p>
        {#if preview.blocked}<p class="notice">{preview.blocked}</p>{/if}
        {#each preview.notes as note, i (i)}<p class="faint small">{note}</p>{/each}

        {#each VERDICTS as verdict (verdict)}
          {@const b = bucket(preview, verdict)}
          {@const shown = expanded[verdict] ? b.items : b.items.slice(0, SHOWN)}
          <section
            class="bucket {verdict}"
            aria-labelledby={`withdrawal-${verdict}-${uid}`}
            data-testid={`withdrawal-${verdict}`}
          >
            <h3 id={`withdrawal-${verdict}-${uid}`}>
              {LABEL[verdict]} <span class="count-badge">{countText(b.total, b.open)}</span>
            </h3>
            <p class="faint small">{HINT[verdict]}</p>
            {#if b.items.length}
              <ul>
                {#each shown as item (item.id)}{@render row(item)}{/each}
              </ul>
            {:else if !b.gaps.length}<p class="faint">None.</p>{/if}
            {#if b.items.length > shown.length}
              <button
                type="button"
                class="btn sm"
                onclick={() => (expanded = { ...expanded, [verdict]: true })}
                >Show all {fmtInt(b.items.length)} listed results</button
              >
            {/if}
            {#each b.gaps as gap, i (i)}
              <p class="gap">
                <strong
                  >{gap.count === null
                    ? 'Uncounted results.'
                    : `${fmtInt(gap.count)} not listed.`}</strong
                >
                {gap.reason}
              </p>
            {/each}
          </section>
        {/each}

        {#if preview.queries.length && preview.canApply && writable && !failure}
          <section class="answers" aria-label="Registered answers">
            <p>
              Comparing registered answers creates a draft branch, withdraws the target there and
              runs each query on both states. The draft branch remains afterwards.
            </p>
            <button
              type="button"
              class="btn"
              disabled={!!busy || writer === null}
              onclick={() => void answers()}>Compare answers on a draft branch</button
            >
          </section>
        {/if}
        {#if answersError}<p class="error-box" role="alert">
            The registered answers were not compared. {answersError}
          </p>{/if}

        {#if canConfirm}
          <label class="consent">
            <input
              type="checkbox"
              bind:checked={() => agreed, (on) => (consent = on ? writer : null)}
              onchange={() => agreed && void recheck()}
            />
            <span>
              I want to withdraw <span class="mono">{preview.target.iri}</span> from {branch.name}
              on branch {branch.branch}.{#if incomplete && unknown}{' '}I accept that {unknown.open
                  ? 'an uncounted number of'
                  : fmtInt(unknown.total)} dependent result{!unknown.open && unknown.total === 1
                  ? ' is'
                  : 's are'} unknown.{/if}
            </span>
          </label>
        {:else if !writable}
          <p class="faint">Confirming a withdrawal needs {needs}.</p>
        {/if}
      </div>
    {/if}

    {#if ownDraft}<p class="faint small">
        Draft branch <a
          href={`${resolve('/datasets/[name]', { name: branch.name })}?branch=${encodeURIComponent(ownDraft)}`}
          >{ownDraft}</a
        > stays available after this dialog closes.
      </p>{/if}
  </div>
  {#snippet actions()}
    <button class="btn ghost" disabled={busy === 'confirm'} onclick={close}
      >{applied === null ? 'Cancel' : 'Close'}</button
    >
    {#if applied === null && writable}
      <button
        class="btn danger solid"
        disabled={!canConfirm || !agreed}
        onclick={() => void confirm()}>Withdraw</button
      >
    {/if}
  {/snippet}
</Modal>

<WhyDrawer {ds} target={why} {prefixes} onclose={() => (why = null)} />

<style>
  .explorer,
  .outcome,
  .bucket,
  .answers {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--sp-2);
  }
  .outcome {
    gap: var(--sp-3);
  }
  .pick {
    display: flex;
    flex-wrap: wrap;
    align-items: end;
    gap: var(--sp-2);
  }
  .pick .iri {
    flex: 1 1 18rem;
    min-width: 0;
  }
  .status:empty {
    display: none;
  }
  .bucket {
    border-left: 3px solid var(--border-strong);
    padding-left: var(--sp-3);
  }
  .bucket.lost {
    border-left-color: var(--removed);
  }
  .bucket.survives {
    border-left-color: var(--added);
  }
  .bucket.unknown {
    border-left-color: var(--warn);
  }
  h3 {
    margin: 0;
    font-size: var(--fs-md);
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: var(--sp-2);
  }
  li {
    overflow-wrap: anywhere;
    min-width: 0;
  }
  .what {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
  }
  .what .mono {
    min-width: 0;
  }
  .gap,
  .notice {
    border-left: 3px solid var(--warn);
    padding-left: var(--sp-2);
  }
  .bucket .gap {
    border: 0;
    padding: 0;
  }
  .consent {
    display: flex;
    align-items: baseline;
    gap: var(--sp-2);
    overflow-wrap: anywhere;
  }
  .receipt:focus {
    outline: none;
  }
  details > summary {
    cursor: pointer;
  }
</style>
