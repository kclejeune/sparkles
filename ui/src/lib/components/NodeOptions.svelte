<script lang="ts">
  import type { ChoiceModel, Selection } from '$lib/node-options';
  let {
    model,
    node,
    selection,
    choose,
    disabled,
  }: {
    model: ChoiceModel;
    node: string;
    selection: Selection;
    choose: (key: string, index: number, option: number) => void;
    disabled: boolean;
  } = $props();
</script>

{#each model.alternatives ?? [] as group, i (i)}
  <label class="row"
    >Choose {group.kind === 'xone' ? 'exactly one' : 'an alternative'} (sh:{group.kind})
    <select
      class="select"
      {disabled}
      value={selection[node]?.[i] ?? 0}
      onchange={(e) => choose(node, i, Number(e.currentTarget.value))}
    >
      {#each group.options as opt, j (j)}<option value={j}>{opt.label || opt.shape}</option>{/each}
    </select></label
  >
  <p class="small faint">
    Switching removes editable values unique to the previous choice when you save.
  </p>
{/each}
