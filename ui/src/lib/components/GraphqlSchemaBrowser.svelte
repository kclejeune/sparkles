<script lang="ts">
  // The API schema of a dataset: its types with their fields, arguments and descriptions,
  // or the SDL as the server prints it. A type name leads to that type, and a root field can
  // start a document in the playground.
  import { namedType, typeGroups, type ApiSchema, type FieldDef, type TypeDef } from '$lib/graphql';
  import GraphqlEditor from './GraphqlEditor.svelte';
  import Icon from './Icon.svelte';

  let {
    sdl,
    schema,
    name,
    ontry,
  }: {
    sdl: string;
    schema: ApiSchema;
    /** What the schema belongs to, for the downloaded file's name. */
    name: string;
    ontry: (kind: 'query' | 'mutation', field: FieldDef) => void;
  } = $props();

  let view = $state<'types' | 'sdl'>('types');
  let filter = $state('');
  let chosen = $state<string | null>(null);
  let detail: HTMLElement | undefined = $state();
  let copied = $state(false);

  const groups = $derived(typeGroups(schema, filter));
  const type = $derived<TypeDef | undefined>(
    schema.types.get(chosen ?? '') ?? schema.types.get(schema.query) ?? groups[0]?.types[0],
  );
  const root = $derived(
    type?.name === schema.query ? 'query' : type?.name === schema.mutation ? 'mutation' : null,
  );
  /** The types whose fields or members name the open one. */
  const usedBy = $derived(
    type && !root
      ? [...schema.types.values()].filter(
          (t) =>
            t !== type &&
            (t.links.includes(type.name) ||
              t.fields.some(
                (f) =>
                  namedType(f.type) === type.name ||
                  f.args.some((a) => namedType(a.type) === type.name),
              )),
        )
      : [],
  );

  function open(n: string) {
    chosen = n;
    detail?.focus({ preventScroll: true });
    detail?.scrollIntoView?.({ block: 'nearest' });
  }

  async function copy() {
    await navigator.clipboard.writeText(sdl);
    copied = true;
    setTimeout(() => (copied = false), 1500);
  }

  function download() {
    const url = URL.createObjectURL(new Blob([sdl], { type: 'text/plain' }));
    const a = document.createElement('a');
    a.href = url;
    a.download = `${name.replace('@', '-')}.graphql`;
    a.click();
    URL.revokeObjectURL(url);
  }
</script>

{#snippet ref(t: string)}
  {@const n = namedType(t)}
  {@const at = t.indexOf(n)}
  <span class="mono ref"
    >{t.slice(0, at)}{#if schema.types.has(n)}<button
        type="button"
        class="link"
        onclick={() => open(n)}>{n}</button
      >{:else}{n}{/if}{t.slice(at + n.length)}</span
  >
{/snippet}

<section class="panel" aria-label="API schema">
  <div class="panel-head">
    <span class="segmented" role="radiogroup" aria-label="Schema view">
      {#each [['types', 'Types'], ['sdl', 'SDL']] as const as [v, l] (v)}
        <button type="button" role="radio" aria-checked={view === v} onclick={() => (view = v)}
          >{l}</button
        >
      {/each}
    </span>
    <span class="faint small">{schema.types.size} types</span>
    <span class="spacer"></span>
    <button class="btn sm ghost" type="button" onclick={copy}
      ><Icon name="copy" size={13} /> {copied ? 'Copied' : 'Copy SDL'}</button
    >
    <button class="btn sm ghost" type="button" onclick={download}
      ><Icon name="download" size={13} /> Download</button
    >
  </div>
  {#if view === 'sdl'}
    <div class="panel-body">
      <GraphqlEditor value={sdl} label="API schema as SDL" readonly height={520} />
    </div>
  {:else}
    <div class="browser">
      <nav aria-label="Schema types">
        <input
          class="input"
          type="search"
          placeholder="Filter types and fields"
          aria-label="Filter types and fields"
          bind:value={filter}
        />
        {#each groups as g (g.label)}
          <h3>{g.label}</h3>
          <ul>
            {#each g.types as t (t.name)}
              <li>
                <button
                  type="button"
                  class="type mono"
                  aria-current={t === type ? 'true' : undefined}
                  onclick={() => open(t.name)}>{t.name}</button
                >
              </li>
            {/each}
          </ul>
        {:else}
          <p class="faint small">No type or field matches.</p>
        {/each}
      </nav>
      {#if type}
        <article bind:this={detail} tabindex="-1" aria-label={type.name}>
          <h2 class="mono">{type.name} <span class="badge">{type.kind}</span></h2>
          {#if type.description}<p class="muted">{type.description}</p>{/if}
          {#if type.links.length}
            <p class="small">
              {type.kind === 'union' ? 'One of' : 'Implements'}
              {#each type.links as l, i (l)}{i ? ', ' : ''}{@render ref(l)}{/each}
            </p>
          {/if}
          {#if type.fields.length}
            <ul class="fields" aria-label="Fields of {type.name}">
              {#each type.fields as f (f.name)}
                <li>
                  <div class="field">
                    <span class="mono"><strong>{f.name}</strong>: </span>{@render ref(f.type)}
                    {#if root}
                      <button
                        type="button"
                        class="btn sm ghost try"
                        aria-label="Try {f.name} in the playground"
                        onclick={() => ontry(root, f)}><Icon name="play" size={12} /> Try</button
                      >
                    {/if}
                  </div>
                  {#if f.description}<p class="muted small">{f.description}</p>{/if}
                  {#if f.args.length}
                    <ul class="args small" aria-label="Arguments of {f.name}">
                      {#each f.args as a (a.name)}
                        <li>
                          <span class="mono">{a.name}: </span>{@render ref(a.type)}{#if a.default}
                            <span class="mono faint">= {a.default}</span>{/if}
                          {#if a.description}<span class="muted">{a.description}</span>{/if}
                        </li>
                      {/each}
                    </ul>
                  {/if}
                </li>
              {/each}
            </ul>
          {/if}
          {#if type.values.length}
            <ul class="fields" aria-label="Values of {type.name}">
              {#each type.values as v (v.name)}
                <li>
                  <span class="mono">{v.name}</span>
                  {#if v.description}<p class="muted small">{v.description}</p>{/if}
                </li>
              {/each}
            </ul>
          {/if}
          {#if usedBy.length}
            <p class="small used">
              Used by
              {#each usedBy as t, i (t.name)}{i ? ', ' : ''}{@render ref(t.name)}{/each}
            </p>
          {/if}
        </article>
      {/if}
    </div>
  {/if}
</section>

<style>
  .browser {
    display: grid;
    grid-template-columns: minmax(200px, 280px) minmax(0, 1fr);
    min-height: 320px;
  }
  nav {
    display: grid;
    align-content: start;
    gap: var(--sp-1);
    padding: var(--sp-3);
    border-right: 1px solid var(--border);
    max-height: 640px;
    overflow: auto;
  }
  nav h3 {
    margin-top: var(--sp-2);
    font-size: var(--fs-sm);
    color: var(--text-3);
  }
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .type {
    display: block;
    width: 100%;
    min-height: var(--target-size);
    padding: var(--sp-1) var(--sp-2);
    border: 0;
    border-radius: var(--r-sm);
    background: none;
    color: var(--text);
    font-size: var(--fs-sm);
    text-align: left;
    overflow-wrap: anywhere;
    cursor: pointer;
  }
  .type:hover {
    background: var(--hover);
  }
  .type[aria-current] {
    background: var(--spark-soft);
    color: var(--spark-ink);
  }
  .type:focus-visible,
  article:focus-visible {
    outline: 2px solid var(--focus-ring);
    outline-offset: -2px;
  }
  article {
    display: grid;
    align-content: start;
    gap: var(--sp-3);
    padding: var(--sp-3) var(--sp-4);
    max-height: 640px;
    overflow: auto;
  }
  article h2 {
    font-size: var(--fs-md);
    overflow-wrap: anywhere;
  }
  .fields > li {
    padding: var(--sp-2) 0;
    border-top: 1px solid var(--border);
    overflow-wrap: anywhere;
  }
  .field {
    font-size: var(--fs-sm);
  }
  .try {
    margin-left: var(--sp-2);
  }
  .args {
    margin: var(--sp-1) 0 0 var(--sp-4);
    display: grid;
    gap: var(--sp-1);
  }
  .link {
    padding: 0;
    border: 0;
    background: none;
    color: var(--iri);
    font: inherit;
    cursor: pointer;
  }
  .field .ref,
  .args .ref {
    margin-left: 1ch;
  }
  .used {
    overflow-wrap: anywhere;
  }
  @media (max-width: 760px) {
    .browser {
      grid-template-columns: minmax(0, 1fr);
    }
    nav {
      max-height: 260px;
      border-right: 0;
      border-bottom: 1px solid var(--border);
    }
  }
</style>
