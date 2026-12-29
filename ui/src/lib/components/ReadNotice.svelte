<script lang="ts">
  // What a panel says about a read that is not current: still loading, stale, failed, refused
  // or missing on this server. It draws nothing for a current one. The text holds no ticking
  // age, because a screen reader announces every change of a live region.
  import { errorMessage } from '$lib/api';
  import { fmtTime } from '$lib/format';
  import type { ReadPhase } from '$lib/read-state.svelte';

  let {
    phase,
    what,
    error = null,
    at = 0,
    busy = false,
    unsupported,
    onretry,
  }: {
    phase: ReadPhase;
    /** What was read, as in "Could not read {what}." */
    what: string;
    error?: unknown;
    /** When the answer on screen was read. */
    at?: number;
    busy?: boolean;
    /** What a server without the route does not do. */
    unsupported: string;
    onretry: () => void;
  } = $props();
</script>

{#snippet retry()}
  <button class="btn sm" onclick={onretry} disabled={busy}>Retry</button>
{/snippet}

{#if phase === 'loading'}
  <p class="notice faint" role="status"><span class="spinner"></span> Loading {what}…</p>
{:else if phase === 'unsupported'}
  <p class="notice muted" role="status" data-phase={phase}>
    <span class="badge">Unsupported</span>
    <span>{unsupported}</span>
  </p>
{:else if phase === 'unauthorized'}
  <div class="notice error-box" role="alert" data-phase={phase}>
    <span
      ><strong>Not permitted to read {what}.</strong>
      <span class="muted">{errorMessage(error)}</span></span
    >
    {@render retry()}
  </div>
{:else if phase === 'unavailable'}
  <div class="notice error-box" role="alert" data-phase={phase}>
    <span
      ><strong>Could not read {what}.</strong>
      <span class="muted">{errorMessage(error)}</span></span
    >
    {@render retry()}
  </div>
{:else if phase === 'stale'}
  <div class="notice stale" role="status" data-phase={phase}>
    <span class="badge warn">Stale</span>
    <span
      >Last read {fmtTime(new Date(at).toISOString())}.{#if error !== null}{' '}The newest read
        failed: {errorMessage(error)}{/if}</span
    >
    {@render retry()}
  </div>
{/if}

<style>
  .notice {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
    margin: 0;
  }
  .notice > span:not(.badge, .spinner) {
    flex: 1 1 14rem;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .stale {
    padding: var(--sp-2) var(--sp-3);
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--warn-soft);
  }
</style>
