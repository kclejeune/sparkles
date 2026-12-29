<script lang="ts">
  import type { RecallResult } from '$lib/ask-api';
  import { filterChoices, principalName, type MemoryFilter } from '$lib/memory';
  let {
    result,
    before = null,
    filter = $bindable(),
  }: { result: RecallResult; before?: RecallResult | null; filter: MemoryFilter } = $props();
  const citations = $derived([
    ...result.citations,
    ...(before?.citations ?? []),
    ...(result.superseded ?? []),
    ...(before?.superseded ?? []),
  ]);
  const choices = $derived(filterChoices({ citations }));
  const fields = $derived([
    { key: 'source', label: 'Source', values: citations.map((c) => c.source) },
    { key: 'recorder', label: 'Recorded by', values: citations.map((c) => c.recordedBy) },
    { key: 'scope', label: 'Scope', values: citations.map((c) => c.scope) },
    {
      key: 'status',
      label: 'Review status',
      values: citations.map((c) => ('status' in c ? c.status : undefined)),
    },
  ] as const);
</script>

{#each ['graphs', 'agents'] as key}
  {@const field = key === 'graphs' ? 'graphs' : 'agents'}
  {@const label = field === 'graphs' ? 'Graphs' : 'Agents'}
  <label class="row small"
    >{label}
    <select
      class="select sm"
      multiple
      size={Math.min(Math.max(choices[field].length, 1), 4)}
      aria-label={label}
      onchange={(e) =>
        (filter = {
          ...filter,
          [field]: new Set(Array.from(e.currentTarget.selectedOptions, (o) => o.value)),
        })}
    >
      {#each choices[field] as value (value)}<option {value} selected={filter[field].has(value)}
          >{field === 'graphs' ? value : principalName(value)}</option
        >{/each}
    </select>
  </label>
{/each}
{#each fields as field (field.key)}
  {@const values = [...new Set(field.values.flatMap((v) => (v ? [v] : [])))].sort()}
  {#if values.length || filter[field.key]}
    <label class="row small"
      >{field.label}
      <select
        class="select sm"
        aria-label={field.label}
        value={filter[field.key] ?? ''}
        onchange={(e) => (filter = { ...filter, [field.key]: e.currentTarget.value })}
      >
        <option value="">All</option>
        {#each values as value (value)}<option {value}>{principalName(value)}</option>{/each}
      </select>
    </label>
  {/if}
{/each}
{#if filter.agents.size || filter.graphs.size || fields.some((f) => filter[f.key])}
  <button class="btn ghost sm" onclick={() => (filter = { agents: new Set(), graphs: new Set() })}
    >Clear filters</button
  >
{/if}

<style>
  label {
    min-width: 0;
    flex-wrap: wrap;
  }
  select {
    max-width: min(220px, 100%);
  }
  /* wide enough for the graph IRIs it lists */
  select[multiple] {
    height: auto;
    max-width: min(320px, 100%);
  }
</style>
