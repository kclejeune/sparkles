<script lang="ts">
  import { select } from '$lib/api';
  import { untrack } from 'svelte';
  import { iriForm } from '$lib/iri-form.svelte';
  import { LabelBatch } from '$lib/label-batch';
  import { labelsOfBindings, type Lit } from '$lib/ontology';
  import { resultLabelsQuery, termIris } from '$lib/result-labels';
  import type { Term } from '$lib/api';
  import { toasts } from '$lib/app.svelte';
  import {
    displayEntity,
    displayIri,
    displayTerm,
    isVectorLiteral,
    toSparql,
    type PrefixMap,
  } from '$lib/rdf';
  import { MARK_SIGN, MARK_WORD, type Mark } from '$lib/rowdiff';
  import { sortedOrder, type SortSpec } from '$lib/table';
  import Icon from './Icon.svelte';
  import TermView from './TermView.svelte';

  let {
    target,
    at,
    vars,
    rows,
    graphColumn = false,
    prefixes,
    onopen,
    cited,
    highlight = null,
    onhover,
    marks,
  }: {
    /** Dataset and branch, and immutable state of the result to label. */
    target?: string;
    at?: string;
    vars: string[];
    rows: (Term | null)[][];
    graphColumn?: boolean;
    prefixes: PrefixMap;
    onopen?: (iri: string) => void;
    /** Rows a summary cites (0-based), marked in the number column. */
    cited?: ReadonlySet<number>;
    /** A row to scroll to and highlight (0-based). */
    highlight?: { row: number } | null;
    /** The row under the pointer (0-based), or null when it leaves the rows. */
    onhover?: (row: number | null) => void;
    /**
     * The change of each row between two states (the time slider's compare mode), parallel
     * to `rows`. A change column shows `+` for an added row and `−` for a removed one, and
     * removed rows are struck through.
     */
    marks?: readonly Mark[];
  } = $props();

  let labels = $state<ReadonlyMap<string, Lit[]>>(new Map());
  let batch = $state.raw<LabelBatch | null>(null);
  $effect(() => {
    const t = target;
    const state = at;
    void rows;
    const mode = iriForm.mode;
    const ctl = new AbortController();
    labels = new Map();
    const b =
      t && mode === 'label'
        ? new LabelBatch(
            async (iris) =>
              labelsOfBindings(
                (await select(t, resultLabelsQuery(iris), {
                  at: state,
                  signal: ctl.signal,
                })) as never,
              ),
            (more) => {
              labels = new Map([...labels, ...more]);
            },
          )
        : null;
    batch = b;
    return () => {
      ctl.abort();
      b?.reset();
    };
  });

  const ROW_H = 26;
  const OVERSCAN = 12;

  let scroller: HTMLDivElement | undefined = $state();
  let scrollTop = $state(0);
  let viewportH = $state(400);
  let sort = $state<SortSpec | null>(null);
  let widths = $state<number[]>([]);

  const entityName = (iri: string) => displayEntity(iri, prefixes, labels.get(iri));

  // Reset sorting and scroll only when the result changes, not when labels arrive.
  $effect(() => {
    void rows;
    sort = null;
    scrollTop = 0;
    if (scroller) scroller.scrollTop = 0;
  });
  $effect(() => {
    widths = vars.map((_, c) => {
      let max = graphColumn && c === 3 ? 'Default graph'.length : vars[c].length + 2;
      const n = Math.min(rows.length, 300);
      for (let i = 0; i < n; i++) {
        const t = rows[i][c];
        // literal suffix as TermView renders it: "@lang" or "^^prefix:local" (smaller font)
        const suffix =
          t?.type === 'literal' && !isVectorLiteral(t)
            ? t['xml:lang']
              ? t['xml:lang'].length + 2
              : t.datatype
                ? Math.ceil((displayIri(t.datatype, prefixes).length + 3) * 0.85)
                : 0
            : 0;
        const len = displayTerm(t, prefixes, entityName).length + suffix;
        if (len > max) max = len;
      }
      return Math.round(Math.min(460, Math.max(90, max * 7.4 + 28)));
    });
  });

  const order = $derived(sortedOrder(rows, sort, prefixes, entityName));

  // scroll a highlighted row into the middle of the view
  $effect(() => {
    const h = highlight;
    if (!h || !scroller) return;
    const pos = order.indexOf(h.row);
    if (pos < 0) return;
    const top = Math.max(0, pos * ROW_H - viewportH / 2 + ROW_H);
    scroller.scrollTop = top;
    scrollTop = top;
  });

  const start = $derived(Math.max(0, Math.floor(scrollTop / ROW_H) - OVERSCAN));
  const end = $derived(
    Math.min(rows.length, Math.ceil((scrollTop + viewportH) / ROW_H) + OVERSCAN),
  );
  const visible = $derived(order.slice(start, end));
  $effect(() => {
    const b = batch;
    const wanted = visible.flatMap((i) => rows[i].flatMap(termIris));
    untrack(() => {
      for (const iri of wanted) b?.want(iri);
    });
  });
  const rnWidth = $derived(Math.max(44, String(rows.length).length * 8 + 20));
  const CHG_W = 34;
  const chgWidth = $derived(marks ? CHG_W : 0);
  const template = $derived(
    `${rnWidth}px ${marks ? `${CHG_W}px ` : ''}${widths.map((w) => `${w}px`).join(' ')} minmax(0, 1fr)`,
  );
  const totalW = $derived(rnWidth + chgWidth + widths.reduce((a, b) => a + b, 0));

  function toggleSort(col: number) {
    if (!sort || sort.col !== col) sort = { col, dir: 1 };
    else if (sort.dir === 1) sort = { col, dir: -1 };
    else sort = null;
  }

  async function copy(t: Term | null) {
    if (!t) return;
    const text = t.type === 'literal' ? t.value : t.type === 'uri' ? t.value : toSparql(t);
    try {
      await navigator.clipboard.writeText(text);
      toasts.push(
        'success',
        'Copied to clipboard',
        text.length > 80 ? text.slice(0, 80) + '…' : text,
        1600,
      );
    } catch (e) {
      toasts.error('Could not copy', e);
    }
  }

  /** Reports the row under the pointer to `onhover`. */
  function hovering(el: HTMLElement) {
    const cb = onhover;
    if (!cb) return;
    const over = (e: PointerEvent) => {
      const ri = (e.target as HTMLElement).closest?.('[data-ri]')?.getAttribute('data-ri');
      cb(ri == null ? null : Number(ri));
    };
    const leave = () => cb(null);
    el.addEventListener('pointerover', over);
    el.addEventListener('pointerleave', leave);
    return () => {
      el.removeEventListener('pointerover', over);
      el.removeEventListener('pointerleave', leave);
    };
  }

  // Column resizing
  function startResize(e: PointerEvent, col: number) {
    e.preventDefault();
    e.stopPropagation();
    const x0 = e.clientX;
    const w0 = widths[col];
    const move = (ev: PointerEvent) => {
      widths[col] = Math.max(60, w0 + ev.clientX - x0);
    };
    const up = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  }
</script>

<div
  class="grid"
  bind:this={scroller}
  bind:clientHeight={viewportH}
  onscroll={(e) => (scrollTop = (e.currentTarget as HTMLDivElement).scrollTop)}
  role="grid"
  aria-rowcount={rows.length + 1}
  aria-colcount={vars.length}
>
  <div class="head" style:grid-template-columns={template} style:min-width="{totalW}px" role="row">
    <div class="cell rn" role="columnheader">#</div>
    {#if marks}
      <div
        class="cell chg"
        role="columnheader"
        title="Added (+) or removed (−) since the earlier state"
      >
        ±
      </div>
    {/if}
    {#each vars as v, c (v + c)}
      <div
        class="cell th"
        role="columnheader"
        aria-sort={sort?.col === c ? (sort.dir === 1 ? 'ascending' : 'descending') : 'none'}
      >
        <button class="sort" onclick={() => toggleSort(c)} title="Sort by ?{v}">
          <span class="t-var">?{v}</span>
          {#if sort?.col === c}<span class="arrow">{sort.dir === 1 ? '↑' : '↓'}</span>{/if}
        </button>
        <span
          class="resize"
          role="separator"
          aria-orientation="vertical"
          onpointerdown={(e) => startResize(e, c)}
        ></span>
      </div>
    {/each}
    <div class="cell filler"></div>
  </div>
  <div
    class="body"
    style:height="{rows.length * ROW_H}px"
    style:min-width="{totalW}px"
    {@attach hovering}
  >
    <div class="window" style:transform="translateY({start * ROW_H}px)">
      {#each visible as ri, k (ri)}
        {@const row = rows[ri]}
        <div
          class="tr"
          class:odd={(start + k) % 2 === 1}
          class:hl={highlight?.row === ri}
          class:added={marks?.[ri] === 'added'}
          class:removed={marks?.[ri] === 'removed'}
          style:grid-template-columns={template}
          role="row"
          aria-selected={highlight?.row === ri ? true : undefined}
          data-ri={ri}
        >
          <div class="cell rn" class:cited={cited?.has(ri)} role="rowheader">
            {#if cited?.has(ri)}<span class="cite-mark" title="Cited by the summary">◂</span
              >{/if}{ri + 1}
          </div>
          {#if marks}
            <div
              class="cell chg"
              role="gridcell"
              aria-label={marks[ri] ? MARK_WORD[marks[ri]] : undefined}
              title={marks[ri] && marks[ri] !== 'kept' ? MARK_WORD[marks[ri]] : undefined}
            >
              {MARK_SIGN[marks[ri] ?? 'kept']}
            </div>
          {/if}
          {#each row as term, c (c)}
            <div class="cell td" role="gridcell">
              <span class="val">
                {#if graphColumn && c === 3 && !term}Default graph{:else}<TermView
                    {labels}
                    {term}
                    {prefixes}
                    {onopen}
                  />{/if}
              </span>
              {#if term}
                <button
                  class="copy"
                  title="Copy value"
                  aria-label="Copy value"
                  onclick={() => copy(term)}
                >
                  <Icon name="copy" size={12} />
                </button>
              {/if}
            </div>
          {/each}
          <div class="cell filler"></div>
        </div>
      {/each}
    </div>
  </div>
</div>

<style>
  .grid {
    position: relative;
    height: 100%;
    overflow: auto;
    font-size: var(--fs);
    contain: strict;
  }
  .head {
    position: sticky;
    top: 0;
    z-index: 2;
    display: grid;
    height: 30px;
    background: var(--surface-2);
    border-bottom: 1px solid var(--border);
  }
  .body {
    position: relative;
  }
  .window {
    position: absolute;
    left: 0;
    right: 0;
    top: 0;
    will-change: transform;
  }
  .tr {
    display: grid;
    height: 26px;
    border-bottom: 1px solid color-mix(in srgb, var(--border) 60%, transparent);
  }
  .tr.odd {
    background: color-mix(in srgb, var(--surface-2) 45%, transparent);
  }
  .tr:hover {
    background: var(--hover);
  }
  .tr.hl,
  .tr.hl .rn {
    background: color-mix(in srgb, var(--iri) 16%, var(--surface));
  }
  .rn.cited {
    color: var(--iri);
    font-weight: 600;
  }
  .cite-mark {
    margin-right: 3px;
  }
  .cell {
    position: relative;
    display: flex;
    align-items: center;
    min-width: 0;
    padding: 0 10px;
    border-right: 1px solid color-mix(in srgb, var(--border) 60%, transparent);
  }
  .cell.filler {
    border-right: 0;
  }
  .rn {
    justify-content: flex-end;
    color: var(--text-3);
    font-size: var(--fs-xs);
    font-variant-numeric: tabular-nums;
    position: sticky;
    left: 0;
    background: inherit;
    z-index: 1;
  }
  .head .rn {
    background: var(--surface-2);
  }
  .tr .rn {
    background: var(--surface);
  }
  .chg {
    justify-content: center;
    font-weight: 700;
    color: var(--text-3);
  }
  .tr.added .chg {
    color: var(--added);
    background: var(--added-soft);
  }
  .tr.removed .chg {
    color: var(--removed);
    background: var(--removed-soft);
  }
  .tr.added {
    box-shadow: inset 3px 0 0 var(--added);
  }
  .tr.removed {
    box-shadow: inset 3px 0 0 var(--removed);
  }
  .tr.removed .val {
    text-decoration: line-through;
    text-decoration-thickness: 1px;
    color: var(--text-2);
  }
  .th {
    padding: 0;
  }
  .sort {
    all: unset;
    display: flex;
    align-items: center;
    gap: 4px;
    width: 100%;
    height: 100%;
    padding: 0 10px;
    font-family: var(--font-mono);
    font-size: var(--fs-sm);
    font-weight: 600;
    cursor: pointer;
    box-sizing: border-box;
  }
  .sort:hover {
    background: var(--hover);
  }
  .sort:focus-visible {
    box-shadow: inset 0 0 0 2px var(--iri);
  }
  .arrow {
    color: var(--spark-ink);
  }
  .resize {
    position: absolute;
    right: -3px;
    top: 0;
    bottom: 0;
    width: 6px;
    cursor: col-resize;
    z-index: 1;
  }
  .resize:hover {
    background: var(--iri);
    opacity: 0.4;
  }
  .val {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
    flex: 1;
    font-family: var(--font-mono);
    font-size: 12px;
  }
  .copy {
    all: unset;
    display: none;
    place-items: center;
    width: 20px;
    height: 20px;
    margin-right: -6px;
    border-radius: 4px;
    color: var(--text-2);
    cursor: pointer;
    flex: none;
    background: var(--surface);
    box-shadow: 0 0 0 1px var(--border);
  }
  .td:hover .copy,
  .copy:focus-visible {
    display: grid;
  }
  .copy:hover {
    color: var(--text);
  }
</style>
