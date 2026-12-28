<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import * as api from '$lib/api';
  import { editableReasonInputs, validImportLimit } from '$lib/reasoning-ux';
  let {
    target,
    graphs,
    readOnly,
    status,
    onchanged,
    inputs = $bindable(),
  }: {
    target: string;
    graphs: string[];
    readOnly: boolean;
    status: api.ReasoningStatus | null;
    onchanged: () => void;
    inputs: api.ReasonInputs | undefined;
  } = $props();
  type Schema = {
    enabled: boolean;
    source?: 'graph' | 'upload';
    graph?: string;
    schema?: Record<string, number>;
    warnings?: string[];
  };
  const path = $derived('/api/v1/datasets/' + encodeURIComponent(target) + '/settings/rdfs');
  let schema = $state<Schema>(),
    error = $state(''),
    busy = $state(false);
  let mode = $state('off'),
    graph = $state('default'),
    file = $state<File>(),
    syntax = $state('text/turtle');
  let mapping = $state(''),
    mappingError = $state('');
  const ctl = new AbortController();
  const choices = $derived(
    [
      ...new Set([
        'default',
        ...graphs,
        ...(inputs?.dataGraphs ?? []),
        ...(inputs?.ontologyGraphs ?? []),
        ...(schema?.graph ? [schema.graph] : []),
      ]),
    ].filter((g) => !g.startsWith('_:') && g !== 'urn:x-sparkles:inferred'),
  );
  async function readSchema(save = false) {
    busy = true;
    error = '';
    try {
      const init: RequestInit = !save
        ? {}
        : mode === 'off'
          ? { method: 'DELETE' }
          : mode === 'graph'
            ? {
                method: 'PUT',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ graph }),
              }
            : { method: 'PUT', headers: { 'Content-Type': syntax }, body: file };
      const result = await api.json<Schema>(path, {
        ...init,
        signal: ctl.signal,
        cache: 'no-store',
      });
      if (ctl.signal.aborted) return;
      schema = result;
      mode = result.source ?? 'off';
      graph = result.graph ?? 'default';
      if (save) onchanged();
    } catch (e) {
      error = api.errorMessage(e);
    } finally {
      busy = false;
    }
  }
  onMount(() => {
    void readSchema();
  });
  onDestroy(() => ctl.abort());
  let skipped = $state('');
  function configure(enabled: boolean) {
    inputs = enabled ? editableReasonInputs(status?.inputs) : undefined;
    skipped = inputs?.skipImports?.join('\n') ?? '';
    mapping = inputs?.locationMapping ? JSON.stringify(inputs.locationMapping, null, 2) : '';
    mappingError = '';
  }
  function mappingChanged(text: string) {
    if (!inputs) return;
    mapping = text;
    try {
      const value = text.trim() ? JSON.parse(text) : undefined;
      if (value !== undefined && !Array.isArray(value)) throw Error();
      inputs.locationMapping = value;
      mappingError = '';
      inputs.invalid = false;
    } catch {
      mappingError = 'Enter a JSON array of location mappings.';
      inputs.invalid = true;
    }
  }
</script>

<details>
  <summary>Input graphs and imports</summary>
  {#if status}
    <dl>
      {#each [['Input graphs', status.inputGraphs], ['Watched graphs', status.watchedGraphs], ['Fetched imports', status.fetchedImports]] as [label, values]}
        {#if Array.isArray(values)}<dt>{label}</dt>
          <dd>{values.join(', ')}</dd>{/if}
      {/each}
    </dl>
  {/if}
  <label
    ><input
      type="checkbox"
      disabled={readOnly}
      checked={!!inputs}
      onchange={(e) => configure(e.currentTarget.checked)}
    /> Configure inputs for this run</label
  >
  {#if inputs}
    <fieldset disabled={readOnly}>
      <label
        >Data graphs<select multiple class="select" bind:value={inputs.dataGraphs}
          >{#each choices as g}<option value={g}>{g}</option>{/each}</select
        ></label
      >
      <label
        >Ontology graphs<select multiple class="select" bind:value={inputs.ontologyGraphs}
          >{#each choices as g}<option value={g}>{g}</option>{/each}</select
        ></label
      >
      <label
        >Imports<select class="select" bind:value={inputs.imports}
          ><option value="none">None</option><option value="dataset">Dataset</option><option
            value="fetch">Fetch</option
          ></select
        ></label
      >
      <label
        >Maximum imports<input
          class="input"
          type="number"
          required
          min="0"
          max="1000"
          step="1"
          bind:value={inputs.maxImports}
        /></label
      >
      {#if !validImportLimit(inputs.maxImports)}
        <p role="alert">Enter a whole number from 0 to 1000.</p>
      {/if}
      <label
        >Skip imports (one IRI per line)<textarea
          class="input mono"
          rows="3"
          value={skipped}
          oninput={(e) => {
            skipped = e.currentTarget.value;
            if (inputs)
              inputs.skipImports = skipped
                .split('\n')
                .map((iri) => iri.trim())
                .filter(Boolean);
          }}></textarea></label
      >
      <label
        >Location mapping file (JSON)<input
          type="file"
          accept=".json"
          onchange={async (e) => {
            const f = e.currentTarget.files?.[0];
            const owner = inputs;
            if (f && owner) {
              owner.invalid = true;
              try {
                const text = await f.text();
                if (owner === inputs) mappingChanged(text);
              } catch {
                mappingError = 'Could not read the mapping file.';
              }
            }
          }}
        /></label
      >
      <label
        >Location mappings<textarea
          class="input mono"
          rows="3"
          value={mapping}
          oninput={(e) => mappingChanged(e.currentTarget.value)}></textarea></label
      >
      {#if mappingError}<p role="alert">{mappingError}</p>{/if}
    </fieldset>
  {/if}
</details>
<details>
  <summary
    >RDFS on read {schema?.enabled
      ? '· ' + (schema.graph ?? 'uploaded schema')
      : schema
        ? '· off'
        : ''}</summary
  >
  {#if error}<p role="alert">{error}</p>{/if}
  {#if schema}
    {#if schema.schema}<p>
        {Object.entries(schema.schema)
          .map(([k, n]) => n + ' ' + k)
          .join(' · ')}
      </p>{/if}
    {#each schema.warnings ?? [] as warning}<p class="banner warn">{warning}</p>{/each}
    <fieldset disabled={readOnly || busy}>
      <label
        >Schema source<select class="select" bind:value={mode}
          ><option value="off">Off</option><option value="graph">Dataset graph</option><option
            value="upload">Upload</option
          ></select
        ></label
      >
      {#if mode === 'graph'}
        <label
          >Schema graph<select class="select" bind:value={graph}
            >{#each choices as g}<option value={g}>{g}</option>{/each}</select
          ></label
        >
      {:else if mode === 'upload'}
        <label
          >Schema format<select class="select" bind:value={syntax}
            >{#each ['text/turtle', 'application/n-triples', 'application/rdf+xml', 'application/ld+json', 'application/trig', 'application/n-quads'] as s}<option
                value={s}>{s}</option
              >{/each}</select
          ></label
        >
        <label
          >Schema file<input
            type="file"
            onchange={(e) => (file = e.currentTarget.files?.[0])}
          /></label
        >
      {/if}
      <button class="btn sm" disabled={mode === 'upload' && !file} onclick={() => readSchema(true)}
        >Save RDFS setting</button
      >
    </fieldset>
  {/if}
</details>

<style>
  fieldset,
  label:not(:has(input[type='checkbox'])) {
    display: grid;
    gap: 6px;
    min-width: 0;
  }
  fieldset {
    border: 0;
    padding: 8px 0;
    gap: 12px;
  }
  select[multiple] {
    height: 6rem;
  }
  details {
    overflow-wrap: anywhere;
  }
  summary {
    cursor: pointer;
  }
</style>
