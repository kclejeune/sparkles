<script lang="ts">
  // Says which lists of a workbench editor's context bar could not be read, with a retry.
  import { MAIN } from '$lib/branches';

  let {
    graphsError,
    branchesError,
    branch,
    onretry,
  }: {
    graphsError: string | null;
    branchesError: string | null;
    branch: string | null;
    onretry: () => void;
  } = $props();
</script>

{#if graphsError !== null || branchesError !== null}
  <div class="error-box side-errors" role="alert">
    <div>
      {#if graphsError !== null}
        <p><strong>Could not read the vocabulary graphs.</strong> {graphsError}</p>
      {/if}
      {#if branchesError !== null}
        <p>
          <strong>Could not read the branches.</strong>
          {branchesError} The editor cannot tell whether {branch ?? MAIN} is protected. The server refuses
          edits to a protected branch.
        </p>
      {/if}
    </div>
    <button class="btn sm" onclick={onretry}>Retry</button>
  </div>
{/if}

<style>
  .side-errors {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sp-2);
  }
  p {
    margin: 0;
  }
</style>
