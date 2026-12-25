<script lang="ts">
  import { untrack } from 'svelte';
  import * as api from '$lib/api';
  import { guardConfig, guardForm, type GuardSource } from '$lib/validation-config';
  import { toasts } from '$lib/app.svelte';
  import GuardReportView from './GuardReportView.svelte';
  import type { PrefixMap } from '$lib/rdf';

  let {
    target,
    current,
    prefixes,
    onsaved,
    oncancel,
  }: {
    target: string;
    current: api.WriteValidation | null;
    prefixes: PrefixMap;
    onsaved: (target: string) => void;
    oncancel: () => void;
  } = $props();
  // Capture the target/config at opening; the parent remounts on a branch change.
  const initial = untrack(() => current);
  const initialTarget = untrack(() => target);
  const originals: (GuardSource | null)[] =
    initial?.language === 'combined'
      ? initial.config.guards.map((config) => ({
          language: config.language ?? (config.schema ? 'shex' : 'shacl'),
          config,
        }))
      : [initial];
  let forms = $state(originals.map(guardForm));
  const fresh = (language: 'shacl' | 'shex') => ({
    ...guardForm(null),
    language,
    syntax: language === 'shex' ? 'shexc' : 'text/turtle',
  });
  function addGuard() {
    forms.push(fresh(forms[0].language === 'shacl' ? 'shex' : 'shacl'));
  }
  /** Without a guard there is no record either: offer to validate the past with the setup. */
  let backfill = $state(false);
  const recorded = $derived(forms.filter((f) => f.record && f.mode !== 'off'));
  let busy = $state(false);
  let error = $state<string | null>(null);
  let report = $state<api.GuardReport | null>(null);
  // the less used settings start collapsed unless the installed guard changes one of them
  const defaults = guardForm(null);
  const advanced = (opened: ReturnType<typeof guardForm>) =>
    opened.baseline !== defaults.baseline ||
    opened.timeoutSeconds !== defaults.timeoutSeconds ||
    opened.reportLimit !== defaults.reportLimit ||
    opened.includeInferences !== defaults.includeInferences ||
    opened.record !== defaults.record ||
    (opened.source === 'inline' && !!opened.sourceGraphs.trim());
  let more = $state(originals.map((v) => advanced(guardForm(v))));
  function original(language: 'shacl' | 'shex') {
    return originals.find((x) => x?.language === language) ?? null;
  }
  /** The guard is saved by now, so a refusal here is only reported. */
  async function validatePast(language: 'shacl' | 'shex') {
    try {
      await api.backfillValidation(initialTarget, { language });
      toasts.push('success', 'Validating past commits');
    } catch (e) {
      if (e instanceof api.ApiError && e.code === 'nothing-to-backfill') return;
      toasts.error('Could not validate past commits', e);
    }
  }
  async function save(e: Event) {
    e.preventDefault();
    busy = true;
    error = null;
    report = null;
    try {
      await api.setWriteValidation(
        initialTarget,
        forms.length === 1
          ? guardConfig(forms[0], original(forms[0].language))
          : { format: 4, guards: forms.map((f) => guardConfig(f, original(f.language))) },
      );
      if (!initial && backfill) for (const f of recorded) await validatePast(f.language);
      onsaved(initialTarget);
    } catch (e) {
      error = api.errorMessage(e);
      if (e instanceof api.ApiError && e.status === 409 && e.body?.validation)
        report = e.body.validation as api.GuardReport;
    } finally {
      busy = false;
    }
  }
</script>

<!-- an invalid field in the closed disclosure, such as an empty timeout, opens it -->
<form
  onsubmit={save}
  oninvalidcapture={(e) => {
    if ((e.target as Element).closest('details')) more = forms.map(() => true);
  }}
  aria-label="Write validation configuration"
  class="guard-form"
>
  {#each forms as form, i (i)}
    {#if forms.length > 1}<div class="row">
        <strong>{form.language === 'shacl' ? 'SHACL' : 'ShEx'}</strong>
        <button
          type="button"
          class="btn sm"
          onclick={() => {
            forms.splice(i, 1);
            more.splice(i, 1);
          }}>Remove guard</button
        >
      </div>{/if}
    <div class="fields">
      <label
        >Language <select
          class="select"
          value={form.language}
          disabled={forms.length > 1}
          onchange={(event) => {
            forms[i] = fresh(event.currentTarget.value === 'shex' ? 'shex' : 'shacl');
          }}><option value="shacl">SHACL</option><option value="shex">ShEx</option></select
        ></label
      >
      <label
        >Mode <select class="select" bind:value={form.mode}
          ><option value="warn">Warn</option><option value="reject">Reject</option><option
            value="off">Off</option
          ></select
        ></label
      >
      {#if form.language === 'shacl'}<label
          >Threshold <select class="select" bind:value={form.threshold}
            ><option value="violation">Violation</option><option value="warning">Warning</option
            ><option value="info">Info</option></select
          ></label
        >{/if}
      <label
        >Data <select class="select" bind:value={form.dataSelection}
          ><option value="default">Default graph</option><option value="union"
            >Union of graphs</option
          ><option value="graphs">Selected graphs</option></select
        ></label
      >
    </div>
    {#if form.dataSelection === 'graphs'}<label
        >Data graph IRIs (one per line) <textarea
          class="input mono"
          rows="3"
          bind:value={form.dataGraphs}></textarea></label
      >{/if}
    <label
      >Shapes or schema source <select class="select" bind:value={form.source}>
        {#if original(form.language)}<option value="keep">Keep the installed source</option>{/if}
        <option value="inline">Enter shapes or schema</option><option value="graphs"
          >Read from named graphs</option
        >
      </select></label
    >
    {#if form.source === 'inline'}
      <label
        >Syntax <select class="select" bind:value={form.syntax}>
          {#if form.language === 'shacl'}<option value="text/turtle">Turtle</option><option
              value="text/shaclc">SHACL Compact</option
            ><option value="application/ld+json">JSON-LD</option><option value="application/rdf+xml"
              >RDF/XML</option
            >
          {:else}<option value="shexc">ShEx Compact</option><option value="shexj">ShEx JSON</option
            ><option value="shexr">ShEx RDF (Turtle)</option>{/if}
        </select></label
      >
      <label
        >{form.language === 'shacl' ? 'Shapes' : 'Schema'}
        <textarea class="input mono" rows="8" required bind:value={form.text}></textarea></label
      >
    {:else if form.source === 'graphs'}
      <label
        >{form.language === 'shacl' ? 'Shape' : 'Schema'} graph IRIs (one per line)
        <textarea class="input mono" rows="3" bind:value={form.sourceGraphs}></textarea></label
      >
    {/if}
    {#if form.language === 'shex'}
      <label>Schema base IRI <input class="input mono" bind:value={form.base} /></label>
      <label
        >Shape map (compact text or JSON array) <textarea
          class="input mono"
          rows="4"
          required
          bind:value={form.shapeMap}></textarea></label
      >
    {/if}
    <details class="disclosure" bind:open={more[i]}>
      <summary>Baseline, limits and inferences</summary>
      <div class="disclosure-body">
        <div class="fields">
          <label
            >Baseline <select class="select" bind:value={form.baseline}
              ><option value="strict">Strict: all blocking results</option><option
                value="grandfather">Grandfather: newly introduced results</option
              ></select
            ></label
          >
          <label
            >Timeout (seconds) <input
              class="input"
              type="number"
              min="0.001"
              step="any"
              required
              bind:value={form.timeoutSeconds}
            /></label
          >
          <label
            >Report limit <input
              class="input"
              type="number"
              min="1"
              max="10000"
              required
              bind:value={form.reportLimit}
            /></label
          >
        </div>
        <label class="check"
          ><input type="checkbox" bind:checked={form.includeInferences} /> Include materialized inferences</label
        >
        <label class="check"
          ><input type="checkbox" bind:checked={form.record} /> Record the results of each commit</label
        >
        {#if form.source === 'inline'}
          <label
            >Also read {form.language === 'shacl' ? 'shapes' : 'the schema'} from graphs (one per line)
            <textarea class="input mono" rows="3" bind:value={form.sourceGraphs}></textarea></label
          >
        {/if}
        <p class="faint">
          In Reject mode, Strict refuses a write that leaves blocking results, so a transaction that
          leaves no blocking results passes. Grandfather refuses only new blocking results. Warn
          mode commits either way and reports the results.
        </p>
      </div>
    </details>
  {/each}
  {#if forms.length === 1}<button class="btn sm" type="button" onclick={addGuard}
      >Add {forms[0].language === 'shex' ? 'SHACL' : 'ShEx'} guard</button
    >{/if}
  {#if !initial && recorded.length}
    <label class="check"
      ><input type="checkbox" bind:checked={backfill} /> Validate past commits after saving</label
    >
  {/if}
  {#if error}<div class="error-box" role="alert">{error}</div>{/if}
  {#if report}<GuardReportView {report} {prefixes} />{/if}
  <div class="row">
    <button class="btn primary" disabled={busy}>{busy ? 'Saving…' : 'Save validation'}</button
    ><button class="btn" type="button" disabled={busy} onclick={oncancel}>Cancel</button>
  </div>
</form>

<style>
  .guard-form {
    display: grid;
    gap: 12px;
    padding-top: 14px;
    border-top: 1px solid var(--border);
  }
  .fields {
    display: flex;
    flex-wrap: wrap;
    gap: 12px;
  }
  label {
    display: grid;
    gap: 4px;
  }
  .faint {
    margin: 0;
  }
  .check {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  textarea {
    width: 100%;
    resize: vertical;
  }
</style>
