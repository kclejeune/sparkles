<script lang="ts">
  import { useKeymap } from './launcher.svelte';

  let {
    onBox,
    onLasso,
    onEdit,
  }: {
    onBox?: () => void;
    onLasso?: () => void;
    onEdit?: () => void;
  } = $props();

  useKeymap([
    { id: 'embedding.box', label: 'Toggle box selection', run: () => onBox?.() },
    { id: 'embedding.lasso', label: 'Toggle lasso selection', run: () => onLasso?.() },
    { id: 'browse.edit', label: 'Edit term', run: () => onEdit?.() },
  ]);
</script>
