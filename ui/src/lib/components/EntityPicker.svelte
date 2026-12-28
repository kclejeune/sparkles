<script lang="ts">
  // A combobox over Explore's label search that also takes a pasted IRI or prefixed name,
  // and with `literals` a quoted literal (the WAI-ARIA combobox pattern with a listbox).
  import { onDestroy } from 'svelte';
  import Icon from './Icon.svelte';
  import * as api from '$lib/api';
  import type { Term } from '$lib/api';
  import * as ex from '$lib/explore';
  import { shortLabel } from '$lib/graph';
  import { displayEntity, displayIri } from '$lib/rdf';

  export type Picked = { term: Term; label: string };

  let {
    id,
    label,
    ds,
    prefixes,
    value = $bindable(null),
    literals = false,
    hideLabel = false,
    describedby,
    invalid = false,
    disabled = false,
    search,
    onpicked,
  }: {
    id: string;
    label: string;
    ds: string;
    prefixes: Record<string, string>;
    value?: Picked | null;
    /** Offer a typed `"…"` as a literal (a path may end at one). */
    literals?: boolean;
    /** Keep the label for assistive technology only (a form shows its own). */
    hideLabel?: boolean;
    /** The ids of the texts that describe the input, such as its problems. */
    describedby?: string;
    invalid?: boolean;
    disabled?: boolean;
    /** How to search, in place of Explore's label search. */
    search?: (text: string, signal: AbortSignal) => Promise<ex.SearchHit[]>;
    onpicked?: () => void;
  } = $props();

  let text = $state('');
  let open = $state(false);
  let active = $state(0);
  let hits = $state<ex.SearchHit[]>([]);
  let searching = $state(false);
  let err = $state<string | null>(null);
  let timer: ReturnType<typeof setTimeout> | undefined;
  let blurTimer: ReturnType<typeof setTimeout> | undefined;
  let ctl: AbortController | undefined;
  let input: HTMLInputElement | undefined = $state();

  /** The term the text names directly: an IRI, a prefixed name, or a quoted literal. */
  const direct = $derived.by((): Picked | null => {
    const q = text.trim();
    if (!q) return null;
    const bare = q.replace(/^<(.*)>$/, '$1');
    if (/^(https?|urn|mailto|file):/i.test(bare))
      return { term: { type: 'uri', value: bare }, label: shortLabel(bare, prefixes) };
    const pn = /^([A-Za-z][\w.-]*)?:(\S*)$/.exec(q);
    if (pn && prefixes[pn[1] ?? ''] != null) {
      const iri = prefixes[pn[1] ?? ''] + pn[2];
      return { term: { type: 'uri', value: iri }, label: shortLabel(iri, prefixes) };
    }
    const lit = /^"(.*)"$/.exec(q);
    if (literals && lit) return { term: { type: 'literal', value: lit[1] }, label: q };
    return null;
  });

  const options = $derived<(Picked & { direct?: boolean; iri?: string })[]>([
    ...(direct ? [{ ...direct, direct: true }] : []),
    ...hits
      .filter((h) => !(direct?.term.type === 'uri' && direct.term.value === h.iri))
      .map((h) => ({
        term: { type: 'uri' as const, value: h.iri },
        label: displayEntity(h.iri, prefixes, h.label ? [{ '@value': h.label }] : undefined),
        iri: h.iri,
      })),
  ]);

  /** Give up the search waiting or in flight and its hits, whose text is no longer the one typed. */
  function stopSearch() {
    clearTimeout(timer);
    ctl?.abort();
    ctl = undefined;
    searching = false;
    err = null;
    hits = [];
  }

  onDestroy(() => {
    stopSearch();
    clearTimeout(blurTimer);
  });

  function onInput() {
    stopSearch();
    clearTimeout(blurTimer);
    open = true;
    active = 0;
    const q = text.trim();
    if (q.length < 2 || direct) return;
    searching = true;
    timer = setTimeout(async () => {
      const c = (ctl = new AbortController());
      try {
        const found = await (search ? search(q, c.signal) : ex.search(ds, q, c.signal));
        if (ctl === c) hits = found;
      } catch (e) {
        if (ctl === c) err = api.errorMessage(e);
      } finally {
        if (ctl === c) searching = false;
      }
    }, 250);
  }

  function pick(o: Picked) {
    stopSearch();
    value = { term: o.term, label: o.label };
    text = '';
    open = false;
    onpicked?.();
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      open = true;
      active = Math.min(active + 1, options.length - 1);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      active = Math.max(active - 1, 0);
    } else if (e.key === 'Enter' && open && options[active]) {
      // Enter picks an option; with the list closed it finds paths (the panel's form)
      e.preventDefault();
      e.stopPropagation();
      pick(options[active]);
    } else if (e.key === 'Escape' && open && text) {
      e.stopPropagation();
      open = false;
    } else if (e.key === 'Backspace' && !text && value) {
      value = null;
    }
  }

  export function focus() {
    input?.focus();
  }

  const listId = $derived(`${id}-list`);
  const shown = $derived(open && text.trim().length >= 2);
</script>

<div class="picker">
  <label class="lbl" class:sr={hideLabel} for={id}>{label}</label>
  <div class="box field-shell">
    {#if value}
      <span class="chip" title={value.term.type === 'uri' ? value.term.value : value.label}>
        <span class="chip-label">{value.label}</span>
        <button
          type="button"
          class="chip-x"
          aria-label="Clear {label}"
          {disabled}
          onclick={() => {
            value = null;
            input?.focus();
          }}><Icon name="x" size={14} /></button
        >
      </span>
    {/if}
    <input
      {id}
      bind:this={input}
      bind:value={text}
      class="input"
      placeholder={value ? '' : literals ? 'Label, IRI or "literal"' : 'Label or IRI'}
      autocomplete="off"
      role="combobox"
      aria-expanded={shown && options.length > 0}
      aria-controls={listId}
      aria-autocomplete="list"
      aria-describedby={describedby}
      aria-invalid={invalid || undefined}
      {disabled}
      aria-activedescendant={shown && options[active] ? `${listId}-${active}` : undefined}
      oninput={onInput}
      onkeydown={onKey}
      onfocus={() => {
        clearTimeout(blurTimer);
        open = true;
      }}
      onblur={() => (blurTimer = setTimeout(() => (open = false), 150))}
    />
    {#if searching}<span class="spinner"></span>{/if}
  </div>
  {#if shown}
    <div class="results" id={listId} role="listbox" aria-label="{label} choices">
      {#each options as o, i (o.label + (o.direct ? '!' : '') + (o.iri ?? ''))}
        <div
          id="{listId}-{i}"
          role="option"
          tabindex="-1"
          aria-selected={i === active}
          class="hit"
          class:active={i === active}
          onmouseenter={() => (active = i)}
          onmousedown={(e) => e.preventDefault()}
          onclick={() => pick(o)}
          onkeydown={() => {}}
        >
          {#if o.direct}
            <span
              >Use <span class="mono"
                >{o.term.type === 'uri' ? displayIri(o.term.value, prefixes) : o.label}</span
              ></span
            >
          {:else}
            <span class="hit-label">{o.label}</span>
            <span class="hit-iri mono">{displayIri(o.iri ?? '', prefixes)}</span>
          {/if}
        </div>
      {:else}
        {#if !searching}<div class="hit none">
            {err ?? `Nothing matches “${text.trim()}”.`}
          </div>{/if}
      {/each}
    </div>
  {/if}
</div>

<style>
  .picker {
    position: relative;
    min-width: 0;
    flex: 1 1 200px;
  }
  .lbl.sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }
  .lbl {
    display: block;
    font-size: var(--fs-xs);
    color: var(--text-2);
    margin-bottom: 3px;
  }
  .box {
    display: flex;
    align-items: center;
    gap: var(--sp-1);
    border: 1px solid var(--control-edge);
    border-radius: var(--r);
    background: var(--surface);
    padding: 2px 6px;
    min-height: max(32px, var(--target-size));
  }
  .box:has(input[aria-invalid='true']) {
    border-color: var(--danger);
  }
  .input {
    flex: 1;
    min-width: 40px;
    border: 0;
    background: transparent;
    color: var(--text);
    padding: 4px 2px;
    outline: none;
  }
  .chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    max-width: 70%;
    padding: 1px 4px 1px 8px;
    border-radius: var(--r-pill);
    background: color-mix(in srgb, var(--spark) 14%, var(--surface));
    font-size: var(--fs-sm);
  }
  .chip-label {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .chip-x {
    border: 0;
    background: transparent;
    color: var(--text-2);
    cursor: pointer;
    display: grid;
    place-items: center;
    flex: none;
    width: var(--target-size);
    height: var(--target-size);
    padding: 0;
  }
  .results {
    position: absolute;
    z-index: 30;
    left: 0;
    right: 0;
    top: 100%;
    margin-top: 2px;
    max-height: 260px;
    overflow: auto;
    background: var(--surface);
    border: 1px solid var(--border-strong);
    border-radius: var(--r);
    box-shadow: var(--shadow-pop);
  }
  .hit {
    min-height: var(--target-size);
    justify-content: center;
    display: flex;
    flex-direction: column;
    padding: 6px 10px;
    cursor: pointer;
    min-width: 0;
  }
  .hit.active {
    background: color-mix(in srgb, var(--spark) 12%, var(--surface));
  }
  .hit-label {
    font-size: var(--fs-sm);
  }
  .hit-iri {
    font-size: var(--fs-xs);
    color: var(--text-3);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .hit.none {
    color: var(--text-3);
    cursor: default;
  }
</style>
