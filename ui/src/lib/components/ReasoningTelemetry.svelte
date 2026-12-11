<script lang="ts">
  import type { ReasoningStatus, Task } from '$lib/api';
  import { fmtBytes, fmtInt, fmtMs } from '$lib/format';
  import type { Classification } from '$lib/ontology';
  import { buildClassificationTelemetry, materializationCompleteness } from '$lib/reasoning-ux';
  import Icon from './Icon.svelte';

  let {
    classification = null,
    status = null,
    activeTask = null,
    compact = false,
  }: {
    /** Optional OWL classification result with per-stage timing stats. */
    classification?: Classification | null;
    /** Optional dataset materialization status (`GET /$/reason/{ds}`). */
    status?: ReasoningStatus | null;
    /** Optional live running reasoning task from `GET /$/tasks`. */
    activeTask?: Task | null;
    compact?: boolean;
  } = $props();

  const classTel = $derived(classification ? buildClassificationTelemetry(classification) : null);
  const matBadge = $derived(status ? materializationCompleteness(status) : null);
  const run = $derived(status?.run ?? null);

  const badgeIcon = (tone: 'ok' | 'warn' | 'danger' | 'info') =>
    tone === 'ok' ? 'check' : tone === 'info' ? 'info' : 'alert';
</script>

{#if activeTask || classTel || status}
  <section
    class="telemetry"
    class:compact
    aria-label="Reasoning telemetry"
    data-testid="reasoning-telemetry"
  >
    {#if activeTask}
      <div class="live-task" role="status">
        <span class="spinner"></span>
        <span class="badge iri">Running</span>
        <span class="msg">{activeTask.message || 'Materializing inferences…'}</span>
        {#if activeTask.progress != null}
          <span class="mono small faint">{Math.round(activeTask.progress * 100)}%</span>
        {/if}
      </div>
    {/if}

    {#if classTel}
      <div class="row-top">
        <span
          class="badge {classTel.completeness.tone}"
          title={classTel.completeness.detail}
          data-testid="completeness-badge"
        >
          <Icon name={badgeIcon(classTel.completeness.tone)} size={12} />
          {classTel.completeness.label}
        </span>
        <span class="badge mono">{classTel.tier}</span>
        {#if classTel.incremental}
          <span class="badge">Incremental</span>
        {/if}
        <span
          class="mono small reason-ms"
          data-testid="reason-ms"
          title="Total reasoning time across stages"
        >
          reason_ms: <strong>{fmtMs(classTel.totalMs)}</strong>
        </span>
      </div>

      {#if classTel.stages.length > 0}
        <div class="stage-bar" role="img" aria-label="Reasoning stage breakdown">
          {#each classTel.stages as st (st.key)}
            <span
              class="seg"
              style:width="{Math.max(st.pct, 3)}%"
              style:background={st.color}
              title="{st.label}: {fmtMs(st.ms)} ({Math.round(st.pct)}%)"
            ></span>
          {/each}
        </div>
        <div class="stage-legend">
          {#each classTel.stages as st (st.key)}
            <span class="st-item mono">
              <i class="dot" style:background={st.color}></i>
              {st.label} <strong>{fmtMs(st.ms)}</strong>
            </span>
          {/each}
        </div>
      {/if}

      {#if !compact && (classTel.contexts != null || classTel.conclusions != null || classTel.estimatedBytes != null || classTel.threads != null)}
        <div class="meta-chips faint mono small">
          {#if classTel.contexts != null}
            <span>{fmtInt(classTel.contexts)} contexts</span>
          {/if}
          {#if classTel.conclusions != null}
            <span>{fmtInt(classTel.conclusions)} conclusions</span>
          {/if}
          {#if classTel.threads != null && classTel.threads > 0}
            <span>{classTel.threads} {classTel.threads === 1 ? 'thread' : 'threads'}</span>
          {/if}
          {#if classTel.estimatedBytes != null && classTel.estimatedBytes > 0}
            <span>{fmtBytes(classTel.estimatedBytes)} est.</span>
          {/if}
        </div>
      {/if}
    {/if}

    {#if status && matBadge}
      <div class="row-top">
        <span
          class="badge {matBadge.tone}"
          title={matBadge.detail}
          data-testid="materialization-completeness-badge"
        >
          <Icon name={badgeIcon(matBadge.tone)} size={12} />
          {matBadge.label}
        </span>
        <span class="badge mono">{status.profile}</span>
        {#if run}
          <span class="badge" title={run.fallback ? `Fallback to full: ${run.fallback}` : ''}>
            {run.method}
          </span>
        {/if}
        <span class="mono small faint">{fmtInt(status.inferred)} inferred triples</span>
      </div>

      {#if run}
        <div class="meta-chips mono small">
          {#if run.inferredAdded > 0 || run.inferredRemoved > 0}
            <span class="ok-txt">+{fmtInt(run.inferredAdded)} added</span>
            {#if run.inferredRemoved > 0}
              <span class="warn-txt">−{fmtInt(run.inferredRemoved)} removed</span>
            {/if}
          {/if}
          {#if run.peakBytes && run.peakBytes > 0}
            <span class="faint">peak {fmtBytes(run.peakBytes)}</span>
          {/if}
          {#if run.baseScans && run.baseScans > 0}
            <span class="faint">{fmtInt(run.baseScans)} index scans</span>
          {/if}
          {#if run.threads && run.threads > 0}
            <span class="faint">{run.threads} {run.threads === 1 ? 'thread' : 'threads'}</span>
          {/if}
          {#if run.changes}
            <span class="faint">
              delta: {fmtInt(run.changes.checked)} checked · {fmtInt(run.changes.derived)} derived ({run
                .changes.source})
            </span>
          {/if}
        </div>
        {#if run.fallback}
          <p class="faint small fallback">Full recompute fallback: {run.fallback}</p>
        {/if}
        {#if run.ruleGroups && run.ruleGroups.length > 0}
          <div class="meta-chips faint mono small">
            <span>Rule groups:</span>
            {#each run.ruleGroups as g, i (i)}
              <span>
                #{i + 1} ({g.rules} rules, {g.rounds}
                {g.rounds === 1 ? 'round' : 'rounds'})
              </span>
            {/each}
          </div>
        {/if}
      {/if}
    {/if}
  </section>
{/if}

<style>
  .telemetry {
    display: grid;
    gap: 7px;
    padding: 8px 10px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface-2);
    font-size: var(--fs-xs);
  }
  .telemetry.compact {
    padding: 6px 8px;
    gap: 5px;
  }
  .live-task {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    padding-bottom: 5px;
    border-bottom: 1px solid var(--border);
  }
  .msg {
    color: var(--text);
  }
  .row-top {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
  }
  .reason-ms {
    margin-left: auto;
    color: var(--text-2);
  }
  .stage-bar {
    display: flex;
    height: 6px;
    border-radius: 999px;
    overflow: hidden;
    background: var(--border);
    gap: 1px;
  }
  .seg {
    height: 100%;
    min-width: 3px;
  }
  .stage-legend {
    display: flex;
    flex-wrap: wrap;
    gap: 6px 12px;
    color: var(--text-2);
  }
  .st-item {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
  .dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    display: inline-block;
  }
  .meta-chips {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 10px;
  }
  .ok-txt {
    color: var(--ok);
  }
  .warn-txt {
    color: var(--warn);
  }
  .fallback {
    margin: 0;
  }
  .badge.ok {
    color: var(--ok);
    background: var(--ok-soft);
  }
  .badge.warn {
    color: var(--warn);
    background: color-mix(in srgb, var(--warn) 14%, transparent);
  }
  .badge.danger {
    color: var(--danger);
    background: var(--danger-soft);
  }
  .badge.info,
  .badge.iri {
    color: var(--iri);
    background: color-mix(in srgb, var(--iri) 12%, transparent);
  }
</style>
