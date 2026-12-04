<script lang="ts">
  // Inline add-entry form chrome shared by the Models and Notifications settings sections.
  import type { Snippet } from 'svelte';

  let {
    label,
    busy = false,
    error = null,
    note,
    onsubmit,
    oncancel,
    children,
  }: {
    label: string;
    busy?: boolean;
    error?: string | null;
    note?: string;
    onsubmit: (e: SubmitEvent) => void | Promise<void>;
    oncancel: () => void;
    children: Snippet;
  } = $props();
</script>

<form class="add" {onsubmit} aria-label={label}>
  {@render children()}
  <div class="add-actions">
    <button type="button" class="btn sm" onclick={oncancel}>Cancel</button>
    <button class="btn primary sm" type="submit" disabled={busy}>Add</button>
  </div>
  {#if error}<p class="bad small">{error}</p>{/if}
  {#if note}<p class="faint small">{note}</p>{/if}
</form>

<style>
  .add {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: 8px 12px;
    margin: 0 0 12px;
    padding: 10px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface-2);
  }
  .add :global(.field) {
    display: grid;
    gap: 4px;
    font-size: var(--fs-sm);
    color: var(--text-2);
    min-width: 0;
  }
  .add :global(.grow) {
    flex: 1 1 240px;
  }
  .add-actions {
    display: flex;
    gap: 6px;
  }
  .add p {
    flex-basis: 100%;
    margin: 0;
  }
  .small {
    font-size: var(--fs-sm);
  }
  .bad {
    color: var(--danger);
  }
</style>
