<script lang="ts">
  import type { Snippet } from 'svelte';
  import { currentLabel, environmentLabel, instances } from '$lib/instances.svelte';
  import Icon from './Icon.svelte';

  let {
    open = $bindable(false),
    title,
    width = 440,
    onclose,
    closeDisabled = false,
    children,
    actions,
  }: {
    open?: boolean;
    title: string;
    width?: number;
    onclose?: () => void;
    closeDisabled?: boolean;
    children: Snippet;
    actions?: Snippet;
  } = $props();

  const current = $derived(instances.list?.current);
  let dialog: HTMLDialogElement | undefined = $state();
  // Each instance names itself, so a dialog stacked over another announces its own title.
  const uid = $props.id();
  const titleId = `modal-title-${uid}`;

  $effect(() => {
    if (!dialog) return;
    if (open && !dialog.open) dialog.showModal();
    else if (!open && dialog.open) dialog.close();
  });

  function close() {
    if (closeDisabled) return;
    open = false;
    onclose?.();
  }
</script>

<dialog
  bind:this={dialog}
  style:width="{width}px"
  closedby={closeDisabled ? 'none' : 'closerequest'}
  onclose={(event) => {
    // A queued close can arrive after showModal() has reopened the same element.
    if (!open || event.currentTarget.open) return;
    // The browser may close the dialog despite a cancelled Escape; reopen it while closing
    // is disabled so a pending action keeps its dialog.
    if (closeDisabled) dialog?.showModal();
    else close();
  }}
  onkeydown={(e) => {
    // Leave the native close request to the top dialog only.
    if (e.key === 'Escape') e.stopPropagation();
  }}
  oncancel={(e) => {
    if (closeDisabled) e.preventDefault();
  }}
  onclick={(e) => e.target === dialog && close()}
  aria-labelledby={titleId}
>
  {#if open}
    <div class="head">
      <h2 id={titleId}>{title}</h2>
      {#if current?.environment}
        <span class="badge" title={currentLabel()}>
          <span class="name">{current.name}</span> · {environmentLabel(current.environment)}
        </span>
      {/if}
      <button class="btn ghost icon sm" onclick={close} aria-label="Close" disabled={closeDisabled}
        ><Icon name="x" size={14} /></button
      >
    </div>
    <div class="body">{@render children()}</div>
    {#if actions}<div class="actions">{@render actions()}</div>{/if}
  {/if}
</dialog>

<style>
  /* A centred card; on a phone (760 px and narrower) a sheet docked at the bottom of the
     screen, full width, whose body scrolls under a fixed head and footer, so the actions stay
     within reach of a thumb and above the on-screen keyboard. */
  dialog {
    max-width: calc(100vw - 2 * var(--sp-4));
    max-height: calc(100dvh - 2 * var(--sp-6));
    padding: 0;
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    background: var(--surface);
    color: var(--text);
    box-shadow: var(--shadow-overlay);
    flex-direction: column;
  }
  dialog[open] {
    display: flex;
  }
  dialog::backdrop {
    background: var(--scrim);
    backdrop-filter: blur(2px);
  }
  @media (prefers-reduced-motion: no-preference) {
    dialog[open] {
      animation: pop 0.14s ease-out;
    }
  }
  @keyframes pop {
    from {
      opacity: 0;
      transform: translateY(6px) scale(0.985);
    }
  }
  @keyframes rise {
    from {
      transform: translateY(24px);
      opacity: 0.6;
    }
  }
  .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sp-2);
    flex: none;
    padding: 14px var(--sp-4) 6px;
  }
  .head h2 {
    font-size: var(--fs-md);
    overflow-wrap: anywhere;
  }
  .head .badge {
    min-width: 0;
  }
  .head .name {
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .head button {
    flex: none;
  }
  .body {
    flex: 1 1 auto;
    min-height: 0;
    overflow: auto;
    padding: var(--sp-2) var(--sp-4) var(--sp-4);
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    align-content: start;
    gap: var(--sp-3);
  }
  .actions {
    display: flex;
    justify-content: flex-end;
    flex-wrap: wrap;
    gap: var(--sp-2);
    flex: none;
    padding: var(--sp-3) var(--sp-4);
    border-top: 1px solid var(--border);
    background: var(--surface-2);
    border-radius: 0 0 var(--r-lg) var(--r-lg);
  }
  @media (max-width: 760px) {
    dialog {
      width: 100% !important;
      max-width: none;
      max-height: 90dvh;
      margin: auto 0 0;
      border-width: 1px 0 0;
      border-radius: var(--r-lg) var(--r-lg) 0 0;
    }
    @media (prefers-reduced-motion: no-preference) {
      dialog[open] {
        animation: rise 0.18s ease-out;
      }
    }
    .head {
      display: grid;
      grid-template-columns: minmax(0, 1fr) auto;
      padding-top: var(--sp-4);
    }
    .head .badge {
      grid-row: 2;
      grid-column: 1 / -1;
      justify-self: start;
      max-width: 100%;
    }
    .actions {
      padding-bottom: calc(var(--sp-3) + env(safe-area-inset-bottom));
      border-radius: 0;
    }
  }
</style>
