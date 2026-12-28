<script lang="ts">
  // Change requests of governed vocabularies (ROADMAP item 627, U12 "Vocabulary governance"):
  // the dataset's governed vocabularies with the caller's roles, its change requests by
  // state, and for the open one its history, approvals and the actions the caller's roles
  // allow. The server decides every action; a refusal shows as a toast.
  import { onDestroy, untrack } from 'svelte';
  import { page } from '$app/state';
  import { app } from '$lib/app.svelte';
  import { principalKey } from '$lib/auth';
  import { auth, type Lease } from '$lib/auth.svelte';
  import { fmtRelative } from '$lib/format';
  import {
    actions,
    approvalText,
    eventText,
    hasMore,
    identityOf,
    stateLabel,
    type RequestState,
    type StateFilter,
  } from '$lib/change-requests';
  import { ChangeRequestsPageState } from '$lib/change-requests-page.svelte';
  import ChangeRequestDiff from '$components/ChangeRequestDiff.svelte';

  const ds = $derived(page.url.searchParams.get('ds'));
  const me = $derived(identityOf(auth.who ?? null));
  const prefixes = $derived(ds ? app.prefixes(ds) : {});

  import * as api from '$lib/api';
  import { sameReview } from '$lib/change-requests-diff';
  const ctrl = new ChangeRequestsPageState({
    // the caller's roles decide on an action, and every role needs to read the dataset
    lease: (d, goesOn) => auth.lease(d, 'read', goesOn),
  });
  onDestroy(() => ctrl.close());
  let reviewed = $state.raw<api.Diff | null>(null);
  /**
   * The check of both revisions before a decision. It holds the other decisions back only
   * while its request is open for the caller who started it.
   */
  let verification = $state.raw<Lease | null>(null);
  const verifying = $derived(verification?.stands() ?? false);
  /** The request on the screen: its dataset, the caller and its id. */
  const subject = $derived(JSON.stringify([ctrl.ds, principalKey(auth.who), ctrl.open?.id]));
  /** Why the last decision on a request was not sent. */
  let warning = $state.raw<{ about: string; text: string } | null>(null);

  /** Take one decision at a time, also when two are pressed before the buttons are disabled. */
  function take(decision: () => Promise<void>) {
    if (idle) void decision();
  }

  async function decide(action: 'approve' | 'merge') {
    const r = ctrl.open;
    const on = ctrl.ds;
    const pinned = reviewed;
    const typed = ctrl.typedReview();
    if (!on || !r?.target || !pinned) return;
    const lease = auth.lease(on, 'read', () => ctrl.open === r && ctrl.ds === on && ds === on);
    if (!lease?.stands()) return;
    verification = lease;
    warning = null;
    const about = subject;
    function invalidateReview() {
      reviewed = null;
      warning = { about, text: 'A branch moved. Review the new revisions before deciding.' };
    }
    try {
      const live = await api.diff(on, {
        fromBranch: r.target,
        toBranch: r.source,
        from: 'head',
        to: 'head',
      });
      if (!lease.stands() || reviewed !== pinned) return;
      if (!sameReview(pinned, live) || live.to.commit.seq !== r.sourceHead) {
        invalidateReview();
        await ctrl.show(r, { keepReview: true });
        return;
      }
      await (action === 'approve'
        ? ctrl.review('approve', typed)
        : ctrl.merge(pinned.from.commit.seq, invalidateReview));
    } catch (e) {
      if (lease.stands()) {
        reviewed = null;
        const why = api.errorMessage(e);
        warning = { about, text: `Could not verify both revisions. Refresh the diff. ${why}` };
      }
    } finally {
      if (verification === lease) verification = null;
    }
  }
  let filter = $state<StateFilter>('open');

  const can = $derived(ctrl.open ? actions(ctrl.open, me) : null);
  const editable = $derived(ctrl.editable);
  const openVocabulary = $derived(
    ctrl.open ? (ctrl.vocabularies.find((v) => v.id === ctrl.open?.vocabulary) ?? null) : null,
  );

  $effect(() => {
    // without read access the caller keeps nothing, and the server says what is refused
    const lost = auth.caller !== null && ds && !auth.can(ds, 'read');
    // it goes at once, also while the reads wait after refusals
    const reads = auth.reader !== null;
    const context = [ds, filter, lost ? '' : auth.reader, reads] as const;
    untrack(() => void ctrl.setContext(...context));
  });
  $effect(() => {
    if (ds && auth.reader !== null) void app.loadPrefixes(ds);
  });
  const idle = $derived(!ctrl.busy && !verifying && auth.caller !== null);

  // the badge tone of a request's state: merged and approved read as done, rejected as
  // closed, and the open states stay neutral
  function stateTone(state: RequestState): string {
    if (state === 'merged' || state === 'approved') return 'ok';
    if (state === 'rejected') return 'danger';
    return '';
  }

  function onSubmit(e: SubmitEvent) {
    e.preventDefault();
    void ctrl.submit();
  }
</script>

<svelte:head><title>Change requests{ds ? ` · ${ds}` : ''} | Sparkles</title></svelte:head>

<div class="page-container workbench">
  <header class="page-head">
    <div>
      <h1>Change requests</h1>
      <p class="muted">Proposed changes to the governed vocabularies of a dataset.</p>
    </div>
  </header>
  {#if !ds}
    <p class="muted">Choose a dataset to see its governed vocabularies.</p>
  {:else}
    {#if ctrl.loadError}<div class="error-box" role="alert">{ctrl.loadError}</div>{/if}
    <section class="panel" aria-labelledby="vocabs">
      <div class="panel-head"><h2 id="vocabs">Governed vocabularies</h2></div>
      {#if ctrl.refreshing}<p class="panel-body">Discovering vocabularies…</p>
      {:else if ctrl.vocabularyError}<p class="panel-body" role="alert">
          Vocabulary discovery failed. {ctrl.vocabularyError}
          <button class="btn sm" onclick={() => ctrl.refresh()}>Retry</button>
        </p>
      {:else if ctrl.vocabularies.length === 0}
        <p class="panel-body muted">No vocabulary of /{ds} is governed.</p>
      {:else}
        <ul class="panel-body rows">
          {#each ctrl.vocabularies as v (v.id)}
            <li>
              <strong>{v.title}</strong>
              <span class="muted"
                >on {v.branch ?? 'a deleted branch'}, {v.requiredApprovals}
                {v.requiredApprovals === 1 ? 'approval' : 'approvals'} needed</span
              >
              {#if v.yourRoles.length}<span class="badge">{v.yourRoles.join(', ')}</span>{/if}
            </li>
          {/each}
        </ul>
      {/if}
    </section>

    {#if editable.length}
      <section class="panel" aria-labelledby="new">
        <div class="panel-head"><h2 id="new">Open a change request</h2></div>
        <form class="panel-body new" onsubmit={onSubmit}>
          {#if editable.length > 1}
            <label class="field"
              >Vocabulary
              <select class="select" bind:value={ctrl.draft.vocabulary}>
                {#each editable as v (v.id)}<option value={v.id}>{v.title}</option>{/each}
              </select></label
            >
          {/if}
          <label class="field"
            >Source branch <input class="input" bind:value={ctrl.draft.source} required /></label
          >
          <label class="field"
            >Title <input
              class="input"
              bind:value={ctrl.draft.title}
              required
              maxlength="256"
            /></label
          >
          <label class="field"
            >Description <textarea class="textarea" bind:value={ctrl.draft.description} rows="3"
            ></textarea></label
          >
          <label class="form-row"
            ><input type="checkbox" bind:checked={ctrl.draft.review} /> Open for review now</label
          >
          <div>
            <button
              class="btn primary"
              type="submit"
              disabled={ctrl.creating ||
                auth.caller === null ||
                !ctrl.draft.source.trim() ||
                !ctrl.draft.title.trim()}>Open request</button
            >
          </div>
        </form>
      </section>
    {/if}

    <section class="panel" aria-labelledby="list">
      <div class="panel-head">
        <h2 id="list">Requests</h2>
        <span class="spacer"></span>
        <label class="form-row"
          >State
          <select class="select" bind:value={filter}>
            <option value="open">Open</option>
            <option value="draft">Draft</option>
            <option value="review">In review</option>
            <option value="approved">Approved</option>
            <option value="merged">Merged</option>
            <option value="rejected">Rejected</option>
          </select></label
        >
      </div>
      {#if ctrl.requests.length === 0}
        <p class="panel-body muted">
          {#if hasMore(ctrl.next)}
            No matching change requests in this partial scan yet. Load more to keep scanning.
          {:else}
            No change requests in this state.
          {/if}
        </p>
      {:else}
        <div class="table-scroll">
          <table class="data">
            <thead
              ><tr
                ><th>Title</th><th>Branches</th><th>State</th><th>Approvals</th><th>Updated</th></tr
              ></thead
            >
            <tbody>
              {#each ctrl.requests as r (r.id)}
                <tr class:current={ctrl.open?.id === r.id}>
                  <td><button class="link" onclick={() => ctrl.show(r)}>{r.title}</button></td>
                  <td>{r.source} → {r.target ?? 'a deleted branch'}</td>
                  <td><span class="badge {stateTone(r.state)}">{stateLabel(r.state)}</span></td>
                  <td>{r.unreadable ? 'Branch unreadable' : approvalText(r.approvals)}</td>
                  <td class="faint">{fmtRelative(r.updated)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
        {#if ctrl.partial && hasMore(ctrl.next)}
          <p class="panel-body muted">Partial scan — more requests remain.</p>
        {/if}
      {/if}
      {#if hasMore(ctrl.next)}
        <div class="panel-body">
          <button
            class="btn sm"
            disabled={ctrl.loadingMore || ctrl.refreshing}
            onclick={() => ctrl.refresh(true)}>More</button
          >
        </div>
      {/if}
    </section>

    {#if ctrl.open && can}
      <section class="panel" aria-label="Change request {ctrl.open.title}">
        <div class="panel-head"><h2>{ctrl.open.title}</h2></div>
        <div class="panel-body detail">
          <p class="muted">
            {ctrl.open.author} proposes {ctrl.open.source}{ctrl.open.sourceHead != null
              ? ` at commit ${ctrl.open.sourceHead}`
              : ''} for {ctrl.open.target ?? 'a deleted branch'} ·
            <span class="badge {stateTone(ctrl.open.state)}">{stateLabel(ctrl.open.state)}</span>
            · {approvalText(ctrl.open.approvals)}
          </p>
          {#if ctrl.open.sourceGone}<div class="error-box">
              The source branch no longer exists.
            </div>{/if}
          {#if ctrl.open.merging}<p class="muted">A merge of this request is running.</p>{/if}
          {#if ctrl.open.description}<p class="description">{ctrl.open.description}</p>{/if}
          {#if warning?.about === subject}<p role="alert">{warning.text}</p>{/if}
          <ChangeRequestDiff
            onready={(d) => (reviewed = d)}
            {ds}
            request={ctrl.open}
            vocabulary={openVocabulary}
            {prefixes}
          />
          <ol class="rows events" aria-label="History">
            {#each ctrl.open.events ?? [] as e, i (i)}
              <li>
                {eventText(e)}
                <span class="faint">{fmtRelative(e.at)}</span>
                {#if e.body}<blockquote>{e.body}</blockquote>{/if}
              </li>
            {/each}
          </ol>
          {#if can.comment || can.review}
            <label class="field"
              >Review <textarea
                class="textarea"
                bind:value={ctrl.reviewBody}
                rows="3"
                placeholder="What you looked at"></textarea></label
            >
          {/if}
          <div class="actions">
            {#if can.comment}
              <button
                class="btn"
                disabled={!idle || !ctrl.reviewBody.trim()}
                onclick={() => take(() => ctrl.review('comment'))}>Comment</button
              >
            {/if}
            {#if can.approve}
              <button
                class="btn"
                disabled={!idle || !reviewed}
                onclick={() => take(() => decide('approve'))}>Approve</button
              >
            {/if}
            {#if can.review}
              <button
                class="btn"
                disabled={!idle}
                onclick={() => take(() => ctrl.review('changes'))}>Ask for changes</button
              >
            {/if}
            {#if can.merge}
              <button
                class="btn primary"
                disabled={!idle || !reviewed}
                onclick={() => take(() => decide('merge'))}>Merge</button
              >
            {/if}
            {#if can.author && ctrl.open.status === 'draft'}
              <button
                class="btn"
                disabled={!idle}
                onclick={() => take(() => ctrl.move('review', 'Opened for review'))}
                >Open for review</button
              >
            {/if}
            {#if can.author && ctrl.open.status === 'review'}
              <button
                class="btn"
                disabled={!idle}
                onclick={() => take(() => ctrl.move('draft', 'Moved to draft'))}
                >Back to draft</button
              >
            {/if}
            {#if can.author || can.reject}
              <button
                class="btn danger"
                disabled={!idle}
                onclick={() => take(() => ctrl.move('rejected', 'Closed'))}
                >{can.author ? 'Withdraw' : 'Reject'}</button
              >
            {/if}
          </div>
        </div>
      </section>
    {/if}
  {/if}
</div>

<style>
  .rows {
    display: grid;
    gap: var(--sp-2);
    margin: 0;
    padding-left: var(--sp-5);
  }
  .rows li {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-1) var(--sp-2);
  }
  .new {
    display: grid;
    gap: var(--sp-3);
    max-width: 36rem;
  }
  .detail {
    display: grid;
    gap: var(--sp-3);
  }
  .detail p {
    margin: 0;
  }
  .spacer {
    flex: 1;
  }
  tr.current td {
    background: var(--active);
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sp-2);
  }
  button.link {
    background: none;
    border: 0;
    padding: 0;
    font: inherit;
    color: var(--iri);
    text-align: left;
    cursor: pointer;
  }
  button.link:hover {
    text-decoration: underline;
  }
  blockquote {
    flex-basis: 100%;
    margin: 0;
    padding: var(--sp-2) var(--sp-3);
    border-radius: var(--r);
    background: var(--surface-2);
    color: var(--text-2);
    white-space: pre-wrap;
  }
  .description {
    white-space: pre-wrap;
  }
</style>
