<script lang="ts">
  import Explorer from './dashboards/Explorer.svelte';
  let { name, canEdit }: { name: string; canEdit: boolean; head?: number } = $props();
</script>

{#key name}<Explorer {name} {canEdit} />{/key}
