<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import * as api from '$lib/api';
  import { app, toasts } from '$lib/app.svelte';
  import type { Whoami } from '$lib/auth';
  import { auth } from '$lib/auth.svelte';
  import { datasetNameHint, validDatasetName } from '$lib/dataset-name';
  import {
    useDatasetCreateRecovery,
    type DatasetCreateOutcome,
    type DatasetCreateRecovery,
  } from '$lib/dataset-create.svelte';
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

  type CreateProblem = { message: string; requestId?: string; next: string };
  type CreateRequest = {
    name: string;
    recovery: DatasetCreateRecovery;
    controller: AbortController;
    unauthorized: boolean;
  };
  type NameCheck = { outcome: DatasetCreateOutcome } & (
    | { state: 'checking' | 'found' }
    | { state: 'failed'; message: string }
    | { state: 'absent' | 'allowed'; caller: Whoami }
  );

  const recovery = useDatasetCreateRecovery();
  let name = $state('');
  let type = $state<api.DatasetType>('persistent');
  let pendingCreate = $state.raw<CreateRequest | null>(null);
  let createProblem = $state<CreateProblem | null>(null);
  let nameCheck = $state.raw<NameCheck | null>(null);
  let nameInput: HTMLInputElement | undefined = $state();
  let cancelButton: HTMLButtonElement | undefined = $state();
  let feedback: HTMLDivElement | undefined = $state();
  let checkButton: HTMLButtonElement | undefined = $state();
  let allowButton: HTMLButtonElement | undefined = $state();
  let permissionsButton: HTMLButtonElement | undefined = $state();
  let deleteBusy = $state(false);
  let deleteError = $state<string | null>(null);
  let confirmText = $state('');

  // full-text search from the start over every string literal; the dataset's Full-text panel
  // narrows the predicates later
  let text = $state(false);

  const validName = $derived(validDatasetName(name));
  const exists = $derived(app.datasets.some((d) => d.name === name));
  const createBusy = $derived(pendingCreate !== null);
  const previousOutcome = $derived(exists ? undefined : recovery()?.get(name));
  const permissionsError = $derived(auth.enabled ? auth.error : null);
  const permissionsFailed = $derived(permissionsError !== null);
  const callerPending = $derived(auth.rechecking || permissionsFailed);
  // A catalog hit retires the outcome. A caller reload invalidates negative evidence
  // and any unused consent, even if the same session retains administrator access.
  const check = $derived.by(() => {
    if (!nameCheck || nameCheck.outcome !== previousOutcome) return null;
    if ('caller' in nameCheck && (callerPending || nameCheck.caller !== auth.who)) return null;
    return nameCheck;
  });
  const guarded = $derived(!!previousOutcome && check?.state !== 'allowed' && !createBusy);
  const unknown = $derived(guarded && previousOutcome?.kind === 'unknown' ? previousOutcome : null);
  const blocked = $derived(callerPending || exists || guarded);
  const showFeedback = $derived(guarded || !!createProblem || permissionsFailed);
  const showCheck = $derived(guarded && !permissionsFailed);
  const showAllow = $derived(showCheck && check?.state === 'absent');

  // The catalog or a permissions reload can remove controls independently of the
  // detail request. Hand off focus before the focused element leaves the dialog.
  $effect.pre(() => {
    if (!createOpen || createBusy) return;
    const active = document.activeElement;
    if (
      (!showFeedback && feedback?.contains(active)) ||
      (!showCheck && active === checkButton) ||
      (!showAllow && active === allowButton) ||
      (!permissionsFailed && active === permissionsButton)
    )
      cancelButton?.focus();
  });

  let previousSession = untrack(recovery);
  $effect(() => {
    const session = recovery();
    if (session === previousSession) return;
    if (previousSession !== null) {
      pendingCreate?.controller.abort();
      pendingCreate = null;
      closeCreate();
      name = '';
      type = 'persistent';
      text = false;
    }
    previousSession = session;
  });

  let disposed = false;
  onDestroy(() => {
    disposed = true;
    const operation = pendingCreate;
    if (!operation) return;
    if (recovery() === operation.recovery && !operation.unauthorized) rememberStopped(operation);
    operation.controller.abort();
  });

  function closeCreate() {
    if (createBusy) return;
    createOpen = false;
    createProblem = null;
    nameCheck = null;
  }

  function rememberStopped(operation: CreateRequest) {
    operation.recovery.set(operation.name, {
      kind: 'unknown',
      message: 'The browser stopped waiting for the server response.',
    });
  }

  function stopWaiting() {
    const operation = pendingCreate;
    if (!operation || recovery() !== operation.recovery) return;
    pendingCreate = null;
    operation.controller.abort();
    if (operation.unauthorized) {
      createProblem = {
        message: 'The server refused the request.',
        next: 'Check that you are signed in as a server administrator before trying again.',
      };
    } else {
      rememberStopped(operation);
    }
  }

  async function checkName() {
    const session = recovery();
    const outcome = previousOutcome;
    if (!session || !outcome || !guarded || callerPending || check?.state === 'checking') return;
    const checking = { outcome, state: 'checking' } as const;
    const current = () => createOpen && !disposed && recovery() === session && check === checking;
    nameCheck = checking;
    createProblem = null;
    try {
      await api.getDataset(name, {
        onUnauthorized: () => {
          if (current()) void auth.unauthorized();
        },
      });
    } catch (error) {
      if (!current()) return;
      if (!(error instanceof api.ApiError && error.status === 404)) {
        nameCheck = { outcome, state: 'failed', message: api.errorMessage(error) };
        return;
      }
      // Hidden and missing datasets both return 404. Session grants can change
      // between requests. A reload already in flight predates this observation.
      const caller = auth.enabled ? await auth.recheck() : auth.who;
      if (!current()) return;
      if (!caller || caller !== auth.who || callerPending) {
        nameCheck = null;
        return;
      }
      if (!caller.authEnabled || !Object.hasOwn(caller.datasets, name)) {
        // Token scope can still hide the name from a server administrator.
        if (caller.principal.kind === 'token' || caller.tokenId || caller.method === 'bearer') {
          nameCheck = {
            outcome,
            state: 'failed',
            message:
              'Token access may hide this dataset. Check with an unrestricted administrator.',
          };
        } else nameCheck = { outcome, state: 'absent', caller };
        return;
      }
    }
    // Both detail and a newer caller document can positively identify the name.
    if (!current()) return;
    const confirmed = { kind: 'confirmed' } as const;
    session.set(name, confirmed);
    nameCheck = { outcome: confirmed, state: 'found' };
    if (document.activeElement === checkButton) cancelButton?.focus();
    void app.refreshDatasets();
  }

  function allowRetry() {
    if (callerPending || check?.state !== 'absent') return;
    nameCheck = { ...check, state: 'allowed' };
    nameInput?.focus();
  }

  function createNextStep(status: number) {
    if (status === 409) return 'Refresh the dataset list or choose another name.';
    if (status === 401)
      return 'Check that you are signed in as a server administrator before trying again.';
    return status === 403 ? '' : 'Check the settings and try again.';
  }

  async function create(e: SubmitEvent) {
    e.preventDefault();
    const session = recovery();
    if (!createOpen || !session || createBusy || !validName || blocked) return;
    const operation: CreateRequest = {
      name,
      recovery: session,
      controller: new AbortController(),
      unauthorized: false,
    };
    const current = () =>
      !disposed && createOpen && recovery() === session && pendingCreate === operation;
    pendingCreate = operation;
    nameCheck = null;
    createProblem = null;
    try {
      await api.createDataset(operation.name, type, text ? { text: true } : {}, {
        signal: operation.controller.signal,
        onUnauthorized: () => {
          if (!current()) return;
          operation.unauthorized = true;
          void auth.unauthorized();
        },
      });
    } catch (err) {
      if (!current()) return;
      const failure = err instanceof api.ApiError ? err : null;
      const status = failure?.status ?? 0;
      const message = api.errorMessage(err);
      const requestId = failure?.requestId;
      if (!operation.unauthorized && (status < 400 || status === 408 || status >= 500)) {
        session.set(operation.name, { kind: 'unknown', message, requestId });
      } else {
        createProblem = { message, requestId, next: createNextStep(status) };
      }
      pendingCreate = null;
      return;
    }
    if (!current()) return;
    session.set(operation.name, { kind: 'confirmed' });
    pendingCreate = null;
    closeCreate();
    name = '';
    text = false;
    toasts.push('success', `Created dataset ${operation.name}`);
    oncreated?.(operation.name);
  }

  function focusCreateProblem(alert: HTMLElement) {
    const dialog = alert.closest('dialog');
    const active = document.activeElement;
    if (dialog && (active === dialog || !dialog.contains(active))) alert.focus();
  }

  async function remove() {
    if (!deleteTarget) return;
    const target = deleteTarget;
    deleteBusy = true;
    deleteError = null;
    try {
      await api.deleteDataset(target);
      toasts.push('success', `Deleted dataset ${target}`);
      if (app.current === target) app.setDataset(null);
      await app.refreshDatasets();
      deleteTarget = null;
      ondeleted?.(target);
    } catch (err) {
      if (err instanceof api.ApiError && err.code === 'declared-dataset') {
        deleteError = api.DECLARED_TEXT;
        void app.refreshDatasets();
      } else deleteError = api.errorMessage(err);
    } finally {
      deleteBusy = false;
    }
  }
</script>

<Modal bind:open={createOpen} title="New dataset" closeDisabled={createBusy} onclose={closeCreate}>
  <form id="create-ds" onsubmit={create} class="form">
    <label class="field">
      Name
      <!-- svelte-ignore a11y_autofocus (Start in the dataset name field when opening the dialog.) -->
      <input
        class="input mono"
        bind:this={nameInput}
        bind:value={name}
        oninput={() => (nameCheck = null)}
        placeholder="my-dataset"
        autocomplete="off"
        required
        readonly={createBusy}
        autofocus
      />
      <span class="hint" class:bad={name && (!validName || exists)}>
        {#if name && !validName}{datasetNameHint}{:else if exists}A dataset with this name already
          exists.{:else}Served at <span class="mono">/{name || 'name'}/sparql</span>{/if}
      </span>
    </label>
    <fieldset disabled={createBusy}>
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
      <input type="checkbox" bind:checked={text} disabled={createBusy} />
      <span
        ><strong>Enable full-text search</strong><span class="muted"
          >Indexes every string literal. The dataset's Full-text panel narrows the predicates.</span
        ></span
      >
    </label>
    <p
      class="hint"
      role="status"
      class:sr-only={!createBusy && !auth.rechecking && check?.state !== 'found'}
    >
      {#if createBusy}
        Creating dataset…
      {:else if auth.rechecking}
        Checking permissions…
      {:else if check?.state === 'found' || exists}
        The server confirmed this dataset exists.
      {/if}
    </p>
  </form>
  {#snippet actions()}
    {#if showFeedback}
      <div bind:this={feedback} class="create-feedback">
        <!-- svelte-ignore a11y_no_noninteractive_tabindex (The error can scroll on a short viewport.) -->
        <div class="error-box" role="alert" tabindex="0" {@attach focusCreateProblem}>
          {#if createProblem}
            <strong>Could not create dataset.</strong>
            <p>{createProblem.message} {createProblem.next}</p>
            {#if createProblem.requestId}
              <p class="hint">Request <span class="mono">{createProblem.requestId}</span></p>
            {/if}
          {/if}
          {#if unknown}
            <strong>Dataset creation outcome is unknown.</strong>
            <p>{unknown.message} Check the dataset list for this name before trying again.</p>
            {#if unknown.requestId}
              <p class="hint">Request <span class="mono">{unknown.requestId}</span></p>
            {/if}
          {:else if guarded}
            <strong>The server previously confirmed this dataset.</strong>
          {/if}
          {#if check?.state === 'absent'}
            <p>
              No dataset with this name was found.
              {#if unknown}The previous request may still complete.{/if}
            </p>
          {:else if check?.state === 'failed'}
            <p>Could not check the dataset. {check.message}</p>
          {/if}
          {#if permissionsFailed}
            <p>Could not load permissions. {permissionsError}</p>
          {/if}
        </div>
        {#if showCheck || permissionsFailed}
          <div class="recovery-actions">
            {#if permissionsFailed}
              <button
                class="btn"
                bind:this={permissionsButton}
                aria-disabled={auth.rechecking}
                onclick={() => {
                  if (auth.rechecking) return;
                  nameInput?.focus();
                  void auth.unauthorized();
                }}>Retry loading permissions</button
              >
            {:else}
              <button
                class="btn"
                bind:this={checkButton}
                onclick={checkName}
                aria-disabled={callerPending || check?.state === 'checking'}
              >
                {check?.state === 'checking' ? 'Checking…' : 'Check for dataset'}
              </button>
              {#if showAllow}
                <button bind:this={allowButton} class="btn" onclick={allowRetry}>Allow retry</button
                >
              {/if}
            {/if}
          </div>
        {/if}
      </div>
    {/if}
    {#if createBusy}
      <button class="btn" onclick={stopWaiting}>Stop waiting</button>
    {/if}
    <button bind:this={cancelButton} class="btn" onclick={closeCreate} disabled={createBusy}
      >Cancel</button
    >
    <button
      class="btn primary"
      type="submit"
      form="create-ds"
      disabled={!validName || blocked}
      aria-disabled={createBusy || undefined}
    >
      {#if createBusy}<span class="spinner"></span>{/if} Create dataset
    </button>
  {/snippet}
</Modal>

<Modal
  open={deleteTarget != null}
  title="Delete dataset?"
  onclose={() => {
    deleteTarget = null;
    confirmText = '';
    deleteError = null;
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
  {#if deleteError}<div class="error-box" role="alert">{deleteError}</div>{/if}
  {#snippet actions()}
    <button class="btn" onclick={() => (deleteTarget = null)}>Cancel</button>
    <button
      class="btn danger solid"
      onclick={remove}
      disabled={deleteBusy || confirmText !== deleteTarget}
    >
      {#if deleteBusy}<span class="spinner"></span>{/if} Delete {deleteTarget}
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
  .create-feedback {
    flex: 1 0 100%;
    min-width: 0;
  }
  .create-feedback .error-box {
    max-height: min(12rem, 28dvh);
    overflow: auto;
    overflow-wrap: anywhere;
  }
  .recovery-actions {
    display: flex;
    flex-wrap: wrap;
    justify-content: flex-end;
    gap: var(--sp-2);
    margin-top: var(--sp-2);
  }
  .hint.bad {
    color: var(--danger);
  }
  .btn.primary[aria-disabled='true'] {
    background: var(--surface-3);
    color: var(--text-2);
    cursor: not-allowed;
    filter: none;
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
