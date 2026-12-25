<script lang="ts">
  // The panel of one element of the Pattern pane (spec U08 §2.2, §2.5): what the element
  // is, where it is in the text, and every canvas edit on it as a control. An edge changes
  // its predicate or path, turns optional on or off, or goes. A variable is renamed, gets
  // filters or values, starts an edge or goes with its triples. An edge also moves into a
  // MINUS, a NOT EXISTS or a GRAPH, or gets an alternative in a UNION, and the handle of a
  // group and a VALUES have panels of their own. A locked block shows its text and
  // goes only after a confirmation the pane asks for.
  import type { Drawing, PatternOk } from '$lib/pattern';
  import {
    describe,
    groupLabel,
    groupsOf,
    isOptional,
    last,
    negated,
    valuesOf,
  } from '$lib/pattern';
  import { tick } from 'svelte';
  import { filterKeys, lockedBlocks, pathForms, type AnyEdit } from '$lib/pattern-edits';
  import { expression, formOf, formsFor, NO_VALUE, OP_LABEL, type Op } from '$lib/pattern-filters';
  import type { Choice } from '$lib/pattern-schema';
  import type { Focusable } from './PatternCanvas.svelte';
  import Icon from './Icon.svelte';
  import PatternPicker from './PatternPicker.svelte';

  let {
    el,
    drawing,
    answer,
    text,
    readonly = false,
    sheet = false,
    intent = null,
    predicates,
    short,
    note = null,
    datatypes,
    planInfo = null,
    onshowplan,
    onedit,
    onrename,
    onedge,
    onedgein,
    ondeletelocked,
    onremovewaiting,
    onclose,
  }: {
    el: Focusable;
    drawing: Drawing;
    answer: PatternOk;
    /** the query text, for line numbers */
    text: string;
    /** no edits: a result's pattern, or text that does not parse */
    readonly?: boolean;
    /** a bottom sheet on a phone */
    sheet?: boolean;
    /** what opens with the panel: the filter form, after `F` */
    intent?: 'filter' | null;
    /** the predicate picker's choices for this element */
    predicates: (typed: string) => Choice[];
    short: (iri: string) => string;
    /** why the picker has no schema, when it has none */
    note?: string | null;
    /** the datatypes a variable's values were seen with, or null */
    datatypes: (v: string) => string[] | null;
    /** the operator of the plan this element stands for, with its numbers (U04 §11) */
    planInfo?: { id: string; operator: string; description: string; lines: string[] } | null;
    /** show the operator in the plan tree */
    onshowplan?: (id: string) => void;
    onedit: (e: AnyEdit) => void;
    /** a rename, which the pane confirms when locked blocks use the variable */
    onrename: (from: string, to: string) => void;
    /** start an edge from this node */
    onedge: (node: string) => void;
    /** start an edge in the group of a handle, or in another branch of its union */
    onedgein: (group: string, branch: boolean) => void;
    /** delete a locked block or chip, after the pane's confirmation */
    ondeletelocked: (key: string, text: string, filter: boolean) => void;
    onremovewaiting: (node: string) => void;
    onclose: () => void;
  } = $props();

  /** The values of a VALUES the panel lists at most. */
  const SHOWN_VALUES = 50;
  const VALUE_HINT = 'ex:lyon, "text" or 42';

  const lineOf = (offset: number) => text.slice(0, offset).split('\n').length;
  const edge = $derived('edge' in el ? el.edge : undefined);
  const triple = $derived(edge?.triple);
  const node = $derived('node' in el ? el.node : undefined);
  const locked = $derived(node?.locked);
  const isVar = $derived(node?.kind === 'var' && !node.fromLocked);
  const varName = $derived(isVar && node ? node.id.slice(2) : '');

  // the predicate picker of an edge
  let newPred = $state('');
  // the group forms of an edge: the name of a GRAPH, or the predicate of an alternative
  let groupForm = $state<'graph' | 'or' | null>(null);
  let graphName = $state('');
  let otherPred = $state('');
  // the value to add to a VALUES, or the first of a variable's new one
  let newValue = $state('');
  let valuesOpen = $state(false);
  // the rename field of a variable
  let newName = $state('');
  // the filter form of a variable: a new filter, or a chip being edited
  let filterOpen = $state(false);
  let filterKey = $state<string | null>(null);
  let filterOp = $state<Op>('=');
  let filterValue = $state('');
  /** a regex's flags: `i` for a new filter, those of the chip for one being edited */
  let filterFlags = $state('i');
  $effect(() => {
    // a new element starts with empty fields
    void el;
    newPred = '';
    newName = '';
    groupForm = null;
    graphName = otherPred = newValue = '';
    valuesOpen = false;
    filterOpen = false;
    filterKey = null;
    if (intent === 'filter' && isVar) {
      openFilter(null);
      void tick().then(() => panel?.querySelector<HTMLElement>('select')?.focus());
    }
  });
  let panel: HTMLElement | undefined = $state();
  /** whether a locked node is a block of the WHERE group, which the canvas may delete */
  const deletable = $derived(
    !!node && (node.kind === 'chip' || lockedBlocks(answer).some((b) => b.key === node.id)),
  );

  /** The group of a handle, and the VALUES of a values node. */
  const group = $derived(
    node?.kind === 'group' ? groupsOf(answer).find((x) => x.key === node.id) : undefined,
  );
  const values = $derived(
    node?.kind === 'values' ? valuesOf(answer).find((x) => x.key === node.id)?.values : undefined,
  );
  /** Whether an edge can go into a group: not from an OPTIONAL, a MINUS or a NOT EXISTS. */
  const movable = $derived(!!triple && !negated(triple.path) && !isOptional(triple.path));
  const inGraph = $derived(!!triple?.path.some((g) => g.graph));
  /** An alternative makes a UNION, or a branch more beside one that holds the edge alone. */
  const canOr = $derived(
    movable &&
      !!triple &&
      (!triple.path.some((g) => g.kind === 'union') ||
        (last(triple.path).kind === 'union-branch' && last(triple.path).items.length === 1)),
  );

  /** Open a form of the panel with its first field focused. */
  async function openForm(open: () => void) {
    open();
    await tick();
    panel?.querySelector<HTMLInputElement>('form.first input')?.focus();
  }

  const dts = $derived(isVar ? datatypes(varName) : null);
  const ops = $derived(formsFor(dts));
  /** The filters on this variable that the canvas understands, with their keys. */
  const chips = $derived(
    node?.filters && node.kind !== 'chip'
      ? node.filters.map((key, i) => ({
          key,
          label: node.subtitle.slice(-node.filters!.length)[i],
        }))
      : [],
  );

  function openFilter(key: string | null) {
    filterKey = key;
    filterOpen = true;
    filterOp = ops[0] ?? '=';
    filterValue = '';
    filterFlags = 'i';
    if (key) {
      const f = filterOf(key);
      if (f?.expr) {
        const form = formOf(f.expr);
        filterOp = form.op;
        filterValue = form.value;
        filterFlags = form.flags ?? 'i';
      }
    }
  }

  /** The filter of a key, among the pattern's filters. */
  const filterOf = (key: string) => filterKeys(answer).find((x) => x.key === key)?.filter;

  function submitFilter(ev: SubmitEvent) {
    ev.preventDefault();
    const expr = expression(filterOp, varName, filterValue, dts?.[0] ?? null, filterFlags);
    onedit(
      filterKey
        ? { kind: 'filter-edit', filter: filterKey, expr }
        : { kind: 'filter-add', var: varName, expr },
    );
  }
</script>

<div
  class="panel"
  bind:this={panel}
  class:sheet
  role="dialog"
  aria-label="Pattern element"
  aria-modal="false"
>
  <div class="head">
    <strong>{describe(el, drawing)}</strong>
    <button class="btn ghost icon sm" aria-label="Close" title="Close (Escape)" onclick={onclose}
      ><Icon name="x" size={12} /></button
    >
  </div>
  {#if planInfo}
    <div class="plan" data-testid="pattern-plan-info">
      <p>
        <strong>{planInfo.operator}</strong>
        <span class="faint mono small">{planInfo.description}</span>
      </p>
      {#each planInfo.lines as line, i (i)}<p class="small">{line}</p>{/each}
      {#if onshowplan}
        <button class="btn sm" onclick={() => onshowplan?.(planInfo!.id)}>Show in plan</button>
      {/if}
    </div>
  {/if}
  {#if edge && triple}
    <p class="faint small">
      Line {lineOf(triple.triple.range.from)}:
      <span class="mono">{triple.triple.s.text} {triple.triple.p.text} {triple.triple.o.text}</span>
    </p>
    <div class="actions">
      {#if !negated(triple.path)}
        <button
          class="btn sm"
          disabled={readonly}
          onclick={() => onedit({ kind: 'optional', edge: edge.id })}
          aria-pressed={isOptional(triple.path)}
        >
          {isOptional(triple.path) ? 'Required' : 'Optional'}
        </button>
      {/if}
      <button
        class="btn sm danger"
        disabled={readonly}
        onclick={() => onedit({ kind: 'delete', edge: edge.id })}
      >
        <Icon name="trash" size={13} /> Delete
      </button>
    </div>
    {#if !readonly}
      <div class="actions" role="group" aria-label="Group">
        {#if triple.path.length > 1 && !isOptional(triple.path)}
          <button class="btn sm" onclick={() => onedit({ kind: 'move', edge: edge.id, to: 'out' })}
            >Take out of {groupLabel(triple.path)}</button
          >
        {/if}
        {#if movable}
          <button
            class="btn sm"
            title="Keep only solutions without this edge, with MINUS"
            onclick={() => onedit({ kind: 'move', edge: edge.id, to: 'minus' })}>Minus</button
          >
          <button
            class="btn sm"
            title="Keep only solutions without this edge, with FILTER NOT EXISTS"
            onclick={() => onedit({ kind: 'move', edge: edge.id, to: 'not-exists' })}
            >Not exists</button
          >
          {#if !inGraph}
            <button
              class="btn sm"
              title="Match this edge in a named graph"
              aria-expanded={groupForm === 'graph'}
              onclick={() => openForm(() => (groupForm = 'graph'))}>Graph…</button
            >
          {/if}
          {#if canOr}
            <button
              class="btn sm"
              title="Match this edge or another predicate, with UNION"
              aria-expanded={groupForm === 'or'}
              onclick={() => openForm(() => (groupForm = 'or'))}>Or…</button
            >
          {/if}
        {/if}
      </div>
      {#if groupForm === 'graph'}
        <form
          class="row first"
          aria-label="Move into a graph"
          onsubmit={(ev) => {
            ev.preventDefault();
            if (graphName.trim())
              onedit({ kind: 'move', edge: edge.id, to: 'graph', graph: graphName });
          }}
        >
          <input aria-label="Graph" placeholder="?g or an IRI" bind:value={graphName} />
          <button class="btn sm primary" type="submit">Move</button>
        </form>
      {:else if groupForm === 'or'}
        <form
          class="row first"
          aria-label="Add an alternative"
          onsubmit={(ev) => {
            ev.preventDefault();
            if (otherPred.trim()) onedit({ kind: 'alternative', edge: edge.id, p: otherPred });
          }}
        >
          <PatternPicker
            label="Or predicate"
            name="pattern-or"
            bind:value={otherPred}
            placeholder="ex:knows"
            choices={predicates}
            {short}
            {note}
          />
          <button class="btn sm primary" type="submit">Add</button>
        </form>
      {/if}
      <form
        class="row"
        aria-label="Change the predicate"
        onsubmit={(ev) => {
          ev.preventDefault();
          if (newPred.trim()) onedit({ kind: 'predicate', edge: edge.id, p: newPred });
        }}
      >
        <PatternPicker
          label="New predicate"
          name="pattern-predicate"
          bind:value={newPred}
          placeholder={triple.triple.p.text}
          choices={predicates}
          {short}
          {note}
        />
        <button class="btn sm" type="submit">Change</button>
      </form>
      {#if triple.triple.p.kind !== 'var'}
        <div class="actions" role="group" aria-label="Path">
          {#each pathForms(triple.triple.p.text) as f (f.text)}
            <button
              class="btn sm"
              aria-pressed={f.text === triple.triple.p.text}
              title={f.text}
              onclick={() =>
                f.text !== triple.triple.p.text &&
                onedit({ kind: 'predicate', edge: edge.id, p: f.text })}>{f.label}</button
            >
          {/each}
        </div>
      {/if}
    {/if}
  {:else if locked}
    <p class="faint small">
      Line {lineOf(locked.range.from)}. Edit locked parts in the text editor. Canvas edits leave
      them unchanged.
    </p>
    <pre class="mono locked-text">{locked.text}</pre>
    {#if node?.warn}
      <p class="warn small" role="note">{node.subtitle.at(-1)}</p>
    {/if}
    {#if !readonly && node && deletable}
      <div class="actions">
        <button
          class="btn sm danger"
          onclick={() =>
            ondeletelocked(
              node.kind === 'chip' ? node.filters![0] : node.id,
              locked.text,
              node.kind === 'chip',
            )}><Icon name="trash" size={13} /> Delete…</button
        >
      </div>
    {/if}
  {:else if group}
    <p class="faint small">Line {lineOf(group.group.range.from)}</p>
    {#if !readonly}
      <div class="actions">
        <button class="btn sm" onclick={() => onedgein(group.key, false)}>Edge in this group</button
        >
        {#if group.group.kind === 'union-branch'}
          <button class="btn sm" onclick={() => onedgein(group.key, true)}>Another branch</button>
        {/if}
        <button
          class="btn sm danger"
          onclick={() => onedit({ kind: 'delete-group', group: group.key })}
        >
          <Icon name="trash" size={13} /> Delete the {group.group.kind === 'union-branch'
            ? 'branch'
            : 'group'}
        </button>
      </div>
      {#if group.group.graph}
        <form
          class="row"
          aria-label="Change the graph"
          onsubmit={(ev) => {
            ev.preventDefault();
            if (graphName.trim())
              onedit({ kind: 'graph-name', group: group.key, graph: graphName });
          }}
        >
          <input aria-label="Graph" placeholder={group.group.graph.text} bind:value={graphName} />
          <button class="btn sm" type="submit">Change</button>
        </form>
      {/if}
    {/if}
  {:else if values && node}
    <p class="faint small">Line {lineOf(values.range.from)}</p>
    <ul class="chips values" aria-label="Values of ?{values.var}">
      {#each values.terms.slice(0, SHOWN_VALUES) as t, i (i)}
        <li>
          <span class="mono">{t.kind === 'iri' ? short(t.value) : t.text}</span>
          {#if !readonly && values.terms.length > 1}
            <button
              class="btn sm ghost"
              aria-label="Remove the value {t.text}"
              onclick={() => onedit({ kind: 'values-edit', values: node.id, remove: i })}
              ><Icon name="x" size={12} /></button
            >
          {/if}
        </li>
      {/each}
    </ul>
    {#if values.terms.length > SHOWN_VALUES}
      <p class="faint small">
        {values.terms.length - SHOWN_VALUES} more. Edit the rest in the text editor.
      </p>
    {/if}
    {#if !readonly}
      <form
        class="row"
        aria-label="Add a value"
        onsubmit={(ev) => {
          ev.preventDefault();
          if (newValue.trim()) onedit({ kind: 'values-edit', values: node.id, add: [newValue] });
        }}
      >
        <input aria-label="Value" placeholder={VALUE_HINT} bind:value={newValue} />
        <button class="btn sm" type="submit">Add</button>
      </form>
      <div class="actions">
        <button
          class="btn sm danger"
          onclick={() => onedit({ kind: 'values-delete', values: node.id })}
        >
          <Icon name="trash" size={13} /> Delete
        </button>
      </div>
    {/if}
  {:else if node}
    <p class="faint small">{node.title}</p>
    {#if node.waiting}
      <p class="small">This node is added to the query once an edge connects it.</p>
    {/if}
    {#if !readonly}
      <div class="actions">
        {#if node.kind !== 'literal'}
          <button class="btn sm" onclick={() => onedge(node.id)}>Edge from here</button>
        {/if}
        {#if isVar && !node.waiting}
          <button class="btn sm" onclick={() => openFilter(null)}>Filter</button>
          <button
            class="btn sm"
            aria-expanded={valuesOpen}
            title="Give the variable a list of values, with VALUES"
            onclick={() => openForm(() => (valuesOpen = true))}>Values</button
          >
        {/if}
        {#if node.waiting}
          <button class="btn sm danger" onclick={() => onremovewaiting(node.id)}>Remove</button>
        {:else}
          <button
            class="btn sm danger"
            onclick={() => onedit({ kind: 'delete-node', node: node.id })}
          >
            <Icon name="trash" size={13} /> Delete
          </button>
        {/if}
      </div>
      {#if chips.length}
        <ul class="chips" aria-label="Filters on {node.label}">
          {#each chips as c (c.key)}
            <li>
              <span class="mono">{c.label}</span>
              <button class="btn sm ghost" onclick={() => openFilter(c.key)}>Edit</button>
              <button
                class="btn sm ghost"
                aria-label="Delete the filter {c.label}"
                onclick={() => onedit({ kind: 'filter-delete', filter: c.key })}
                ><Icon name="trash" size={12} /></button
              >
            </li>
          {/each}
        </ul>
      {/if}
      {#if filterOpen}
        <form
          class="row"
          aria-label={filterKey ? 'Edit the filter' : 'Add a filter'}
          onsubmit={submitFilter}
        >
          <select aria-label="Filter form" bind:value={filterOp}>
            {#each ops as op (op)}<option value={op}>{OP_LABEL[op]}</option>{/each}
          </select>
          {#if !NO_VALUE.has(filterOp)}
            <input aria-label="Filter value" bind:value={filterValue} required />
          {/if}
          <button class="btn sm primary" type="submit">{filterKey ? 'Change' : 'Add'}</button>
        </form>
      {/if}
      {#if valuesOpen}
        <form
          class="row first"
          aria-label="Add values"
          onsubmit={(ev) => {
            ev.preventDefault();
            if (newValue.trim())
              onedit({ kind: 'values-add', var: varName, terms: [newValue], own: true });
          }}
        >
          <input aria-label="First value" placeholder={VALUE_HINT} bind:value={newValue} />
          <button class="btn sm primary" type="submit">Add</button>
        </form>
      {/if}
      {#if isVar && !node.waiting}
        <form
          class="row"
          aria-label="Rename the variable"
          onsubmit={(ev) => {
            ev.preventDefault();
            if (newName.trim()) onrename(varName, newName);
          }}
        >
          <input aria-label="New name" placeholder="?{varName}" bind:value={newName} />
          <button class="btn sm" type="submit">Rename</button>
        </form>
      {/if}
    {/if}
  {/if}
</div>

<style>
  .plan {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 6px 8px;
    border-radius: 6px;
    background: var(--surface-2);
  }
  .plan p {
    margin: 0;
  }
  .plan .btn {
    align-self: flex-start;
    margin-top: 4px;
  }
  .panel {
    position: absolute;
    right: 10px;
    bottom: 10px;
    width: min(360px, calc(100% - 20px));
    max-height: calc(100% - 20px);
    overflow: auto;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 8px;
    box-shadow: var(--shadow-pop);
    padding: 10px 12px;
    z-index: 3;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .panel.sheet {
    left: 0;
    right: 0;
    bottom: 0;
    width: auto;
    border-radius: 12px 12px 0 0;
  }
  .head {
    display: flex;
    align-items: flex-start;
    gap: 8px;
    justify-content: space-between;
    font-size: var(--fs-sm);
  }
  .actions,
  .row {
    display: flex;
    gap: 6px;
    flex-wrap: wrap;
    align-items: center;
  }
  .row input,
  .row select {
    flex: 1 1 100px;
    min-width: 0;
    font-size: 12px;
  }
  .sheet .actions :global(.btn),
  .sheet .row :global(.btn),
  .sheet .chips :global(.btn),
  .sheet .row input,
  .sheet .row select {
    min-height: 44px;
  }
  .sheet .actions :global(.btn) {
    flex: 1;
  }
  .chips {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
    font-size: 12px;
  }
  .chips.values {
    max-height: 160px;
    overflow: auto;
  }
  .chips li {
    display: flex;
    align-items: center;
    gap: 4px;
  }
  .chips .mono {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .small {
    font-size: var(--fs-xs, 12px);
    margin: 0;
  }
  .warn {
    color: var(--danger);
  }
  .locked-text {
    margin: 0;
    max-height: 160px;
    overflow: auto;
    white-space: pre-wrap;
    word-break: break-word;
    font-size: 11px;
    background: var(--surface-2);
    padding: 6px 8px;
    border-radius: 4px;
  }
</style>
