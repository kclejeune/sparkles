<script lang="ts">
  // The state of one part of a preview. Every state but `ready` says so, since an empty
  // list under it would otherwise read as "nothing changes".
  import type { Snippet } from 'svelte';
  import { STATE_LABELS, type Section } from '$lib/consequences';
  import Icon from './Icon.svelte';

  let {
    section,
    loading,
    children,
  }: {
    section: Section<unknown>;
    /** What is being read. */
    loading: string;
    /** The actions that lead out of the state. */
    children?: Snippet;
  } = $props();
</script>

{#if section.state === 'loading'}
  <p class="faint" role="status" data-state="loading"><span class="spinner"></span> {loading}</p>
{:else if section.state !== 'ready' || section.message}
  <div
    class="state"
    class:warn={['stale', 'incomplete'].includes(section.state)}
    role="status"
    data-state={section.state}
  >
    <p>
      {#if section.state !== 'ready'}
        <Icon name="alert" size={13} />
        <strong>{STATE_LABELS[section.state]}.</strong>
      {/if}
      {section.message}
    </p>
    {@render children?.()}
  </div>
{/if}

<style>
  p {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .state {
    display: grid;
    gap: var(--sp-2);
    justify-items: start;
    padding: 8px 10px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface-2);
    font-size: var(--fs-sm);
  }
  .state p :global(svg) {
    display: inline-block;
    vertical-align: -2px;
  }
  .state.warn {
    border-color: var(--warn);
  }
</style>
