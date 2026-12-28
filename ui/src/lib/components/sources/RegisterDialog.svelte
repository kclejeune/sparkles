<script lang="ts">
  // Register a resource, by hand or from the metadata that a registry publishes. A metadata
  // preview parses the pasted document on the server and registers nothing.
  import { onDestroy, untrack } from 'svelte';
  import { sourceLeases } from '$lib/source-leases.svelte';
  import { errorMessage } from '$lib/api';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import {
    allows,
    BUILTIN_REGISTRY,
    candidateDefaultKind,
    candidateOptionalMeta,
    emptyVersion,
    findVersion,
    mayCreate,
    registryOptions,
    RESOURCE_ID,
    resourceCreate,
    resourceDraft,
    sourceError,
    versionDraft,
    versionInput,
    versionProblem,
  } from '$lib/sources';
  import * as api from '$lib/sources-api';
  import { LatestRun } from '$lib/supersede';
  import Modal from '$components/Modal.svelte';
  import ResourceFields from './ResourceFields.svelte';
  import VersionFields from './VersionFields.svelte';

  const lease = sourceLeases();
  const runs = new LatestRun();
  onDestroy(() => runs.abortAll());

  let {
    initial = null,
    onclose,
    ondone,
  }: {
    initial?: api.HarvestCandidate | null;
    onclose: () => void;
    ondone: (id: string) => void;
  } = $props();

  const initialSeed = untrack(() => initial);
  const initialMeta = initialSeed ? candidateOptionalMeta(initialSeed) : {};

  let id = $state(initialSeed?.id ?? '');
  let kind = $state<api.Resource['kind']>(
    initialSeed ? candidateDefaultKind(initialSeed) : 'source',
  );
  let draft = $state(
    resourceDraft(
      initialSeed
        ? {
            title: initialSeed.title,
            license: initialMeta.license,
            description: initialMeta.description,
          }
        : undefined,
    ),
  );
  let withVersion = $state(
    initialSeed ? initialSeed.version !== null || initialSeed.distributions.length > 0 : true,
  );
  let version = $state(
    initialSeed
      ? versionDraft({
          version: initialSeed.version,
          distributions: initialSeed.distributions,
        })
      : emptyVersion(),
  );
  let busy = $state(false);
  let error = $state<string | null>(null);

  let harvestSource = $state<'document' | 'registry'>('document');
  let harvestKind = $state<api.HarvestKind>('dcat');
  let document = $state('');
  let configuredRegistries = $state.raw<string[]>([]);
  let registriesLoaded = $state(false);
  const registryChoices = $derived(registryOptions(configuredRegistries));
  let harvestRegistry = $state(BUILTIN_REGISTRY);
  let harvestQuery = $state('');
  let candidates = $state.raw<api.HarvestPreview['candidates'] | null>(null);
  let previewing = $state(false);
  let previewError = $state<string | null>(null);

  const scopes = $derived(sourceCatalog.access?.create ?? []);
  const existing = $derived(initialSeed && id.trim() ? sourceCatalog.find(id.trim()) : undefined);
  const addVersionMode = $derived(existing !== undefined);
  const problem = $derived.by(() => {
    const trimmedId = id.trim();
    if (!trimmedId) return null;
    if (!RESOURCE_ID.test(trimmedId))
      return 'An ID has 1 to 64 letters, digits, dots, hyphens or underscores and starts with a letter or digit.';
    if (addVersionMode && existing) {
      if (!allows(existing, 'add-version'))
        return `Your access does not allow adding a version to ${existing.id}.`;
      if (version.version && findVersion(existing, version.version))
        return `Resource ${existing.id} already has version ${version.version}. Enter a new version identifier.`;
      return null;
    }
    if (!mayCreate(scopes, trimmedId)) return `Your grants let you register ${scopes.join(', ')}.`;
    return null;
  });

  async function ensureRegistries() {
    if (registriesLoaded) return;
    const owns = runs.claim('registries');
    try {
      const res = await api.listCatalogSources(
        { registries: true },
        { signal: runs.signal('registries') },
      );
      if (!owns()) return;
      configuredRegistries = res.registries ?? [];
      registriesLoaded = true;
      const choices = registryOptions(configuredRegistries);
      if (!choices.some((c) => c.name === harvestRegistry)) {
        harvestRegistry = choices[0]?.name ?? BUILTIN_REGISTRY;
      }
    } catch {
      // Fallback to built-in obo-foundry if listing registries fails.
    }
  }

  function cancelPreview() {
    runs.abort('preview');
    previewing = false;
    candidates = null;
    previewError = null;
  }

  async function preview() {
    const access = lease(() => scopes.length > 0);
    if (!access) return;
    const owns = runs.claim('preview');
    const source = harvestSource;
    previewing = true;
    previewError = null;
    candidates = null;
    try {
      const signal = runs.signal('preview');
      const result =
        source === 'registry'
          ? await api.harvestCatalogRegistry(
              {
                registry: harvestRegistry,
                query: harvestQuery.trim() || undefined,
                limit: 50,
                offset: 0,
              },
              access.beforeSend,
              { signal },
            )
          : await api.harvest(harvestKind, document, access.beforeSend, undefined, { signal });
      if (!owns() || !access.stands()) return;
      candidates = result.candidates;
    } catch (e) {
      if (!owns() || !access.stands()) return;
      previewError = sourceError(e, { registry: source === 'registry' });
    } finally {
      if (owns()) previewing = false;
    }
  }

  async function readFile(input: HTMLInputElement) {
    const file = input.files?.[0];
    if (!file) return;
    cancelPreview();
    const owns = runs.claim('preview');
    try {
      const text = await file.text();
      if (!owns()) return;
      document = text;
    } catch (e) {
      if (!owns()) return;
      previewError = errorMessage(e);
    }
  }

  function use(c: api.HarvestPreview['candidates'][number]) {
    id = c.id;
    draft.title = c.title;
    version = versionDraft({ version: c.version, distributions: c.distributions });
    withVersion = c.version !== null || c.distributions.length > 0;
  }

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    const key = id.trim();
    const addingVersion = Boolean(initialSeed && key && sourceCatalog.find(key));
    error =
      problem ??
      (addingVersion || withVersion ? versionProblem(version, sourceCatalog.admin) : null);
    if (error) return;
    if (busy || !key) return;
    const access = lease(() =>
      addingVersion ? sourceCatalog.permits([key], 'add-version') : mayCreate(scopes, key),
    );
    if (!access) return;
    busy = true;
    try {
      if (addingVersion) {
        await api.addVersion(key, versionInput(version), access.beforeSend);
        if (!access.stands()) return;
        await sourceCatalog.changed();
        if (access.stands()) ondone(key);
      } else {
        const made = await api.createResource(
          resourceCreate(key, kind, draft, withVersion ? version : null),
          access.beforeSend,
        );
        if (!access.stands()) return;
        await sourceCatalog.changed();
        if (access.stands()) ondone(made.id);
      }
    } catch (e) {
      if (!access.stands()) return;
      sourceCatalog.noteFailure(e);
      error = sourceError(e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal
  open
  title={addVersionMode && existing ? `Add a version of ${existing.id}` : 'Register a source'}
  width={640}
  {onclose}
  closeDisabled={busy}
>
  {#if !addVersionMode}
    <details>
      <summary>Fill in from registry metadata</summary>
      <div class="stack">
        <div class="row">
          <label class="form-row">
            Source
            <select
              class="select"
              bind:value={harvestSource}
              onchange={() => {
                cancelPreview();
                if (harvestSource === 'registry') void ensureRegistries();
              }}
            >
              <option value="document">Paste or upload document</option>
              <option value="registry">External registry</option>
            </select>
          </label>
        </div>
        {#if harvestSource === 'registry'}
          <div class="two">
            <label class="field"
              >Registry
              <select class="select" bind:value={harvestRegistry} onchange={cancelPreview}>
                {#each registryChoices as opt (opt.name)}
                  <option value={opt.name}>
                    {opt.name}{opt.configured ? '' : ' (built-in)'}
                  </option>
                {/each}
              </select></label
            >
            <label class="field"
              >Search query
              <input
                class="input"
                type="search"
                bind:value={harvestQuery}
                oninput={cancelPreview}
                placeholder="Optional keywords"
              /></label
            >
          </div>
          <div class="row">
            <button
              type="button"
              class="btn sm"
              disabled={!harvestRegistry || previewing}
              onclick={preview}>{previewing ? 'Reading…' : 'Preview registry'}</button
            >
          </div>
        {:else}
          <label class="field"
            >Document format
            <select class="select" bind:value={harvestKind} onchange={cancelPreview}>
              <option value="dcat">DCAT</option>
              <option value="obo-foundry">OBO Foundry registry</option>
              <option value="bioregistry">Bioregistry</option>
              <option value="lov">Linked Open Vocabularies</option>
              <option value="ckan">CKAN</option>
              <option value="databus">Databus</option>
            </select></label
          >
          <label class="field"
            >Document <textarea
              class="textarea mono"
              rows="4"
              bind:value={document}
              oninput={cancelPreview}></textarea></label
          >
          <div class="row">
            <label class="btn sm file-btn"
              >Choose a file<input
                type="file"
                onchange={(e) => void readFile(e.currentTarget)}
              /></label
            >
            <button
              type="button"
              class="btn sm"
              disabled={!document.trim() || previewing}
              onclick={preview}>{previewing ? 'Reading…' : 'Preview metadata'}</button
            >
          </div>
        {/if}
        {#if previewError}<div class="error-box" role="alert">{previewError}</div>{/if}
        {#if candidates}
          <ul aria-label="Sources in the document">
            {#each candidates.slice(0, 50) as c, i (i)}
              <li>
                <span>{c.title} <span class="mono faint">{c.id} {c.version ?? ''}</span></span>
                <button type="button" class="btn sm" aria-label="Use {c.id}" onclick={() => use(c)}
                  >Use</button
                >
              </li>
            {:else}
              <li class="faint">
                {harvestSource === 'registry'
                  ? 'No matching entries found in the registry.'
                  : 'The document names no source.'}
              </li>
            {/each}
          </ul>
          {#if candidates.length > 50}
            <p class="faint">Showing 50 of {candidates.length} sources.</p>
          {/if}
        {/if}
      </div>
    </details>
  {/if}
  <form id="register-source" class="stack" onsubmit={submit}>
    {#if addVersionMode && existing}
      <p class="faint">
        Resource <span class="mono">{existing.id}</span> is already registered. Add a new version with
        verified SHA-256 checksums.
      </p>
      <label class="field"
        >ID <input
          class="input mono"
          bind:value={id}
          required
          readonly={scopes.length === 0}
          aria-invalid={problem ? 'true' : undefined}
          aria-describedby={problem ? 'register-id-problem' : undefined}
        /></label
      >
      {#if problem}<p id="register-id-problem" class="bad">{problem}</p>{/if}
      <VersionFields bind:draft={version} admin={sourceCatalog.admin} />
    {:else}
      <div class="two">
        <label class="field"
          >ID <input
            class="input mono"
            bind:value={id}
            required
            aria-invalid={problem ? 'true' : undefined}
            aria-describedby={problem ? 'register-id-problem' : undefined}
          /></label
        >
        <label class="field"
          >Kind
          <select class="select" bind:value={kind}>
            <option value="source">Source</option>
            <option value="vocabulary">Vocabulary</option>
            <option value="dataset">Dataset</option>
          </select></label
        >
      </div>
      {#if problem}<p id="register-id-problem" class="bad">{problem}</p>{/if}
      <ResourceFields bind:draft />
      <label class="form-row"
        ><input type="checkbox" bind:checked={withVersion} /> Add a first version</label
      >
      {#if withVersion}
        <VersionFields bind:draft={version} admin={sourceCatalog.admin} />
      {:else}
        <p class="faint">
          A check schedule that watches a file or a registry entry can propose the first version.
        </p>
      {/if}
    {/if}
  </form>
  {#if error}<div class="error-box" role="alert">{error}</div>{/if}
  {#snippet actions()}
    <button class="btn" onclick={onclose} disabled={busy}>Cancel</button>
    <button class="btn primary" form="register-source" disabled={busy}>
      {#if busy}<span class="spinner"></span>{/if}
      {addVersionMode ? 'Add version' : 'Register'}
    </button>
  {/snippet}
</Modal>

<style>
  .stack {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--sp-3);
  }
  details > .stack {
    padding-top: var(--sp-3);
  }
  summary {
    cursor: pointer;
    font-weight: 500;
  }
  .two {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 12rem), 1fr));
    gap: var(--sp-3);
  }
  ul {
    display: grid;
    gap: var(--sp-1);
    max-height: 14rem;
    overflow: auto;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  li {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--sp-2);
    overflow-wrap: anywhere;
  }
  p {
    margin: 0;
    font-size: var(--fs-sm);
  }
  .bad {
    color: var(--danger);
  }
</style>
