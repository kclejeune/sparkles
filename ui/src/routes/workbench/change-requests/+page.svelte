<script lang="ts">
  // Change requests of governed vocabularies (ROADMAP item 627, U12 "Vocabulary governance"):
  // the dataset's governed vocabularies with the caller's roles, its change requests by
  // state, and for the open one its history, approvals and the actions the caller's roles
  // allow. The server decides every action; a refusal shows as a toast.
  import { page } from '$app/state';
  import { errorMessage } from '$lib/api';
  import { toasts } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { fmtRelative } from '$lib/format';
  import {
    actions,
    approvalText,
    createRequest,
    eventText,
    getRequest,
    hasMore,
    identityOf,
    listRequests,
    listVocabularies,
    mergeRequest,
    reviewRequest,
    stateLabel,
    updateRequest,
    type ChangeRequest,
    type RequestStatus,
    type StateFilter,
    type Verdict,
    type Vocabulary,
  } from '$lib/change-requests';

  const ds = $derived(page.url.searchParams.get('ds'));
  const me = $derived(identityOf(auth.who ?? null));

  let vocabularies = $state<Vocabulary[]>([]);
  let requests = $state<ChangeRequest[]>([]);
  let next = $state<string | null>(null);
  let partial = $state(false);
  let filter = $state<StateFilter>('open');
  let loadError = $state<string | null>(null);
  let open = $state<ChangeRequest | null>(null);
  let busy = $state(false);
  let loadingMore = $state(false);
  let reviewBody = $state('');
  let draft = $state({ vocabulary: '', source: '', title: '', description: '', review: true });
  let creating = $state(false);
  let listGen = 0;
  let detailGen = 0;
  let prevDs: string | null = null;

  const can = $derived(open ? actions(open, me) : null);
  const editable = $derived(vocabularies.filter((v) => v.yourRoles.includes('editor')));

  async function refresh(more = false) {
    if (!ds) return;
    if (more) {
      if (loadingMore || !hasMore(next)) return;
      loadingMore = true;
    }
    const currentDs = ds;
    const currentFilter = filter;
    const after = more ? (next ?? undefined) : undefined;
    const gen = more ? listGen : ++listGen;
    try {
      const [v, l] = await Promise.all([
        more ? Promise.resolve({ vocabularies }) : listVocabularies(currentDs),
        listRequests(currentDs, { state: currentFilter, after }),
      ]);
      if (gen !== listGen || ds !== currentDs || filter !== currentFilter) return;
      vocabularies = v.vocabularies;
      requests = more ? [...requests, ...l.changeRequests] : l.changeRequests;
      next = l.next;
      partial = l.partial ?? false;
      loadError = null;
    } catch (e) {
      if (gen !== listGen || ds !== currentDs || filter !== currentFilter) return;
      if (!more) {
        vocabularies = [];
        requests = [];
        next = null;
        partial = false;
      }
      loadError = errorMessage(e);
    } finally {
      if (more && gen === listGen) {
        loadingMore = false;
      }
    }
  }

  $effect(() => {
    const currentDs = ds;
    void filter;
    listGen++;
    detailGen++;
    open = null;
    reviewBody = '';
    requests = [];
    next = null;
    partial = false;
    loadError = null;
    loadingMore = false;
    if (currentDs !== prevDs) {
      vocabularies = [];
      draft = { vocabulary: '', source: '', title: '', description: '', review: true };
      prevDs = currentDs;
    }
    if (currentDs) {
      void refresh();
    }
  });

  async function show(r: ChangeRequest) {
    if (!ds) return;
    const currentDs = ds;
    const gen = ++detailGen;
    try {
      const loaded = await getRequest(currentDs, r.id);
      if (gen !== detailGen || ds !== currentDs) return;
      open = loaded;
      reviewBody = '';
    } catch (e) {
      if (gen !== detailGen || ds !== currentDs) return;
      toasts.error('Could not open the change request', e);
    }
  }

  /** Run `f` on the open request, then show it and the list as they are now. */
  async function act(f: (ds: string, r: ChangeRequest) => Promise<unknown>, done: string) {
    if (!ds || !open) return;
    const currentDs = ds;
    const target = open;
    const gen = ++detailGen;
    busy = true;
    try {
      await f(currentDs, target);
      toasts.push('success', done);
      const reloaded = await getRequest(currentDs, target.id);
      if (gen !== detailGen || ds !== currentDs) return;
      open = reloaded;
      reviewBody = '';
      await refresh();
    } catch (e) {
      toasts.error('The server refused', e);
    } finally {
      busy = false;
    }
  }

  const review = (verdict: Verdict) =>
    act(
      (d, r) =>
        reviewRequest(d, r.id, {
          verdict,
          body: reviewBody.trim() || undefined,
          head: verdict === 'approve' ? (r.sourceHead ?? undefined) : undefined,
        }),
      verdict === 'approve' ? 'Approved' : verdict === 'changes' ? 'Changes asked' : 'Commented',
    );

  const move = (status: RequestStatus, done: string) =>
    act((d, r) => updateRequest(d, r.id, { status }), done);

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (!ds) return;
    const currentDs = ds;
    creating = true;
    try {
      const r = await createRequest(currentDs, {
        vocabulary: draft.vocabulary || editable[0]?.id || '',
        source: draft.source.trim(),
        title: draft.title.trim(),
        description: draft.description,
        review: draft.review,
      });
      if (ds !== currentDs) return;
      toasts.push('success', 'Change request opened');
      draft = { vocabulary: '', source: '', title: '', description: '', review: true };
      await refresh();
      if (ds !== currentDs) return;
      await show(r);
    } catch (err) {
      toasts.error('Could not open the change request', err);
    } finally {
      creating = false;
    }
  }
</script>

<svelte:head><title>Change requests · Sparkles</title></svelte:head>

<div class="cr">
  <h1>Change requests</h1>
  {#if !ds}
    <p class="muted">Choose a dataset to see its governed vocabularies.</p>
  {:else}
    {#if loadError}<p class="error" role="alert">{loadError}</p>{/if}
    <section aria-labelledby="vocabs">
      <h2 id="vocabs">Governed vocabularies</h2>
      {#if vocabularies.length === 0}
        <p class="muted">No vocabulary of /{ds} is governed.</p>
      {:else}
        <ul class="vocabs">
          {#each vocabularies as v (v.id)}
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
        <form class="new" onsubmit={submit}>
          {#if editable.length > 1}
            <label
              >Vocabulary
              <select bind:value={draft.vocabulary}>
                {#each editable as v (v.id)}<option value={v.id}>{v.title}</option>{/each}
              </select></label
            >
          {/if}
          <label>Source branch <input bind:value={draft.source} required /></label>
          <label>Title <input bind:value={draft.title} required maxlength="256" /></label>
          <label>Description <textarea bind:value={draft.description} rows="3"></textarea></label>
          <label class="inline"
            ><input type="checkbox" bind:checked={draft.review} /> Open for review now</label
          >
          <button type="submit" disabled={creating || !draft.source.trim() || !draft.title.trim()}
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
      {#if requests.length === 0}
        <p class="muted">
          {#if hasMore(next)}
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
            {#each requests as r (r.id)}
              <tr class:current={open?.id === r.id}>
                <td><button class="link" onclick={() => show(r)}>{r.title}</button></td>
                <td>{r.source} → {r.target ?? 'a deleted branch'}</td>
                <td><span class="badge state-{r.state}">{stateLabel(r.state)}</span></td>
                <td>{r.unreadable ? 'Branch unreadable' : approvalText(r.approvals)}</td>
                <td>{fmtRelative(r.updated)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
        {#if partial && hasMore(next)}
          <p class="muted">Partial scan — more requests remain.</p>
        {/if}
      {/if}
      {#if hasMore(next)}
        <button disabled={loadingMore} onclick={() => refresh(true)}>More</button>
      {/if}
    </section>

    {#if open && can}
      <section class="detail" aria-label="Change request {open.title}">
        <h2>{open.title}</h2>
        <p class="muted">
          {open.author} proposes {open.source}{open.sourceHead != null
            ? ` at commit ${open.sourceHead}`
            : ''} for {open.target ?? 'a deleted branch'} ·
          <span class="badge state-{open.state}">{stateLabel(open.state)}</span>
          · {approvalText(open.approvals)}
        </p>
        {#if open.sourceGone}<p class="error">The source branch no longer exists.</p>{/if}
        {#if open.merging}<p class="muted">A merge of this request is running.</p>{/if}
        {#if open.description}<p class="description">{open.description}</p>{/if}
        <ol class="events" aria-label="History">
          {#each open.events ?? [] as e, i (i)}
            <li>
              {eventText(e)}
              <span class="muted">{fmtRelative(e.at)}</span>
              {#if e.body}<blockquote>{e.body}</blockquote>{/if}
            </li>
          {/each}
        </ol>
        {#if can.comment || can.review}
          <label
            >Review <textarea bind:value={reviewBody} rows="3" placeholder="What you looked at"
            ></textarea></label
          >
        {/if}
        <div class="actions">
          {#if can.comment}
            <button disabled={busy || !reviewBody.trim()} onclick={() => review('comment')}
              >Comment</button
            >
          {/if}
          {#if can.approve}
            <button disabled={busy} onclick={() => review('approve')}>Approve</button>
          {/if}
          {#if can.review}
            <button disabled={busy} onclick={() => review('changes')}>Ask for changes</button>
          {/if}
          {#if can.merge}
            <button
              class="primary"
              disabled={busy}
              onclick={() => act((d, r) => mergeRequest(d, r.id), 'Merged')}>Merge</button
            >
          {/if}
          {#if can.author && open.status === 'draft'}
            <button disabled={busy} onclick={() => move('review', 'Opened for review')}
              >Open for review</button
            >
          {/if}
          {#if can.author && open.status === 'review'}
            <button disabled={busy} onclick={() => move('draft', 'Moved to draft')}
              >Back to draft</button
            >
          {/if}
          {#if can.author || can.reject}
            <button disabled={busy} onclick={() => move('rejected', 'Closed')}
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
