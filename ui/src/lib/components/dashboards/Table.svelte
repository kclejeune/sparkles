<script lang="ts">
  import { resolve } from '$app/paths';
  import { text, type Frame } from '$lib/dashboards';
  import { toSparql } from '$lib/rdf';
  let {
    data,
    ds,
    branch,
    triples = false,
  }: { data: Frame; ds: string; branch: string; triples?: boolean } = $props();
  let filter = $state(''),
    offset = $state(0),
    sort = $state(-1),
    dir = $state(1);
  const rows = $derived.by(() => {
    const filtered = data.rows.filter(
      (row) => !filter || row.some((t) => text(t).toLowerCase().includes(filter.toLowerCase())),
    );
    return sort < 0
      ? filtered
      : filtered.sort(
          (a, b) => dir * text(a[sort]).localeCompare(text(b[sort]), undefined, { numeric: true }),
        );
  });
  function download(ext: string) {
    const csv = (x: string) =>
      '"' + (/^[=+@\-\t\r]/.test(x) ? "'" : '') + x.replaceAll('"', '""') + '"';
    const body =
      ext === 'json'
        ? JSON.stringify({ columns: data.cols, rows })
        : ext === 'ttl'
          ? rows.map((row) => row.map((t) => (t ? toSparql(t) : '')).join(' ') + ' .').join('\n')
          : [data.cols, ...rows.map((row) => row.map(text))]
              .map((r) => r.map(csv).join(','))
              .join('\r\n');
    const a = document.createElement('a');
    a.href = URL.createObjectURL(new Blob([body], { type: 'text/plain' }));
    a.download = 'results.' + ext;
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 1000);
  }
</script>

<div class="row">
  <input
    class="input"
    placeholder="Filter rows"
    aria-label="Filter rows"
    bind:value={filter}
    oninput={() => (offset = 0)}
  />
  <button class="btn sm" disabled={!offset} onclick={() => (offset -= 25)}>Previous</button>
  <span>{rows.length ? offset + 1 : 0}–{Math.min(offset + 25, rows.length)} of {rows.length}</span>
  <button class="btn sm" disabled={offset + 25 >= rows.length} onclick={() => (offset += 25)}
    >Next</button
  >
  {#each triples ? ['csv', 'json', 'ttl'] : ['csv', 'json'] as format}<button
      class="btn ghost sm"
      onclick={() => download(format)}>{format === 'ttl' ? 'Turtle' : format.toUpperCase()}</button
    >{/each}
</div>
<div class="table-scroll">
  <table>
    <thead
      ><tr>
        {#each data.cols as c, i}<th
            aria-sort={sort !== i ? 'none' : dir === 1 ? 'ascending' : 'descending'}
            ><button
              onclick={() => {
                dir = sort === i ? -dir : 1;
                sort = i;
                offset = 0;
              }}>{c} {sort === i ? (dir === 1 ? '↑' : '↓') : ''}</button
            ></th
          >{/each}
      </tr></thead
    ><tbody>
      {#each rows.slice(offset, offset + 25) as row}<tr
          >{#each row as t}<td
              >{#if t?.type === 'uri'}<a
                  href={resolve('/explore') +
                    '?' +
                    new URLSearchParams({ ds, branch, iri: t.value })}>{t.value}</a
                >{:else}{text(t)}{/if}</td
            >{/each}</tr
        >{/each}
    </tbody>
  </table>
</div>

<style>
  .row {
    flex-wrap: wrap;
    margin-block: var(--sp-1-5);
  }
  input {
    max-width: 12rem;
  }
  .table-scroll {
    overflow: auto;
  }
  table {
    width: 100%;
    text-align: left;
  }
  th,
  td {
    padding: var(--sp-1-5);
    border-bottom: 1px solid var(--border);
    max-width: 26rem;
    overflow-wrap: anywhere;
  }
  th {
    background: var(--surface-3);
  }
  th button {
    cursor: pointer;
  }
</style>
