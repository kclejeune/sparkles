<script lang="ts" module>
  export type CommitListItem = {
    seq: number;
    kind: string;
    message?: string | null;
    timestamp: string;
  };
</script>

<script lang="ts" generics="T extends CommitListItem">
  // Shared accordion commit list chrome for EditorHistory and EntityHistory:
  // error/empty/loading states, expandable commit rows with relative timestamps,
  // full-diff link, and "Older commits" pagination. Each caller owns its loader,
  // request invalidation, teardown, diff rendering, and revert authorization.
  import type { Snippet } from 'svelte';
  import { resolve } from '$app/paths';
  import * as api from '$lib/api';
  import { commitKindLabel, fmtCommitTime } from '$lib/commits';
  import { diffGraphHref } from '$lib/diff-graph';
  import { fmtRelative } from '$lib/format';
  import Icon from './Icon.svelte';

  let {
    name,
    branch = null,
    commits,
    open,
    loading,
    error,
    hasMore,
    now,
    listLabel,
    emptyText,
    loadingText,
    className = 'history',
    ontoggle,
    onmore,
    meta,
    body,
    commitActions,
    footer,
  }: {
    name: string;
    branch?: string | null;
    commits: readonly T[];
    open: number | null;
    loading: boolean;
    error: Error | null;
    hasMore: boolean;
    now: number;
    listLabel: string;
    emptyText: string;
    loadingText: string;
    className?: string;
    ontoggle: (commit: T) => void;
    onmore: () => void;
    meta?: Snippet<[T]>;
    body: Snippet<[T]>;
    commitActions?: Snippet<[T]>;
    footer?: Snippet;
  } = $props();

  const fullDiff = (c: T) =>
    diffGraphHref(resolve('/explore'), name, String(c.seq), String(Math.max(c.seq - 1, 0)), {
      branch,
    });
</script>

<div class="commit-history {className}">
  {#if error}<p class="error-box" role="alert">{api.errorMessage(error)}</p>{/if}
  {#if !commits.length && !loading && !error}<p class="empty">{emptyText}</p>{/if}
  <ol class="commits" aria-label={listLabel}>
    {#each commits as c (c.seq)}
      <li class:open={open === c.seq}>
        <button class="row" aria-expanded={open === c.seq} onclick={() => ontoggle(c)}>
          <Icon name="chevron" size={12} />
          <span class="msg">{c.message || commitKindLabel(c.kind)}</span>
          <span class="mono faint small">#{c.seq}</span>
          {@render meta?.(c)}
          <span class="faint small" title={fmtCommitTime(c.timestamp)}
            >{fmtRelative(c.timestamp, now)}</span
          >
        </button>
        {#if open === c.seq}
          <div class="body">
            {@render body(c)}
            <div class="actions">
              <a class="btn ghost sm" href={fullDiff(c)}
                ><Icon name="external" size={13} /> Full diff of commit {c.seq}</a
              >
              {@render commitActions?.(c)}
            </div>
          </div>
        {/if}
      </li>
    {/each}
  </ol>
  {#if hasMore}
    <button class="btn ghost sm" disabled={loading} onclick={onmore}
      >{#if loading}<span class="spinner"></span>{/if} Older commits</button
    >
  {:else if loading}
    <p class="faint small"><span class="spinner"></span> {loadingText}</p>
  {:else}
    {@render footer?.()}
  {/if}
</div>

<style>
  .commit-history {
    display: grid;
    gap: var(--sp-2);
    align-content: start;
  }
  .commits {
    margin: 0;
    padding: 0;
    list-style: none;
    display: grid;
  }
  .commits > li {
    border-bottom: 1px solid var(--border);
  }
  .row {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    width: 100%;
    min-height: var(--ctl-h);
    padding: 4px var(--sp-2);
    border: 0;
    background: none;
    color: var(--text);
    text-align: left;
    cursor: pointer;
  }
  .row:hover {
    background: var(--hover);
  }
  .row:focus-visible {
    box-shadow: var(--focus);
  }
  .row :global(.icon) {
    flex: none;
    color: var(--text-3);
  }
  li.open .row :global(.icon) {
    transform: rotate(90deg);
  }
  .msg {
    flex: 1 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .body {
    display: grid;
    gap: var(--sp-2);
    padding: 0 var(--sp-2) var(--sp-3) calc(var(--sp-2) + 20px);
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sp-2);
  }
  .small {
    font-size: var(--fs-sm);
  }
  @media (max-width: 760px) {
    .row {
      flex-wrap: wrap;
    }
    .msg {
      flex-basis: calc(100% - 24px);
    }
    .body {
      padding-left: 0;
      padding-right: 0;
    }
  }
</style>
