<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import { splitTarget } from '$lib/branches';
  import { supportError } from '$lib/classification-read';
  import * as api from '$lib/api';
  import type { AxiomJson, Selection } from '$lib/ontology';
  import {
    endpoint,
    post,
    selector,
    type DocumentResult,
    type SemanticDiff,
    type Diagram as DiagramData,
    type ClassificationResult,
  } from './review';
  import Refactor from './Refactor.svelte';
  import Diagram from './Diagram.svelte';
  let {
    target,
    sel,
    commit,
    etag,
    readonly,
    restricted,
    selected,
    name,
    add,
    committed,
    refresh,
  }: {
    target: string;
    sel: Selection;
    commit: number;
    etag: string | null;
    readonly: boolean;
    restricted: boolean;
    selected: string | null;
    name: (iri: string) => string;
    add: (axioms: AxiomJson[]) => void;
    committed: (seq: number | null, label: string, iri: string | null) => void;
    refresh: () => void;
  } = $props();
  const tools = [
    'Manchester document',
    'Refactor',
    'Semantic diff',
    'Classification',
    'Justification',
    'Schema diagram',
  ] as const;
  let tool = $state<(typeof tools)[number]>('Manchester document');
  let text = $state('');
  let goal = $state('');
  let from = $state(untrack(() => Math.max(0, commit - 1)));
  let to = $state(untrack(() => commit));
  const current = $derived(splitTarget(target));
  let fromBranch = $state(untrack(() => current.branch));
  let toBranch = $state(untrack(() => current.branch));
  let branches = $state.raw<api.Branch[]>([]);
  $effect(() => {
    if (tool !== 'Semantic diff') return;
    const abort = new AbortController();
    branches = [];
    fromBranch = toBranch = current.branch;
    const initialHead = untrack(() => commit);
    from = Math.max(0, initialHead - 1);
    to = initialHead;
    void api.branches(current.name, abort.signal).then(
      (list) => {
        if (!abort.signal.aborted) branches = list.branches.filter((b) => !b.broken);
      },
      () => {},
    ); // Branch discovery can be unavailable to a reader of the current branch.
    return () => abort.abort();
  });
  const choices = $derived([
    { name: current.branch, head: commit },
    ...branches.filter((b) => b.name !== current.branch),
  ]);
  function head(branch: string) {
    return choices.find((b) => b.name === branch)?.head;
  }
  let engine = $state('native');
  let busy = $state(false);
  let problem = $state('');
  let doc = $state.raw<DocumentResult>();
  let diff = $state.raw<SemanticDiff>();
  let diagram = $state.raw<DiagramData>();
  let result = $state.raw<ClassificationResult>();
  let ctl = new AbortController();
  onDestroy(() => ctl.abort());
  function clear() {
    ctl.abort();
    busy = false;
    problem = '';
    doc = undefined;
    diff = undefined;
    diagram = undefined;
    result = undefined;
  }
  // A live refresh invalidates revision-dependent results but keeps the
  // author's document and the axiom they are editing.
  $effect(() => {
    void commit;
    void etag;
    untrack(clear);
  });
  async function run() {
    clear();
    ctl = new AbortController();
    const { signal } = ctl;
    busy = true;
    const base = endpoint(target);
    const at = 'commit:' + commit;
    try {
      if (tool === 'Manchester document') {
        const answer = await api.json<DocumentResult>(
          base + '/parse',
          post({ as: 'document', text }, signal),
        );
        if (!signal.aborted) doc = answer;
      } else if (tool === 'Semantic diff') {
        const params = new URLSearchParams({
          ...selector(sel),
          fromBranch,
          toBranch,
          from: String(from),
          to: String(to),
          semantic: 'true',
          assertions: 'true',
        });
        const answer = await api.json<SemanticDiff>(base + '/diff?' + params, { signal });
        if (
          answer.from !== from ||
          answer.to !== to ||
          answer.fromBranch !== fromBranch ||
          answer.toBranch !== toBranch
        )
          throw new Error('The comparison returned different branches or commits.');
        if (!signal.aborted) diff = answer;
      } else if (tool === 'Schema diagram') {
        const params = new URLSearchParams({ ...selector(sel), view: 'diagram', at });
        const answer = await api.json<DiagramData>(base + '?' + params, { signal });
        if (answer.commit !== commit) throw new Error('Diagram revision changed.');
        if (!signal.aborted) diagram = answer;
      } else {
        const action =
          tool === 'Justification'
            ? { justify: goal.trim().startsWith('{') ? JSON.parse(goal) : goal.trim() }
            : engine === 'external'
              ? { engine }
              : {};
        const answer = await api.json<ClassificationResult>(
          base + '/classify?' + new URLSearchParams({ at }),
          post({ ...sel, graph: sel.graph ?? 'default', ...action }, signal),
        );
        if (answer.commit !== commit) throw new Error('Classification revision changed.');
        if (!signal.aborted) result = answer;
      }
    } catch (e) {
      if (!signal.aborted)
        problem = tool === 'Justification' ? supportError(e) : api.errorMessage(e);
    } finally {
      if (!signal.aborted) busy = false;
    }
  }
</script>

<section class="panel review" aria-label="Ontology review">
  <div class="panel-head">
    <label
      >Review tool <select class="select" bind:value={tool} onchange={clear}
        >{#each tools as choice (choice)}<option>{choice}</option>{/each}</select
      ></label
    >
    <span class="faint">Commit {commit} · {sel.graph ?? 'default graph'}</span>
  </div>
  <div class="panel-body">
    {#if tool === 'Refactor'}
      {#key JSON.stringify([commit, etag])}
        <Refactor
          {target}
          graph={sel.graph}
          {selected}
          {etag}
          {commit}
          readonly={readonly || restricted}
          {committed}
          {refresh}
        />
      {/key}
    {:else}
      <form
        onsubmit={(e) => {
          e.preventDefault();
          void run();
        }}
        oninput={clear}
      >
        {#if tool === 'Manchester document'}
          <label
            >Manchester document<textarea
              class="input mono"
              rows="10"
              required
              placeholder={'Ontology: <urn:books>\nClass: <urn:Book>'}
              bind:value={text}></textarea></label
          >
        {:else if tool === 'Semantic diff'}
          <label
            >From branch <select
              class="select"
              bind:value={fromBranch}
              onchange={(e) => {
                from = head(e.currentTarget.value) ?? 0;
                clear();
              }}
            >
              {#each choices as b (b.name)}<option value={b.name}>{b.name}</option>{/each}
            </select></label
          >
          <label
            >From commit <input
              class="input"
              required
              type="number"
              min="0"
              max={head(fromBranch)}
              bind:value={from}
            /></label
          >
          <label
            >To branch <select
              class="select"
              bind:value={toBranch}
              onchange={(e) => {
                to = head(e.currentTarget.value) ?? 0;
                clear();
              }}
            >
              {#each choices as b (b.name)}<option value={b.name}>{b.name}</option>{/each}
            </select></label
          >
          <label
            >To commit <input
              class="input"
              required
              type="number"
              min="0"
              max={head(toBranch)}
              bind:value={to}
            /></label
          >
        {:else if tool === 'Classification'}
          <label
            >Reasoner <select class="select" bind:value={engine}>
              <option value="native">Native classifier</option><option value="external"
                >External DL adapter</option
              >
            </select></label
          >
          {#if engine === 'external'}<p>
              Requires an installed adapter. This run leaves the graph unchanged.
            </p>{/if}
        {:else if tool === 'Justification'}
          <label
            >Axiom in functional syntax or JSON<textarea
              class="input mono"
              rows="3"
              placeholder="SubClassOf(<urn:A> <urn:B>)"
              required
              bind:value={goal}></textarea></label
          >
        {/if}
        <div>
          <button class="btn primary" disabled={busy}
            >{tool === 'Manchester document'
              ? 'Convert document'
              : tool === 'Semantic diff'
                ? 'Compare commits'
                : tool === 'Classification'
                  ? 'Classify'
                  : tool === 'Justification'
                    ? 'Find support'
                    : 'Draw schema'}</button
          >
          {#if busy}<button class="btn" type="button" onclick={clear}>Cancel</button>{/if}
        </div>
      </form>
    {/if}
    {#if problem}<p role="alert" class="error-box">{problem}</p>{/if}
    {#if doc}
      <h2>Canonical Manchester</h2>
      <pre>{doc.manchester}</pre>
      <details>
        <summary>Functional syntax</summary>
        <pre>{doc.ofn}</pre>
      </details>
      {#if !readonly && doc.axioms.length}
        <p>
          Add {doc.axioms.length} axioms to this graph. The existing ontology header stays unchanged.
        </p>
        <button class="btn" onclick={() => add(doc!.axioms.map((row) => row.axiom))}
          >Preview additions</button
        >
      {/if}
    {:else if diff}
      <h2>{diff.fromBranch} · {diff.from} → {diff.toBranch} · {diff.to}</h2>
      {#if !diff.hierarchy.complete}<p class="warn-text">
          Classification was incomplete or inconsistent. Some effects are unknown.
        </p>{/if}
      {#if diff.truncated}<p class="warn-text">The server truncated the axiom list.</p>{/if}
      {#each ['added', 'removed'] as side (side)}
        {@const key = side === 'added' ? 'added' : 'removed'}
        <h3>{key === 'added' ? 'Added' : 'Removed'} axioms · {diff[key].length}</h3>
        {#each diff[key] as row, i (i)}<p>
            <span class="badge" class:danger={row.effect === 'effectual'}>{row.effect}</span>
            {row.manchester}
          </p>{/each}
        <details>
          <summary>Hierarchy changes · {diff.hierarchy[key].edges.length}</summary>
          {#each diff.hierarchy[key].edges as edge, i (i)}<p>
              {edge.source}
              {edge.kind}
              {edge.target}
            </p>{/each}
          {#if diff.hierarchy[key].truncated}<p>Additional relationships omitted.</p>{/if}
        </details>
      {/each}
    {:else if result}
      {#if result.support}
        <h2>Checked support · {result.support.length} axioms</h2>
        <code>{result.goal?.ofn}</code>
        {#each result.support as row, i (i)}<p>{row.manchester}</p>{/each}
      {:else}
        <h2>
          Classification · {result.consistency ??
            (result.consistent ? 'consistent' : 'inconsistent')}
        </h2>
        {#if result.complete === false}<p class="warn-text">
            This classification is incomplete.
          </p>{/if}
        {#if result.axioms}<pre>{result.axioms.join('\n')}</pre>{/if}
        {#if result.unsatisfiable?.length}<h3>Unsatisfiable classes</h3>
          <pre>{result.unsatisfiable.join('\n')}</pre>{/if}
      {/if}
    {:else if diagram}
      <Diagram {diagram} {target} graph={sel.graph} {selected} {name} />
    {/if}
  </div>
</section>

<style>
  .review {
    overflow: auto;
    overflow-wrap: anywhere;
    min-height: 0;
  }
  .panel-head,
  form,
  .panel-body {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sp-3);
    align-items: center;
  }
  .panel-body {
    flex-direction: column;
    align-items: stretch;
  }
  form {
    align-items: end;
  }
  label {
    display: grid;
    gap: var(--sp-1);
    min-width: 0;
  }
  label:has(textarea) {
    width: 100%;
  }
  textarea {
    height: auto;
  }
  pre {
    white-space: pre-wrap;
    max-height: 24rem;
    overflow: auto;
  }
</style>
