<script lang="ts">
  import type { DashboardPanel, PanelKind } from '$lib/api';
  import { app } from '$lib/app.svelte';
  import SparqlEditor from '../SparqlEditor.svelte';
  import Promote from './Promote.svelte';
  let {
    panel = $bindable(),
    ds,
    branch,
    server,
    close,
  }: {
    panel: DashboardPanel;
    ds: string;
    branch: string;
    server: boolean;
    close: () => void;
  } = $props();
  const kinds: PanelKind[] = [
    'stat',
    'timeseries',
    'bar',
    'table',
    'text',
    'gauge',
    'bargauge',
    'scatter',
    'histogram',
    'heatmap',
  ];
  let error = $state('');
  function add() {
    const refId = [...'ABCDEFGH'].find((id) => !panel.targets.some((t) => t.refId === id));
    if (refId)
      panel.targets.push({
        kind: 'sparql',
        refId,
        query: 'SELECT ?s ?p ?o WHERE { ?s ?p ?o } LIMIT 100',
      });
  }
  function change(kind: PanelKind) {
    panel.kind = kind;
    panel.options = {};
    if (kind === 'text') panel.targets = [];
    else if (!panel.targets.length) add();
  }
</script>

<div class="row">
  <h3>Panel settings</h3>
  <span class="spacer"></span><button class="btn sm" onclick={close}>Done</button>
</div>
<label>Title<input class="input" bind:value={panel.title} /></label>
<label
  >Visualization<select
    class="select"
    value={panel.kind}
    onchange={(e) => change(e.currentTarget.value as PanelKind)}
    >{#each kinds as k}<option value={k}>{k === 'timeseries' ? 'Time series · line' : k}</option
      >{/each}</select
  ></label
>
{#if panel.kind === 'text'}
  <label
    >Text and Markdown<textarea
      class="input"
      rows="6"
      value={panel.options?.content ?? ''}
      oninput={(e) => (panel.options = { content: e.currentTarget.value })}></textarea></label
  >
{:else}
  {#each panel.targets as target, i (target.refId)}
    <fieldset>
      <legend>Query {target.refId}</legend>
      <div class="row">
        <select
          class="select"
          aria-label="Source"
          value={target.kind}
          onchange={(e) => {
            const kind = e.currentTarget.value as typeof target.kind;
            panel.targets[i] = {
              refId: target.refId,
              kind,
              branch: target.branch,
              dataset: target.dataset,
              ...(kind === 'sparql' ? { query: '' } : { name: '' }),
            };
          }}
          ><option value="sparql">SPARQL</option><option value="storedQuery">Stored query</option
          ><option value="view">Incremental view</option></select
        >
        {#if panel.targets.length > 1}<button
            class="btn sm"
            onclick={() => panel.targets.splice(i, 1)}>Remove</button
          >{/if}
      </div>
      {#if server}<label
          >Dataset<select class="select" bind:value={target.dataset}
            ><option value={undefined}>{ds}</option>{#each app.datasets as d}<option value={d.name}
                >{d.name}</option
              >{/each}</select
          ></label
        >{/if}
      <label
        >Branch<input
          class="input"
          value={target.branch ?? ''}
          oninput={(e) => (target.branch = e.currentTarget.value || undefined)}
          placeholder={branch}
        /></label
      >
      {#if target.kind === 'sparql'}
        <div class="editor">
          <SparqlEditor
            docId={target.refId}
            value={target.query ?? ''}
            onchange={(v) => (target.query = v)}
            completion={{
              prefixes: () => app.prefixes(target.dataset || ds),
              vocab: () => app.vocab[target.dataset || ds] ?? [],
            }}
            onrun={() => close()}
          />
        </div>
        <Promote
          ds={target.dataset || ds}
          branch={target.branch || branch}
          {target}
          oncreate={(name) => {
            panel.targets[i] = {
              refId: target.refId,
              kind: 'view',
              name,
              branch: target.branch,
              dataset: target.dataset,
            };
          }}
        />
      {:else}<label>Name<input class="input" bind:value={target.name} /></label>{/if}
    </fieldset>
  {/each}
  <button class="btn sm" disabled={panel.targets.length >= 8} onclick={add}>Add query</button>
  {#if panel.options}
    {#if panel.kind === 'timeseries'}<label
        >Timestamp column<input class="input" bind:value={panel.options.timeField} /></label
      >
    {:else if panel.kind === 'bar'}<label
        >Category column<input class="input" bind:value={panel.options.categoryField} /></label
      >
    {:else if panel.kind === 'scatter' || panel.kind === 'heatmap'}<label
        >X column<input class="input" bind:value={panel.options.xField} /></label
      >
      <label>Y column<input class="input" bind:value={panel.options.yField} /></label>{/if}
    {#if panel.kind === 'timeseries' || panel.kind === 'bar'}
      <label
        >Measure columns<input
          class="input"
          value={panel.options.valueFields?.join(', ') ?? ''}
          onchange={(e) =>
            (panel.options!.valueFields = e.currentTarget.value
              .split(',')
              .map((s) => s.trim())
              .filter(Boolean))}
        /></label
      >
    {:else if panel.kind !== 'table' && panel.kind !== 'scatter'}<label
        >Value column<input class="input" bind:value={panel.options.valueField} /></label
      >{/if}
  {/if}
  <details>
    <summary>Thresholds, overrides, transforms and limits</summary>
    {#each ['thresholds', 'overrides', 'transforms', 'limits'] as key}
      <label
        >{key}<textarea
          class="input mono"
          rows="3"
          value={JSON.stringify(
            panel[key as keyof DashboardPanel] ?? (key === 'limits' ? {} : []),
            null,
            2,
          )}
          onchange={(e) => {
            try {
              const v = JSON.parse(e.currentTarget.value);
              if (
                key === 'limits'
                  ? !v || typeof v !== 'object' || Array.isArray(v)
                  : !Array.isArray(v) ||
                    v.some(
                      (item) =>
                        !item ||
                        typeof item !== 'object' ||
                        Array.isArray(item) ||
                        (key === 'overrides' &&
                          (!item.match ||
                            (item.decimals != null &&
                              (!Number.isInteger(item.decimals) ||
                                item.decimals < 0 ||
                                item.decimals > 20)))) ||
                        (key === 'transforms' &&
                          item.fields != null &&
                          !Array.isArray(item.fields)),
                    )
              )
                throw Error('Invalid ' + key);
              Object.assign(panel, { [key]: v });
              error = '';
            } catch {
              error = 'Check the JSON for ' + key;
            }
          }}></textarea></label
      >
    {/each}
    {#if error}<p role="alert">{error}</p>{/if}
  </details>
{/if}

<style>
  label {
    display: grid;
    gap: var(--sp-1);
    margin-block: var(--sp-2-5);
  }
  fieldset {
    padding: var(--sp-2-5);
    border: 1px solid var(--border);
    margin-block: var(--sp-3);
    min-width: 0;
  }
  input,
  textarea {
    min-width: 0;
    width: 100%;
  }
  .editor {
    height: 180px;
    overflow: auto;
    margin-block: var(--sp-2);
    border: 1px solid var(--border);
  }
  details {
    margin-top: var(--sp-3);
  }
  .row {
    flex-wrap: wrap;
  }
</style>
