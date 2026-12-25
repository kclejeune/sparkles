<script lang="ts">
  import ReportHistory from '$components/ReportHistory.svelte';
  import { type ValidationRun, sameInputs, downloadValidation } from '$lib/validation-queue';
  // The ShEx side of the dataset page's Validate panel: a schema (ShExC or ShExJ) and a
  // shape map, validated through `POST /{ds}/shex`. Both are kept per dataset in
  // localStorage; a dataset without a draft starts from an example built from its
  // classes with the most instances.
  import * as api from '$lib/api';
  import { onBranch } from '$lib/branches';
  import { toasts } from '$lib/app.svelte';
  import { displayIri, type PrefixMap } from '$lib/rdf';
  import {
    exampleDraft,
    exampleMaps,
    readDraft,
    schemaPrefixes,
    shexDraftKey,
    syntaxError,
    topClasses,
  } from '$lib/shex';
  import { load, save } from '$lib/storage';
  import { shexDiagram } from '$lib/shexc';
  import Icon from './Icon.svelte';
  import ShapeDiagram from './ShapeDiagram.svelte';
  import ShexResults from './ShexResults.svelte';
  import TurtleEditor from './TurtleEditor.svelte';

  let {
    name,
    branch = null,
    info,
    prefixes,
    namedGraphs,
    explore,
    conforms = $bindable(null),
  }: {
    name: string;
    /** The branch to work on (null: `main`). */
    branch?: string | null;
    info: api.DatasetInfo | undefined;
    prefixes: PrefixMap;
    /** The dataset's named graphs, for the data graph choice. */
    namedGraphs: string[];
    explore: (iri: string) => string;
    /** Whether the last validation conformed (null: none yet). */
    conforms?: boolean | null;
  } = $props();

  const target = $derived(onBranch(name, branch));

  let schema = $state('');
  let map = $state('');
  let discoveryError = $state('');
  let discovering = $state(true);
  let classes = $state<string[]>([]);
  let graph = $state('default');
  let useInferences = $state(true);
  let onlyNonconformant = $state(false);
  let validating = $state(false);
  let downloading = $state(false);
  let historyRuns = $state.raw<ValidationRun<api.ShexReport>[]>([]);
  let selectedRun = $state(0);
  const savedRun = $derived(historyRuns[selectedRun]);
  const report = $derived(savedRun?.report);
  const currentInputs = () => ({ target, shapes: schema, map, options: opts() });
  const matches = $derived(!!savedRun && sameInputs(savedRun, currentInputs()));
  $effect(() => {
    void target;
    historyRuns = [];
    selectedRun = 0;
    validating = false;
    error = null;
    return () => {
      ctl?.abort();
      ctl = null;
    };
  });
  let error = $state<string | null>(null);
  let ctl: AbortController | null = null;
  let editor = $state<TurtleEditor>();

  /** The schema and map are the example (no draft yet, nothing edited). */
  let example = $state(false);

  // a dataset's draft, or the example from its classes
  $effect(() => {
    const ds = name;
    const draft = readDraft(load<unknown>(shexDraftKey(ds), null));
    error = null;

    graph = 'default';
    classes = [];
    example = !draft;
    if (draft) ({ schema, map } = draft);
    // the classes feed the example maps, and the example schema
    const ctl = new AbortController();
    discoveryError = '';
    discovering = true;
    api
      .schemaSummary(target, { limit: 50, signal: ctl.signal })
      .then(
        (s) => {
          if (!ctl.signal.aborted) classes = topClasses(s);
        },
        (e) => {
          if (!ctl.signal.aborted) discoveryError = api.errorMessage(e);
        },
      )
      .finally(() => {
        if (!ctl.signal.aborted) discovering = false;
      });
    return () => ctl.abort();
  });

  // the example follows the classes and the prefixes as they arrive
  $effect(() => {
    if (example) ({ schema, map } = exampleDraft(classes, prefixes));
  });

  function keep() {
    example = false;
    save(shexDraftKey(name), { schema, map });
  }

  // prefixes of the dataset and of the schema, for the results
  const resultPrefixes = $derived({ ...prefixes, ...schemaPrefixes(savedRun?.shapes ?? schema) });
  const examples = $derived(exampleMaps(classes, prefixes));

  const opts = () => ({
    graph,
    reasoning: info?.reasoning ? useInferences : undefined,
    onlyNonconformant,
  });

  function failed(e: unknown) {
    const at = syntaxError(e);
    if (at?.schema) editor?.showError(at.line, at.column);
    error = api.errorMessage(e);
  }

  async function validate() {
    ctl?.abort();
    const request = new AbortController();
    ctl = request;
    validating = true;
    error = null;
    editor?.showError(undefined);
    keep();
    const input = currentInputs();
    const started = new Date().toISOString();
    const t0 = performance.now();
    try {
      const result = await api.shex(input.target, input.shapes, input.map, {
        ...input.options,
        signal: request.signal,
      });
      if (request.signal.aborted || target !== input.target) return;
      historyRuns = [
        { ...input, started, elapsed: performance.now() - t0, report: result },
        ...historyRuns.slice(0, 9),
      ];
      selectedRun = 0;
    } catch (e) {
      if (!request.signal.aborted && target === input.target) {
        if (!sameInputs(input, currentInputs()))
          error = 'Validation failed for previous inputs. ' + api.errorMessage(e);
        else failed(e);
      }
    } finally {
      if (ctl === request) {
        validating = false;
        ctl = null;
      }
    }
  }

  async function download() {
    downloading = true;
    try {
      const submitted = target;
      const blob = await api.shexRaw(target, schema, map, 'shapemap', opts());
      downloadValidation(blob, submitted, 'shex-result.json');
    } catch (e) {
      const at = syntaxError(e);
      if (at?.schema) editor?.showError(at.line, at.column);
      toasts.error('Could not download the result map', e);
    } finally {
      downloading = false;
    }
  }

  $effect(() => {
    conforms = matches ? (report?.conforms ?? null) : null;
  });
  const ready = $derived(schema.trim() !== '' && map.trim() !== '');

  let diagramOpen = $state(false);
  let diagramShape = $state<string | null>(null);
  const diagram = $derived.by(() => {
    if (!diagramOpen) return null;
    try {
      return { shapes: shexDiagram(schema, prefixes) };
    } catch (e) {
      return { problem: api.errorMessage(e) };
    }
  });
</script>

<div class="panel-body shex">
  <TurtleEditor
    bind:this={editor}
    value={schema}
    onchange={(v) => {
      schema = v;
      keep();
    }}
    label="ShEx schema"
  />
  <details class="disclosure" bind:open={diagramOpen}>
    <summary>Schema diagram</summary>
    {#if diagram?.shapes}
      <ShapeDiagram
        diagram={diagram.shapes}
        selected={diagramShape}
        onselect={(id) => (diagramShape = id)}
      />
    {:else if diagram}
      <p role="status">The schema cannot be drawn. {diagram.problem}</p>
    {/if}
  </details>
  <label class="field">
    <span class="faint">Shape map</span>
    <textarea
      class="textarea mono"
      rows="2"
      spellcheck="false"
      aria-label="Shape map"
      bind:value={map}
      oninput={keep}></textarea>
  </label>
  {#if discoveryError}<p role="alert">Could not discover vocabulary classes. {discoveryError}</p>
  {:else if !discovering && !classes.length}<p class="faint">
      No vocabulary classes were found.
    </p>{/if}
  <div class="examples faint">
    Examples:
    {#each examples as ex (ex)}
      <button
        class="linkish mono"
        title="Use this shape map"
        onclick={() => {
          map = ex;
          keep();
        }}>{ex.length > 48 ? `${ex.slice(0, 46)}…` : ex}</button
      >
    {/each}
  </div>
  <div class="row opts">
    <label class="inline">
      <span class="faint">Data graph</span>
      <select class="select" bind:value={graph} aria-label="Data graph">
        <option value="default">Default graph</option>
        <option value="union">Union of all graphs</option>
        {#each namedGraphs as g (g)}
          <option value={g}>{displayIri(g, prefixes)}</option>
        {/each}
      </select>
    </label>
    {#if info?.reasoning}
      <label
        class="inline check"
        title="Validate the data together with the materialized inferences"
      >
        <input type="checkbox" bind:checked={useInferences} /> Use inferences
      </label>
    {/if}
    <label class="inline check" title="List only the nodes that do not conform (counts cover all)">
      <input type="checkbox" bind:checked={onlyNonconformant} /> Only nonconformant
    </label>
    <span class="spacer"></span>
    <button
      class="btn"
      onclick={download}
      disabled={downloading || !ready}
      title="Validate and download the result map (ShapeMap JSON)"
    >
      {#if downloading}<span class="spinner"></span>{:else}<Icon name="download" size={13} />{/if} Revalidate
      and download Result (.json)
    </button>
    {#if validating}
      <button class="btn" onclick={() => ctl?.abort()}>Cancel</button>
    {/if}
    <button class="btn primary" onclick={validate} disabled={validating || !ready}>
      {#if validating}<span class="spinner"></span>{:else}<Icon name="check" size={14} />{/if} Validate
    </button>
  </div>
  <ReportHistory runs={historyRuns} bind:selected={selectedRun} {matches} />
  {#if error}<div class="error-box" role="alert">
      <strong>Validation failed.</strong>
      {error}
    </div>{/if}
</div>
{#if report}
  <ShexResults {report} prefixes={resultPrefixes} {explore} />
{/if}

<style>
  .shex {
    display: grid;
    gap: 10px;
  }
  .field {
    display: grid;
    gap: 4px;
    font-size: var(--fs-sm);
  }
  .textarea {
    width: 100%;
    min-height: 44px;
    line-height: 1.5;
  }
  .examples {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 2px 12px;
    margin-top: -4px;
    font-size: var(--fs-sm);
  }
  .linkish {
    all: unset;
    cursor: pointer;
    font-size: var(--fs-sm);
    color: var(--iri);
  }
  .linkish:hover {
    text-decoration: underline;
  }
  .linkish:focus-visible {
    box-shadow: var(--focus);
  }
  .opts {
    flex-wrap: wrap;
    gap: 8px;
  }
  .inline {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: var(--fs-sm);
    min-width: 0;
  }
  .inline .select {
    max-width: 260px;
  }
  .inline.check input {
    accent-color: var(--iri);
    margin: 0;
  }
</style>
