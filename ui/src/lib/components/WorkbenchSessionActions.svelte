<script lang="ts">
  // Shared page-head session controls for the Workbench editors (ontology and thesaurus):
  // live change-feed indicator, undo/redo buttons, Start session, and Merge link.
  import { resolve } from '$app/paths';
  import type * as api from '$lib/api';
  import { MAIN } from '$lib/branches';
  import type { EditSession } from '$lib/edit-session.svelte';
  import FollowState from './FollowState.svelte';
  import Icon from './Icon.svelte';
  import PageActions from './PageActions.svelte';

  let {
    name,
    branch,
    currentBranch,
    canWrite,
    readonly,
    session,
    onretryFollow,
    onstartSession,
    onundo,
    onredo,
  }: {
    name: string;
    branch: string | null;
    currentBranch?: api.Branch;
    canWrite: boolean;
    readonly: boolean;
    session: EditSession;
    onretryFollow: () => void;
    onstartSession: () => void;
    onundo?: () => void;
    onredo?: () => void;
  } = $props();
</script>

<PageActions>
  <FollowState live={session.live} onretry={onretryFollow} />
  {#if canWrite}
    <button
      class="btn ghost"
      disabled={!session.done.length || readonly}
      onclick={() => (onundo ? onundo() : session.undoLast())}
      title={session.done.at(-1) ? `Undo: ${session.done.at(-1)?.label}` : 'Nothing to undo'}
      >Undo{session.done.length ? ` (${session.done.length})` : ''}</button
    >
    <button
      class="btn ghost"
      disabled={!session.undone.length || readonly}
      onclick={() => (onredo ? onredo() : session.redoLast())}
      title={session.undone.at(-1) ? `Redo: ${session.undone.at(-1)?.label}` : 'Nothing to redo'}
      >Redo</button
    >
  {/if}
  {#if canWrite && !branch}
    <button
      class="btn"
      data-primary
      onclick={onstartSession}
      title="Edit on a branch of your own, then merge it"
      ><Icon name="branch" size={14} /> Start session</button
    >
  {/if}
  {#if branch}
    <a
      class="btn"
      data-primary
      href="{resolve('/datasets/[name]/merge', { name })}?source={encodeURIComponent(
        branch,
      )}&target={encodeURIComponent(currentBranch?.upstream ?? MAIN)}"
      ><Icon name="merge" size={14} /> Merge</a
    >
  {/if}
</PageActions>
