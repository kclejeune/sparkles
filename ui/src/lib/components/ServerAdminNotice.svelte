<script lang="ts">
  // Why a server-admin control is missing: the caller is still being read, that read failed,
  // or the caller lacks the permission. Shows nothing to a confirmed server admin.
  import { auth } from '$lib/auth.svelte';

  let { action }: { /** What needs the permission, to start a sentence. */ action: string } =
    $props();
</script>

{#if auth.serverAdmin}
  <!-- the controls show instead -->
{:else if auth.error !== null}
  <div class="error-box" role="alert">
    <strong>Could not check your permissions.</strong>
    <span>{action} is off until they are known. {auth.error}</span>
    <button class="btn sm" disabled={auth.rechecking} onclick={() => void auth.load()}>
      Check again
    </button>
  </div>
{:else if !auth.who}
  <p class="faint">Checking your permissions…</p>
{:else}
  <p class="faint">{action} needs the server-admin permission.</p>
{/if}

<style>
  p {
    margin: 0;
  }
</style>
