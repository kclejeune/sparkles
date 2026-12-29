<script lang="ts">
  import ValidationQueue from '$components/ValidationQueue.svelte';
  import { rejectionText } from '$lib/validation-queue';
  import { onMount } from 'svelte';
  import * as api from '$lib/api';
  import { onBranch } from '$lib/branches';
  import { fmtInt, fmtMs, fmtRelative } from '$lib/format';
  import { displayIri, type PrefixMap } from '$lib/rdf';
  import { LatestRun } from '$lib/supersede';
  import { baselineBadge, checkLine, fallbackText, firstResult } from '$lib/write-validation';
  import { poll, type PollRetry } from '$lib/poll';
  import Icon from './Icon.svelte';
  import ValidationConfigForm from './ValidationConfigForm.svelte';
  import { toasts } from '$lib/app.svelte';

  let {
    name,
    branch = null,
    prefixes,
    refreshKey = 0,
    canEdit = false,
    onchange,
  }: {
    name: string;
    /** The branch to work on (null: `main`). */
    branch?: string | null;
    prefixes: PrefixMap;
    /** Bump to reload the status (data changed). */
    refreshKey?: number;
    canEdit?: boolean;
    /** The guard was set or removed. */
    onchange?: () => void;
  } = $props();

  const target = $derived(onBranch(name, branch));

  type Loaded = { kind: 'on'; v: api.WriteValidation } | { kind: 'off' } | { kind: 'unsupported' };

  let response = $state<{ target: string; value: Loaded } | null>(null);
  let failure = $state<{ target: string; message: string } | null>(null);
  const loaded = $derived(response?.target === target ? response.value : null);
  const error = $derived(failure?.target === target ? failure.message : null);
  let now = $state(Date.now());
  let editing = $state(false);
  let disabling = $state(false);
  $effect(() => {
    void target;
    editing = false;
  });

  async function disable() {
    if (loaded?.kind !== 'on') return;
    const captured = target;
    disabling = true;
    try {
      await api.removeWriteValidation(captured);
      if (captured === target) {
        editing = false;
        onchange?.();
        await load();
      }
      toasts.push('success', 'Write validation disabled');
    } catch (e) {
      toasts.error('Could not disable validation', e);
    } finally {
      disabling = false;
    }
  }
  const runs = new LatestRun();

  async function load(retry?: PollRetry) {
    const owns = runs.claim('validation');
    const captured = target;
    try {
      const v = await api.writeValidation(captured, undefined, retry);
      if (!owns() || captured !== target) return;
      response = { target: captured, value: v ? { kind: 'on', v } : { kind: 'off' } };
      failure = null;
    } catch (e) {
      if (!owns() || captured !== target) return;
      if (e instanceof api.ApiError && (e.status === 404 || e.status === 501)) {
        response = { target: captured, value: { kind: 'unsupported' } };
        failure = null;
      } else {
        response = null;
        failure = { target: captured, message: api.errorMessage(e) };
      }
    }
  }

  $effect(() => {
    void target;
    void refreshKey;
    void load();
  });

  let panel = $state<HTMLElement>();

  onMount(() => {
    // relative times only: no request
    const t = setInterval(() => (now = Date.now()), 10_000);
    // other clients write too: follow the counters while the panel is on screen, less and
    // less often while they do not move
    let last = '';
    const p = poll(
      async (retry) => {
        await load(retry);
        const counters = JSON.stringify(loaded?.kind === 'on' ? loaded.v.status : null);
        const changed = last !== '' && counters !== last;
        last = counters;
        return changed;
      },
      {
        interval: 10_000,
        maxIdle: 120_000,
        when: () => loaded?.kind === 'on',
        target: () => panel,
        immediate: false,
      },
    );
    return () => {
      clearInterval(t);
      p.stop();
    };
  });

  const installed = $derived(loaded?.kind === 'on' ? loaded.v : null);
  const combined = $derived(installed?.language === 'combined' ? installed : null);
  const v = $derived(installed?.language !== 'combined' ? installed : null);
  const st = $derived(v?.status ?? null);
  const badge = $derived(st ? baselineBadge(st.baseline) : null);
  const iri = (s: string) => {
    const x = s.startsWith('<') && s.endsWith('>') ? s.slice(1, -1) : s;
    return /^[a-z][a-z0-9+.-]*:/i.test(x) ? displayIri(x, prefixes) : x;
  };
  const counters = $derived(
    st
      ? (['passed', 'warned', 'rejected', 'skipped', 'bypassed'] as const).map(
          (k) => [k, st.counters[k] ?? 0] as const,
        )
      : [],
  );
</script>

<section class="panel" bind:this={panel}>
  <div class="panel-head">
    <h2>Write-time validation</h2>
    <span class="spacer"></span>
    {#if canEdit && loaded && loaded.kind !== 'unsupported'}
      <button class="btn sm" disabled={disabling} onclick={() => (editing = !editing)}
        >{editing ? 'Cancel' : v ? 'Configure' : 'Configure validation'}</button
      >
      {#if installed}<button class="btn ghost sm" disabled={disabling} onclick={disable}
          >{disabling ? 'Disabling…' : 'Disable'}</button
        >{/if}
    {/if}
    {#if v}
      <span class="badge {v.config.mode === 'reject' ? 'iri' : ''}" title="Mode">
        {v.config.mode}
      </span>
      <span class="badge">{v.language === 'shex' ? 'ShEx' : 'SHACL'}</span>
      {#if badge}
        <span class="badge {badge.cls}">
          <Icon name={badge.cls === 'ok' ? 'check' : 'alert'} size={12} />
          {badge.label}
        </span>
      {/if}
    {/if}
  </div>
  <div class="panel-body wv">
    {#if error}
      <p class="faint">Could not load the validation status: {error}</p>
    {:else if !loaded}
      <p class="faint"><span class="spinner"></span> Loading…</p>
    {:else if loaded.kind === 'unsupported'}
      <p class="faint">This server does not support write-time validation.</p>
    {:else if loaded.kind === 'off'}
      <p class="faint">
        Writes are not validated.{#if canEdit}{' '}Configure validation to warn about or reject
          invalid writes.{/if}
      </p>
    {:else if combined}
      <dl class="facts">
        {#each combined.status.guards as section (section.language)}
          <div>
            <dt>{section.language === 'shex' ? 'ShEx' : 'SHACL'}</dt>
            <dd>
              {section.status.mode} · {fmtInt(section.status.shapeCount)} shapes
              {#if section.status.baseline?.conforms != null}
                · {fmtInt(section.status.baseline.blocking)} blocking at commit
                {section.status.baseline.commit}
              {/if}
              {@render rejections(section.status)}
            </dd>
          </div>
        {/each}
      </dl>
    {:else if v && st}
      <dl class="facts">
        <div>
          <dt>Results at the head</dt>
          <dd>
            {#if st.baseline && st.baseline.conforms !== null}
              {fmtInt(st.baseline.bySeverity.violation)} violations ·
              {fmtInt(st.baseline.bySeverity.warning)} warnings ·
              {fmtInt(st.baseline.bySeverity.info)} infos
              <span class="faint">at commit {st.baseline.commit}</span>
            {:else}
              <span class="faint">Unknown: the next validated write runs a full validation</span>
            {/if}
          </dd>
        </div>
        <div>
          <dt>Decides on</dt>
          <dd>
            {#if v.language === 'shex'}
              every nonconformant association{#if v.config.baseline === 'grandfather'}, new ones
                only (grandfather){/if}
            {:else}
              results at or above <strong>{v.config.threshold ?? 'violation'}</strong
              >{#if v.config.baseline === 'grandfather'}, new ones only (grandfather){/if}
            {/if}
          </dd>
        </div>
        <div>
          <dt>Shapes</dt>
          <dd>
            {fmtInt(st.shapeCount)}
            {#if st.incremental}
              <span class="faint">
                · {fmtInt(st.incremental.localShapes)} validated incrementally
                {#if st.incremental.fullShapes.length}
                  · {fmtInt(st.incremental.fullShapes.length)} in full on every write
                {/if}
              </span>
            {:else if st.associations != null}
              <span class="faint">· {fmtInt(st.associations)} associations</span>
            {/if}
          </dd>
        </div>
        <div>
          <dt>Last full validation</dt>
          <dd>{st.lastFullMillis != null ? fmtMs(st.lastFullMillis) : '—'}</dd>
        </div>
        {#if st.lastCheck}
          <div>
            <dt>Last validated write</dt>
            <dd>
              <span
                class="badge sm {st.lastCheck.status === 'rejected'
                  ? 'danger'
                  : st.lastCheck.status === 'warned'
                    ? 'warn'
                    : 'ok'}">{st.lastCheck.status}</span
              >
              {checkLine(st.lastCheck)}
              <span class="faint">· {fmtRelative(st.lastCheck.time, now)}</span>
            </dd>
          </div>
        {/if}
        <div>
          <dt>Since the server started</dt>
          <dd class="counters">
            {#each counters as [k, n] (k)}
              <span><strong>{fmtInt(n)}</strong> {k}</span>
            {/each}
          </dd>
        </div>
      </dl>
      {#if st.incremental?.fullShapes.length}
        <details class="full">
          <summary class="faint">Shapes validated in full on every write</summary>
          <ul>
            {#each st.incremental.fullShapes as f (f.shape)}
              <li>
                <code>{iri(f.shape)}</code> <span class="faint">({fallbackText(f.reason)})</span>
              </li>
            {/each}
          </ul>
        </details>
      {/if}
      {#if st.warnings.length}
        <ul class="warnings">
          {#each st.warnings as w (w)}
            <li><Icon name="alert" size={12} /> {w}</li>
          {/each}
        </ul>
      {/if}
      {@render rejections(st)}
    {/if}
    {#if editing && canEdit && loaded && loaded.kind !== 'unsupported'}
      {#key target}
        <ValidationConfigForm
          {target}
          current={installed}
          {prefixes}
          oncancel={() => (editing = false)}
          onsaved={(savedTarget) => {
            if (savedTarget === target) {
              editing = false;
              onchange?.();
              void load();
            }
          }}
        />
      {/key}
    {/if}
  </div>
</section>

{#snippet rejections(st: api.WriteValidationStatus)}
  {#if st.recentRejections?.length}
    <ValidationQueue items={st.recentRejections} text={rejectionText} label="rejected writes"
      >{#snippet children(visible)}<div class="table-wrap">
          <table class="table">
            <caption class="faint">Recently rejected writes</caption>
            <thead>
              <tr><th>When</th><th>Write</th><th>Blocking</th><th>First result</th></tr>
            </thead>
            <tbody>
              {#each visible as r, i (i)}
                {@const f = firstResult(r)}
                <tr>
                  <td title={r.time}>{fmtRelative(r.time, now)}</td>
                  <td>{r.kind} <span class="faint">({r.strategy})</span></td>
                  <td>
                    {fmtInt(r.introduced ?? r.blocking)}{#if r.introduced != null}
                      <span class="faint"> new</span>{/if}
                  </td>
                  <td class="first">
                    {#if f}<code>{iri(f.shape)}</code> at
                      <code>{iri(f.node)}</code>{:else}—{/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>{/snippet}</ValidationQueue
    >
  {/if}
{/snippet}

<style>
  .wv {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 10px;
    font-size: var(--fs-sm);
  }
  .facts {
    display: grid;
    gap: 6px;
    margin: 0;
  }
  .facts > div {
    display: grid;
    grid-template-columns: 11rem minmax(0, 1fr);
    gap: 8px;
  }
  .facts dt {
    color: var(--text-2);
  }
  .facts dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .counters {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 12px;
  }
  .badge.sm {
    font-size: var(--fs-xs, 11px);
    padding: 0 6px;
  }
  .warnings,
  .full ul {
    margin: 0;
    padding-left: 1.1rem;
  }
  .warnings {
    list-style: none;
    padding: 0;
    color: var(--warn);
  }
  .table-wrap {
    overflow-x: auto;
  }
  caption {
    text-align: left;
    padding-bottom: 4px;
  }
  .first {
    overflow-wrap: anywhere;
  }
  @media (max-width: 760px) {
    .facts > div {
      grid-template-columns: minmax(0, 1fr);
      gap: 0;
    }
  }
</style>
