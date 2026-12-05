<script lang="ts" module>
  export type IndexFact = {
    label: string;
    value: string | number;
    title?: string;
  };
</script>

<script lang="ts">
  // Key metric grid shared across the dataset index panels (full-text, spatial, vector).
  let {
    items,
    columns = 4,
  }: {
    items: readonly IndexFact[];
    columns?: 3 | 4;
  } = $props();
</script>

<dl class="facts" class:cols-3={columns === 3}>
  {#each items as item (item.label)}
    <div>
      <dt title={item.title}>{item.label}</dt>
      <dd>{item.value}</dd>
    </div>
  {/each}
</dl>

<style>
  .facts {
    display: grid;
    grid-template-columns: repeat(4, 1fr);
    gap: 8px;
    margin: 0;
  }
  .facts.cols-3 {
    grid-template-columns: repeat(3, minmax(0, 1fr));
  }
  .facts dt {
    color: var(--text-2);
    font-size: var(--fs-xs);
  }
  .facts dd {
    margin: 2px 0 0;
    font-size: var(--fs-md);
    font-weight: 600;
    font-variant-numeric: tabular-nums;
  }
  @media (max-width: 760px) {
    .facts:not(.cols-3) {
      grid-template-columns: 1fr 1fr;
    }
  }
</style>
