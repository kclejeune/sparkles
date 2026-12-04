<script lang="ts">
  // Change requests of governed vocabularies (ROADMAP item 627, U12 "Vocabulary governance"):
  // the dataset's governed vocabularies with the caller's roles, its change requests by
  // state, and for the open one its history, approvals and the actions the caller's roles
  // allow. The server decides every action; a refusal shows as a toast.
  import { page } from '$app/state';
  import { app } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { fmtRelative } from '$lib/format';
  import {
    actions,
    approvalText,
    eventText,
    hasMore,
    identityOf,
    stateLabel,
    type StateFilter,
  } from '$lib/change-requests';
  import { ChangeRequestsPageState } from '$lib/change-requests-page.svelte';
  import ChangeRequestDiff from '$components/ChangeRequestDiff.svelte';

  const ds = $derived(page.url.searchParams.get('ds'));
  const me = $derived(identityOf(auth.who ?? null));
  const prefixes = $derived(ds ? app.prefixes(ds) : {});

  const ctrl = new ChangeRequestsPageState();
  let filter = $state<StateFilter>('open');

  const can = $derived(ctrl.open ? actions(ctrl.open, me) : null);
  const editable = $derived(ctrl.editable);
  const openVocabulary = $derived(
    ctrl.open ? (ctrl.vocabularies.find((v) => v.id === ctrl.open?.vocabulary) ?? null) : null,
  );

  $effect(() => {
    void ctrl.setContext(ds, filter);
    if (ds) void app.loadPrefixes(ds);
  });

  function onSubmit(e: SubmitEvent) {
    e.preventDefault();
    void ctrl.submit();
  }
</script>

<svelte:head><title>Change requests · Sparkles</title></svelte:head>

<div class="cr">
  <h1>Change requests</h1>
  {#if !ds}
    <p class="muted">Choose a dataset to see its governed vocabularies.</p>
  {:else}
    {#if ctrl.loadError}<p class="error" role="alert">{ctrl.loadError}</p>{/if}
    <section aria-labelledby="vocabs">
      <h2 id="vocabs">Governed vocabularies</h2>
      {#if ctrl.vocabularies.length === 0}
        <p class="muted">No vocabulary of /{ds} is governed.</p>
      {:else}
        <ul class="vocabs">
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
      <section aria-labelledby="new">
        <h2 id="new">Open a change request</h2>
        <form class="new" onsubmit={onSubmit}>
          {#if editable.length > 1}
            <label
              >Vocabulary
              <select bind:value={ctrl.draft.vocabulary}>
                {#each editable as v (v.id)}<option value={v.id}>{v.title}</option>{/each}
              </select></label
            >
          {/if}
          <label>Source branch <input bind:value={ctrl.draft.source} required /></label>
          <label>Title <input bind:value={ctrl.draft.title} required maxlength="256" /></label>
          <label
            >Description <textarea bind:value={ctrl.draft.description} rows="3"></textarea></label
          >
          <label class="inline"
            ><input type="checkbox" bind:checked={ctrl.draft.review} /> Open for review now</label
          >
          <button
            type="submit"
            disabled={ctrl.creating || !ctrl.draft.source.trim() || !ctrl.draft.title.trim()}
            >Open request</button
          >
        </form>
      </section>
    {/if}

    <section aria-labelledby="list">
      <h2 id="list">Requests</h2>
      <label
        >State
        <select bind:value={filter}>
          <option value="open">Open</option>
          <option value="draft">Draft</option>
          <option value="review">In review</option>
          <option value="approved">Approved</option>
          <option value="merged">Merged</option>
          <option value="rejected">Rejected</option>
        </select></label
      >
      {#if ctrl.requests.length === 0}
        <p class="muted">
          {#if hasMore(ctrl.next)}
            No matching change requests in this partial scan yet. Load more to keep scanning.
          {:else}
            No change requests in this state.
          {/if}
        </p>
      {:else}
        <table>
          <thead
            ><tr><th>Title</th><th>Branches</th><th>State</th><th>Approvals</th><th>Updated</th></tr
            ></thead
          >
          <tbody>
            {#each ctrl.requests as r (r.id)}
              <tr class:current={ctrl.open?.id === r.id}>
                <td><button class="link" onclick={() => ctrl.show(r)}>{r.title}</button></td>
                <td>{r.source} → {r.target ?? 'a deleted branch'}</td>
                <td><span class="badge state-{r.state}">{stateLabel(r.state)}</span></td>
                <td>{r.unreadable ? 'Branch unreadable' : approvalText(r.approvals)}</td>
                <td>{fmtRelative(r.updated)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
        {#if ctrl.partial && hasMore(ctrl.next)}
          <p class="muted">Partial scan — more requests remain.</p>
        {/if}
      {/if}
      {#if hasMore(ctrl.next)}
        <button disabled={ctrl.loadingMore || ctrl.refreshing} onclick={() => ctrl.refresh(true)}
          >More</button
        >
      {/if}
    </section>

    {#if ctrl.open && can}
      <section class="detail" aria-label="Change request {ctrl.open.title}">
        <h2>{ctrl.open.title}</h2>
        <p class="muted">
          {ctrl.open.author} proposes {ctrl.open.source}{ctrl.open.sourceHead != null
            ? ` at commit ${ctrl.open.sourceHead}`
            : ''} for {ctrl.open.target ?? 'a deleted branch'} ·
          <span class="badge state-{ctrl.open.state}">{stateLabel(ctrl.open.state)}</span>
          · {approvalText(ctrl.open.approvals)}
        </p>
        {#if ctrl.open.sourceGone}<p class="error">The source branch no longer exists.</p>{/if}
        {#if ctrl.open.merging}<p class="muted">A merge of this request is running.</p>{/if}
        {#if ctrl.open.description}<p class="description">{ctrl.open.description}</p>{/if}
        <ChangeRequestDiff {ds} request={ctrl.open} vocabulary={openVocabulary} {prefixes} />
        <ol class="events" aria-label="History">
          {#each ctrl.open.events ?? [] as e, i (i)}
            <li>
              {eventText(e)}
              <span class="muted">{fmtRelative(e.at)}</span>
              {#if e.body}<blockquote>{e.body}</blockquote>{/if}
            </li>
          {/each}
        </ol>
        {#if can.comment || can.review}
          <label
            >Review <textarea bind:value={ctrl.reviewBody} rows="3" placeholder="What you looked at"
            ></textarea></label
          >
        {/if}
        <div class="actions">
          {#if can.comment}
            <button
              disabled={ctrl.busy || !ctrl.reviewBody.trim()}
              onclick={() => ctrl.review('comment')}>Comment</button
            >
          {/if}
          {#if can.approve}
            <button disabled={ctrl.busy} onclick={() => ctrl.review('approve')}>Approve</button>
          {/if}
          {#if can.review}
            <button disabled={ctrl.busy} onclick={() => ctrl.review('changes')}
              >Ask for changes</button
            >
          {/if}
          {#if can.merge}
            <button class="primary" disabled={ctrl.busy} onclick={() => ctrl.merge()}>Merge</button>
          {/if}
          {#if can.author && ctrl.open.status === 'draft'}
            <button disabled={ctrl.busy} onclick={() => ctrl.move('review', 'Opened for review')}
              >Open for review</button
            >
          {/if}
          {#if can.author && ctrl.open.status === 'review'}
            <button disabled={ctrl.busy} onclick={() => ctrl.move('draft', 'Moved to draft')}
              >Back to draft</button
            >
          {/if}
          {#if can.author || can.reject}
            <button disabled={ctrl.busy} onclick={() => ctrl.move('rejected', 'Closed')}
              >{can.author ? 'Withdraw' : 'Reject'}</button
            >
          {/if}
        </div>
      </section>
    {/if}
  {/if}
</div>

<style>
  .cr {
    display: grid;
    gap: 1rem;
    max-width: 72rem;
    padding: 1rem;
  }
  .muted {
    color: var(--muted, #888);
  }
  .error {
    color: var(--danger, #c33);
  }
  .vocabs,
  .events {
    display: grid;
    gap: 0.4rem;
    padding-left: 1.2rem;
  }
  .new {
    display: grid;
    gap: 0.5rem;
    max-width: 36rem;
  }
  .new label,
  .detail label {
    display: grid;
    gap: 0.2rem;
  }
  .new label.inline {
    display: flex;
    align-items: center;
    gap: 0.4rem;
  }
  table {
    width: 100%;
    border-collapse: collapse;
  }
  th,
  td {
    text-align: left;
    padding: 0.3rem 0.5rem;
    border-bottom: 1px solid var(--border, #ddd);
  }
  tr.current {
    background: var(--hover, rgba(127, 127, 127, 0.1));
  }
  .badge {
    border-radius: 0.6rem;
    padding: 0 0.5rem;
    font-size: 0.85em;
    border: 1px solid var(--border, #ccc);
  }
  .state-approved,
  .state-merged {
    border-color: var(--ok, #2a7);
  }
  .state-rejected {
    border-color: var(--danger, #c33);
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: 0.5rem;
  }
  button.link {
    background: none;
    border: none;
    padding: 0;
    color: var(--link, inherit);
    text-decoration: underline;
    cursor: pointer;
  }
  blockquote {
    margin: 0.2rem 0 0;
    padding-left: 0.6rem;
    border-left: 2px solid var(--border, #ccc);
    white-space: pre-wrap;
  }
  .description {
    white-space: pre-wrap;
  }
  @media (max-width: 40rem) {
    table {
      display: block;
      overflow-x: auto;
    }
  }
</style>
