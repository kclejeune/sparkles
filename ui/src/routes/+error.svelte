<script lang="ts">
  import { page } from '$app/state';
  import NotFound from '$components/NotFound.svelte';
</script>

{#if page.status === 404}
  <NotFound />
{:else}
  <div class="page-container">
    <h1>This page could not be shown</h1>
    <div class="error-box" role="alert">{page.error?.message ?? 'Unknown error'}</div>
  </div>
{/if}
