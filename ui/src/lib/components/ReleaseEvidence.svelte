<script lang="ts">
  // What stands behind one state of the release board: the gate's own report, the two commits
  // the answer was read at, the rows that differ, and for a row the statements the merge
  // changes that mention its terms.
  import { app } from '$lib/app.svelte';
  import { onBranch } from '$lib/branches';
  import { fmtInt } from '$lib/format';
  import { STATUS_LABEL, type Cell } from '$lib/release-board';
  import type { ReleaseBoardState } from '$lib/release-board.svelte';
  import { MARK_SIGN, MARK_WORD } from '$lib/rowdiff';
  import DiffLines from './DiffLines.svelte';
  import Icon from './Icon.svelte';
  import RevisionLinks from './RevisionLinks.svelte';
  import TermView from './TermView.svelte';

  let { board, cell, onclose }: { board: ReleaseBoardState; cell: Cell; onclose: () => void } =
    $props();

  const PAGE = 100;
  let shown = $state(PAGE);
  let heading = $state<HTMLHeadingElement>();
  const prefixes = $derived(app.prefixes(board.ds));
  const changes = $derived(cell.comparison?.changes);
  const preview = $derived(board.preview!);

  export function focus() {
    heading?.focus();
  }

  function onkeydown(e: KeyboardEvent) {
    if (e.key !== 'Escape' || e.defaultPrevented) return;
    e.preventDefault();
    onclose();
  }
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<section
  id="release-evidence"
  class="panel evidence"
  aria-labelledby="release-evidence-title"
  {onkeydown}
>
  <div class="panel-head">
    <h2 id="release-evidence-title" tabindex="-1" bind:this={heading}>
      {cell.title}: {STATUS_LABEL[cell.status]}
    </h2>
    <span class="spacer"></span>
    <button class="btn sm ghost" onclick={onclose}><Icon name="x" size={12} /> Close</button>
  </div>
  <div class="panel-body">
    {#if cell.reason}<p>{cell.reason}</p>{/if}

    {#if cell.check}
      <h3>Gate check</h3>
      <dl>
        <dt>Check</dt>
        <dd class="mono">{cell.check}</dd>
        {#if cell.result}
          <dt>Result</dt>
          <dd>
            {cell.result.status}{#if cell.result.severity}, severity {cell.result.severity}{/if}
            {#if cell.result.findings != null}, {fmtInt(cell.result.findings)} findings{/if}
            {#if cell.result.code}({cell.result.code}){/if}
          </dd>
        {/if}
      </dl>
      {#if cell.result?.messages?.length || cell.result?.notes?.length}
        <ul>
          {#each cell.result?.messages ?? [] as m}<li>{m}</li>{/each}
          {#each cell.result?.notes ?? [] as n}<li>{n.severity}: {n.message}</li>{/each}
        </ul>
      {/if}
    {/if}

    {#if cell.read}
      <h3>Compared answers</h3>
      <dl>
        <dt>Before</dt>
        <dd>
          <span class="mono at">{preview.target.branch}@{preview.target.seq}</span>
          <RevisionLinks ds={board.ds} branch={preview.target.branch} seq={preview.target.seq} />
        </dd>
        <dt>After</dt>
        <dd>
          <span class="mono at">{preview.source.branch}@{preview.source.seq}</span>
          <RevisionLinks ds={board.ds} branch={preview.source.branch} seq={preview.source.seq} />
        </dd>
        <dt>Stored query</dt>
        <dd>
          <span class="mono">{cell.read.name}</span>, version {cell.read.version}
          {#if cell.read.digest}<code class="digest">{cell.read.digest}</code>{/if}
        </dd>
      </dl>
      {#if cell.status === 'comparing'}
        <p class="faint row"><span class="spinner"></span> Comparing the answers…</p>
      {:else if !cell.comparison}
        <p class="faint">These answers have not been compared.</p>
        <button class="btn sm" onclick={() => board.compareCell(cell.key)}>Compare now</button>
      {:else}
        {#if cell.comparison.reason !== cell.reason}<p>{cell.comparison.reason}</p>{/if}
        {#if cell.comparison.status === 'unavailable'}
          <button class="btn sm" onclick={() => board.compareCell(cell.key)}>Compare again</button>
        {/if}
      {/if}
    {/if}

    {#if changes}
      <h3>Changed rows</h3>
      <div class="table-scroll rows">
        <table class="data" aria-label="Changed rows of {cell.title}">
          <thead>
            <tr>
              <th scope="col">Change</th>
              {#each changes.vars as v (v)}<th scope="col" class="mono">{v}</th>{/each}
              <th scope="col">Support</th>
            </tr>
          </thead>
          <tbody>
            {#each changes.rows.slice(0, shown) as row, i (i)}
              {@const open = board.evidenceRow === i}
              <tr class={changes.marks[i]}>
                <td>
                  <span aria-hidden="true">{MARK_SIGN[changes.marks[i]]}</span>
                  {MARK_WORD[changes.marks[i]]}
                </td>
                {#each changes.vars as v, j (v)}
                  <td><TermView term={row[j]} {prefixes} /></td>
                {/each}
                <td>
                  <button
                    class="btn sm ghost"
                    aria-expanded={open}
                    aria-label="Changed statements for row {i + 1}"
                    onclick={() => (open ? board.closeRow() : board.openRow(i))}>Statements</button
                  >
                </td>
              </tr>
              {#if open && board.evidence}
                {@const e = board.evidence}
                <tr class="support">
                  <td colspan={changes.vars.length + 2}>
                    {#if e.state === 'loading'}
                      <span class="faint row"><span class="spinner"></span> Reading…</span>
                    {:else if e.state !== 'ready'}
                      <p role="alert">
                        {e.state === 'unauthorized'
                          ? 'You may not read the changed statements.'
                          : 'The changed statements could not be read.'}
                        {e.message}
                      </p>
                    {:else if !e.value.quads.length}
                      <p>
                        No changed statement names a term of this row. The change comes through
                        statements that the answer does not show, as in a longer join or a count.
                      </p>
                    {:else}
                      <p class="faint">
                        {fmtInt(e.value.total)}
                        {e.value.total === 1
                          ? 'changed statement names'
                          : 'changed statements name'}
                        a term of this row. They are related changes and not a proof of the row.
                        {#if e.value.total > e.value.quads.length}
                          The first {fmtInt(e.value.quads.length)} are listed.
                        {/if}
                      </p>
                      <DiffLines
                        quads={e.value.quads}
                        total={e.value.total}
                        label="Changed statements"
                        ds={onBranch(board.ds, preview.source.branch)}
                        at="commit:{preview.source.seq}"
                      />
                    {/if}
                  </td>
                </tr>
              {/if}
            {/each}
          </tbody>
        </table>
      </div>
      {#if changes.rows.length > shown}
        <p class="row">
          <span class="faint">{fmtInt(shown)} of {fmtInt(changes.rows.length)} changed rows</span>
          <button class="btn sm" onclick={() => (shown += PAGE)}>Show more rows</button>
        </p>
      {/if}
    {/if}
  </div>
</section>

<style>
  .evidence h3 {
    margin: 14px 0 6px;
    font-size: var(--fs-sm);
  }
  .evidence p,
  .evidence ul {
    margin: 0 0 8px;
    font-size: var(--fs-sm);
    overflow-wrap: anywhere;
  }
  dl {
    display: grid;
    grid-template-columns: max-content minmax(0, 1fr);
    gap: 4px 14px;
    margin: 0 0 8px;
    font-size: var(--fs-sm);
  }
  dt {
    color: var(--text-2);
  }
  dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .at {
    margin-right: 8px;
  }
  .digest {
    display: block;
    font-size: var(--fs-xs);
    color: var(--text-3);
  }
  .rows {
    max-height: 480px;
    overflow: auto;
  }
  table.data {
    font-size: var(--fs-sm);
  }
  table.data td {
    vertical-align: top;
  }
  tr.added > td:first-child {
    color: var(--added);
  }
  tr.removed > td:first-child {
    color: var(--removed);
  }
  table.data .support td {
    background: var(--surface-2);
  }
</style>
