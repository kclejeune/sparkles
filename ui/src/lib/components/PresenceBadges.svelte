<script lang="ts">
  // Active co-editor presence badges for the open entity in the Ontology Workbench
  // (docs/specs/U12-ontology-workbench/SPEC.md, roadmap item 629).
  import { editorInitials, otherEditors, type CoeditEditor } from '$lib/coedit';

  let {
    editors,
    selfSessionId,
  }: {
    editors: CoeditEditor[];
    selfSessionId: string;
  } = $props();

  const others = $derived(otherEditors(editors, selfSessionId));
</script>

{#if others.length}
  <div
    class="presence-badges"
    role="status"
    aria-label="Active co-editors ({others.length})"
    data-coedit-presence
  >
    {#each others as ed (ed.sessionId)}
      <span
        class="presence-chip"
        class:editing={ed.mode === 'editing'}
        title="{ed.displayName} ({ed.mode === 'editing' ? 'editing' : 'viewing'}){ed.editingAxiom
          ? `: ${ed.editingAxiom}`
          : ''}"
      >
        <span class="avatar" aria-hidden="true">{editorInitials(ed.displayName)}</span>
        <span class="who">{ed.displayName}</span>
        <span class="dot" aria-hidden="true"></span>
      </span>
    {/each}
  </div>
{/if}

<style>
  .presence-badges {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .presence-chip {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 2px 8px 2px 3px;
    border-radius: 999px;
    border: 1px solid var(--border);
    background: var(--surface-2, var(--bg-muted, rgba(127, 127, 127, 0.08)));
    font-size: 0.78rem;
    line-height: 1.2;
    max-width: 180px;
  }
  .presence-chip.editing {
    border-color: var(--accent, #2563eb);
  }
  .avatar {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 18px;
    height: 18px;
    border-radius: 999px;
    background: var(--accent, #2563eb);
    color: var(--accent-fg, #fff);
    font-size: 0.65rem;
    font-weight: 600;
    flex-shrink: 0;
  }
  .who {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .dot {
    width: 6px;
    height: 6px;
    border-radius: 999px;
    background: var(--muted, #888);
    flex-shrink: 0;
  }
  .presence-chip.editing .dot {
    background: var(--success, #16a34a);
  }
</style>
