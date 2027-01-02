<script lang="ts">
  // The server page's Models section (C19 §11.4), for server administrators: the
  // providers with their status, a form to add one, the model configuration as a layered
  // settings kind with the same sources, locks and resets as a dataset's settings, and the
  // API keys. Keys are write-only. A key typed in Replace is read from the form when it is
  // sent and never kept in the component's state. The Add form starts from a preset or from
  // nothing. Turning a provider's certificate checks off needs an acknowledgement before
  // the change is sent (C19 §11.6). Model fields offer the server's bundled catalog (C38)
  // beside the models the configuration names, and follow the form's unsaved changes. The
  // section is read-only until the server's policy says that it accepts configuration
  // writes.
  import { onMount } from 'svelte';
  import * as api from '$lib/api';
  import { toasts } from '$lib/app.svelte';
  import {
    catalogModel,
    matchEndpoint,
    modelChoices,
    permits,
    type ModelChoice,
  } from '$lib/api/models';
  import { fmtTime } from '$lib/format';
  import {
    MODELS_URL,
    PROVIDER_KINDS,
    PROVIDER_PRESETS,
    deleteSecret,
    enablesInsecure,
    httpsProviders,
    groupProvider,
    listSecrets,
    modelFields,
    modelSuggestions,
    modelsStatus,
    newProviderPatch,
    presetForm,
    providerKinds,
    providerNames,
    putSecret,
    removedProviders,
    roleErrors,
    secretState,
    type ModelsStatus,
    type SecretInfo,
  } from '$lib/models-settings';
  import { fieldWrite } from '$lib/registries-settings';
  import {
    fieldInfo,
    getAt,
    parsePath,
    patchKind,
    readKind,
    resetKind,
    type FieldDef,
    type FormValues,
    type JsonObject,
    type SettingsKind,
  } from '$lib/settings';
  import { buildSecretFields, entryLocked, runKindWrite } from '$lib/server-settings';
  import ConfirmDangerModal from './ConfirmDangerModal.svelte';
  import Icon from './Icon.svelte';
  import Modal from './Modal.svelte';
  import RemovedSettingsEntries from './RemovedSettingsEntries.svelte';
  import SettingRow from './SettingRow.svelte';
  import SettingsAddForm from './SettingsAddForm.svelte';
  import SettingsModelFacts from './SettingsModelFacts.svelte';
  import SettingsModelPicker from './SettingsModelPicker.svelte';
  import SettingsKindPanel, { type FieldExtras } from './SettingsKindPanel.svelte';

  let status = $state<ModelsStatus | null>(null);
  let statusError = $state<string | null>(null);
  let secrets = $state<SecretInfo[] | null>(null);
  /** How the server keeps stored keys: `sealed` or `plaintext`. */
  let storage = $state<string | null>(null);
  /** Where the sealing key comes from: `configured` or `generated`. */
  let keySource = $state<string | null>(null);
  let secretsError = $state<string | null>(null);
  /** The `models` kind as the panel last showed it. */
  let kind = $state<SettingsKind | null>(null);
  let kindError = $state<string | null>(null);
  let busy = $state(false);
  /** The server said that it accepts changes of the configuration; it has the last word. */
  let writable = $state(false);
  /** Whether the server's policy was read, which decides what a read-only section says. */
  let policy = $state<'loading' | 'read' | 'failed'>('loading');

  let addOpen = $state(false);
  /** The preset the Add form started from, or '' for Custom. */
  let addPreset = $state('');
  let addName = $state('');
  let addKind = $state<string>('openai');
  let addEndpoint = $state('');
  let addSecret = $state('');
  let addModel = $state('');
  let addError = $state<string | null>(null);

  /** The providers a pending write turns certificate checks off for, and its answer. */
  let insecureAsk = $state<{ names: string[]; resolve: (ok: boolean) => void } | null>(null);
  let insecureAck = $state(false);

  let removeProvider = $state<string | null>(null);
  /** The secret whose Replace form is open. */
  let replacing = $state<string | null>(null);
  let removeSecret = $state<SecretInfo | null>(null);

  const fields = $derived(modelFields(kind));
  // the panel starts again when the providers or their protocols change, since its
  // form has a group of fields for each
  const fieldsKey = $derived(
    JSON.stringify([providerKinds(kind), httpsProviders(kind), kind?.effective.enabled]),
  );
  /** The switch of every feature that calls a model. */
  const aiOn = $derived(kind?.effective.enabled !== false);
  const aiInfo = $derived(kind && fieldInfo(kind, 'enabled'));
  const removed = $derived(removedProviders(kind));

  /** The checks of the role lists against the providers and their allowed models. */
  const checkRoles = (form: FormValues, effective: JsonObject) => roleErrors(effective, form);

  const catalog = $derived(status?.catalog);
  /**
   * The catalog provider of a configured provider: the one the server matched, or the match
   * of the protocol and endpoint in the form once they differ from those the server read.
   */
  function catalogOf(name: string, effective: JsonObject): string | undefined {
    const p = getAt(effective, ['providers', name]) as JsonObject | undefined;
    const saved = status?.providers.find((x) => x.name === name);
    if (saved && saved.kind === p?.kind && saved.endpoint === p?.endpoint)
      return saved.catalogProvider;
    return matchEndpoint(catalog, String(p?.kind ?? ''), String(p?.endpoint ?? ''));
  }
  /**
   * The models to suggest for a provider: those its options and the role entries in the form
   * name, then those of the saved configuration. The form's entries of `role`, the role list
   * that asks, are left out, since a model being typed there would suggest itself.
   */
  function suggestionsOf(name: string, effective: JsonObject, role?: string): string[] {
    const roles = { ...(effective.roles as JsonObject | undefined) };
    if (role !== undefined) delete roles[role];
    const form = kind && { ...kind, effective: { providers: effective.providers, roles } };
    return [
      ...new Set([...modelSuggestions(form, null, name), ...modelSuggestions(kind, status, name)]),
    ];
  }
  /** The models the field of a provider offers, or undefined without a catalog match. */
  function choicesOf(
    name: string,
    effective: JsonObject,
    allowed?: unknown,
    role?: string,
  ): ModelChoice[] | undefined {
    const c = catalogOf(name, effective);
    if (!catalog || !c) return undefined;
    return modelChoices(catalog, c, suggestionsOf(name, effective, role), allowed);
  }
  const addChoices = $derived(
    modelChoices(catalog, matchEndpoint(catalog, addKind, addEndpoint), []),
  );

  /**
   * Suggestions, inherited values and declared names for the structured fields, from the
   * configuration the form gives. A role offers only models its provider's allowed models
   * permit.
   */
  function extras(d: FieldDef, effective: JsonObject): FieldExtras {
    const p = parsePath(d.path);
    if (p[0] === 'roles') {
      const allowedOf = (name: string) => getAt(effective, ['providers', name, 'allowedModels']);
      return {
        suggest: ({ provider: name }) =>
          typeof name === 'string'
            ? suggestionsOf(name, effective, p[1]).filter((m) => permits(allowedOf(name), m))
            : [],
        entryChoices: ({ provider: name }) =>
          typeof name === 'string' ? choicesOf(name, effective, allowedOf(name), p[1]) : undefined,
      };
    }
    if (p[0] !== 'providers' || p.length < 3) return {};
    const name = p[1];
    const suggestions = suggestionsOf(name, effective);
    const choices = choicesOf(name, effective);
    if (d.type !== 'map') return { suggestions, choices };
    const provider = getAt(effective, ['providers', name]);
    const inherited: Record<string, unknown> = {};
    for (const f of d.entry ?? []) {
      const v = getAt(provider, parsePath(f.path));
      if (v !== undefined) inherited[f.path] = v;
    }
    const declared = Object.keys(
      (getAt(kind?.declared, ['providers', name, 'models']) as JsonObject | undefined) ?? {},
    );
    return { suggestions, choices, inherited, declared };
  }

  /** The keys the API key fields name, masked, and a way to store one. */
  const secretFields = $derived(
    buildSecretFields(secrets, { noun: 'key', put: putSecret, afterStore: loadStatus }),
  );

  async function loadStatus() {
    const [m, s] = await Promise.allSettled([modelsStatus(), listSecrets()]);
    if (m.status === 'fulfilled') {
      status = m.value;
      statusError = null;
    } else statusError = api.errorMessage(m.reason);
    if (s.status === 'fulfilled') {
      secrets = s.value.secrets;
      storage = s.value.storage ?? null;
      keySource = s.value.keySource ?? null;
      secretsError = null;
    } else secretsError = api.errorMessage(s.reason);
  }

  /** The latest read of the policy; the answer of an earlier one is dropped. */
  let policyRead = 0;
  /**
   * Read whether `--lock-config`, a configuration file or read-only mode refuses changes. The
   * section is read-only until the answer is there, and stays so when it does not say or
   * there is none. With `fresh` the server is asked again, whatever answer is cached.
   */
  async function loadPolicy(fresh = false) {
    const read = ++policyRead;
    writable = false;
    policy = 'loading';
    try {
      const { capabilities } = await (fresh ? api.cachedServerInfo(0) : api.cachedServerInfo());
      if (read !== policyRead) return;
      writable = capabilities?.config?.serverSettings.models?.methods.PATCH?.writable === true;
      policy = 'read';
    } catch {
      if (read !== policyRead) return;
      policy = 'failed';
    }
  }

  async function loadKind() {
    try {
      kind = await readKind(MODELS_URL);
      kindError = null;
    } catch (e) {
      kindError = api.errorMessage(e);
    }
  }

  onMount(() => {
    void loadKind();
    void loadStatus();
    void loadPolicy();
  });

  /** After a change of the kind: the providers' status and the keys follow it. */
  function onKind(k: SettingsKind) {
    const changed = kind?.etag !== k.etag;
    kind = k;
    if (changed) void loadStatus();
  }

  /**
   * A write outside the panel, with the ETag the panel last read. A 412 reloads the
   * kind, and any other refusal is shown with the server's message.
   */
  async function write(what: string, failed: string, fn: (etag?: string) => Promise<SettingsKind>) {
    busy = true;
    try {
      return await runKindWrite({
        etag: kind?.etag,
        what,
        failed,
        staleTitle: 'The model configuration changed elsewhere',
        mutate: fn,
        onSaved: (next) => {
          kind = next;
          void loadStatus();
        },
        onStale: loadKind,
      });
    } finally {
      busy = false;
    }
  }

  async function toggleAi(box: HTMLInputElement) {
    if (!kind) return;
    const on = box.checked;
    const change = fieldWrite(kind, 'enabled', on, true);
    await write(
      on ? 'AI features are on' : 'AI features are off',
      'Could not change the AI features',
      (etag) =>
        'reset' in change
          ? resetKind(MODELS_URL, change.reset, etag)
          : patchKind(MODELS_URL, change.patch, etag),
    );
    // a refused change leaves the box as the server has it
    box.checked = aiOn;
  }

  /** Fill the Add form from a preset, or empty it for Custom. */
  function pickPreset(name: string) {
    addPreset = name;
    const f = presetForm(name);
    // a name typed already stays, unless it is another preset's
    if (!addName.trim() || PROVIDER_PRESETS.some((p) => p.name === addName.trim()))
      addName = f.name;
    addKind = f.kind;
    addEndpoint = f.endpoint;
    addSecret = f.secret;
    addModel = f.model;
    addError = null;
  }

  /**
   * Before a write of the panel: a patch that turns certificate checks off for a provider
   * is sent only after the acknowledgement in the dialog.
   */
  function confirmWrite(patch: JsonObject, effective: JsonObject): Promise<boolean> {
    const names = enablesInsecure(patch, effective);
    if (!names.length) return Promise.resolve(true);
    insecureAck = false;
    return new Promise((resolve) => (insecureAsk = { names, resolve }));
  }

  function answerInsecure(ok: boolean) {
    insecureAsk?.resolve(ok && insecureAck);
    insecureAsk = null;
    insecureAck = false;
  }

  async function addProvider(e: SubmitEvent) {
    e.preventDefault();
    const r = newProviderPatch(providerNames(kind), {
      name: addName,
      kind: addKind,
      endpoint: addEndpoint,
      secret: addSecret,
      model: addModel,
      preset: addPreset,
    });
    if ('error' in r) {
      addError = r.error;
      return;
    }
    addError = null;
    const name = addName.trim();
    if (
      await write(`Added provider ${name}`, `Could not add provider ${name}`, (etag) =>
        patchKind(MODELS_URL, r.patch, etag),
      )
    ) {
      addOpen = false;
      addName = addEndpoint = addSecret = addModel = addPreset = '';
    }
  }

  async function confirmRemoveProvider() {
    const name = removeProvider;
    if (!name) return;
    const ok = await write(
      `Removed provider ${name}`,
      `Could not remove provider ${name}`,
      (etag) => patchKind(MODELS_URL, { providers: { [name]: null } }, etag),
    );
    if (ok) removeProvider = null;
  }

  function restoreProvider(path: string, name: string) {
    void write(
      `Provider ${name} uses the server config again`,
      `Could not restore provider ${name}`,
      (etag) => resetKind(MODELS_URL, path, etag),
    );
  }

  /** Whether the operator locked the provider or a field of it, which keeps it. */
  const providerLocked = (name: string) => entryLocked(kind, 'providers', name);

  /** Send the key typed in a Replace form, then clear the form. */
  async function replaceKey(e: SubmitEvent, name: string) {
    e.preventDefault();
    const form = e.currentTarget as HTMLFormElement;
    const input = form.elements.namedItem('value') as HTMLInputElement | null;
    if (!input?.value.trim()) return;
    busy = true;
    try {
      await putSecret(name, input.value);
      toasts.push('success', `Saved a new key for ${name}`);
      replacing = null;
      await loadStatus();
    } catch (err) {
      toasts.error(`Could not save the key for ${name}`, err);
    } finally {
      input.value = '';
      form.reset();
      busy = false;
    }
  }

  async function confirmRemoveSecret() {
    const s = removeSecret;
    if (!s) return;
    busy = true;
    try {
      await deleteSecret(s.name);
      toasts.push(
        'success',
        s.declared
          ? `${s.name} uses the server config's key again`
          : `Removed the stored key for ${s.name}`,
      );
      removeSecret = null;
      await loadStatus();
    } catch (e) {
      toasts.error(`Could not remove the key for ${s.name}`, e);
    } finally {
      busy = false;
    }
  }

  /** Who names a secret: providers, then notification channels. */
  const usedBy = (s: SecretInfo) => {
    const users = [...s.providers, ...(s.channels ?? []).map((c) => `channel ${c}`)];
    return users.length ? `Used by ${users.join(', ')}.` : 'Not used by any provider.';
  };

  const keyOf = (p: { apiKey?: { secret: string; source: string } }) =>
    p.apiKey ? `${p.apiKey.secret} (${p.apiKey.source})` : 'none';
</script>

<section class="models" aria-label="Models" data-testid="models-section">
  <div class="panel">
    <div class="panel-head">
      <h2>Models</h2>
      {#if status}
        {#if kind && !aiOn}<span class="badge warn">AI off</span>{/if}
        <span class="badge {status.configured ? 'ok' : ''}"
          >{status.configured
            ? `${status.providers.length} provider${status.providers.length === 1 ? '' : 's'}`
            : 'not configured'}</span
        >
      {/if}
      <span class="spacer"></span>
      <button
        class="btn sm"
        disabled={busy || !kind || !writable}
        onclick={() => (addOpen = !addOpen)}><Icon name="plus" size={13} /> Add provider</button
      >
      <button
        class="btn ghost icon sm"
        aria-label="Reload models"
        onclick={() => {
          void loadKind();
          void loadStatus();
          void loadPolicy(true);
        }}><Icon name="refresh" size={13} /></button
      >
    </div>
    <div class="panel-body">
      <p class="faint intro">
        Changes apply to the next request and override the server's model configuration until reset.
      </p>
      {#if policy !== 'loading' && !writable}
        <p class="faint intro" data-testid="models-read-only">
          <Icon name="lock" size={12} />
          {#if policy === 'failed'}
            Could not read whether this server accepts changes to the model configuration, so it is
            shown read-only. Reload models to try again.
          {:else}
            This server does not accept changes to the model configuration, so it is shown
            read-only.
          {/if}
        </p>
      {/if}
      {#if aiInfo}
        <SettingRow
          id="ai-features"
          label="AI features"
          help="Turned off, the server calls no model provider and keeps this configuration. Embedding models that run in the server process keep working. To use only local models, leave it on and allow just the loopback network for outbound requests."
          info={aiInfo}
          canEdit={writable}
          {busy}
          onreset={() =>
            void write(
              'The AI features follow the server configuration again',
              'Could not reset the AI features',
              (etag) => resetKind(MODELS_URL, 'enabled', etag),
            )}
        >
          <input
            id="ai-features"
            type="checkbox"
            checked={aiOn}
            disabled={!writable || busy || aiInfo.locked}
            onchange={(e) => void toggleAi(e.currentTarget)}
          />
        </SettingRow>
      {/if}
      {#if catalog}
        <p class="faint intro" data-testid="models-catalog">
          Model fields suggest entries of the catalog {catalog.source}, revision {catalog.snapshotRevision},
          read on {catalog.retrievedAt.slice(0, 10)}. Any other model ID can be typed. The catalog
          is part of the server and is not fetched.
        </p>
      {/if}
      {#if addOpen && writable}
        <SettingsAddForm
          label="Add a provider"
          {busy}
          error={addError}
          note="Presets fill in well-known providers. For an OpenAI-compatible gateway, choose Custom with the openai protocol."
          onsubmit={addProvider}
          oncancel={() => (addOpen = false)}
        >
          <label class="field"
            >Preset
            <select
              class="select"
              value={addPreset}
              onchange={(e) => pickPreset(e.currentTarget.value)}
            >
              <option value="">Custom</option>
              {#each PROVIDER_PRESETS as p (p.name)}<option value={p.name}>{p.label}</option>{/each}
            </select>
          </label>
          <label class="field"
            >Name <input class="input mono" bind:value={addName} placeholder="gateway" /></label
          >
          <label class="field"
            >Protocol
            <select class="select" bind:value={addKind}>
              {#each PROVIDER_KINDS as k (k)}<option value={k}>{k}</option>{/each}
            </select>
          </label>
          <label class="field grow"
            >Endpoint <input
              class="input mono"
              bind:value={addEndpoint}
              placeholder="https://llm.example/v1"
            /></label
          >
          <label class="field"
            >Key (secret name) <input
              class="input mono"
              bind:value={addSecret}
              placeholder="optional"
            /></label
          >
          <div class="field">
            <label for="add-provider-model">Model</label>
            <SettingsModelPicker
              id="add-provider-model"
              value={addModel}
              choices={addChoices}
              placeholder="optional"
              onchange={(v) => (addModel = v)}
            />
          </div>
        </SettingsAddForm>
      {/if}
      {#if statusError}
        <div class="error-box">
          <strong>Could not load provider status.</strong>
          {statusError}
        </div>
      {:else if !status}
        <p class="faint"><span class="spinner"></span> Loading…</p>
      {:else if status.providers.length === 0}
        <p class="faint">
          No providers configured. Add one, or start the server with a model configuration
          (--model-config).
        </p>
      {:else}
        <div class="scroll-x">
          <table class="data" aria-label="Model providers">
            <thead>
              <tr><th>Provider</th><th>Protocol</th><th>Endpoint</th><th>Key</th><th>Models</th></tr
              >
            </thead>
            <tbody>
              {#each status.providers as p (p.name)}
                <tr data-provider={p.name}>
                  <td class="mono">{p.name}</td>
                  <td class="muted">{p.kind}</td>
                  <td class="mono small">
                    {p.endpoint}
                    {#if p.unverified}
                      <span
                        class="badge danger"
                        title="Certificate verification is off for this provider (tls.insecureSkipVerify). Anyone on the network path can read its API key and prompts."
                        ><Icon name="alert" size={11} /> unverified</span
                      >
                    {:else if p.tls?.caCert?.status === 'unreadable'}
                      <span class="badge danger" title={p.tls.caCert.message}>CA unreadable</span>
                    {:else if p.tls?.verification === 'custom-ca'}
                      <span class="badge" title="The certificate is also checked against tls.caCert"
                        >custom CA</span
                      >
                    {/if}
                  </td>
                  <td>
                    <span
                      class="badge {p.status === 'ok' ? 'ok' : 'danger'}"
                      title={p.status === 'ok'
                        ? 'The API key is available'
                        : 'The API key is missing or cannot be read'}
                      >{p.status === 'ok' ? 'ok' : 'key missing'}</span
                    >
                    <span class="faint small">{keyOf(p)}</span>
                  </td>
                  <td class="small">
                    {#each p.models as m, i (m.name)}{i ? ', ' : ''}<span
                        class="mono"
                        class:bad={m.status?.state === 'failing'}
                        title={m.status?.message ?? m.status?.state}>{m.name}</span
                      >{#if catalogModel(catalog, p.catalogProvider, m.name)?.status === 'deprecated'}
                        <span class="badge warn" title="The catalog lists this model as deprecated"
                          >deprecated</span
                        >{/if}{:else}<span class="faint">—</span>{/each}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
      <RemovedSettingsEntries
        items={removed}
        entityLabel="Provider"
        entityNoun="provider"
        sourceLabel="the server config"
        busy={busy || !writable}
        onrestore={restoreProvider}
      />
    </div>
  </div>

  {#if kindError}
    <div class="error-box">
      <strong>Could not load the model configuration.</strong>
      {kindError}
    </div>
  {:else if kind}
    {#key fieldsKey}
      <SettingsKindPanel
        title="Model configuration"
        text="Providers, per-model options, role lists and routing."
        url={MODELS_URL}
        {fields}
        canEdit={writable}
        declaredName="the server's model configuration"
        forbiddenText="Changing the model configuration requires the server-admin permission on a server that is not read-only."
        onchange={onKind}
        {confirmWrite}
        check={checkRoles}
        {extras}
        secrets={secretFields}
      >
        {#snippet groupExtra(group: string)}
          {@const name = groupProvider(group)}
          {#if name}
            {@const lock = providerLocked(name)}
            <div class="provider-actions">
              <span class="spacer"></span>
              <button
                type="button"
                class="btn danger sm"
                disabled={busy || lock || !writable}
                title={lock
                  ? 'This provider, or some of its fields, is locked in the settings file'
                  : 'Remove this provider'}
                onclick={() => (removeProvider = name)}
                aria-label="Remove provider {name}"><Icon name="trash" size={12} /> Remove</button
              >
            </div>
          {/if}
        {/snippet}
        {#snippet entryExtra(d, model, entry, set, disabled, effective)}
          {@const name = parsePath(d.path)[1]}
          {@const record = catalogModel(catalog, catalogOf(name, effective), model)}
          {#if kind && record}
            <SettingsModelFacts
              {kind}
              {effective}
              provider={name}
              {model}
              {entry}
              {record}
              {disabled}
              onfill={set}
            />
          {/if}
        {/snippet}
      </SettingsKindPanel>
    {/key}
  {/if}

  <div class="panel" data-testid="model-keys">
    <div class="panel-head"><h2>API keys</h2></div>
    <div class="panel-body">
      <p class="faint intro">
        Keys are write-only and override the server config's key until removed.
      </p>
      {#if storage === 'sealed' && keySource === 'generated'}
        <p class="faint" data-testid="secrets-storage">
          Stored keys are encrypted with a key the server generated in its data directory (<code
            >secrets.key</code
          >). This protects copies made without that file, such as backups, but not against someone
          who can read the whole data directory. To keep the key elsewhere, start the server with
          <code>--secrets-key</code>.
        </p>
      {:else if storage === 'sealed'}
        <p class="faint" data-testid="secrets-storage">
          Stored keys are encrypted with the server's secrets key.
        </p>
      {:else if storage === 'plaintext'}
        <p class="faint" data-testid="secrets-storage">
          Stored keys are not encrypted. Anyone who can read the data directory can read them.
        </p>
      {/if}
      {#if secretsError}
        <div class="error-box">
          <strong>Could not load API keys.</strong>
          {secretsError}
        </div>
      {:else if !secrets}
        <p class="faint"><span class="spinner"></span> Loading…</p>
      {:else if secrets.length === 0}
        <p class="faint">No provider uses an API key.</p>
      {:else}
        <ul class="keys">
          {#each secrets as s (s.name)}
            {@const st = secretState(s)}
            <li class="key" data-secret={s.name}>
              <div class="key-head">
                <span class="mono name">{s.name}</span>
                <span class="badge {st.set ? 'ok' : 'danger'}">{st.set ? 'set' : 'not set'}</span>
                <span class="src" class:overrides={st.overrides} title={st.title}>{st.label}</span>
                {#if s.locked}
                  <span
                    class="src"
                    title="Locked in the settings file, so only the server config's key is used"
                    ><Icon name="lock" size={11} /> locked</span
                  >
                {/if}
                {#if s.overridden}
                  <span
                    class="src warn"
                    title="The stored key is ignored because this key is locked"
                    ><Icon name="alert" size={11} /> stored key ignored</span
                  >
                {/if}
                <span class="spacer"></span>
                {#if !s.locked}
                  <button
                    class="btn sm"
                    disabled={busy}
                    onclick={() => (replacing = replacing === s.name ? null : s.name)}
                    aria-label="Replace the key for {s.name}">Replace</button
                  >
                {/if}
                {#if s.setAt}
                  <button
                    class="btn sm"
                    disabled={busy}
                    onclick={() => (removeSecret = s)}
                    aria-label="{s.declared
                      ? 'Use server config for'
                      : 'Remove the stored key for'} {s.name}"
                    >{s.declared ? 'Use server config' : 'Remove stored key'}</button
                  >
                {/if}
              </div>
              <div class="faint small">
                {s.setAt ? `Set ${fmtTime(s.setAt)}. ` : ''}{usedBy(s)}
              </div>
              {#if replacing === s.name}
                <form class="replace" onsubmit={(e) => replaceKey(e, s.name)}>
                  <input
                    class="input mono"
                    type="password"
                    name="value"
                    autocomplete="off"
                    spellcheck="false"
                    aria-label="New key for {s.name}"
                    placeholder="Paste the key"
                  />
                  <button
                    type="button"
                    class="btn sm"
                    onclick={() => (replacing = null)}
                    disabled={busy}>Cancel</button
                  >
                  <button class="btn primary sm" type="submit" disabled={busy}>Save key</button>
                </form>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  </div>
</section>

<ConfirmDangerModal
  open={removeProvider != null}
  title="Remove provider {removeProvider ?? ''}?"
  {busy}
  onclose={() => (removeProvider = null)}
  onconfirm={confirmRemoveProvider}
>
  <p>
    New requests stop using this provider. If it comes from the server config, it stays removed
    until you choose Use server config. Remove it from any role lists first.
  </p>
</ConfirmDangerModal>

<Modal
  open={insecureAsk != null}
  title="Turn off certificate verification?"
  onclose={() => answerInsecure(false)}
>
  <p>
    Without certificate verification for <span class="mono"
      >{insecureAsk?.names.join(', ') ?? ''}</span
    >, the server cannot tell the provider apart from someone intercepting the connection. Anyone on
    the network path could then read and change the API key and every prompt, including data from
    your datasets.
  </p>
  <p>For an internal CA or a self-signed certificate, set a CA certificate (tls.caCert) instead.</p>
  <label class="ack">
    <input type="checkbox" bind:checked={insecureAck} />
    I understand that anyone on the network path can read the API key and the prompts sent to this provider.
  </label>
  {#snippet actions()}
    <button class="btn" onclick={() => answerInsecure(false)}>Cancel</button>
    <button class="btn danger solid" disabled={!insecureAck} onclick={() => answerInsecure(true)}
      >Turn off verification</button
    >
  {/snippet}
</Modal>

<ConfirmDangerModal
  open={removeSecret != null}
  title={removeSecret?.declared
    ? `Use the server config's key for ${removeSecret?.name}?`
    : `Remove the key for ${removeSecret?.name ?? ''}?`}
  confirmLabel={removeSecret?.declared ? 'Use server config' : 'Remove'}
  {busy}
  onclose={() => (removeSecret = null)}
  onconfirm={confirmRemoveSecret}
>
  <p>
    {#if removeSecret?.declared}
      The stored key is removed, and the key from the server config is used again.
    {:else}
      The stored key is removed. Providers that use it cannot be called until a new key is set.
    {/if}
  </p>
</ConfirmDangerModal>

<style>
  .models {
    display: grid;
    gap: 16px;
    min-width: 0;
  }
  /* the providers table scrolls in its own box, so a panel may be narrower than it */
  .models > :global(*) {
    min-width: 0;
  }
  .intro {
    max-width: 80ch;
    margin: 0 0 10px;
    font-size: var(--fs-sm);
  }
  .scroll-x {
    overflow-x: auto;
  }
  .small {
    font-size: var(--fs-sm);
  }
  .bad {
    color: var(--danger);
  }
  .provider-actions {
    display: flex;
    padding: 2px 10px 6px;
  }
  .keys {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 8px;
  }
  .key {
    display: grid;
    gap: 4px;
    padding: 8px 10px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    min-width: 0;
  }
  .key-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 8px;
  }
  .key .name {
    font-weight: 600;
  }
  .src {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: var(--fs-xs);
    font-weight: 500;
    color: var(--text-3);
    cursor: help;
  }
  .src.overrides,
  .src.warn {
    color: var(--warn);
  }
  .replace {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    align-items: center;
  }
  .ack {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    font-weight: 500;
  }
  .ack input {
    margin-top: 3px;
  }
  .replace .input {
    flex: 1 1 260px;
    max-width: 480px;
  }
</style>
