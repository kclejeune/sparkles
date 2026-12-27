<script lang="ts">
  // The answer to an address without a page. A source that the caller may not see renders the
  // same view as an address that never existed, so it takes no detail about either.
  import { resolve } from '$app/paths';
</script>

<svelte:head><title>Not found | Sparkles</title></svelte:head>

<div class="page-container" data-testid="not-found">
  <header class="page-head">
    <div>
      <h1>Page not found</h1>
      <p class="muted">There is no page at this address, or you do not have access to it.</p>
    </div>
  </header>
  <p><a class="btn" href={resolve('/datasets')}>Go to datasets</a></p>
</div>
