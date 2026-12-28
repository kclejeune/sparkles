<!-- Load one of the demo presets into a new or an existing dataset, then open its starter
     queries. An existing dataset is read first, and the load names the head that was shown,
     so data that arrived since is never replaced or added to unseen. -->
<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import { goto } from '$app/navigation';
  import { resolve } from '$app/paths';
  import * as api from '$lib/api';
  import { app } from '$lib/app.svelte';
  import { callerSessionKey } from '$lib/auth';
  import { auth } from '$lib/auth.svelte';
  import { datasetNameHint, validDatasetName } from '$lib/dataset-name';
  import { useDatasetCreateRecovery } from '$lib/dataset-create.svelte';
  import {
    demoAccess,
    demoContents,
    demoProblem,
    freeDatasetName,
    loadDemo,
    type DemoContents,
    type DemoOutcome,
    type DemoStep,
    type DemoTarget,
  } from '$lib/demo-load';
  import {
    DEMO_PRESETS,
    demoPageSearch,
    demoPreset,
    type DemoPreset,
    type StarterQuery,
  } from '$lib/demo-presets';
  import { fmtInt } from '$lib/format';
  import { LatestRun } from '$lib/supersede';
  import Modal from './Modal.svelte';

  let {
    open = $bindable(false),
    choice = null,
  }: {
    open?: boolean;
    /** The preset to start on, when the dialog opens for one. */
    choice?: string | null;
  } = $props();

  type Review = { name: string } & (
    | { state: 'loading' }
    | { state: 'failed'; message: string }
    | ({ state: 'ready' } & DemoContents)
  );
  type Failure = Extract<DemoOutcome, { kind: 'failed' | 'stopped' }>;
  type Loaded = Extract<DemoOutcome, { kind: 'loaded' }>;

  const recovery = useDatasetCreateRecovery();
  const runs = new LatestRun();

  let preset = $state.raw<DemoPreset>(DEMO_PRESETS[0]);
  let kind = $state<'new' | 'existing'>('new');
  let typedName = $state<string | null>(null);
  let type = $state<api.DatasetType>('persistent');
  let existing = $state('');
  let mode = $state<'append' | 'replace'>('append');
  let agreed = $state(false);
  let confirmText = $state('');
  let review = $state.raw<Review | null>(null);
  /** Raised to read the existing dataset again. */
  let reads = $state(0);
  /** What the server said about writes; null while it has not answered. */
  let readOnly = $state<boolean | null>(null);
  let serverError = $state<string | null>(null);
  let step = $state<DemoStep | null>(null);
  let problem = $state.raw<{ failure: Failure; dataset: string } | null>(null);
  let done = $state.raw<{ outcome: Loaded; preset: DemoPreset } | null>(null);

  // a dataset the server has confirmed counts before the dataset list shows it
  const names = $derived([
    ...new Set([
      ...app.datasets.map((d) => d.name),
      ...[...(recovery() ?? [])].filter(([, o]) => o.kind === 'confirmed').map(([name]) => name),
    ]),
  ]);
  const access = $derived(
    demoAccess({ who: auth.who, error: auth.error, readOnly, serverError, datasets: names }),
  );
  const busy = $derived(step !== null);
  const newName = $derived(typedName ?? freeDatasetName(preset.id, names));
  const taken = $derived(names.includes(newName));
  // an earlier request for this name, here or in the New dataset dialog, never settled
  const unsettled = $derived(!taken && !busy && !!recovery()?.has(newName));
  const ready = $derived(review?.state === 'ready' && review.name === existing ? review : null);
  // an empty dataset has nothing to replace, so it is only ever added to, without consent
  const replacing = $derived(kind === 'existing' && !!ready?.quads && mode === 'replace');
  const consent = $derived(
    !!ready && (ready.quads === 0 || (replacing ? confirmText === existing : agreed)),
  );
  const canLoad = $derived(
    !access.reason &&
      (kind === 'new'
        ? access.create && validDatasetName(newName) && !taken && !unsettled
        : access.writable.includes(existing) && consent),
  );
  const loadedInfo = $derived(
    done ? app.datasets.find((d) => d.name === done?.outcome.dataset) : undefined,
  );

  function reset() {
    runs.abortAll();
    step = null;
    problem = null;
    done = null;
    review = null;
    typedName = null;
    type = 'persistent';
    mode = 'append';
    reads++;
    clearConsent();
    if (open) void readServer();
  }

  /** Nothing can be loaded until the server has said that it accepts writes. */
  async function readServer() {
    const current = runs.claim('server');
    readOnly = serverError = null;
    try {
      const info = await api.cachedServerInfo();
      if (current()) readOnly = info.readOnly === true;
    } catch (e) {
      if (current()) serverError = api.errorMessage(e);
    }
  }

  function clearConsent() {
    agreed = false;
    confirmText = '';
  }

  $effect(() => {
    if (!open) return;
    untrack(() => {
      reset();
      kind = 'new';
      preset = demoPreset(choice) ?? DEMO_PRESETS[0];
    });
  });

  // Keep the target one the caller may use, as the caller and the dataset list load.
  $effect(() => {
    if (!open || access.reason) return;
    if (kind === 'new' && !access.create) kind = 'existing';
    if (kind === 'existing' && !access.writable.length && access.create) kind = 'new';
    if (!access.writable.includes(existing))
      existing =
        app.current && access.writable.includes(app.current)
          ? app.current
          : (access.writable[0] ?? '');
  });

  // Read what a load would add to or replace. A new choice supersedes the read.
  $effect(() => {
    void reads;
    if (!open || kind !== 'existing' || !existing) return;
    const name = existing;
    untrack(() => {
      if (!busy) void readExisting(name);
    });
  });

  async function readExisting(name: string) {
    const current = runs.claim('review');
    clearConsent();
    // the choice to replace was made for one dataset
    if (review?.name !== name) mode = 'append';
    review = { name, state: 'loading' };
    try {
      const contents = await demoContents(name, runs.signal('review'));
      if (current()) review = { name, state: 'ready', ...contents };
    } catch (e) {
      if (current()) review = { name, state: 'failed', message: api.errorMessage(e) };
    }
  }

  // Another person, or nobody, is signed in now: what this one was doing is over.
  let session = untrack(() => callerSessionKey(auth.who));
  $effect(() => {
    const now = callerSessionKey(auth.who);
    if (now === session) return;
    const replaced = session !== null;
    session = now;
    if (replaced) untrack(reset);
  });

  onDestroy(() => {
    if (step === 'create') rememberCreate(newName, 'The browser stopped waiting for the server.');
    runs.abortAll();
  });

  function rememberCreate(name: string, message: string, requestId?: string) {
    recovery()?.set(name, { kind: 'unknown', message, requestId });
  }

  let stop: AbortController | null = null;

  async function load(e: SubmitEvent) {
    e.preventDefault();
    if (busy || !canLoad) return;
    const target: DemoTarget =
      kind === 'new'
        ? { kind, name: newName, type }
        : {
            kind,
            name: existing,
            mode: replacing ? 'replace' : 'append',
            revision: ready!.revision,
          };
    const chosen = preset;
    // `current` turns false when the dialog is reset or unmounted, `stop` ends the wait here
    const current = runs.claim('load');
    const controller = (stop = new AbortController());
    const signal = AbortSignal.any([controller.signal, runs.signal('load')!]);
    problem = null;
    step = target.kind === 'new' ? 'create' : 'write';
    // the name field must keep its name when the dataset is created
    if (target.kind === 'new') typedName = target.name;
    const outcome = await loadDemo(chosen, target, signal, (s) => {
      if (current()) step = s;
    });
    if (!current()) return;
    if (outcome.kind === 'loaded') {
      if (outcome.created) recovery()?.set(target.name, { kind: 'confirmed' });
      delete app.vocab[target.name];
      step = null;
      done = { outcome, preset: chosen };
      void app.loadPrefixes(target.name, true);
      // nothing here waits for the list, which may be slow or never arrive
      void refreshAfter(target.name, outcome.created, current);
      return;
    }
    if (outcome.created) recovery()?.set(target.name, { kind: 'confirmed' });
    else if (outcome.step === 'create' && outcome.unknown)
      rememberCreate(target.name, outcome.message, outcome.requestId);
    // the other requests already told the page about a refused session
    if (outcome.step === 'write' && outcome.status === 401) void auth.unauthorized();
    problem = { failure: outcome, dataset: target.name };
    // what was read before the load may be out of date, also when the load was only stopped
    if (outcome.created) {
      kind = 'existing';
      existing = target.name;
      typedName = null;
    }
    step = null;
    reads++;
    void refreshAfter(target.name, outcome.created, current);
  }

  /** Learn the datasets after a load. One that it created may be gone again. */
  async function refreshAfter(name: string, created: boolean, current: () => boolean) {
    const session = recovery();
    const entry = session?.get(name);
    await app.refreshDatasets();
    if (!created || app.datasetsError || app.datasets.some((d) => d.name === name)) return;
    // a later request for the name has recorded its own outcome, which this list may predate
    if (session?.get(name) !== entry) return;
    // do not move on to whichever dataset comes first
    if (current() && kind === 'existing' && existing === name) kind = 'new';
    session?.delete(name);
  }

  function choose(p: DemoPreset) {
    preset = p;
    problem = null;
    clearConsent();
  }

  // says nothing about a dataset that the list does not show yet
  const missingText = (q: StarterQuery) => !!q.needsText && !!loadedInfo && !loadedInfo.text;

  function openQuery(q: StarterQuery) {
    if (!done) return;
    showDataset();
    app.pendingQuery = { query: q.query, title: q.title };
    void goto(resolve('/query'));
  }

  /** Work on the head of the loaded dataset's main branch from here on. */
  function showDataset() {
    if (!done) return;
    app.setDataset(done.outcome.dataset);
    app.queryAt = app.queryBranch = '';
  }

  const STEPS: Record<DemoStep, string> = {
    create: 'Creating the dataset…',
    check: 'Reading the new dataset…',
    write: 'Loading the data…',
  };
</script>

<Modal bind:open title="Load a demo dataset" width={640} closeDisabled={busy}>
  {#if done}
    {@const { outcome, preset: loaded } = done}
    <div class="stack">
      <p role="status" tabindex="-1" class="result" {@attach (el) => el.focus()}>
        <strong>{loaded.title}</strong>
        {#if !outcome.changed}
          was already loaded. Nothing changed in
        {:else if outcome.replaced}
          is loaded. Commit {outcome.commit} replaced everything in
        {:else}
          is loaded. Commit {outcome.commit} added {fmtInt(outcome.inserted)} quads to
        {/if}
        <a href={resolve('/datasets/[name]', { name: outcome.dataset })}>{outcome.dataset}</a>.
      </p>
      <section aria-labelledby="demo-queries">
        <h3 id="demo-queries">Starter queries</h3>
        <ul class="queries">
          {#each loaded.queries as q (q.title)}
            <li>
              <div>
                <strong>{q.title}</strong>
                <span class="hint">{q.summary}</span>
                {#if missingText(q)}
                  <span class="hint"
                    >This query needs full-text search, which {outcome.dataset} does not have. Its page
                    has a Full-text panel to enable it.</span
                  >
                {/if}
              </div>
              <button
                class="btn sm"
                aria-label="Open starter query: {q.title}"
                onclick={() => openQuery(q)}>Open starter query</button
              >
            </li>
          {/each}
        </ul>
      </section>
      <section aria-labelledby="demo-tour">
        <h3 id="demo-tour">Try this</h3>
        <ol class="tour">
          {#each loaded.tour as t (t)}<li>{t}</li>{/each}
        </ol>
      </section>
    </div>
  {:else}
    <form id="load-demo" class="stack" onsubmit={load}>
      {#if access.reason}
        <div class="notice" role="note">
          <p>{access.reason}</p>
          {#if access.retry}
            <button type="button" class="btn sm" onclick={readServer}>Try again</button>
          {/if}
        </div>
      {/if}
      <fieldset disabled={busy}>
        <legend>Demo</legend>
        {#each DEMO_PRESETS as p (p.id)}
          <label class="preset" class:chosen={p === preset}>
            <!-- svelte-ignore a11y_autofocus (Start on the chosen demo when opening the dialog.) -->
            <input
              autofocus={p === preset}
              type="radio"
              name="demo-preset"
              value={p.id}
              checked={p === preset}
              onchange={() => choose(p)}
            />
            <span><strong>{p.title}</strong><span class="hint">{p.summary}</span></span>
          </label>
        {/each}
      </fieldset>
      {#if !access.reason}
        <fieldset disabled={busy}>
          <legend>Load into</legend>
          <div class="segmented" role="radiogroup" aria-label="Load into">
            <label
              ><input
                type="radio"
                name="demo-destination"
                bind:group={kind}
                value="new"
                disabled={!access.create}
              />A new dataset</label
            >
            <label
              ><input
                type="radio"
                name="demo-destination"
                bind:group={kind}
                value="existing"
                disabled={!access.writable.length}
              />An existing dataset</label
            >
          </div>
          {#if !access.create}
            <span class="hint">Only a server administrator can create a dataset.</span>
          {/if}
        </fieldset>
        {#if kind === 'new'}
          <label class="field">
            Name
            <input
              class="input mono"
              value={newName}
              oninput={(e) => (typedName = e.currentTarget.value)}
              autocomplete="off"
              readonly={busy}
            />
            <span class="hint" class:bad={!busy && (!validDatasetName(newName) || taken)}>
              {#if busy}&nbsp;{:else if !validDatasetName(newName)}{datasetNameHint}{:else if taken}A
                dataset with this name already exists. Choose another name, or load into the
                existing dataset.{:else if unsettled}An earlier request to create this dataset may
                still complete. Choose another name, or check this one under New dataset.{:else}{fmtInt(
                  preset.quads,
                )} quads in one commit.{/if}
            </span>
          </label>
          <fieldset disabled={busy}>
            <legend>Storage</legend>
            <div class="segmented" role="radiogroup" aria-label="Storage">
              <label
                ><input
                  type="radio"
                  name="demo-storage"
                  bind:group={type}
                  value="persistent"
                />Persistent</label
              >
              <label
                ><input
                  type="radio"
                  name="demo-storage"
                  bind:group={type}
                  value="mem"
                />In-memory</label
              >
            </div>
          </fieldset>
        {:else}
          <label class="field">
            Dataset
            <select class="input" bind:value={existing} disabled={busy}>
              {#each access.writable as name (name)}<option value={name}>{name}</option>{/each}
            </select>
            <span class="hint" role="status">
              {#if review?.state === 'loading'}Reading {review.name}…{:else if ready}{ready.name} holds
                {fmtInt(ready.quads)} quads at commit {ready.revision.head}.{/if}
            </span>
          </label>
          {#if review?.state === 'failed'}
            <div class="error-box" role="alert">
              <p>Could not read {review.name}. {review.message}</p>
              <button type="button" class="btn sm" onclick={() => reads++}>Read it again</button>
            </div>
          {:else if ready && ready.quads > 0}
            <fieldset disabled={busy}>
              <legend>Data already in {existing}</legend>
              <div class="segmented" role="radiogroup" aria-label="Data already there">
                <label
                  ><input
                    type="radio"
                    name="demo-existing-data"
                    bind:group={mode}
                    value="append"
                    onchange={clearConsent}
                  />Keep it and add</label
                >
                <label
                  ><input
                    type="radio"
                    name="demo-existing-data"
                    bind:group={mode}
                    value="replace"
                    onchange={clearConsent}
                  />Replace all of it</label
                >
              </div>
            </fieldset>
            {#if mode === 'append'}
              <label class="check">
                <input type="checkbox" bind:checked={agreed} disabled={busy} />
                <span
                  >Add {fmtInt(preset.quads)} demo quads to the {fmtInt(ready.quads)} in {existing}.
                  {#if preset.blankNodes}<span class="hint"
                      >Loading this demo twice repeats its unnamed nodes.</span
                    >{/if}</span
                >
              </label>
            {:else}
              <label class="field">
                <span
                  >This removes all {fmtInt(ready.quads)} quads of
                  <strong class="mono">{existing}</strong>, in every graph. Type its name to
                  confirm.</span
                >
                <input
                  class="input mono"
                  aria-label="Type {existing} to confirm"
                  bind:value={confirmText}
                  placeholder={existing}
                  autocomplete="off"
                  readonly={busy}
                />
              </label>
            {/if}
          {/if}
        {/if}
      {/if}
      <p class="hint" role="status">{step ? STEPS[step] : ''}</p>
    </form>
  {/if}
  {#snippet actions()}
    {#if done}
      {@const { outcome, preset: loaded } = done}
      <button class="btn" onclick={reset}>Load another</button>
      <a
        class="btn primary"
        href={resolve(loaded.next.path) + demoPageSearch(loaded.next, outcome.dataset)}
        onclick={showDataset}>{loaded.next.label}</a
      >
    {:else}
      {#if problem}
        {@const words = demoProblem(problem.failure, problem.dataset)}
        <div class="error-box problem" role="alert" tabindex="-1" {@attach (el) => el.focus()}>
          <strong>{words.title}</strong>
          <p>{problem.failure.message} {words.next}</p>
          {#if problem.failure.requestId}
            <p class="hint">Request <span class="mono">{problem.failure.requestId}</span></p>
          {/if}
        </div>
      {/if}
      {#if busy}
        <button class="btn" onclick={() => stop?.abort()}>Stop waiting</button>
      {/if}
      <button class="btn" onclick={() => (open = false)} disabled={busy}>Cancel</button>
      {#if replacing}
        <button
          class="btn danger solid"
          type="submit"
          form="load-demo"
          disabled={!busy && !canLoad}
          aria-disabled={busy || undefined}
        >
          {#if busy}<span class="spinner"></span>{/if}
          Replace with demo data
        </button>
      {:else}
        <button
          class="btn primary"
          type="submit"
          form="load-demo"
          disabled={!busy && !canLoad}
          aria-disabled={busy || undefined}
        >
          {#if busy}<span class="spinner"></span>{/if}
          Load demo data
        </button>
      {/if}
    {/if}
  {/snippet}
</Modal>

<style>
  .stack {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 14px;
  }
  .stack p,
  .stack h3 {
    margin: 0;
  }
  h3 {
    font-size: var(--fs);
  }
  .result:focus {
    outline: none;
  }
  .hint {
    font-weight: 400;
    font-size: var(--fs-sm);
    color: var(--text-3);
  }
  .hint.bad {
    color: var(--danger);
  }
  .notice {
    display: grid;
    justify-items: start;
    gap: var(--sp-2);
    padding: var(--sp-2) var(--sp-3);
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface-2);
    color: var(--text-2);
  }
  fieldset {
    border: 0;
    padding: 0;
    margin: 0;
    display: grid;
    justify-items: start;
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
  .preset,
  .check {
    display: flex;
    gap: var(--sp-2);
    align-items: flex-start;
    cursor: pointer;
  }
  .preset {
    width: 100%;
    padding: var(--sp-2) var(--sp-3);
    border: 1px solid var(--border);
    border-radius: var(--r);
  }
  .preset.chosen {
    border-color: color-mix(in srgb, var(--iri) 45%, var(--border));
    background: color-mix(in srgb, var(--iri) 6%, var(--surface));
  }
  .preset > span,
  .check > span,
  .queries li > div {
    display: grid;
    gap: 2px;
    min-width: 0;
  }
  .preset input,
  .check input {
    margin-top: 3px;
    accent-color: var(--iri);
  }
  .queries {
    list-style: none;
    margin: var(--sp-1) 0 0;
    padding: 0;
  }
  .queries li {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sp-3);
    padding: var(--sp-2) 0;
    border-top: 1px solid var(--border);
  }
  .queries .btn {
    flex: none;
  }
  .tour {
    margin: var(--sp-1) 0 0;
    padding-left: 1.4em;
    display: grid;
    gap: var(--sp-1);
  }
  .problem {
    flex: 1 0 100%;
    max-height: min(12rem, 28dvh);
    overflow: auto;
    overflow-wrap: anywhere;
  }
  .btn.primary[aria-disabled='true'] {
    background: var(--surface-3);
    color: var(--text-2);
    cursor: not-allowed;
    filter: none;
  }
  a.btn {
    text-decoration: none;
  }
</style>
