<script lang="ts">
  import { select } from '$lib/api';
  import { tick, untrack } from 'svelte';
  import { iriForm } from '$lib/iri-form.svelte';
  import { LabelBatch } from '$lib/label-batch';
  import { labelsOfBindings, type Lit } from '$lib/ontology';
  import { resultLabelsQuery, termIris } from '$lib/result-labels';
  import type { Term } from '$lib/api';
  import { toasts } from '$lib/app.svelte';
  import { displayEntity, toSparql, type PrefixMap } from '$lib/rdf';
  import { isNumber, termText, truncateMiddle } from '$lib/term-format';
  import { MARK_SIGN, MARK_WORD, type Mark } from '$lib/rowdiff';
  import { moveCell, sortedOrder, type SortSpec } from '$lib/table';
  import Icon from './Icon.svelte';
  import TermView from './TermView.svelte';

  let {
    target,
    at,
    baseTarget,
    baseAt,
    vars,
    rows,
    graphColumn = false,
    prefixes,
    onopen,
    cited,
    highlight = null,
    onhover,
    why,
    onwhy,
    marks,
  }: {
    /** Dataset and branch, and immutable state of the result to label. */
    target?: string;
    at?: string;
    /** Removed rows belong to the comparison's earlier read. */
    baseTarget?: string;
    baseAt?: string;
    vars: string[];
    rows: (Term | null)[][];
    graphColumn?: boolean;
    prefixes: PrefixMap;
    onopen?: (iri: string, mark?: Mark) => void;
    /** Rows a summary cites (0-based), marked in the number column. */
    cited?: ReadonlySet<number>;
    /** A row to scroll to and highlight (0-based). */
    highlight?: { row: number } | null;
    /** Derived triples grounded by the bindings of this row. */
    why?: (row: (Term | null)[]) => import('$lib/why').WhyTriple[];
    onwhy?: (triple: import('$lib/why').WhyTriple, opener: HTMLElement) => void;
    /** The row under the pointer (0-based), or null when it leaves the rows. */
    onhover?: (row: number | null) => void;
    /**
     * The change of each row between two states (the time slider's compare mode), parallel
     * to `rows`. A change column shows `+` for an added row and `−` for a removed one, and
     * removed rows are struck through.
     */
    marks?: readonly Mark[];
  } = $props();

  function labelSource(scope: () => [string | undefined, string | undefined]) {
    let labels = $state<ReadonlyMap<string, Lit[]>>(new Map());
    let batch = $state.raw<LabelBatch | null>(null);
    $effect(() => {
      const [ds, revision] = scope();
      void rows;
      labels = new Map();
      batch = null;
      if (!ds || iriForm.mode !== 'label') return;
      const ctl = new AbortController();
      const reader = new LabelBatch(
        async (iris) =>
          labelsOfBindings(
            (await select(ds, resultLabelsQuery(iris), {
              at: revision,
              signal: ctl.signal,
            })) as never,
          ),
        (more) => {
          labels = new Map([...labels, ...more]);
        },
      );
      batch = reader;
      return () => {
        ctl.abort();
        reader.reset();
      };
    });
    return {
      get labels() {
        return labels;
      },
      get batch() {
        return batch;
      },
    };
  }

  const current = labelSource(() => [target, at]);
  const earlier = labelSource(() => [baseTarget, baseAt]);
  const source = (row: number) => (marks?.[row] === 'removed' ? earlier : current);

  const ROW_H = 26;
  const OVERSCAN = 12;

  let scroller: HTMLDivElement | undefined = $state();
  const id = $props.id();
  let cursor = $state({ row: 0, col: 0 });
  let scrollTop = $state(0);
  let viewportH = $state(400);
  let sort = $state<SortSpec | null>(null);
  let widths = $state<number[]>([]);
  /** The widths dragged by hand, which a change of labels or of rendering keeps. */
  let resized: (number | undefined)[] = [];
  function resize(col: number, width: number) {
    resized[col] = widths[col] = Math.max(60, width);
  }

  const entityName = (iri: string, row: number) =>
    displayEntity(iri, prefixes, source(row).labels.get(iri));

  /** What a cell shows for an IRI, where one with no short name loses its middle. */
  const cellName = (iri: string, row: number) => {
    const name = entityName(iri, row);
    return name === iri && !iriForm.full ? truncateMiddle(name) : name;
  };

  // Reset sorting and scroll only when the result changes, not when labels arrive.
  $effect(() => {
    void rows;
    sort = null;
    resized = [];
    cursor = { row: 0, col: 0 };
    scrollTop = 0;
    if (scroller) scroller.scrollTop = 0;
  });
  $effect(() => {
    widths = vars.map((_, c) => {
      let max = graphColumn && c === 3 ? 'Default graph'.length : vars[c].length + 2;
      const n = Math.min(rows.length, 300);
      for (let i = 0; i < n; i++) {
        const text = termText(rows[i][c], prefixes, (iri) => cellName(iri, i), iriForm.raw);
        if (text.length > max) max = text.length;
      }
      return resized[c] ?? Math.round(Math.min(460, Math.max(90, max * 7.4 + 28)));
    });
  });
  /** Columns that hold only numbers, whose heading aligns with them. */
  const numeric = $derived(
    vars.map((_, c) => {
      const cells = rows.slice(0, 300).flatMap((r) => r[c] ?? []);
      return !iriForm.raw && cells.length > 0 && cells.every(isNumber);
    }),
  );

  // Sort on the labels available at the time of the gesture. A late label batch
  // must not move another term under the keyboard cursor.
  const order = $derived.by(() => {
    const input = rows,
      spec = sort;
    return untrack(() => sortedOrder(input, spec, prefixes, entityName));
  });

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
    for (const i of visible) {
      const batch = source(i).batch;
      if (!batch) continue;
      for (const iri of rows[i].flatMap(termIris)) batch.want(iri);
    }
  });
  const rnWidth = $derived(Math.max(44, String(rows.length).length * 8 + 20) + (why ? 88 : 0));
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
    const text = toSparql(t);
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

  const cellId = (r: number, c: number) => `${id}-cell-${r}-${c}`;
  async function navigate(e: KeyboardEvent) {
    if (e.target !== scroller || !scroller || !rows.length || !vars.length) return;
    const ri = order[cursor.row];
    const term = rows[ri]?.[cursor.col];
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'c') {
      if (window.getSelection()?.toString()) return;
      e.preventDefault();
      await copy(term);
      return;
    }
    if (e.key === 'Enter' && term?.type === 'uri') {
      e.preventDefault();
      onopen?.(term.value, marks?.[ri]);
      return;
    }
    const next = moveCell(
      cursor.row,
      cursor.col,
      rows.length,
      vars.length,
      e.key,
      Math.max(1, Math.floor((viewportH - 30) / ROW_H)),
      e.ctrlKey || e.metaKey,
    );
    if (!next) return;
    e.preventDefault();
    cursor = next;
    const top = next.row * ROW_H;
    scrollTop = scroller.scrollTop = Math.max(
      0,
      Math.min(top, Math.max(scrollTop, top + ROW_H + 30 - viewportH)),
    );
    await tick();
    document
      .getElementById(cellId(next.row, next.col))
      ?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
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
      resize(col, w0 + ev.clientX - x0);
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
  tabindex="0"
  onkeydown={navigate}
  aria-label="Results. Arrow keys move, Enter opens an IRI and Control+C copies an RDF term."
  aria-activedescendant={cursor.row >= start && cursor.row < end && vars.length
    ? cellId(cursor.row, cursor.col)
    : undefined}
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
        class:number={numeric[c]}
        role="columnheader"
        aria-sort={sort?.col === c ? (sort.dir === 1 ? 'ascending' : 'descending') : 'none'}
      >
        <button class="sort" onclick={() => toggleSort(c)} title="Sort by ?{v}">
          <span class="t-var">?{v}</span>
          {#if sort?.col === c}<span class="arrow">{sort.dir === 1 ? '↑' : '↓'}</span>{/if}
        </button>
        <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions (ARIA splitters are focusable with arrow-key resizing.) -->
        <span
          class="resize"
          role="separator"
          aria-orientation="vertical"
          tabindex="0"
          aria-label="Resize {v}"
          aria-valuenow={widths[c] ?? 90}
          aria-valuemin="60"
          onkeydown={(e) => {
            if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return;
            e.preventDefault();
            resize(c, widths[c] + (e.key === 'ArrowRight' ? 16 : -16));
          }}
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
        {@const targets = why?.(row) ?? []}
        <div
          class="tr"
          class:odd={(start + k) % 2 === 1}
          class:hl={highlight?.row === ri}
          class:added={marks?.[ri] === 'added'}
          class:removed={marks?.[ri] === 'removed'}
          style:grid-template-columns={template}
          role="row"
          aria-selected={highlight?.row === ri ? true : undefined}
          aria-rowindex={start + k + 2}
          data-ri={ri}
        >
          <div class="cell rn" class:cited={cited?.has(ri)} role="rowheader">
            {#if targets.length === 1}
              <button class="btn sm ghost" onclick={(e) => onwhy?.(targets[0], e.currentTarget)}
                >Why?</button
              >
            {:else if targets.length > 1}
              <select
                class="select sm"
                style="max-width:82px"
                aria-label="Why? Row {ri + 1}"
                onchange={(e) => {
                  const el = e.currentTarget;
                  const index = Number(el.value);
                  el.value = '';
                  onwhy?.(targets[index], el);
                }}
              >
                <option value="" disabled selected>Why?</option>
                {#each targets as t, i}<option value={i}
                    >{[t.s, t.p, t.o].map((x) => toSparql(x)).join(' ')}</option
                  >{/each}
              </select>
            {/if}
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
            <!-- svelte-ignore a11y_interactive_supports_focus (The grid owns focus through aria-activedescendant.) -->
            <div
              class="cell td"
              role="gridcell"
              id={cellId(start + k, c)}
              class:number={!iriForm.raw && isNumber(term)}
              class:current={cursor.row === start + k && cursor.col === c}
              onpointerdown={() => (cursor = { row: start + k, col: c })}
            >
              <span class="val">
                {#if graphColumn && c === 3 && !term}Default graph{:else}<TermView
                    labels={source(ri).labels}
                    {term}
                    {prefixes}
                    onopen={onopen ? (iri) => onopen?.(iri, marks?.[ri]) : undefined}
                  />{/if}
              </span>
              {#if term}
                <button
                  class="copy"
                  title="Copy RDF term"
                  tabindex="-1"
                  aria-label="Copy RDF term"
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
  .grid:focus .current {
    outline: 2px solid var(--focus-ring);
    outline-offset: -2px;
  }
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
  .th.number .sort {
    justify-content: flex-end;
  }
  .td.number .val {
    text-align: right;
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
