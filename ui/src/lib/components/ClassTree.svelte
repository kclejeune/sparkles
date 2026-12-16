<script lang="ts">
  import type { Schema } from '$lib/explore';
  import { deltaText, type CountChange } from '$lib/explore-time';
  import { fmtCompact } from '$lib/format';
  import { shortLabel } from '$lib/graph';
  import type { PrefixMap } from '$lib/rdf';
  import ClassTree from './ClassTree.svelte';
  import Icon from './Icon.svelte';

  let {
    schema,
    iris,
    prefixes,
    open,
    selected,
    onselect,
    ontoggle,
    depth = 0,
    path = [],
    changes,
  }: {
    schema: Schema;
    iris: string[];
    prefixes: PrefixMap;
    open: Set<string>;
    selected: string | null;
    onselect: (iri: string) => void;
    ontoggle: (iri: string) => void;
    depth?: number;
    path?: string[];
    /** Comparing two commits: the change of each class's instances. */
    changes?: ReadonlyMap<string, CountChange>;
  } = $props();
</script>

<ul class="tree" role={depth === 0 ? 'tree' : 'group'}>
  {#each iris as iri (iri)}
    {@const c = schema.classes.get(iri)}
    {#if c && !path.includes(iri)}
      {@const kids = c.subs.filter((s) => !path.includes(s))}
      {@const isOpen = open.has(iri)}
      {@const ch = changes?.get(iri)}
      <li
        role="treeitem"
        aria-expanded={kids.length ? isOpen : undefined}
        aria-selected={selected === iri}
      >
        <div class="node" class:sel={selected === iri} style:padding-left="{depth * 16 + 4}px">
          {#if kids.length}
            <button
              class="twisty"
              class:open={isOpen}
              aria-expanded={isOpen}
              aria-label={isOpen ? 'Collapse' : 'Expand'}
              onclick={() => ontoggle(iri)}
            >
              <Icon name="chevron" size={12} />
            </button>
          {:else}
            <span class="twisty-space"></span>
          {/if}
          <button class="label" title={iri} onclick={() => onselect(iri)}>
            <span class="name">{c.label ?? shortLabel(iri, prefixes)}</span>
            {#if c.label}<span class="iri">{shortLabel(iri, prefixes)}</span>{/if}
          </button>
          {#if c.cycle.length}<span
              class="cycle"
              title="On a subClassOf cycle with {c.cycle
                .map((x) => schema.classes.get(x)?.label ?? shortLabel(x, prefixes))
                .join(', ')}"><Icon name="cycle" size={12} /></span
            >{/if}
          {#if !c.declared && !c.builtin}<span
              class="tag"
              title="Used (as a type or in a subClassOf axiom) but not declared as rdfs:Class, owl:Class or rdfs:Datatype"
              >undeclared</span
            >{/if}
          {#if kids.length}<span class="kids faint" title="{kids.length} subclasses"
              >{kids.length}</span
            >{/if}
          {#if ch}
            <span
              class="delta"
              class:add={ch.delta > 0 || ch.mark === 'added'}
              class:del={ch.delta < 0}
              title={ch.mark === 'added'
                ? 'Added since the earlier commit'
                : 'Instances since the earlier commit'}
              >{#if ch.mark === 'added'}<span class="tag new">added</span>{/if}{deltaText(
                ch.delta,
              )}</span
            >
          {/if}
          <span class="count" class:zero={!c.instances} title="{c.instances} instances"
            >{fmtCompact(c.instances)}</span
          >
        </div>
        {#if kids.length && isOpen}
          <ClassTree
            {schema}
            iris={kids}
            {prefixes}
            {open}
            {selected}
            {onselect}
            {ontoggle}
            depth={depth + 1}
            path={[...path, iri]}
            {changes}
          />
        {/if}
      </li>
    {/if}
  {/each}
</ul>

<style>
  .tree {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .node {
    display: flex;
    align-items: center;
    gap: 4px;
    min-height: max(28px, var(--target-size));
    padding-right: 10px;
    border-radius: 4px;
  }
  .node:hover {
    background: var(--hover);
  }
  .node.sel {
    background: color-mix(in srgb, var(--iri) 12%, transparent);
  }
  .twisty {
    all: unset;
    display: grid;
    place-items: center;
    width: var(--target-size);
    height: var(--target-size);
    border-radius: 3px;
    color: var(--text-3);
    cursor: pointer;
    flex: none;
  }
  .twisty:hover {
    color: var(--text);
    background: var(--active);
  }
  .twisty :global(.icon) {
    transition: transform 0.12s;
  }
  .twisty.open :global(.icon) {
    transform: rotate(90deg);
  }
  .twisty-space {
    width: var(--target-size);
    flex: none;
  }
  .label {
    all: unset;
    display: flex;
    align-items: center;
    min-height: var(--target-size);
    gap: 8px;
    min-width: 0;
    flex: 1;
    cursor: pointer;
    overflow: hidden;
    white-space: nowrap;
  }
  .twisty:focus-visible,
  .label:focus-visible {
    outline: 2px solid var(--focus-ring);
    outline-offset: -2px;
  }
  .name {
    font-weight: 500;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .iri {
    font-family: var(--font-mono);
    font-size: var(--fs-xs);
    color: var(--text-3);
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .kids {
    font-size: var(--fs-xs);
  }
  .cycle {
    display: inline-flex;
    color: var(--warn);
    flex: none;
  }
  .tag {
    flex: none;
    padding: 0 5px;
    border: 1px solid var(--border);
    border-radius: 8px;
    font-size: 10px;
    color: var(--text-3);
  }
  .count {
    min-width: 34px;
    text-align: right;
    font-size: var(--fs-xs);
    font-weight: 600;
    font-variant-numeric: tabular-nums;
    color: var(--literal);
  }
  .delta {
    flex: none;
    display: inline-flex;
    align-items: baseline;
    gap: 4px;
    font-size: var(--fs-xs);
    font-weight: 600;
    font-variant-numeric: tabular-nums;
  }
  .delta.add {
    color: var(--added);
  }
  .delta.del {
    color: var(--removed);
  }
  .tag.new {
    color: var(--added);
    border-color: var(--added);
  }
  .count.zero {
    color: var(--text-3);
    font-weight: 400;
  }
</style>
