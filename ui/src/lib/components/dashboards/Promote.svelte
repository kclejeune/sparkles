<script lang="ts">
  import { goto } from '$app/navigation';
  import { resolve } from '$app/paths';
  import { auth } from '$lib/auth.svelte';
  import {
    listDashboards,
    errorMessage,
    serverInfo,
    type DashboardTarget,
    type DashboardIndex,
    type PanelKind,
    type ViewStatus,
  } from '$lib/api';
  import { panelFor, pin, viewTarget } from '$lib/dashboards';
  import Modal from '../Modal.svelte';
  import Author from './Author.svelte';
  let {
    ds,
    branch = 'main',
    target,
    kind = 'table',
    parameters,
    at,
    onrebind,
  }: {
    ds: string;
    branch?: string;
    target: DashboardTarget;
    kind?: PanelKind;
    /** The names of the dashboard's parameters. */
    parameters?: string[];
    /** The dashboard's pin, which a target without its own pin reads. */
    at?: string;
    /** Makes the panel of `target` read the created view, when the author asks for it. */
    onrebind?: (target: DashboardTarget) => void;
  } = $props();
  let dialog = $state(false),
    action = $state(''),
    index = $state<DashboardIndex>(),
    scope = $state(''),
    error = $state(''),
    readOnly = $state(true),
    created = $state.raw<ViewStatus>();
  const rebound = $derived(created && viewTarget(target, created, branch, parameters, at));
  async function open(next: string) {
    action = next;
    error = '';
    scope = ds;
    readOnly = true;
    dialog = true;
    try {
      const status = await serverInfo();
      readOnly = !!(status.readOnly || status.capabilities?.config?.lockConfig);
      if (readOnly) error = 'This server has disabled configuration changes.';
    } catch (e) {
      error = errorMessage(e);
    }
  }
  $effect(() => {
    if (action !== 'pin') return;
    const ctl = new AbortController();
    index = undefined;
    void listDashboards(scope, ctl.signal)
      .then((v) => {
        if (!ctl.signal.aborted) index = v;
      })
      .catch((e) => {
        if (!ctl.signal.aborted) error = errorMessage(e);
      });
    return () => ctl.abort();
  });
  function choose(id: string) {
    pin(panelFor({ ...target, dataset: ds, branch }, kind), scope, id, auth.tenure);
    dialog = false;
    const q = new URLSearchParams({ ds: scope, edit: '1', pin: String(Date.now()) });
    void goto(resolve('/dashboards/[[id]]', { id: id || undefined }) + '?' + q);
  }
</script>

{#if target.kind === 'sparql'}
  <button
    class="btn sm"
    disabled={!auth.confirmed(ds, 'admin')}
    title="Requires administration on main and the selected branch"
    onclick={() => open('view')}>Promote to incremental view</button
  >
{/if}
{#if !onrebind}<button class="btn sm" onclick={() => open('pin')}
    >{target.kind === 'view' ? 'Pin to dashboard' : 'Add to dashboard'}</button
  >{/if}
<Modal
  bind:open={dialog}
  width={680}
  onclose={() => (action = '')}
  title={action === 'pin' ? 'Pin to dashboard' : 'Promote to incremental view'}
>
  {#if error}<p role="alert">{error}</p>{:else if readOnly}<p>
      Checking server availability. A writable server is required.
    </p>
  {:else if action === 'view'}
    <Author
      {ds}
      {branch}
      initial={target.query ?? ''}
      done={(view) => {
        created = view;
        action = 'created';
      }}
    />
  {:else if action === 'created'}
    <p>View created. The first evaluation runs in the background.</p>
    {#if onrebind && rebound}
      <p>The panel still reads its original query.</p>
      {#if rebound.target}<p>
          Reading the view returns the same rows{target.at ? ' at ' + target.at : ''}. Viewers of
          the panel need access to the view.
        </p>{:else}<p role="note">{rebound.reason}</p>{/if}
      <button
        class="btn"
        disabled={!rebound.target}
        onclick={() => {
          if (!rebound.target) return;
          onrebind(rebound.target);
          dialog = false;
          action = '';
        }}>Use view in panel</button
      >
    {/if}
  {:else if action === 'pin'}
    <label
      >Destination <select class="select" bind:value={scope}
        ><option value={ds}>{ds}</option><option value="">Server</option></select
      ></label
    >
    {#if index}
      {#each index.dashboards.filter((d) => d.writable) as d}<p>
          <button class="btn" onclick={() => choose(d.id)}>{d.title} · {d.visibility}</button>
        </p>{/each}
      {#if index.canWrite || index.canCreatePrivate}<p>
          <button class="btn primary" onclick={() => choose('')}>New dashboard</button>
        </p>{:else}<p>No writable dashboards in this scope.</p>{/if}
    {/if}
  {/if}
</Modal>
