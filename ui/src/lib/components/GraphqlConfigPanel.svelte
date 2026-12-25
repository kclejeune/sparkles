<script lang="ts">
  // The GraphQL configuration of a dataset: the mapping schema with drafts from its shapes or
  // its data, the options of a version, the warnings and errors of a save with their lines,
  // and the kept versions. A caller without admin access reads the same page.
  import { fmtRelative } from '$lib/format';
  import { LIMITS } from '$lib/graphql';
  import type { StoredConfig } from '$lib/graphql-api';
  import type { GraphqlConfigState } from '$lib/graphql-config.svelte';
  import ConfirmDangerModal from './ConfirmDangerModal.svelte';
  import GraphqlEditor from './GraphqlEditor.svelte';
  import Icon from './Icon.svelte';

  let {
    ctrl,
    canAdmin,
    onchanged,
  }: {
    ctrl: GraphqlConfigState;
    canAdmin: boolean;
    /** A version was installed or removed, so the API schema is another one. */
    onchanged: () => void;
  } = $props();

  const uid = $props.id();
  let editor: GraphqlEditor | undefined = $state();
  /** The configuration whose removal is asked about. */
  let removing = $state.raw<StoredConfig | null>(null);
  // the question stands only for the configuration on screen and a caller who may remove it
  const confirming = $derived(canAdmin && removing !== null && removing === ctrl.base);
  $effect(() => {
    if (!confirming) removing = null;
  });

  const locked = $derived(!canAdmin || !!ctrl.busy || ctrl.loading);
  const blocked = $derived(ctrl.dirty ? ctrl.checked.error : 'There are no changes to save.');

  async function save() {
    if (await ctrl.save()) onchanged();
    else editor?.showError(ctrl.error?.errors.find((e) => e.line)?.line);
  }
  async function remove() {
    if (confirming && (await ctrl.remove())) onchanged();
  }
</script>

{#if ctrl.loadError}
  <div class="error-box" role="alert">
    {ctrl.loadError}
    <button class="btn sm" onclick={() => ctrl.load()}>Retry</button>
  </div>
{:else}
  <section class="panel" aria-labelledby="{uid}-sdl" aria-busy={ctrl.loading}>
    <div class="panel-head">
      <h2 id="{uid}-sdl">Mapping schema</h2>
      {#if ctrl.base}<span class="badge">version {ctrl.base.version}</span>
      {:else if !ctrl.loading}<span class="badge">not installed</span>{/if}
      {#if ctrl.dirty}<span class="badge warn">unsaved</span>{/if}
      <span class="spacer"></span>
      {#if canAdmin}
        <button class="btn sm" disabled={locked} onclick={() => ctrl.draft('shapes')}
          >Draft from shapes</button
        >
        <button class="btn sm" disabled={locked} onclick={() => ctrl.draft('observed')}
          >{#if ctrl.busy === 'draft'}<span class="spinner"></span>{/if} Draft from data</button
        >
      {/if}
    </div>
    <div class="panel-body body">
      <p class="muted small">
        GraphQL SDL whose types and fields name RDF classes and predicates. The server generates the
        API schema that clients see from it.
        {#if !canAdmin}Changing it needs admin access to the dataset.{/if}
      </p>
      {#if canAdmin}
        <details class="drafting">
          <summary>Draft options</summary>
          <fieldset disabled={locked}>
            <legend class="sr-only">Draft options</legend>
            <label class="field"
              >Shapes graph
              <input
                class="input mono"
                bind:value={ctrl.drafting.shapesGraph}
                placeholder="A graph IRI, or empty for the write guard's shapes"
              /></label
            >
            <label class="field"
              >Data read
              <select class="select" bind:value={ctrl.drafting.data}>
                <option value="default">Default graph</option>
                <option value="union">Every graph</option>
                <option value="graph">One named graph</option>
              </select></label
            >
            {#if ctrl.drafting.data === 'graph'}
              <label class="field"
                >Graph drafted from
                <input
                  class="input mono"
                  bind:value={ctrl.drafting.graph}
                  placeholder="A graph IRI"
                /></label
              >
            {/if}
            <label class="field"
              >Classes, one IRI per line
              <textarea
                class="textarea mono"
                rows="2"
                bind:value={ctrl.drafting.classes}
                placeholder="Empty for every class"></textarea></label
            >
            <div class="limits">
              <label class="field" title="A class with fewer instances is left out"
                >Fewest instances
                <input
                  class="input"
                  inputmode="numeric"
                  bind:value={ctrl.drafting.minInstances}
                /></label
              >
              <label
                class="field"
                title="The share of a class's instances that must have a property for the draft to include it"
                >Support
                <select class="select" bind:value={ctrl.drafting.support}>
                  <option value="1">100%</option>
                  <option value="0.9">90%</option>
                  <option value="0.5">50%</option>
                  <option value="0.1">10%</option>
                </select></label
              >
            </div>
            <label class="form-row"
              ><input type="checkbox" bind:checked={ctrl.drafting.reasoning} /> Count materialized inferences
              as data</label
            >
            <p class="muted small">
              The shapes graph applies to a draft from shapes, and the other options to a draft from
              data.
            </p>
          </fieldset>
        </details>
      {/if}
      {#if ctrl.conflict}
        <div class="error-box" role="alert">
          Another version was installed after this form was opened. Load it to start from it, which
          drops the edits here.
          <button class="btn sm" onclick={() => ctrl.load(true)}>Load the installed version</button>
        </div>
      {/if}
      {#if ctrl.error}
        <div class="error-box" role="alert">
          {#if ctrl.error.errors.length}
            <strong>The mapping schema is not valid.</strong>
            <ul>
              {#each ctrl.error.errors as e, i (i)}
                <li>
                  {e.message}
                  {#if e.line}
                    <button class="btn sm ghost" onclick={() => editor?.showError(e.line)}
                      >Line {e.line}</button
                    >
                  {/if}
                </li>
              {/each}
            </ul>
          {:else}{ctrl.error.message}{/if}
        </div>
      {/if}
      {#if ctrl.note}
        <div class="note" role="status">
          <p>
            {ctrl.note.text}
            {#if ctrl.replaced !== null}
              <button class="btn sm ghost" onclick={() => ctrl.undoDraft()}
                >Restore the previous text</button
              >
            {/if}
          </p>
          {#if ctrl.note.details.length}
            <ul class="small warn-text">
              {#each ctrl.note.details as d, i (i)}<li>{d}</li>{/each}
            </ul>
          {/if}
        </div>
      {/if}
      <GraphqlEditor
        bind:this={editor}
        value={ctrl.form.sdl}
        onchange={(v) => (ctrl.form.sdl = v)}
        label="Mapping schema"
        readonly={locked}
        height={360}
        hint={canAdmin ? 'Draft a schema, or write one' : 'No mapping schema is installed'}
      />
    </div>
  </section>

  <section class="panel" aria-labelledby="{uid}-options">
    <div class="panel-head"><h2 id="{uid}-options">Options</h2></div>
    <fieldset class="panel-body options" disabled={locked}>
      <legend class="sr-only">Configuration options</legend>
      <label class="field"
        >Graphs read
        <select class="select" bind:value={ctrl.form.data}>
          <option value="default">Default graph</option>
          <option value="union">Every graph</option>
          <option value="graphs">Named graphs</option>
        </select></label
      >
      {#if ctrl.form.data === 'graphs'}
        <label class="field"
          >Graph IRIs, one per line
          <textarea class="textarea mono" rows="3" bind:value={ctrl.form.graphs}></textarea></label
        >
      {/if}
      <label class="field"
        >Reasoning
        <select class="select" bind:value={ctrl.form.reasoning}>
          <option value="">Each request chooses</option>
          <option value="true">Always read materialized inferences</option>
          <option value="false">Always read asserted data</option>
        </select></label
      >
      <label class="form-row"
        ><input type="checkbox" bind:checked={ctrl.form.introspection} /> Allow introspection to every
        reader</label
      >
      <label
        class="form-row"
        title="Callers without admin access run only the stored GraphQL queries that every reader of the dataset sees"
        ><input type="checkbox" bind:checked={ctrl.form.persistedOnly} /> Stored queries only</label
      >
      <label class="form-row"
        ><input type="checkbox" bind:checked={ctrl.form.mutations} /> Generate mutations</label
      >
      {#if ctrl.form.mutations}
        <label class="field"
          >Graph mutations write
          <input
            class="input mono"
            bind:value={ctrl.form.mutationGraph}
            placeholder={ctrl.form.data === 'default' ? 'default' : 'A graph IRI, or default'}
          /></label
        >
      {/if}
      <div class="limits">
        {#each LIMITS as l (l.key)}
          <label class="field" title={l.title}
            >{l.label}
            <input
              class="input"
              inputmode="numeric"
              placeholder="Server limit"
              bind:value={ctrl.form.limits[l.key]}
            /></label
          >
        {/each}
      </div>
    </fieldset>
    {#if canAdmin}
      <form
        class="panel-body save"
        onsubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        <label class="field grow"
          >Message
          <input
            class="input"
            bind:value={ctrl.message}
            placeholder="What changed, for the list of versions"
          /></label
        >
        <button
          class="btn primary"
          type="submit"
          disabled={locked || !!blocked || ctrl.conflict}
          title={blocked ?? undefined}
          >{#if ctrl.busy === 'save'}<span class="spinner"></span>{/if}
          {ctrl.base ? 'Save new version' : 'Install'}</button
        >
        <button
          class="btn"
          type="button"
          disabled={locked || !ctrl.dirty}
          onclick={() => ctrl.load(true)}>Discard edits</button
        >
        {#if ctrl.base}
          <button
            class="btn danger"
            type="button"
            disabled={locked}
            onclick={() => (removing = ctrl.base)}>Remove</button
          >
        {/if}
      </form>
      {#if ctrl.dirty && blocked}<p class="panel-body warn-text small">{blocked}</p>{/if}
    {/if}
  </section>

  {#if ctrl.versions.length}
    <section class="panel" aria-labelledby="{uid}-versions">
      <div class="panel-head">
        <h2 id="{uid}-versions">Versions</h2>
        <span class="faint small">newest first</span>
      </div>
      <div class="table-scroll">
        <table class="data">
          <thead
            ><tr
              ><th>Version</th><th>Saved</th><th>Author</th><th>Message</th><th
                ><span class="sr-only">Actions</span></th
              ></tr
            ></thead
          >
          <tbody>
            {#each ctrl.versions as v (v.version)}
              <tr>
                <td>{v.version}{v.version === ctrl.base?.version ? ' (installed)' : ''}</td>
                <td title={v.created}>{fmtRelative(v.created)}</td>
                <td>{v.author ?? ''}</td>
                <td class="message">{v.message ?? ''}</td>
                <td class="actions"
                  ><button
                    class="btn sm ghost"
                    disabled={!!ctrl.busy || ctrl.loading}
                    aria-label="Open version {v.version}"
                    onclick={() => ctrl.open(v.version)}><Icon name="eye" size={13} /> Open</button
                  ></td
                >
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    </section>
  {/if}
{/if}

<ConfirmDangerModal
  open={confirming}
  title="Remove the GraphQL configuration"
  confirmLabel="Remove configuration"
  busy={ctrl.busy === 'remove'}
  error={confirming ? (ctrl.error?.message ?? null) : null}
  onclose={() => (removing = null)}
  onconfirm={remove}
>
  <p>
    Clients can no longer run GraphQL against {ctrl.target}. All {ctrl.versions.length} kept
    {ctrl.versions.length === 1 ? 'version is' : 'versions are'} removed too. The data does not change.
  </p>
</ConfirmDangerModal>

<style>
  .body,
  .options {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--sp-3);
  }
  .drafting fieldset {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--sp-3);
    margin: var(--sp-2) 0 0;
    padding: 0;
    border: 0;
    max-width: 640px;
  }
  .options {
    margin: 0;
    border: 0;
    max-width: 640px;
  }
  .field {
    display: grid;
    gap: var(--sp-1);
    font-size: var(--fs-sm);
    min-width: 0;
  }
  .limits {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(130px, 1fr));
    gap: var(--sp-3);
  }
  .save {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: var(--sp-2);
    border-top: 1px solid var(--border);
  }
  .grow {
    flex: 1 1 240px;
  }
  .note ul,
  .error-box ul {
    margin: var(--sp-1) 0 0;
    padding-left: var(--sp-4);
  }
  .message {
    overflow-wrap: anywhere;
  }
</style>
