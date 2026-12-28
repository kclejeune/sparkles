<script lang="ts">
  import ReadWorkspace from '$components/ReadWorkspace.svelte';

  let { children } = $props();
</script>

<ReadWorkspace {children} />
