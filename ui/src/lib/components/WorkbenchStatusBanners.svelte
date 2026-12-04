<script lang="ts">
  // Shared status and error banners for the Workbench editors: session branch errors,
  // other-writer commit notices, read-only / protected-branch notices, and load errors.
  import { MAIN } from '$lib/branches';
  import Icon from './Icon.svelte';

  let {
    name,
    branch,
    canWrite,
    protectedBranch,
    sessionError,
    sessionNotice,
    ondismissNotice,
    readonlyViews,
    extraNotice = null,
    loadError,
    loadErrorTitle,
  }: {
    name: string;
    branch: string | null;
    canWrite: boolean;
    protectedBranch: boolean;
    sessionError: string | null;
    sessionNotice: string | null;
    ondismissNotice: () => void;
    readonlyViews: string;
    extraNotice?: string | null;
    loadError: string | null;
    loadErrorTitle: string;
  } = $props();
</script>

{#if sessionError}<p class="error-box" role="alert">{sessionError}</p>{/if}
{#if sessionNotice}
  <p class="notice" role="status">
    {sessionNotice}. The views show the new state.
    <button class="btn ghost sm" onclick={ondismissNotice} aria-label="Dismiss"
      ><Icon name="x" size={12} /></button
    >
  </p>
{/if}
{#if protectedBranch}
  <p class="notice" role="status">
    {branch ?? MAIN} is protected and takes changes through merges only. Start a session branch to edit.
  </p>
{:else if !canWrite && name}
  <p class="notice" role="status">
    <span
      ><strong>Read-only.</strong> You can read {name} but not edit it, so the editing controls are hidden.
      {readonlyViews}</span
    >
  </p>
{:else if extraNotice && name}
  <p class="notice" role="status">
    {extraNotice}
  </p>
{/if}
{#if loadError !== null}
  <div class="error-box" role="alert">
    <strong>{loadErrorTitle}</strong>
    {loadError}
  </div>
{/if}

<style>
  .notice {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 6px 10px;
    border-radius: var(--r);
    background: var(--spark-soft);
    font-size: var(--fs-sm);
  }
</style>
