<script lang="ts">
  import { untrack } from 'svelte';
  import SparqlEditor from '../SparqlEditor.svelte';
  import { app } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { confirmWrite } from '$lib/instances.svelte';
  import { fmtBytes } from '$lib/format';
  import { lintAny, formatAny } from '$lib/fmt-wasm';
  import {
    explainView,
    putIncrementalView,
    errorMessage,
    ApiError,
    type Eligibility,
    type IncrementalPlan,
    type IncrementalDefinition,
    type ViewStatus,
  } from '$lib/api';
  let {
    ds,
    branch,
    initial,
    existing,
    done,
  }: {
    ds: string;
    branch: string;
    initial: string;
    existing?: ViewStatus;
    done: (view: ViewStatus) => void;
  } = $props();
  const original = untrack(() => existing?.definition);
  let query = $state(untrack(() => initial)),
    name = $state(untrack(() => existing?.name ?? '')),
    mode = $state(original?.mode ?? 'table'),
    graph = $state(original?.graph ?? ''),
    release = $state(original?.declassify ?? false);
  let selectors = $state(untrack(() => original?.branches?.join(', ') ?? branch)),
    maintenance = $state(original?.maintenance ?? 'async'),
    failure = $state(original?.onFailure ?? 'suspend'),
    provenance = $state(original?.provenance ?? 'none'),
    memory = $state(original?.memoryBytes ?? 268435456),
    keep = $state(original?.keepCommits ?? 0);
  let editor = $state<SparqlEditor>(),
    info = $state<Eligibility>(),
    error = $state(''),
    busy = $state(false),
    refresh = $state(0);
  const definition = $derived<IncrementalDefinition>({
    ...(original?.storedQuery ? { storedQuery: original.storedQuery } : { query }),
    principal: original?.principal,
    mode,
    branches: selectors
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean),
    maintenance: mode === 'graph' ? 'async' : maintenance,
    onFailure: mode === 'table' && maintenance === 'commit' ? failure : 'suspend',
    memoryBytes: memory,
    keepCommits: keep,
    provenance,
    ...(mode === 'graph' ? { graph: graph.trim() || undefined, declassify: release } : {}),
  });
  const completion = { prefixes: () => app.prefixes(ds), vocab: () => app.vocab[ds] ?? [] };
  $effect(() => {
    const args = [ds, branch, definition, name] as const;
    void refresh;
    info = undefined;
    error = '';
    const ctl = new AbortController();
    const timer = setTimeout(() => {
      if (!original?.storedQuery)
        void lintAny({ text: query, language: 'sparql' }, ctl.signal)
          .then((r) => {
            if (!ctl.signal.aborted) editor?.setLint(r.diagnostics);
          })
          .catch(() => {});
      void explainView(...args, ctl.signal)
        .then((v) => {
          if (!ctl.signal.aborted) info = v;
        })
        .catch((e) => {
          if (!ctl.signal.aborted) error = errorMessage(e);
        });
    }, 350);
    return () => {
      clearTimeout(timer);
      ctl.abort();
    };
  });
  async function format() {
    const text = query;
    try {
      const r = await formatAny({ text, language: 'sparql' });
      if (query === text) {
        editor?.replaceFormatted(r.text, r.cursorOffset);
        query = r.text;
      }
    } catch (e) {
      error = errorMessage(e);
    }
  }
  async function save() {
    if (!info?.canManage || !confirmWrite((existing ? 'Update ' : 'Create ') + name + '?')) return;
    busy = true;
    try {
      done(await putIncrementalView(ds, name, definition, !existing, auth.tenure));
    } catch (e) {
      error =
        e instanceof ApiError && e.status === 412
          ? 'This name is already in use. Choose another name.'
          : errorMessage(e);
    } finally {
      busy = false;
    }
  }
</script>

{#snippet plan(node: IncrementalPlan)}
  <li>
    <strong>{node.operator}</strong> · {node.mode}
    {node.vars.join(', ')}
    {node.detail ?? ''}
    {#if node.children}<ul>
        {#each node.children as child}{@render plan(child)}{/each}
      </ul>{/if}
  </li>
{/snippet}
<div class="controls">
  <label>View name<input class="input" bind:value={name} disabled={!!existing} /></label>
  <label>Branches or globs<input class="input" bind:value={selectors} /></label>
  <label
    >Mode<select class="select" bind:value={mode}
      ><option value="table">Table</option><option value="graph">Graph</option></select
    ></label
  >
  {#if mode === 'graph'}
    <label
      >Output graph<input
        class="input"
        placeholder={'urn:x-sparkles:view:' + name}
        bind:value={graph}
      /></label
    >
    <label
      ><input type="checkbox" bind:checked={release} /> Declassify output for graph readers</label
    >
    <p>
      Restricted datasets require declassification. Only asynchronous CONSTRUCT views can write a
      graph.
    </p>
  {:else}
    <label
      >Maintenance<select class="select" bind:value={maintenance}
        ><option value="async">Asynchronous</option><option value="commit">Commit time</option
        ></select
      ></label
    >
    {#if maintenance === 'commit'}<label
        >On failure<select class="select" bind:value={failure}
          ><option value="suspend">Suspend</option><option value="reject">Reject commit</option
          ></select
        ></label
      >{/if}
  {/if}
  <label
    >Provenance<select class="select" bind:value={provenance}
      >{#each ['none', 'count', 'why', 'lineage'] as v}<option>{v}</option>{/each}</select
    ></label
  >
  <label>Keep commits<input class="input" type="number" min="0" bind:value={keep} /></label>
  <label
    >State budget in bytes<input class="input" type="number" min="1" bind:value={memory} /></label
  >
</div>
{#if original?.storedQuery}<p>Stored query · {original.storedQuery}</p>{:else}
  <div class="editor">
    <SparqlEditor
      bind:this={editor}
      docId="definition"
      value={query}
      onchange={(v) => (query = v)}
      onrun={() => refresh++}
      onformat={format}
      {completion}
    />
  </div>
  <button class="btn sm" onclick={format}>Format SPARQL</button>
  {#if /[?$]__/.test(query)}<p>
      Views have no dashboard parameters. Project the time and filter columns and keep filters on
      the panel.
    </p>{/if}
{/if}
<section aria-live="polite">
  {#if error}<p role="alert">{error}</p>{:else if info}
    {#if !info.canManage}<p role="alert">
        Saving requires admin on main, the active branch and each selected branch.
      </p>{/if}
    <strong>{info.kind} · eligible</strong> · {fmtBytes(memory)} limit
    {#if info.poolRemainingBytes != null}
      · {fmtBytes(info.poolRemainingBytes)} pool headroom{/if}
    {#if info.evaluationReason}<p>
        Whole query recomputes because of {info.evaluationReason}.
      </p>{/if}
    <details open>
      <summary>Operator plan</summary>
      <ul>{@render plan(info.plan)}</ul>
    </details>
  {:else}Checking eligibility…{/if}
</section>
<button class="btn primary" disabled={!info?.canManage || !name.trim() || busy} onclick={save}
  >{existing ? 'Update view' : 'Create view'}</button
>

<style>
  .controls {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(145px, 1fr));
    gap: var(--sp-2-5);
  }
  label {
    display: grid;
    gap: var(--sp-1);
  }
  input,
  select {
    min-width: 0;
  }
  .editor {
    height: 175px;
    overflow: auto;
    border: 1px solid var(--border);
    margin-block: var(--sp-2-5);
  }
  section {
    margin-block: var(--sp-2-5);
    padding: var(--sp-2-5);
    background: var(--surface-3);
    border-radius: var(--r);
  }
  ul {
    padding-left: var(--sp-4);
  }
</style>
