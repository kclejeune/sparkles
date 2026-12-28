<script lang="ts">
  import type { Component, Snippet } from 'svelte';

  // Mount the same route boundary and page as SvelteKit, without starting a router.
  let { Layout, Page }: { Layout: Component<{ children: Snippet }>; Page: Component } = $props();
</script>

<Layout><Page /></Layout>
