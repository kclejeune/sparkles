<script lang="ts">
  import * as api from '$lib/api';
  import { app, toasts } from '$lib/app.svelte';
  import Modal from './Modal.svelte';

  let {
    createOpen = $bindable(false),
    deleteTarget = $bindable(null),
    oncreated,
    ondeleted,
  }: {
    createOpen?: boolean;
    deleteTarget?: string | null;
    oncreated?: (name: string) => void;
    ondeleted?: (name: string) => void;
  } = $props();

  let name = $state('');
  let type = $state<api.DatasetType>('persistent');
  let busy = $state(false);
  let error = $state<string | null>(null);
  let confirmText = $state('');

  // full-text search from the start over every string literal; the dataset's Full-text panel
  // narrows the predicates later
  let text = $state(false);

  const validName = $derived(/^[A-Za-z0-9_.-]+$/.test(name));
  const exists = $derived(app.datasets.some((d) => d.name === name));

  async function create(e: Event) {
    e.preventDefault();
    if (!validName || exists) return;
    busy = true;
    error = null;
    const opts = text ? { text: true as const } : {};
    try {
      await api.createDataset(name, type, opts);
      toasts.push('success', `Created dataset ${name}`);
      await app.refreshDatasets();
      oncreated?.(name);
      createOpen = false;
      name = '';
      text = false;
    } catch (err) {
      error = api.errorMessage(err);
    } finally {
      busy = false;
    }
  }

  async function remove() {
    if (!deleteTarget) return;
    const target = deleteTarget;
    busy = true;
    error = null;
    try {
      await api.deleteDataset(target);
      toasts.push('success', `Deleted dataset ${target}`);
      if (app.current === target) app.setDataset(null);
      await app.refreshDatasets();
      deleteTarget = null;
      ondeleted?.(target);
    } catch (err) {
      if (err instanceof api.ApiError && err.code === 'declared-dataset') {
        error = api.DECLARED_TEXT;
        void app.refreshDatasets();
      } else error = api.errorMessage(err);
    } finally {
      busy = false;
    }
  }
</script>

<Modal bind:open={createOpen} title="New dataset" onclose={() => (error = null)}>
  <form id="create-ds" onsubmit={create} class="form">
    <label class="field">
      Name
      <input
        class="input mono"
        bind:value={name}
        placeholder="my-dataset"
        autocomplete="off"
        required
        {@attach (el) => el.focus()}
      />
      <span class="hint" class:bad={name && (!validName || exists)}>
        {#if name && !validName}Use letters, digits, “_”, “-” or “.”.{:else if exists}A dataset with
          this name already exists.{:else}Served at <span class="mono"
            >/{name || 'name'}/sparql</span
          >{/if}
      </span>
    </label>
    <fieldset>
      <legend>Storage</legend>
      <div class="segmented" role="radiogroup" aria-label="Storage">
        <label><input type="radio" bind:group={type} value="persistent" />Persistent</label>
        <label><input type="radio" bind:group={type} value="mem" />In-memory</label>
      </div>
      <span class="hint"
        >{type === 'mem'
          ? 'Fast scratch space, emptied on restart.'
          : 'Indexed on disk and kept across restarts.'}</span
      >
    </fieldset>
    <label class="check">
      <input type="checkbox" bind:checked={text} />
      <span
        ><strong>Enable full-text search</strong><span class="muted"
          >Indexes every string literal. The dataset's Full-text panel narrows the predicates.</span
        ></span
      >
    </label>
    {#if error}<div class="error-box">{error}</div>{/if}
  </form>
  {#snippet actions()}
    <button class="btn" onclick={() => (createOpen = false)}>Cancel</button>
    <button
      class="btn primary"
      type="submit"
      form="create-ds"
      disabled={busy || !validName || exists}
    >
      {#if busy}<span class="spinner"></span>{/if} Create dataset
    </button>
  {/snippet}
</Modal>

<Modal
  open={deleteTarget != null}
  title="Delete dataset?"
  onclose={() => {
    deleteTarget = null;
    confirmText = '';
    error = null;
  }}
>
  <p>
    This permanently removes <strong class="mono">{deleteTarget}</strong> and all of its files.
    Queries against
    <span class="mono">/{deleteTarget}</span> will return 404.
  </p>
  <label class="field">
    Type the dataset name to confirm
    <input
      class="input mono"
      bind:value={confirmText}
      placeholder={deleteTarget ?? ''}
      autocomplete="off"
    />
  </label>
  {#if error}<div class="error-box">{error}</div>{/if}
  {#snippet actions()}
    <button class="btn" onclick={() => (deleteTarget = null)}>Cancel</button>
    <button
      class="btn danger solid"
      onclick={remove}
      disabled={busy || confirmText !== deleteTarget}
    >
      {#if busy}<span class="spinner"></span>{/if} Delete {deleteTarget}
    </button>
  {/snippet}
</Modal>

<style>
  .form {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 14px;
  }
  .hint {
    font-weight: 400;
    font-size: var(--fs-sm);
    color: var(--text-3);
  }
  .hint.bad {
    color: var(--danger);
  }
  fieldset {
    border: 0;
    padding: 0;
    margin: 0;
    display: grid;
    gap: 6px;
    min-width: 0;
  }
  legend {
    font-size: var(--fs-sm);
    color: var(--text-2);
    font-weight: 500;
    margin-bottom: 4px;
    padding: 0;
  }
  .check {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    cursor: pointer;
  }
  .check > span {
    display: grid;
    gap: 2px;
    font-size: var(--fs-sm);
  }
  .check input {
    margin-top: 2px;
    accent-color: var(--iri);
  }
</style>
