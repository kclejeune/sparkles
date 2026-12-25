<script lang="ts">
  import { onMount } from 'svelte';
  import * as api from '$lib/api';
  import { onBranch } from '$lib/branches';
  import { toasts } from '$lib/app.svelte';
  import { fmtInt, fmtRelative } from '$lib/format';
  import type { PrefixMap } from '$lib/rdf';
  import { poll, type PollRetry } from '$lib/poll';
  import { Generation } from '$lib/supersede';
  import { taskActive, taskFeed } from '$lib/tasks.svelte';
  import { validImportLimit } from '$lib/reasoning-ux';
  import InferenceSettings from './InferenceSettings.svelte';
  import DiagnosticsPanel from './DiagnosticsPanel.svelte';
  import Icon from './Icon.svelte';
  import ReasoningTelemetry from './ReasoningTelemetry.svelte';

  let {
    name,
    branch = null,
    info,
    busy = false,
    readOnly = false,
    canWrite = false,
    graphs = [],
    prefixes,
    explore,
    onstart,
    onchanged,
  }: {
    name: string;
    /** The branch to work on (null: `main`). */
    branch?: string | null;
    info: api.DatasetInfo | undefined;
    /** Another action is starting; disables the task buttons. */
    busy?: boolean;
    readOnly?: boolean;
    canWrite?: boolean;
    graphs?: string[];
    prefixes: PrefixMap;
    /** Explorer URL of an IRI. */
    explore: (iri: string) => string;
    /** Start a task with a toast (the page's task runner). */
    onstart: (label: string, fn: () => Promise<api.Task>) => Promise<void>;
    /** Something changed on the server: refresh the dataset. */
    onchanged: () => void;
  } = $props();

  const target = $derived(onBranch(name, branch));

  // --- status ----------------------------------------------------------------
  let status = $state<api.ReasoningStatus | null>(null);
  /** Why the last read failed, while the status read before it stays shown. */
  let statusError = $state<string | null>(null);
  let now = $state(Date.now());
  /** Every read and write of the status, so that only the newest one sets it. */
  const statusRuns = new Generation();
  let statusOf = '';

  async function loadStatus(retry?: PollRetry) {
    const run = statusRuns.bump();
    if (statusOf !== target) {
      // the last status stays through a failed read, but not that of another dataset or branch
      statusOf = target;
      status = null;
      statusError = null;
    }
    try {
      const read = await api.reasonStatus(target, retry);
      if (!statusRuns.isCurrent(run)) return;
      status = read;
      statusError = null;
    } catch (e) {
      if (!statusRuns.isCurrent(run)) return;
      // older servers have no status route: fall back to the dataset info
      const missing = api.routeMissing(e);
      if (missing) status = null;
      statusError = missing ? null : api.errorMessage(e);
    }
  }

  let savingAuto = $state(false);
  /** Turn the dataset's own automatic re-runs on or off, or (null) follow the server. */
  async function setAuto(enabled: boolean | null) {
    const t = target;
    // a read in flight may have seen the setting before this write
    const run = statusRuns.bump();
    savingAuto = true;
    try {
      const saved =
        enabled == null ? await api.clearAutoReasoning(t) : await api.setAutoReasoning(t, enabled);
      if (statusRuns.isCurrent(run)) {
        status = saved;
        statusError = null;
      } else if (t === target) {
        // a read overlapped the write, and only another one tells which of them is newer
        await loadStatus();
      }
    } catch (e) {
      toasts.error('Could not change automatic re-runs', e);
      // the write gave up the read that was in flight
      if (t === target) void loadStatus();
    } finally {
      savingAuto = false;
    }
  }

  $effect(() => {
    // reload when the dataset or its recorded reasoning changes
    void target;
    void JSON.stringify(info?.reasoning ?? null);
    void loadStatus();
  });

  let panel = $state<HTMLElement>();

  onMount(() => {
    // the countdown to a planned run ticks locally, with no request
    const t = setInterval(() => (now = Date.now()), 1000);
    // follow a planned automatic run while the panel is on screen; a stale dataset with
    // automatic runs on but none planned yet is checked less and less often
    const p = poll(
      async (retry) => {
        await loadStatus(retry);
        // a failed read backs off, and is tried again until one succeeds
        return !statusError && !!status?.auto.scheduledAt;
      },
      {
        interval: 2000,
        idle: 5000,
        maxIdle: 60_000,
        when: () =>
          !!(statusError || status?.auto.scheduledAt || (status?.auto.enabled && status.stale)),
        target: () => panel,
        immediate: false,
      },
    );
    return () => {
      clearInterval(t);
      p.stop();
    };
  });

  const r = $derived(info?.reasoning ?? null);
  const activeReasonTask = $derived(
    taskFeed.tasks.find(
      (t) => taskActive(t) && t.kind === 'reason' && (t.dataset === name || t.dataset === target),
    ) ?? null,
  );
  const stale = $derived(status ? status.stale : (r?.stale ?? null));
  const since = $derived(status ? status.commitsSince : (r?.commitsSince ?? null));
  const commit = $derived(status ? status.commit : (r?.commit ?? null));
  const freshness = $derived.by(() => {
    if (!r) return null;
    if (stale === false) return { cls: 'ok', label: 'Up to date' };
    if (stale === true)
      return {
        cls: 'warn',
        label:
          since != null
            ? `Stale · ${fmtInt(since)} commit${since === 1 ? '' : 's'} since`
            : 'Stale',
      };
    return { cls: '', label: 'Freshness unknown' };
  });
  const nextRunIn = $derived.by(() => {
    const at = status?.auto.scheduledAt;
    if (!at) return null;
    return Math.max(0, Math.round((new Date(at).getTime() - now) / 1000));
  });

  // --- materialization -------------------------------------------------------
  let inputs = $state<api.ReasonInputs>();
  $effect(() => {
    void target;
    inputs = undefined;
  });
  let profile = $state<api.ReasonProfile>('rdfs');
  let rules = $state(`# Jena rule syntax. rdf:, rdfs:, owl: and xsd: are predefined.
# Add a built-in rule set with:  @include <rdfs> .   (or <owl-rl>)
@prefix ex: <http://example.org/> .

# Everyone who authored something is a Researcher.
[author: (?p ex:authorOf ?d) -> (?p rdf:type ex:Researcher)]`);
  let dropping = $state(false);

  async function dropInf() {
    dropping = true;
    try {
      await api.dropInferences(target);
      toasts.push('success', 'Dropped inferred triples');
      onchanged();
    } catch (e) {
      toasts.error('Could not drop inferences', e);
    } finally {
      dropping = false;
    }
  }
</script>

<section class="panel" bind:this={panel}>
  <div class="panel-head">
    <h2>Reasoning</h2>
    <span class="spacer"></span>
    {#if freshness}
      <span
        class="badge {freshness.cls}"
        title={status?.staleReason ??
          (stale === null ? 'No commit was recorded for these inferences' : '')}
      >
        <Icon name={stale === false ? 'check' : 'alert'} size={12} />
        {freshness.label}
      </span>
    {/if}
  </div>
  <div class="panel-body reason">
    {#if statusError}
      <p class="error-box" role="alert">
        <strong>Could not read the reasoning status.</strong>
        {statusError}
        <button class="btn sm" type="button" onclick={() => void loadStatus()}>Retry</button>
      </p>
    {/if}
    {#if r}
      <div class="status" class:stale={stale !== false}>
        <span class="line">
          <strong>{r.profile}</strong>
          {[
            '',
            `${fmtInt(r.inferred)} inferred`,
            ...(commit != null ? [`at commit ${commit}`] : []),
            fmtRelative(r.at, now),
          ].join(' · ')}
        </span>
        {#if stale !== false}
          <span class="faint why">
            {#if stale === true}
              {status?.staleReason
                ? `${status.staleReason[0].toUpperCase()}${status.staleReason.slice(1)}.`
                : 'The data changed since the inferences were materialized.'}
              Queries may miss new inferences or return ones based on deleted data.
            {:else}
              These inferences do not record the commit they were computed at, so their freshness is
              unknown.
            {/if}
          </span>
          <button
            class="btn primary sm rerun"
            disabled={busy || readOnly}
            onclick={() => onstart('Reasoning', () => api.rerunReasoning(target))}
            title="Re-run {r.profile} on the current data"
          >
            <Icon name="refresh" size={13} /> Re-run reasoning
          </button>
        {/if}
        {#if status?.auto.enabled}
          <span class="faint auto">
            Auto re-run: on ({status.auto.debounceSeconds ?? 0} s after the last update){#if nextRunIn != null},
              next run in {nextRunIn} s{/if}
          </span>
        {/if}
        {#if status && !readOnly}
          <button
            class="btn"
            disabled={savingAuto}
            onclick={() => setAuto(!status?.auto.enabled)}
            title="Applies to this dataset and overrides the server's --auto-reason"
          >
            {status.auto.enabled ? 'Turn auto re-run off' : 'Turn auto re-run on'}
          </button>
          {#if status.auto.source === 'dataset'}
            <button
              class="btn"
              disabled={savingAuto}
              onclick={() => setAuto(null)}
              title="Go back to the server's --auto-reason setting"
            >
              Use server setting
            </button>
          {/if}
        {/if}
        {#if status?.warnings.length}
          <span class="faint">Warnings: {status.warnings.join('; ')}</span>
        {/if}
      </div>
    {/if}
    {#if activeReasonTask || status}
      <ReasoningTelemetry {status} activeTask={activeReasonTask} />
    {/if}
    {#key target}<InferenceSettings
        {target}
        {graphs}
        {status}
        {readOnly}
        {onchanged}
        bind:inputs
      />{/key}
    {#if r && !readOnly}<button
        class="btn sm"
        disabled={busy}
        onclick={() => onstart('Refresh imports', () => api.rerunReasoning(target, true))}
        >Refresh imports</button
      >{/if}
    <div class="profiles" role="radiogroup" aria-label="Reasoning profile">
      {#each [{ v: 'rdfs', l: 'RDFS', d: 'subClassOf, subPropertyOf, domain, range' }, { v: 'owl-rl', l: 'OWL 2 RL', d: 'RDFS plus inverse, symmetric, transitive, sameAs…' }, { v: 'rules', l: 'Custom rules', d: 'Your own rules, Jena rule syntax' }] as const as p (p.v)}
        <label class="opt" class:sel={profile === p.v}>
          <input type="radio" bind:group={profile} value={p.v} />
          <span><strong>{p.l}</strong><span class="faint">{p.d}</span></span>
        </label>
      {/each}
    </div>
    {#if profile === 'rules'}
      <textarea
        class="textarea"
        rows="7"
        bind:value={rules}
        spellcheck="false"
        aria-label="Custom rules"></textarea>
    {/if}
    <div class="row">
      <button class="btn" onclick={dropInf} disabled={dropping || !r || readOnly}>
        {#if dropping}<span class="spinner"></span>{:else}<Icon name="trash" size={13} />{/if} Drop inferences
      </button>
      <span class="spacer"></span>
      <button
        class="btn primary"
        disabled={busy ||
          readOnly ||
          inputs?.invalid ||
          (inputs && !validImportLimit(inputs.maxImports)) ||
          (profile === 'rules' && !rules.trim())}
        onclick={() => onstart('Reasoning', () => api.reason(target, profile, rules, inputs))}
      >
        <Icon name="wand" size={14} /> Materialize inferences
      </button>
    </div>
  </div>
  <DiagnosticsPanel {name} {branch} hasInferences={!!r} {stale} {prefixes} {explore} {canWrite} />
</section>

<style>
  .reason {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 12px;
  }
  .status {
    display: grid;
    gap: 6px;
    padding: 8px 10px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    font-size: var(--fs-sm);
  }
  .status.stale {
    border-color: color-mix(in srgb, var(--warn) 45%, transparent);
    background: color-mix(in srgb, var(--warn) 6%, transparent);
  }
  .rerun {
    justify-self: start;
  }
  .reason > .row {
    flex-wrap: wrap;
  }
  /* three choices side by side where each has room, one under another in a side column */
  .profiles {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
    gap: 8px;
  }
  .opt {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    padding: 8px 10px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    cursor: pointer;
    font-size: var(--fs-sm);
  }
  .opt > span {
    display: grid;
    gap: 2px;
  }
  .opt.sel {
    border-color: var(--iri);
    background: color-mix(in srgb, var(--iri) 6%, transparent);
  }
  .opt input {
    margin-top: 2px;
    accent-color: var(--iri);
  }
</style>
