<script lang="ts">
  import BranchGate from './BranchGate.svelte';
  let gateBranch = $state('');
  import { resolve } from '$app/paths';
  import { onDestroy, untrack } from 'svelte';
  import * as api from '$lib/api';
  import { toasts } from '$lib/app.svelte';
  import { auth, endWithCaller } from '$lib/auth.svelte';
  import {
    aheadBehind,
    deleteWarning,
    fromLabel,
    MAIN,
    storageText,
    validBranchName,
  } from '$lib/branches';
  import { fmtCommitTime } from '$lib/commits';
  import { fmtInt, fmtRelative } from '$lib/format';
  import { normalizeAt, validAt } from '$lib/history';
  import { LatestRun } from '$lib/supersede';
  import Icon from './Icon.svelte';
  import MergeDialog from './MergeDialog.svelte';
  import Modal from './Modal.svelte';

  let {
    name,
    list,
    error = null,
    loading = false,
    current,
    canEdit = false,
    canMerge = false,
    onreload,
    onchange,
    onselect,
  }: {
    name: string;
    /** The dataset's branches, `main` first (null while loading). */
    list: api.Branch[] | null;
    error?: api.ApiError | Error | null;
    loading?: boolean;
    /** The branch the page shows. */
    current: string;
    /** Create, rename, protect and delete branches (admin on a writable server). */
    canEdit?: boolean;
    /** Merge branches (write access on a writable server). */
    canMerge?: boolean;
    onreload?: () => void;
    /** Called after a branch was created, changed, deleted or merged. */
    onchange?: () => void;
    /** Show another branch on the page. */
    onselect?: (branch: string) => void;
  } = $props();

  // --- the actions: each acts on the dataset it started on, for the caller who started it ---
  const runs = new LatestRun();
  let destroyed = false;
  onDestroy(() => {
    destroyed = true;
    runs.abortAll();
  });
  let busy = $state(false);
  /** Whether a confirmed caller may change the branches now. */
  const holds = $derived(canEdit && auth.holder(name, 'admin') !== null);

  /**
   * The dataset whose branches, forms and dialogs are on the screen. The page can name another
   * one a moment before they are replaced.
   */
  let onScreen = untrack(() => name);

  /**
   * One change of a branch, or null when the present caller may not make it. It is not sent
   * once `asked` no longer holds, as when its dialog closed.
   */
  function action(asked = () => true) {
    const ds = onScreen;
    const shown = () => !destroyed && name === ds;
    const lease = auth.lease(ds, 'admin', () => shown() && canEdit && asked());
    if (!lease?.stands() || busy) return null;
    const owns = runs.claim('action');
    busy = true;
    return {
      ds,
      mine: lease.mine,
      beforeSend: lease.beforeSend,
      done: () => {
        if (owns()) busy = false;
      },
    };
  }

  // the page follows a renamed or deleted branch for the caller who changed it, once that
  // caller is confirmed
  let follow = $state.raw<{ ds: string; from: string; to: string; mine: () => boolean } | null>(
    null,
  );
  $effect(() => {
    if (follow === null || auth.caller === null) return;
    const { ds, from, to, mine } = follow;
    follow = null;
    if (mine() && name === ds && current === from) untrack(() => onselect?.(to));
  });

  // a change is read back once a caller is confirmed
  let changed = $state<string | null>(null);
  $effect(() => {
    if (changed === null || auth.caller === null) return;
    const current = changed === name;
    changed = null;
    if (current) untrack(() => onchange?.());
  });

  // another dataset has none of the forms and dialogs of this one
  $effect(() => {
    onScreen = name;
    return () => {
      runs.abortAll();
      busy = formOpen = false;
      renaming = deleting = merging = null;
      gateBranch = '';
    };
  });
  const ends = (open: () => boolean, end: () => void) =>
    endWithCaller({ open, access: () => ({ ds: name, need: 'admin' }), may: () => canEdit, end });

  let formOpen = $state(false);
  let form = $state({ name: '', from: MAIN, at: '', note: '', protected: false });
  const formName = $derived(form.name.trim());
  const nameOk = $derived(validBranchName(formName));
  const taken = $derived(!!list?.some((b) => b.name === formName));
  const atOk = $derived(validAt(form.at));

  function openForm() {
    formOpen = !formOpen;
    if (formOpen) form = { name: '', from: current, at: '', note: '', protected: false };
  }

  ends(
    () => formOpen,
    () => (formOpen = false),
  );

  async function create(e: Event) {
    e.preventDefault();
    if (!nameOk || taken || !atOk) return;
    const submitted = form;
    const act = action(() => formOpen && form === submitted);
    if (!act) return;
    try {
      const b = await api.createBranch(
        act.ds,
        {
          name: formName,
          from: form.from,
          at: normalizeAt(form.at) ?? undefined,
          protected: form.protected || undefined,
          note: form.note.trim() || undefined,
        },
        act.beforeSend,
      );
      if (act.mine()) toasts.push('success', `Created branch ${b.name}`, `from ${fromLabel(b)}`);
      if (form === submitted) formOpen = false;
      changed = act.ds;
    } catch (e) {
      if (act.mine()) toasts.error('Could not create the branch', e);
    } finally {
      act.done();
    }
  }

  async function setProtected(b: api.Branch, on: boolean) {
    const act = action();
    if (!act) return;
    try {
      await api.updateBranch(act.ds, b.name, { protected: on }, act.beforeSend);
      if (act.mine())
        toasts.push(
          'success',
          on ? `${b.name} is protected` : `${b.name} is no longer protected`,
          on ? 'It takes changes through merges only.' : undefined,
        );
      changed = act.ds;
    } catch (e) {
      if (act.mine())
        toasts.error(on ? 'Could not protect the branch' : 'Could not unprotect the branch', e);
    } finally {
      act.done();
    }
  }

  let renaming = $state<{ branch: api.Branch; name: string; error: string | null } | null>(null);
  const renameName = $derived(renaming?.name.trim() ?? '');
  const renameOk = $derived(
    validBranchName(renameName) && !list?.some((b) => b.name === renameName),
  );

  ends(
    () => renaming != null,
    () => (renaming = null),
  );

  async function rename() {
    if (!renaming || !renameOk) return;
    const r = renaming;
    const act = action(() => renaming === r);
    if (!act) return;
    try {
      const b = await api.updateBranch(act.ds, r.branch.name, { name: renameName }, act.beforeSend);
      if (renaming === r) renaming = null;
      if (act.mine()) toasts.push('success', `Renamed ${r.branch.name} to ${b.name}`);
      if (act.mine() && b.grantsChanged)
        toasts.push(
          'info',
          'Update access grants',
          `${b.grantsChanged} grants still use the old name. Update them to give access to ${b.name}.`,
        );
      follow = { ds: act.ds, from: r.branch.name, to: b.name, mine: act.mine };
      changed = act.ds;
    } catch (e) {
      if (renaming === r) r.error = api.errorMessage(e);
      else if (act.mine()) toasts.error(`Could not rename ${r.branch.name}`, e);
    } finally {
      act.done();
    }
  }

  // deleting: a branch with commits its upstream lacks needs a forced delete
  let deleting = $state<{
    branch: api.Branch;
    warning: string | null;
    error: string | null;
  } | null>(null);

  ends(
    () => deleting != null,
    () => (deleting = null),
  );

  function askDelete(b: api.Branch) {
    deleting = { branch: b, warning: deleteWarning(b), error: null };
  }

  async function remove() {
    if (!deleting) return;
    const d = deleting;
    const act = action(() => deleting === d);
    if (!act) return;
    try {
      await api.deleteBranch(act.ds, d.branch.name, d.warning != null, act.beforeSend);
      if (act.mine()) toasts.push('success', `Deleted branch ${d.branch.name}`);
      if (deleting === d) deleting = null;
      follow = { ds: act.ds, from: d.branch.name, to: MAIN, mine: act.mine };
      changed = act.ds;
    } catch (e) {
      if (deleting !== d) {
        if (act.mine()) toasts.error(`Could not delete ${d.branch.name}`, e);
      } else if (e instanceof api.ApiError && e.code === 'unmerged') {
        d.warning = api.errorMessage(e);
        d.error = null;
      } else d.error = api.errorMessage(e);
    } finally {
      act.done();
    }
  }

  /** The dataset page on a branch. */
  const branchHref = (b: string) => {
    const path = resolve('/datasets/[name]', { name });
    return b === MAIN ? path : `${path}?branch=${encodeURIComponent(b)}`;
  };

  let merging = $state.raw<{ ds: string; source: string } | null>(null);

  const unsupported = $derived(
    error instanceof api.ApiError && (error.status === 404 || error.status === 501) && !list,
  );
</script>

<section class="panel" aria-labelledby="branches-title">
  <div class="panel-head">
    <h2 id="branches-title">Branches</h2>
    {#if list}<span class="badge">{fmtInt(list.length)}</span>{/if}
    <span class="spacer"></span>
    {#if canEdit && list}
      <button class="btn sm" onclick={openForm} disabled={busy}>
        <Icon name={formOpen ? 'x' : 'plus'} size={13} />
        {formOpen ? 'Cancel' : 'New branch'}
      </button>
    {/if}
    <button
      class="btn ghost icon sm"
      title="Reload"
      aria-label="Reload branches"
      onclick={() => onreload?.()}
      disabled={loading}
    >
      {#if loading}<span class="spinner"></span>{:else}<Icon name="refresh" size={13} />{/if}
    </button>
  </div>

  {#if unsupported}
    <p class="faint pad">This dataset has no branches.</p>
  {:else if error && !list}
    <div class="pad">
      <div class="error-box">
        <strong>Could not load the branches.</strong>
        <span class="muted">{api.errorMessage(error)}</span>
      </div>
    </div>
  {:else if list}
    {#if formOpen}
      <form class="create" onsubmit={create} aria-label="New branch">
        <label>
          <span class="faint">Name</span>
          <input
            class="input sm mono"
            class:invalid={formName !== '' && (!nameOk || taken)}
            placeholder="dev"
            maxlength="64"
            required
            autocomplete="off"
            bind:value={form.name}
          />
        </label>
        <label>
          <span class="faint">From</span>
          <select class="select sm mono" bind:value={form.from}>
            {#each list as b (b.name)}<option value={b.name}>{b.name}</option>{/each}
          </select>
        </label>
        <label title="The head, a commit number, commit:N or snapshot:NAME of that branch">
          <span class="faint">At</span>
          <input
            class="input sm mono"
            class:invalid={!atOk}
            placeholder="head"
            size="12"
            bind:value={form.at}
          />
        </label>
        <label class="wide">
          <span class="faint">Note</span>
          <input class="input sm" maxlength="1024" bind:value={form.note} />
        </label>
        <label class="check">
          <input type="checkbox" bind:checked={form.protected} /> Protected
        </label>
        <button class="btn sm primary" disabled={busy || !holds || !nameOk || taken || !atOk}>
          {#if busy}<span class="spinner"></span>{/if} Create
        </button>
        {#if formName && (!nameOk || taken)}
          <p class="hint">
            {taken
              ? `A branch named ${formName} exists.`
              : 'Use letters, digits, “.”, “_” or “-”, with at least one letter. head is reserved.'}
          </p>
        {/if}
      </form>
    {/if}

    <div class="list">
      <table class="data branches">
        <thead>
          <tr>
            <th>Branch</th>
            <th class="num">Head</th>
            <th title="The branch and commit it started from, and how far ahead or behind it is">
              From
            </th>
            <th
              title="Own is the bytes only this branch uses. Held is the bytes of other branches' files it keeps on disk."
            >
              Disk
            </th>
            <th><span class="sr-only">Actions</span></th>
          </tr>
        </thead>
        <tbody>
          {#each list as b (b.name)}
            <tr
              class:current={b.name === current}
              aria-current={b.name === current ? 'true' : undefined}
            >
              <td class="bname">
                <div class="row">
                  <a
                    class="mono"
                    href={branchHref(b.name)}
                    title={b.name === current ? 'The branch shown' : `Show ${b.name}`}
                    onclick={(e) => {
                      e.preventDefault();
                      onselect?.(b.name);
                    }}>{b.name}</a
                  >
                  {#if b.protected}
                    <span class="badge iri" title="Takes changes through merges only"
                      ><Icon name="lock" size={10} /> protected</span
                    >
                  {/if}
                  {#if b.broken}<span class="badge warn" title="Its files are damaged">broken</span
                    >{/if}
                </div>
                {#if b.protected}
                  <button
                    class="btn sm ghost"
                    aria-expanded={gateBranch === b.name}
                    onclick={() => (gateBranch = gateBranch === b.name ? '' : b.name)}
                    >Merge gate</button
                  >
                  {#if gateBranch === b.name}{#key name}<BranchGate
                        {name}
                        branch={b.name}
                        {canEdit}
                      />{/key}{/if}
                {/if}
                {#if b.note}<div class="note faint">{b.note}</div>{/if}
              </td>
              <td class="num mono" title="Made {fmtCommitTime(b.modified)}">
                {b.head}
                <div class="faint when">{fmtRelative(b.modified)}</div>
              </td>
              <td title={b.from ? `Created ${fmtCommitTime(b.created)}` : undefined}>
                {#if b.from}
                  <span class="mono">{fromLabel(b)}</span>
                  {#if b.upstream}<div class="faint">{aheadBehind(b)}</div>{/if}
                {:else}<span class="faint">—</span>{/if}
              </td>
              <td>
                {storageText(b)}
                {#if b.storage?.linked}
                  <div>
                    <span
                      class="badge"
                      title="Shares index files with the branch it started from until its first compaction"
                      >linked</span
                    >
                  </div>
                {/if}
              </td>
              <td class="actions">
                <div class="cell-actions">
                  {#if canMerge && b.name !== MAIN}
                    <button
                      class="btn ghost sm"
                      aria-label="Merge {b.name}"
                      title="Merge {b.name} into {b.upstream ?? MAIN}"
                      onclick={() => (merging = { ds: onScreen, source: b.name })}
                      ><Icon name="merge" size={12} /> Merge</button
                    >
                  {/if}
                  {#if canEdit}
                    <button
                      class="btn ghost icon sm"
                      aria-label="Protect {b.name}"
                      title={b.protected
                        ? 'Unprotect: accept updates, uploads and loads again'
                        : 'Protect: take changes through merges only'}
                      aria-pressed={b.protected}
                      disabled={busy || !holds}
                      onclick={() => setProtected(b, !b.protected)}
                      ><Icon name="lock" size={12} /></button
                    >
                    {#if b.name !== MAIN}
                      <button
                        class="btn ghost sm"
                        aria-label="Rename branch {b.name}"
                        disabled={busy}
                        onclick={() => (renaming = { branch: b, name: b.name, error: null })}
                        >Rename</button
                      >
                      <button
                        class="btn ghost icon sm"
                        aria-label="Delete branch {b.name}"
                        title="Delete"
                        disabled={busy}
                        onclick={() => askDelete(b)}><Icon name="trash" size={12} /></button
                      >
                    {/if}
                  {/if}
                </div>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {:else}
    <div class="pad faint row"><span class="spinner"></span> Loading branches…</div>
  {/if}
</section>

<Modal
  open={renaming != null}
  title="Rename branch {renaming?.branch.name ?? ''}"
  onclose={() => (renaming = null)}
>
  {#if renaming}
    <label
      >New name <input
        class="input mono"
        bind:value={renaming.name}
        maxlength="64"
        autocomplete="off"
      /></label
    >
    <p class="faint">
      Access grants refer to branches by name. After renaming, update any grants that use the old
      name.
    </p>
    {#if renameName && !renameOk}<p class="warn-text">Choose a valid, unused branch name.</p>{/if}
    {#if renaming.error}<div class="error-box">{renaming.error}</div>{/if}
  {/if}
  {#snippet actions()}
    <button class="btn" onclick={() => (renaming = null)}>Cancel</button>
    <button class="btn primary" onclick={rename} disabled={busy || !holds || !renameOk}
      >Rename</button
    >
  {/snippet}
</Modal>

<Modal
  open={deleting != null}
  title="Delete branch {deleting?.branch.name ?? ''}?"
  onclose={() => (deleting = null)}
>
  {#if deleting}
    {@const d = deleting}
    <div class="del">
      <p>
        This removes <strong class="mono">{d.branch.name}</strong>, its commits, its snapshots and
        its files. Commits that other branches merged stay in their history.
      </p>
      {#if d.warning}
        <p class="warn-text" role="alert"><Icon name="alert" size={14} /> {d.warning}</p>
      {/if}
      {#if d.error}<div class="error-box">{d.error}</div>{/if}
    </div>
  {/if}
  {#snippet actions()}
    <button class="btn" onclick={() => (deleting = null)}>Cancel</button>
    <button class="btn danger solid" onclick={remove} disabled={busy || !holds}>
      {#if busy}<span class="spinner"></span>{/if}
      {deleting?.warning ? 'Delete anyway' : `Delete ${deleting?.branch.name ?? ''}`}
    </button>
  {/snippet}
</Modal>

{#if list}
  <MergeDialog
    bind:open={() => merging?.ds === name, (open) => open || (merging = null)}
    {name}
    source={merging?.source ?? ''}
    branches={list}
    onmerged={() => (changed = name)}
  />
{/if}

<style>
  .pad {
    padding: 12px 14px;
    font-size: var(--fs-sm);
  }
  .create {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: 8px 12px;
    padding: 10px 14px;
    border-top: 1px solid var(--border);
    font-size: var(--fs-sm);
  }
  .create label {
    display: grid;
    gap: 3px;
    min-width: 0;
  }
  .create .wide {
    flex: 1 1 160px;
  }
  .create .check {
    display: flex;
    align-items: center;
    gap: 6px;
    height: 26px;
  }
  .create .check input {
    accent-color: var(--iri);
    margin: 0;
  }
  .create input.invalid {
    border-color: var(--danger);
  }
  .create .select {
    max-width: 180px;
  }
  .hint {
    flex-basis: 100%;
    margin: 0;
    color: var(--danger);
  }
  .list {
    max-height: 360px;
    overflow: auto;
    border-top: 1px solid var(--border);
  }
  .branches {
    font-size: var(--fs-sm);
  }
  .branches td {
    white-space: nowrap;
    vertical-align: top;
  }
  .branches td.bname {
    white-space: normal;
  }
  .bname a {
    color: var(--text);
    text-decoration: none;
  }
  .bname a:hover {
    text-decoration: underline;
    text-underline-offset: 2px;
  }
  tr.current .bname a {
    color: var(--iri);
    font-weight: 600;
  }
  .note,
  .when {
    font-size: 11px;
  }
  .actions {
    text-align: right;
    width: 1%;
  }
  .sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
  }
  .del {
    display: grid;
    gap: 10px;
  }
  .del p {
    margin: 0;
  }
  .warn-text {
    display: flex;
    align-items: flex-start;
    gap: 6px;
    color: var(--warn);
  }
</style>
