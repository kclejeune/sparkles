<script lang="ts">
  // Active co-editor presence badges for the open entity in the Ontology Workbench
  // (docs/specs/U12-ontology-workbench/SPEC.md, roadmap item 629).
  import { editorInitials, otherEditors, type CoeditEditor } from '$lib/coedit';

  let {
    editors,
    selfSessionId,
  }: {
    editors: CoeditEditor[];
    selfSessionId: string | ReadonlySet<string>;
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
        title="{ed.displayName} ({ed.mode === 'editing' ? 'editing' : 'viewing'})"
      >
        <span class="avatar" aria-hidden="true">{editorInitials(ed.displayName)}</span>
        <span class="who">{ed.displayName}</span>
        <span class="mode">{ed.mode === 'editing' ? 'Editing' : 'Viewing'}</span>
      </span>
    {/each}
  </div>
{/if}

<style>
  .presence-badges {
    display: inline-flex;
    align-items: center;
    gap: var(--sp-1-5);
    flex-wrap: wrap;
  }
  .presence-chip {
    display: inline-flex;
    align-items: center;
    gap: var(--sp-1);
    padding: var(--sp-half) var(--sp-2) var(--sp-half) var(--sp-1);
    border-radius: var(--r-pill);
    border: 1px solid var(--border);
    background: var(--surface-2);
    font-size: var(--fs-sm);
    line-height: var(--lh-tight);
    max-width: 180px;
  }
  .presence-chip.editing {
    border-color: var(--iri);
  }
  .avatar {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 18px;
    height: 18px;
    border-radius: var(--r-pill);
    background: var(--iri);
    color: var(--surface);
    font-size: var(--fs-xs);
    font-weight: 600;
    flex-shrink: 0;
  }
  .who {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .mode {
    color: var(--text-2);
    font-size: var(--fs-xs);
  }
  .presence-chip.editing .mode {
    color: var(--ok);
  }
</style>
