<script lang="ts">
  // One field of an editing form (docs/specs/U02-shape-driven-forms.md §2.2, §2.3): its
  // label and help, an input per value in the widget its constraints choose, and the
  // problems of the browser's checks and the server's check under it.
  import type { Snippet } from 'svelte';
  import type { Term } from '$lib/api';
  import {
    choiceGroup,
    entryOf,
    entryTerm,
    fieldDomId,
    multiValued,
    optionFields,
    REASONS,
    required,
    resultText,
    sameTerm,
    serverPatterns,
    termText,
    valueReason,
    viewerOf,
    type Entry,
    type FieldResult,
    type FormField,
    type Problem,
    type Widget,
  } from '$lib/forms';
  import { displayTerm, type PrefixMap } from '$lib/rdf';
  import { numberStep, typeBounds, XSD } from '$lib/xsd';
  import { searchInstances } from '$lib/explore';
  import EntityPicker from './EntityPicker.svelte';
  import MemberList from './MemberList.svelte';
  import TermView from './TermView.svelte';

  let {
    field,
    widget,
    entries = $bindable(),
    editable,
    problems = [],
    results = [],
    ds,
    prefixes,
    lang = 'en',
    fullText = false,
    child,
    onaddchild,
    key,
  }: {
    field: FormField;
    widget: Widget;
    entries: Entry[];
    /** Whether the person may change this field now. */
    editable: boolean;
    /** The browser's problems of the field and its values. */
    problems?: Problem[];
    /** The server check's results on this field. */
    results?: FieldResult[];
    ds: string;
    prefixes: PrefixMap;
    /** The language new text with a language takes. */
    lang?: string;
    /** The dataset's full-text index is ready, so the entity picker searches with it. */
    fullText?: boolean;
    /** Renders the nested form of a blank-node value (U02 §2.3.1). */
    child?: Snippet<[Term]>;
    /** Adds a new nested child to this field; absent when the field cannot take one. */
    onaddchild?: () => void;
    /** The field's state key, which names its DOM ids (the field id on the root). */
    key?: string;
  } = $props();

  /** The options of an `sh:or` or `sh:xone` field, as pseudo-fields of one value each. */
  const options_ = $derived(optionFields(field));
  /** The field an entry is edited and checked as: its option's, or the field itself. */
  const fieldOf = (e: Entry | undefined) =>
    options_.length ? (options_[e?.option ?? 0] ?? options_[0]) : field;
  /** The widget of an entry: its option's, or the field's. */
  const widgetFor = (e: Entry | undefined): Widget =>
    options_.length ? fieldOf(e).widget : widget;

  /** The entity picker's search: instances of the classes of the entry's field, by label. */
  const searchFor = (e: Entry) => (text: string, signal: AbortSignal) =>
    searchInstances(ds, text, { classes: fieldOf(e).constraints.class ?? [], fullText, signal });

  const base = $derived(fieldDomId(key ?? field.id));
  const c = $derived(field.constraints);
  const viewer = $derived(viewerOf(field));
  const many = $derived(multiValued(field));
  const req = $derived(required(field));
  const options = $derived(c.in ?? []);
  /** The allowed values of an entry: its option's, or the field's. */
  const optionsOf = (e: Entry | undefined) =>
    options_.length ? (fieldOf(e).constraints.in ?? []) : options;
  /** The languages of an entry: its option's, or the field's. */
  const langsOf = (e: Entry | undefined) =>
    (options_.length ? fieldOf(e).constraints.languageIn : c.languageIn) ?? [];
  /** Checkboxes or a radio group for a list of allowed values (`choiceGroup`). */
  const group = $derived(choiceGroup(field, widget));
  const errId = $derived(`${base}-problems`);
  const helpId = $derived(`${base}-help`);
  const hasProblems = $derived(problems.length > 0 || results.length > 0);
  /**
   * The problems listed under the field rather than under a value: those of the field
   * as a whole, and all of them for checkboxes and radio groups, which list no values.
   */
  const fieldProblems = $derived(group ? problems : problems.filter((p) => p.index === null));
  const hasFieldProblems = $derived(fieldProblems.length > 0 || results.length > 0);
  const describedby = $derived(
    [field.description ? helpId : '', hasFieldProblems ? errId : ''].filter(Boolean).join(' ') ||
      undefined,
  );
  /** The description of an entry's input: the help, its own problems, the field's. */
  const entryDescribedby = (i: number) =>
    [
      field.description ? helpId : '',
      entries[i]?.error || entryProblems(i).length ? `${inputId(i)}-problems` : '',
      hasFieldProblems ? errId : '',
    ]
      .filter(Boolean)
      .join(' ') || undefined;
  const full = $derived(
    c.maxCount !== undefined && entries.filter((e) => e.term).length >= c.maxCount,
  );
  /**
   * Whether the field takes one more value: one that cannot grow takes a new value only
   * while fewer are left than it had.
   */
  const growable = $derived(
    field.addable !== false || (!child && entries.length < field.values.length),
  );
  const noted = $derived(serverPatterns(field));
  const inputTypeOf = (w: Widget) =>
    w === 'date'
      ? 'date'
      : w === 'datetime'
        ? 'datetime-local'
        : w === 'number'
          ? 'number'
          : 'text';
  const bounds = $derived.by(() => {
    const b = typeBounds(c.datatype);
    const lit = (t: Term | undefined) => (t?.type === 'literal' ? t.value : undefined);
    return {
      min: lit(c.minInclusive) ?? b.min,
      max: lit(c.maxInclusive) ?? b.max,
    };
  });

  /** The id of an entry's input: the field's own id for the first. */
  const inputId = (i: number) => (i === 0 ? base : `${base}-${i}`);
  /** The accessible name of an entry's input. */
  const nameOf = (i: number) =>
    many && entries.length > 1 ? `${field.label} ${i + 1}` : field.label;

  function setText(i: number, text: string, langTag = entries[i].lang) {
    const e = entries[i];
    const r = entryTerm(fieldOf(e), widgetFor(e), text, langTag, prefixes, e.zone);
    entries[i] = { ...entries[i], text, lang: langTag, term: r.term, error: r.error };
  }

  function setTerm(i: number, term: Term | null, label?: string) {
    entries[i] = {
      ...entries[i],
      term,
      text: term ? termText(term) : '',
      error: undefined,
      label,
    };
  }

  /** Choose the option of an entry: its value starts again in that option's widget. */
  function setOption(i: number, option: number) {
    const e = entryOf(null, options_[option]?.widget ?? widget);
    if (e.lang === '' && options_[option]?.widget === 'text-lang')
      e.lang = options_[option].constraints.languageIn?.[0] ?? lang;
    entries[i] = { ...e, key: entries[i].key, from: entries[i].from, option };
  }

  function add() {
    if (onaddchild) return onaddchild();
    const e = entryOf(null, widgetFor(undefined));
    if (widgetFor(undefined) === 'text-lang') e.lang = langsOf(undefined)[0] ?? lang;
    entries = [...entries, e];
    queueMicrotask(() => document.getElementById(inputId(entries.length - 1))?.focus());
  }

  function remove(i: number) {
    entries = entries.filter((_, j) => j !== i);
    if (!entries.length && (!many || req)) entries = [entryOf(null, widget)];
    queueMicrotask(() => document.getElementById(`${base}-add`)?.focus());
  }

  /** Whether the option `t` is among the values (radio groups and checkbox lists). */
  const chosen = (t: Term) => entries.some((e) => e.term && sameTerm(e.term, t));
  /** Whether the option `t` is a value in a graph the person cannot write. */
  const locked = (t: Term) => entries.some((e) => e.readOnly && e.term && sameTerm(e.term, t));
  /** A radio group whose value the person cannot write cannot change. */
  const radioLocked = $derived(entries.some((e) => e.readOnly));

  function toggle(t: Term, on: boolean) {
    if (on && !chosen(t)) entries = [...entries.filter((e) => e.term), { ...entryOf(t, widget) }];
    else if (!on) entries = entries.filter((e) => !(e.term && sameTerm(e.term, t)));
  }

  function choose(t: Term | null) {
    entries = [{ ...entryOf(t, widget), from: entries[0]?.from }];
  }

  const boolTerm = (v: boolean): Term => ({
    type: 'literal',
    value: String(v),
    datatype: `${XSD}boolean`,
  });
  const optionText = (t: Term) => displayTerm(t, prefixes);
  const optionKey = (t: Term) => JSON.stringify(t);
  const selectValue = (e: Entry | undefined) => (e?.term ? optionKey(e.term) : '');
  const entryProblems = (i: number) => problems.filter((p) => p.index === i);
</script>

<div class="ff" class:invalid={hasProblems} data-field={field.id}>
  {#if !editable}
    <div class="ff-head">
      <span class="ff-label" id="{base}-label">{field.label}</span>
      {#if req}<span class="req">required</span>{/if}
      <span class="ro" title={field.reason ? REASONS[field.reason] : 'Read-only'}
        >read-only{field.reason ? `: ${REASONS[field.reason]}` : ''}</span
      >
    </div>
    {#if field.description}<p class="help" id={helpId}>{field.description}</p>{/if}
    <div class="ro-values" id={base} tabindex="-1" aria-labelledby="{base}-label">
      {#each field.values as v, i (i)}
        <div class="ro-value">
          {#if v.term.type === 'uri' && viewer === 'uri'}
            <span class="mono t-iri">{v.term.value}</span>
          {:else if v.term.type === 'uri' && viewer === 'label' && v.label}
            <span title={v.term.value}>{v.label}</span>
          {:else if v.term.type === 'literal' && viewer === 'literal'}
            <span>{v.term.value}</span>
          {:else}
            <TermView term={v.term} {prefixes} />
          {/if}
        </div>
      {:else}
        <span class="faint">No value</span>
      {/each}
      {#if field.truncated}<span class="faint small">Some values are not shown.</span>{/if}
    </div>
  {:else if group === 'checks'}
    <fieldset class="ff-set" aria-describedby={describedby}>
      <legend class="ff-label"
        >{field.label}{#if req}<span class="req"> required</span>{/if}</legend
      >
      {#if field.description}<p class="help" id={helpId}>{field.description}</p>{/if}
      <div class="choices">
        {#each options as o, i (optionKey(o))}
          <label class="choice">
            <input
              type="checkbox"
              id={i === 0 ? base : `${base}-o${i}`}
              checked={chosen(o)}
              disabled={locked(o)}
              onchange={(e) => toggle(o, e.currentTarget.checked)}
            />
            {optionText(o)}
          </label>
        {/each}
      </div>
    </fieldset>
  {:else if group === 'radio'}
    <fieldset class="ff-set" aria-describedby={describedby}>
      <legend class="ff-label"
        >{field.label}{#if req}<span class="req"> required</span>{/if}</legend
      >
      {#if field.description}<p class="help" id={helpId}>{field.description}</p>{/if}
      <div class="choices" role="radiogroup" aria-label={field.label}>
        {#each options as o, i (optionKey(o))}
          <label class="choice">
            <input
              type="radio"
              name={base}
              id={i === 0 ? base : `${base}-o${i}`}
              checked={chosen(o)}
              disabled={radioLocked}
              onchange={() => choose(o)}
            />
            {optionText(o)}
          </label>
        {/each}
        {#if !req && !radioLocked && entries.some((e) => e.term)}
          <button type="button" class="btn sm ghost" onclick={() => choose(null)}>Clear</button>
        {/if}
      </div>
    </fieldset>
  {:else if widget === 'list'}
    <div class="ff-head">
      <span class="ff-label" id="{base}-label">{field.label}</span>
      {#if req}<span class="req">required</span>{/if}
    </div>
    {#if field.description}<p class="help" id={helpId}>{field.description}</p>{/if}
    <MemberList
      {field}
      bind:entries
      {editable}
      {base}
      problems={problems.filter((p) => p.index !== null)}
      {ds}
      {prefixes}
      {fullText}
      {lang}
    />
  {:else}
    <div class="ff-head">
      {#if many}
        <span class="ff-label" id="{base}-label">{field.label}</span>
      {:else}
        <label class="ff-label" for={base} id="{base}-label">{field.label}</label>
      {/if}
      {#if req}<span class="req">required</span>{/if}
    </div>
    {#if field.description}<p class="help" id={helpId}>{field.description}</p>{/if}
    <div
      class="values"
      role={many ? 'group' : undefined}
      aria-labelledby={many ? `${base}-label` : undefined}
    >
      {#each entries as e, i (e.key)}
        {@const ew = widgetFor(e)}
        {@const el = langsOf(e)}
        <div class="value-row" class:nested-row={!!child && e.term?.type === 'bnode'}>
          {#if options_.length && !e.readOnly && !(child && e.term?.type === 'bnode')}
            <select
              class="select option"
              aria-label="Kind of {nameOf(i)}"
              value={e.option ?? 0}
              onchange={(ev) => setOption(i, Number(ev.currentTarget.value))}
            >
              {#each c.or?.options ?? [] as o, k (o.shape)}<option value={k}>{o.label}</option
                >{/each}
            </select>
          {/if}
          {#if child && e.term?.type === 'bnode'}
            <div class="child" id={inputId(i)} tabindex="-1" aria-label={nameOf(i)} role="group">
              {@render child(e.term)}
            </div>
          {:else if e.readOnly && e.term}
            <div class="ro-value" id={inputId(i)} tabindex="-1" aria-describedby="{inputId(i)}-ro">
              <TermView term={e.term} {prefixes} />
              <span class="faint small" id="{inputId(i)}-ro">{valueReason(e)}</span>
            </div>
          {:else if (ew === 'select' || ew === 'radio') && optionsOf(e).length}
            <select
              class="select"
              id={inputId(i)}
              aria-label={many ? nameOf(i) : undefined}
              aria-describedby={entryDescribedby(i)}
              aria-invalid={hasProblems || undefined}
              value={selectValue(e)}
              onchange={(ev) => {
                const v = ev.currentTarget.value;
                setTerm(i, v ? (JSON.parse(v) as Term) : null);
              }}
            >
              <option value="">{req ? 'Choose a value' : 'None'}</option>
              {#each optionsOf(e) as o (optionKey(o))}
                <option value={optionKey(o)}>{optionText(o)}</option>
              {/each}
            </select>
          {:else if ew === 'checkbox'}
            <input
              type="checkbox"
              id={inputId(i)}
              aria-describedby={entryDescribedby(i)}
              checked={e.term?.type === 'literal' &&
                (e.term.value === 'true' || e.term.value === '1')}
              onchange={(ev) => setTerm(i, boolTerm(ev.currentTarget.checked))}
            />
          {:else if ew === 'boolean-select'}
            <select
              class="select"
              id={inputId(i)}
              aria-label={many ? nameOf(i) : undefined}
              aria-describedby={entryDescribedby(i)}
              value={e.term?.type === 'literal'
                ? e.term.value === '1'
                  ? 'true'
                  : e.term.value === '0'
                    ? 'false'
                    : e.term.value
                : ''}
              onchange={(ev) => {
                const v = ev.currentTarget.value;
                setTerm(i, v ? boolTerm(v === 'true') : null);
              }}
            >
              <option value="">Not set</option>
              <option value="true">true</option>
              <option value="false">false</option>
            </select>
          {:else if ew === 'entity'}
            <EntityPicker
              id={inputId(i)}
              label={nameOf(i)}
              hideLabel
              {ds}
              {prefixes}
              describedby={entryDescribedby(i)}
              invalid={hasProblems}
              search={searchFor(e)}
              bind:value={
                () =>
                  e.term ? { term: e.term, label: e.label ?? displayTerm(e.term, prefixes) } : null,
                (v) => setTerm(i, v?.term ?? null, v?.label)
              }
            />
          {:else if ew === 'textarea'}
            <textarea
              class="textarea"
              id={inputId(i)}
              rows="3"
              aria-label={many ? nameOf(i) : undefined}
              aria-describedby={entryDescribedby(i)}
              aria-invalid={hasProblems || undefined}
              value={e.text}
              oninput={(ev) => setText(i, ev.currentTarget.value)}></textarea>
          {:else}
            <input
              class="input"
              class:mono={ew === 'term' || ew === 'iri'}
              type={inputTypeOf(ew)}
              id={inputId(i)}
              aria-label={many ? nameOf(i) : undefined}
              aria-describedby={entryDescribedby(i)}
              aria-invalid={hasProblems || e.error ? true : undefined}
              step={ew === 'number'
                ? numberStep(fieldOf(e).constraints.datatype)
                : ew === 'datetime'
                  ? '1'
                  : undefined}
              min={ew === 'number' ? bounds.min : undefined}
              max={ew === 'number' ? bounds.max : undefined}
              placeholder={ew === 'term'
                ? 'IRI, prefixed name or "literal"'
                : ew === 'iri'
                  ? 'IRI or prefixed name'
                  : undefined}
              value={e.text}
              oninput={(ev) => setText(i, ev.currentTarget.value)}
            />
            {#if ew === 'text-lang'}
              {#if el.length}
                <select
                  class="select lang"
                  aria-label="Language of {nameOf(i)}"
                  value={e.lang}
                  onchange={(ev) => setText(i, e.text, ev.currentTarget.value)}
                >
                  {#if !el.includes(e.lang)}<option value={e.lang}>{e.lang || 'none'}</option>{/if}
                  {#each el as l (l)}<option value={l}>{l}</option>{/each}
                </select>
              {:else}
                <input
                  class="input lang"
                  aria-label="Language of {nameOf(i)}"
                  placeholder="lang"
                  value={e.lang}
                  oninput={(ev) => setText(i, e.text, ev.currentTarget.value)}
                />
              {/if}
            {/if}
          {/if}
          {#if !e.readOnly && (many || (!req && (ew === 'entity' || (!!child && e.term?.type === 'bnode')) && e.term))}
            <button
              type="button"
              class="btn sm ghost icon"
              aria-label="Remove {nameOf(i)}"
              title="Remove this value"
              onclick={() => remove(i)}>×</button
            >
          {/if}
        </div>
        {#if e.error || entryProblems(i).length}
          <div id="{inputId(i)}-problems">
            {#if e.error}<p class="problem small">{e.error}</p>{/if}
            {#each entryProblems(i) as p (p.message)}
              <p class="problem small">
                <span aria-hidden="true">⚠</span>
                {e.text || optionText(e.term ?? { type: 'literal', value: '' })}
                {p.message}
              </p>
            {/each}
          </div>
        {/if}
      {/each}
      {#if (many && growable) || (onaddchild && !entries.some((e) => e.term))}
        <button
          type="button"
          class="btn sm add"
          id="{base}-add"
          disabled={full}
          title={full ? `At most ${c.maxCount} values` : undefined}
          onclick={add}>+ Add {field.label}</button
        >
      {/if}
    </div>
  {/if}
  {#if hasFieldProblems}
    <div class="problems" id={errId}>
      {#each fieldProblems as p, j (j)}
        <p class="problem small"><span aria-hidden="true">⚠</span> {field.label} {p.message}</p>
      {/each}
      {#each results as r, i (i)}
        <p class="problem small server">
          <span aria-hidden="true">⚠</span>
          {r.value ? `${displayTerm(r.value, prefixes)}: ` : ''}{resultText(r)}
          <span class="faint">(server check)</span>
        </p>
      {/each}
    </div>
  {/if}
  {#if noted.length && editable}
    <p class="faint small">
      The browser cannot check the pattern {noted.join(', ')}. Use Preview to check it on the
      server.
    </p>
  {/if}
</div>

<style>
  .ff {
    display: grid;
    gap: 4px;
    padding: 6px 0;
    min-width: 0;
  }
  .ff-head {
    display: flex;
    align-items: baseline;
    flex-wrap: wrap;
    gap: 6px;
  }
  .ff-label {
    font-weight: 600;
    font-size: var(--fs-sm);
    color: var(--text);
  }
  .req {
    font-size: var(--fs-xs);
    color: var(--text-2);
    font-weight: 500;
  }
  .ro {
    font-size: var(--fs-xs);
    color: var(--text-3);
  }
  .help {
    margin: 0;
    font-size: var(--fs-xs);
    color: var(--text-2);
  }
  .ff-set {
    border: 0;
    padding: 0;
    margin: 0;
    display: grid;
    gap: 4px;
    min-width: 0;
  }
  .ff-set legend {
    padding: 0;
  }
  .choices {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 14px;
    align-items: center;
  }
  .choice {
    display: inline-flex;
    gap: 6px;
    align-items: center;
    font-size: var(--fs-sm);
  }
  .values {
    display: grid;
    gap: 4px;
    min-width: 0;
  }
  .value-row {
    display: flex;
    gap: 6px;
    align-items: center;
    min-width: 0;
  }
  .value-row .input,
  .value-row .select,
  .value-row .textarea {
    flex: 1 1 auto;
    min-width: 0;
  }
  .value-row .lang {
    flex: 0 0 76px;
  }
  .add {
    justify-self: start;
  }
  .ro-values {
    display: grid;
    gap: 2px;
    font-size: var(--fs-sm);
  }
  .ro-values:focus {
    outline: 2px solid var(--focus-ring);
    outline-offset: 2px;
  }
  .problem {
    margin: 0;
    color: var(--danger);
  }
  .option {
    flex: 0 0 auto;
    max-width: 10rem;
  }
  .nested-row {
    align-items: flex-start;
  }
  .child {
    flex: 1 1 100%;
    min-width: 0;
    border-left: 2px solid var(--border);
    padding: 2px 0 2px 10px;
  }
  .problem.server {
    color: var(--warn);
  }
  .invalid :global(.input),
  .invalid :global(.select),
  .invalid :global(.textarea) {
    border-color: color-mix(in srgb, var(--danger) 55%, var(--border));
  }
  .small {
    font-size: var(--fs-xs);
  }
</style>
