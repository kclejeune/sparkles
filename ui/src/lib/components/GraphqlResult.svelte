<script lang="ts">
  // The answer to a GraphQL request: its status, time and commit, the errors with the place
  // each one names, and the response as JSON, as a table of each list, or as the SPARQL that
  // ran. A mutation shows its commit receipt even when the reads after the commit failed.
  import { base } from '$app/paths';
  import { fmtInt, fmtMs } from '$lib/format';
  import { cellText, dataTables } from '$lib/graphql';
  import type { Shown } from '$lib/graphql-page.svelte';
  import { splitTarget, MAIN } from '$lib/branches';
  import Icon from './Icon.svelte';

  let {
    answer,
    onlocate,
  }: {
    answer: Shown;
    /** Show the line of an error in the document. */
    onlocate: (line: number, column?: number) => void;
  } = $props();

  /** The most text of a response, and rows of a table, that the page draws. */
  const TEXT = 200_000;
  const ROWS = 200;

  let view = $state<'json' | 'table' | 'plan'>('json');
  let copied = $state(false);
  const text = $derived(JSON.stringify(answer.body, null, 2));
  const tables = $derived(dataTables(answer.data));
  const shown = $derived(
    (view === 'table' && !tables.length) || (view === 'plan' && !answer.plan) ? 'json' : view,
  );
  const views = $derived([
    { id: 'json' as const, label: 'JSON', off: false, title: 'The whole response' },
    {
      id: 'table' as const,
      label: 'Table',
      off: !tables.length,
      title: tables.length ? 'The rows of each list' : 'The response lists no objects',
    },
    {
      id: 'plan' as const,
      label: 'SPARQL',
      off: !answer.plan,
      title: answer.plan
        ? 'The queries the request ran as'
        : 'Run with Show SPARQL to see the queries',
    },
  ]);
  const receipt = $derived(answer.receipt);
  const wrote = $derived(answer.operation.kind === 'mutation');
  const place = $derived(splitTarget(answer.target));
  const facts = $derived(
    [
      `HTTP ${answer.status}`,
      fmtMs(answer.ms),
      ...(!receipt && answer.commit !== null ? [`read at commit ${fmtInt(answer.commit)}`] : []),
    ].join(' · '),
  );
  const committed = $derived.by(() => {
    if (!receipt) return '';
    const { seq, inserted, deleted } = receipt.commit;
    const counts =
      inserted === undefined || deleted === undefined
        ? ''
        : `: ${fmtInt(inserted)} added, ${fmtInt(deleted)} removed`;
    return `Commit ${fmtInt(seq)} on ${receipt.branch ?? place.branch}${counts}.`;
  });
  const commitHref = $derived(
    `${base}/datasets/${encodeURIComponent(place.name)}?commit=${receipt?.commit.seq}${place.branch === MAIN ? '' : `&branch=${encodeURIComponent(place.branch)}`}`,
  );

  async function copy() {
    await navigator.clipboard.writeText(text);
    copied = true;
    setTimeout(() => (copied = false), 1500);
  }
</script>

<section class="panel" aria-label="Result">
  <div class="panel-head">
    <h2>Result</h2>
    <span class="badge {answer.errors.length ? 'danger' : 'ok'}"
      >{answer.errors.length
        ? `${answer.errors.length} ${answer.errors.length === 1 ? 'error' : 'errors'}`
        : 'OK'}</span
    >
    <span class="faint small">{facts}</span>
    <span class="spacer"></span>
    <span class="segmented" role="radiogroup" aria-label="Result view">
      {#each views as v (v.id)}
        <button
          type="button"
          role="radio"
          aria-checked={shown === v.id}
          disabled={v.off}
          title={v.title}
          onclick={() => (view = v.id)}>{v.label}</button
        >
      {/each}
    </span>
    <button class="btn sm ghost" type="button" onclick={copy}
      ><Icon name="copy" size={13} /> {copied ? 'Copied' : 'Copy'}</button
    >
  </div>
  <div class="panel-body body">
    {#if receipt}
      <p class="receipt" role="status">
        <Icon name="check" size={14} />
        {committed}
        <a href={commitHref}>Show the commit</a>
      </p>
      {#if answer.errors.length}
        <p class="warn-text" role="alert">
          The write is committed. Only reading the selected fields afterwards failed, so do not run
          the mutation again.
        </p>
      {/if}
    {:else if wrote}
      <p class="muted" role="status">
        {answer.errors.length ? 'Nothing was committed.' : 'The request changed nothing.'}
      </p>
    {/if}
    {#if answer.errors.length}
      <ul class="errors" role="alert" aria-label="Errors">
        {#each answer.errors as e, i (i)}
          <li class="error-box">
            <span>{e.message}</span>
            <span class="where small">
              {#if e.code}<span class="mono">{e.code}</span>{/if}
              {#if e.path}<span>at <span class="mono">{e.path}</span></span>{/if}
              {#if e.line}
                <button
                  type="button"
                  class="btn sm ghost"
                  onclick={() => onlocate(e.line!, e.column)}
                  >Line {e.line}{e.column ? `, column ${e.column}` : ''}</button
                >
              {/if}
            </span>
          </li>
        {/each}
      </ul>
    {/if}
    {#if shown === 'json'}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex (a scrolling region takes the focus) -->
      <pre class="mono" tabindex="0" role="region" aria-label="Response as JSON">{text.slice(
          0,
          TEXT,
        )}</pre>
      {#if text.length > TEXT}
        <p class="faint small">
          The first {fmtInt(TEXT)} of {fmtInt(text.length)} characters. Copy takes the whole response.
        </p>
      {/if}
    {:else if shown === 'table'}
      {#each tables as t (t.name)}
        <h3 class="mono">{t.name} <span class="badge">{fmtInt(t.rows.length)}</span></h3>
        {#if t.rows.length}
          <div class="table-scroll">
            <table class="data" aria-label={t.name}>
              <thead
                ><tr
                  >{#each t.columns as c (c)}<th>{c}</th>{/each}</tr
                ></thead
              >
              <tbody>
                {#each t.rows.slice(0, ROWS) as row, i (i)}
                  <tr
                    >{#each t.columns as c (c)}<td class:faint={row[c] == null}
                        >{row[c] === null ? 'null' : cellText(row[c])}</td
                      >{/each}</tr
                  >
                {/each}
              </tbody>
            </table>
          </div>
          {#if t.rows.length > ROWS}
            <p class="faint small">The first {ROWS} of {fmtInt(t.rows.length)} rows.</p>
          {/if}
        {:else}<p class="muted">No rows.</p>{/if}
      {/each}
    {:else if answer.plan}
      <p class="muted small">
        The request ran as {answer.plan.length}
        SPARQL {answer.plan.length === 1 ? 'query' : 'queries'}{#if answer.timing}, with {fmtMs(
            answer.timing.groupsMs ?? 0,
          )} of queries and {fmtMs(answer.timing.assembleMs ?? 0)} of assembly{/if}.
      </p>
      {#each answer.plan as g (g.group)}
        <details open={answer.plan.length < 4}>
          <summary
            ><span class="mono">{g.path}</span>
            <span class="faint small"
              >{g.kind}{g.skipped
                ? ' · skipped'
                : `${g.rows === undefined ? '' : ` · ${fmtInt(g.rows)} rows`}${g.ms === undefined ? '' : ` · ${fmtMs(g.ms)}`}`}</span
            ></summary
          >
          <pre class="mono">{g.sparql}</pre>
        </details>
      {/each}
    {/if}
  </div>
</section>

<style>
  .body {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--sp-3);
  }
  .receipt {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-1);
  }
  .errors {
    display: grid;
    gap: var(--sp-2);
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .errors li {
    display: grid;
    gap: var(--sp-1);
    overflow-wrap: anywhere;
  }
  .where {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-1) var(--sp-3);
    color: var(--text-2);
  }
  pre {
    margin: 0;
    max-height: 560px;
    overflow: auto;
    font-size: var(--fs-sm);
    line-height: 1.5;
    color: var(--text);
  }
  pre:focus-visible {
    outline: none;
    box-shadow: var(--focus);
  }
  details pre {
    padding: var(--sp-2) var(--sp-3);
    border-radius: var(--r);
    background: var(--surface-2);
  }
  summary {
    padding: var(--sp-1) 0;
    cursor: pointer;
  }
  td {
    overflow-wrap: anywhere;
  }
</style>
