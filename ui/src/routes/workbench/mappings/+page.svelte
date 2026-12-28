<script lang="ts">
  // Stored mappings of a dataset (F19 §8, docs/API.md "Stored mappings"): the list
  // with each mapping's last run, an editor for the text, a run form that previews first,
  // and the runs and versions. The mappings belong to the dataset and are shared by its
  // branches; the branch chooses where a run writes. The URL keeps the dataset, the branch
  // and the open mapping (`?ds=&branch=&name=`, or `&new=1` for one being written).
  import { beforeNavigate, goto } from '$app/navigation';
  import { page } from '$app/state';
  import { onDestroy, onMount, untrack } from 'svelte';
  import * as api from '$lib/api';
  import { app, toasts } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { branchParam, MAIN, onBranch } from '$lib/branches';
  import { fmtInt, fmtRelative } from '$lib/format';
  import { MappingRunState } from '$lib/mapping-run.svelte';
  import { KIND_NAMES, kindLabel, KINDS, type MappingKind } from '$lib/mappings';
  import { MappingsPageState } from '$lib/mappings-page.svelte';
  import { routes } from '$lib/routes';
  import { branchAccess } from '$lib/workbench/access.svelte';
  import ConfirmDangerModal from '$components/ConfirmDangerModal.svelte';
  import MappingHistory from '$components/MappingHistory.svelte';
  import MappingRunPanel from '$components/MappingRunPanel.svelte';
  import TurtleEditor from '$components/TurtleEditor.svelte';

  const url = $derived(page.url.searchParams);
  const ds = $derived(url.get('ds') ?? app.current);
  const branch = $derived(branchParam(url.get('branch')));
  const wanted = $derived(url.get('name'));
  const isNew = $derived(url.has('new'));
  const target = $derived(ds ? onBranch(ds, branch) : '');
  const access = branchAccess(
    () => ds ?? '',
    () => branch,
  );
  const canStore = $derived(!!ds && auth.loaded && !auth.error && auth.can(ds, 'admin'));

  const ctrl = new MappingsPageState();
  const run = new MappingRunState();
  let branches = $state.raw<api.Branch[]>([]);
  let branchError = $state<string | null>(null);
  let deleting = $state(false);

  const currentBranch = $derived(branches.find((b) => b.name === (branch ?? MAIN)));
  const canRun = $derived(
    access.ready && access.can('write') && !currentBranch?.protected && !currentBranch?.broken,
  );

  const link = (over: Record<string, string | null> = {}) =>
    routes.mappings(ds ?? '', { branch, name: wanted, ...over });

  onMount(() => {
    const named = url.get('ds');
    if (named && named !== app.current) app.setDataset(named);
  });

  $effect(() => {
    const name = ds;
    untrack(() => void ctrl.setDataset(name));
    branches = [];
    branchError = null;
    if (!name) return;
    const ctl = new AbortController();
    api.branches(name, ctl.signal).then(
      (l) => (branches = l.branches),
      (e) => {
        if (!ctl.signal.aborted) branchError = api.errorMessage(e);
      },
    );
    return () => ctl.abort();
  });

  // the URL chooses what is open; a save or a refresh of the same mapping keeps the draft
  $effect(() => {
    const [name, fresh] = [ds && wanted, ds && isNew];
    untrack(() => {
      if (name) {
        if (ctrl.open?.name !== name) void ctrl.show(name);
      } else if (fresh) {
        if (!ctrl.draft || ctrl.open) ctrl.startNew();
      } else ctrl.close();
    });
  });

  $effect(() => {
    const [t, m] = [target, ctrl.open];
    untrack(() => run.open(t, m));
  });
  const openName = $derived(ctrl.open?.name);
  $effect(() => {
    const t = target;
    if (openName && t) untrack(() => void ctrl.loadHistory(t));
  });
  run.onfinished = (on) => {
    if (on !== target) return;
    void ctrl.refresh();
    void ctrl.loadHistory(on);
  };
  onDestroy(() => {
    run.destroy();
    ctrl.close();
  });

  // Native window close and in-app navigation share this guard.
  const confirmLeave = $derived(ctrl.dirty || run.busy === 'run');
  beforeNavigate((navigation) => {
    if (!confirmLeave) return;
    const to = navigation.to?.url;
    const same =
      to?.pathname === page.url.pathname &&
      (to.searchParams.get('ds') ?? app.current) === ds &&
      to.searchParams.get('name') === wanted &&
      to.searchParams.has('new') === isNew;
    if (same && (run.busy !== 'run' || branchParam(to.searchParams.get('branch')) === branch))
      return;
    const question = ctrl.dirty
      ? 'Discard your unsaved mapping edits?'
      : 'A run is in progress. Leave this page? The run may still commit.';
    if (!window.confirm(question)) navigation.cancel();
  });

  async function save() {
    const created = !ctrl.open;
    const saved = await ctrl.save();
    if (!saved) return;
    toasts.push(
      'success',
      saved.changed === false
        ? `${saved.name} already had this text`
        : `Stored ${saved.name}, version ${saved.version.version}`,
    );
    if (created) await goto(link({ name: saved.name }), { replace: true });
  }

  async function remove() {
    const name = ctrl.open?.name;
    if (!(await ctrl.remove())) return;
    deleting = false;
    toasts.push('success', `Deleted ${name}`);
    await goto(link({ name: null }), { replace: true });
  }

  async function reopen() {
    if (ctrl.open) await ctrl.show(ctrl.open.name);
  }
</script>

<svelte:head><title>Mappings{ds ? ` · ${ds}` : ''} | Sparkles</title></svelte:head>

<div
  class="page-container workbench"
  data-confirm-leave={confirmLeave}
  data-mapping-run={run.busy === 'run'}
>
  <header class="page-head">
    <div>
      <h1>Mappings</h1>
      <p class="muted">
        Stored mappings turn CSV, JSON, Parquet and SQLite sources into triples. Every branch of a
        dataset shares them.
      </p>
    </div>
  </header>
  {#if !ds}
    <p class="muted">Choose a dataset to see its mappings.</p>
  {:else}
    <div class="page-context">
      <label class="form-row"
        >Run on branch
        <select
          class="select"
          value={branch ?? MAIN}
          disabled={!branches.length}
          onchange={(e) => {
            const select = e.currentTarget;
            const b = select.value === MAIN ? null : select.value;
            void goto(link({ branch: b, new: isNew ? '1' : null }), { reset: false }).then(
              // a refused navigation leaves the old branch selected
              () => (select.value = branch ?? MAIN),
            );
          }}
        >
          {#if !branches.some((b) => b.name === (branch ?? MAIN))}
            <option value={branch ?? MAIN}>{branch ?? MAIN}</option>
          {/if}
          {#each branches as b (b.name)}<option value={b.name}
              >{b.name}{b.protected ? ' (protected)' : ''}</option
            >{/each}
        </select></label
      >
      {#if branchError}<span class="muted">The branches could not be read. {branchError}</span>{/if}
    </div>
    {#if ctrl.loadError}<div class="error-box" role="alert">
        {ctrl.loadError}
        <button class="btn sm" onclick={() => ctrl.refresh()}>Retry</button>
      </div>{/if}
    {#if ctrl.warning}<div class="error-box" role="alert">{ctrl.warning}</div>{/if}

    <section class="panel" aria-labelledby="mapping-list">
      <div class="panel-head">
        <h2 id="mapping-list">Stored mappings</h2>
        <span class="spacer"></span>
        {#if canStore}<a class="btn sm" href={link({ name: null, new: '1' })}>New mapping</a>{/if}
      </div>
      {#if !ctrl.mappings.length}
        <p class="panel-body muted">
          {ctrl.loading
            ? 'Reading the mappings…'
            : ctrl.loadError
              ? 'The mappings could not be read.'
              : `/${ds} has no stored mappings.`}
        </p>
      {:else}
        <div class="table-scroll">
          <table class="data">
            <thead
              ><tr><th>Name</th><th>Kind</th><th>Version</th><th>Reads</th><th>Last run</th></tr
              ></thead
            >
            <tbody>
              {#each ctrl.mappings as m (m.name)}
                <tr class:current={ctrl.open?.name === m.name}>
                  <td>
                    <a
                      href={link({ name: m.name })}
                      aria-current={ctrl.open?.name === m.name ? 'true' : undefined}>{m.name}</a
                    >
                    {#if m.description}<div class="faint">{m.description}</div>{/if}
                  </td>
                  <td>{kindLabel(m.kind)}</td>
                  <td>{m.version.version}</td>
                  <td
                    >{[...(m.summary?.files ?? []), ...(m.summary?.connections ?? [])].join(
                      ', ',
                    )}</td
                  >
                  <td class="faint">
                    {#if m.lastRun}
                      {fmtRelative(m.lastRun.time)}, {fmtInt(m.lastRun.quads)} quads{m.lastRun
                        .warnings?.length
                        ? `, ${fmtInt(m.lastRun.warnings.length)} warnings`
                        : ''}
                    {:else}never{/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>

    {#if ctrl.opening}<p class="muted" role="status">Reading {wanted}…</p>{/if}
    {#if ctrl.draft}
      {@const d = ctrl.draft}
      <section class="panel" aria-labelledby="mapping-edit">
        <div class="panel-head">
          <h2 id="mapping-edit">{ctrl.open ? ctrl.open.name : 'New mapping'}</h2>
          {#if ctrl.open}<span class="badge">version {ctrl.open.version.version}</span>{/if}
          {#if ctrl.dirty}<span class="badge">unsaved</span>{/if}
        </div>
        <div class="panel-body body">
          <div class="fields">
            {#if !ctrl.open}
              <label class="field"
                >Name
                <input
                  class="input"
                  value={d.name}
                  maxlength="64"
                  oninput={(e) => ctrl.edit({ name: e.currentTarget.value })}
                /></label
              >
            {/if}
            <label class="field"
              >Kind
              <select
                class="select"
                value={d.kind}
                disabled={!canStore || !!ctrl.open}
                onchange={(e) => ctrl.setKind(e.currentTarget.value as MappingKind)}
              >
                {#each KIND_NAMES as k (k)}<option value={k}>{KINDS[k].label}</option>{/each}
              </select></label
            >
            <label class="field"
              >Description
              <input
                class="input"
                value={d.description}
                maxlength="1024"
                readonly={!canStore}
                oninput={(e) => ctrl.edit({ description: e.currentTarget.value })}
              /></label
            >
          </div>
          {#if canStore}
            {#key KINDS[d.kind].syntax}
              <TurtleEditor
                value={d.text}
                syntax={KINDS[d.kind].syntax}
                label="Mapping text"
                onchange={(text) => ctrl.edit({ text })}
              />
            {/key}
          {:else}
            <pre class="text mono">{d.text}</pre>
            <p class="muted">Storing a mapping needs admin access to /{ds}.</p>
          {/if}
          {#if ctrl.open?.summary}
            {@const s = ctrl.open.summary}
            <p class="muted" data-testid="mapping-summary">
              Version {ctrl.open.version.version} has {fmtInt(s.triplesMaps)}
              {s.triplesMaps === 1 ? 'triples map' : 'triples maps'} and writes to
              {s.graphs === null
                ? 'graphs that it computes from the data'
                : s.graphs.length
                  ? s.graphs.join(', ')
                  : 'the default graph'}.
            </p>
            {#if s.warnings.length}
              <ul>
                {#each s.warnings as w, i (i)}<li>{w}</li>{/each}
              </ul>
            {/if}
          {/if}
          {#if ctrl.editError}
            <div class="error-box" role="alert">
              {ctrl.editError}
              {#if ctrl.conflict && ctrl.open}
                <button class="btn sm" onclick={reopen}>Discard my edits and reload</button>
              {/if}
            </div>
          {/if}
          {#if canStore}
            <label class="field"
              >Version message
              <input
                class="input"
                value={d.message}
                oninput={(e) => ctrl.edit({ message: e.currentTarget.value })}
              /></label
            >
            {#if ctrl.dirty && ctrl.invalid}<p class="muted">{ctrl.invalid}</p>{/if}
            <div class="actions">
              <button
                class="btn primary"
                disabled={!!ctrl.invalid || ctrl.saving || run.busy === 'run'}
                onclick={() => void save()}>{ctrl.saving ? 'Saving…' : 'Save'}</button
              >
              {#if ctrl.open}
                <button
                  class="btn"
                  disabled={!ctrl.dirty || ctrl.saving}
                  onclick={() => ctrl.revert()}>Discard edits</button
                >
                <button
                  class="btn danger"
                  disabled={ctrl.saving || run.busy === 'run'}
                  onclick={() => (deleting = true)}>Delete</button
                >
              {/if}
            </div>
          {/if}
        </div>
      </section>
    {:else if ctrl.editError}
      <div class="error-box" role="alert">{ctrl.editError}</div>
    {/if}

    {#if ctrl.open}
      <MappingRunPanel {run} branch={branch ?? MAIN} allowed={canRun} unsaved={ctrl.dirty} />
      <MappingHistory
        lastRun={ctrl.open.lastRun}
        history={ctrl.history}
        versions={ctrl.versions}
        versionsError={ctrl.versionsError}
        current={ctrl.open.version.version}
        branch={branch ?? MAIN}
        onmore={() => ctrl.loadHistory(target, true)}
        onrestore={canStore
          ? (v) => {
              if (!ctrl.dirty || window.confirm('Discard your unsaved mapping edits?'))
                void ctrl.restore(v);
            }
          : undefined}
      />
    {/if}
  {/if}
</div>

<ConfirmDangerModal
  open={deleting}
  title="Delete {ctrl.open?.name ?? 'mapping'}?"
  confirmLabel="Delete"
  busy={ctrl.saving}
  error={deleting ? ctrl.editError : null}
  onclose={() => (deleting = false)}
  onconfirm={remove}
>
  <p>This deletes the mapping and all of its versions. The triples that its runs wrote stay.</p>
</ConfirmDangerModal>

<style>
  .body {
    display: grid;
    gap: var(--sp-3);
  }
  .body p,
  .body ul {
    margin: 0;
  }
  .fields {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(14rem, 1fr));
    gap: var(--sp-3);
  }
  .spacer {
    flex: 1;
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sp-2);
  }
  .text {
    max-height: 24rem;
    margin: 0;
    overflow: auto;
    white-space: pre-wrap;
  }
  tr.current td {
    background: var(--active);
  }
</style>
