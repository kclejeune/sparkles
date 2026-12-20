<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import * as api from '$lib/api';
  import { isPreview } from '$lib/ontology';
  import type { WritePreview } from '$lib/validation-overlay';
  import DiffLines from '$components/DiffLines.svelte';
  import { refactor, refactorBody, type Refactor, type Plan } from './review';
  let {
    target,
    graph,
    selected,
    etag,
    commit,
    readonly,
    committed,
    refresh,
  }: {
    target: string;
    graph: string | null;
    selected: string | null;
    etag: string | null;
    commit: number;
    readonly: boolean;
    committed: (seq: number | null, label: string, iri: string | null) => void;
    refresh: () => void;
  } = $props();
  let op = $state<Refactor>('rename');
  let source = $state(untrack(() => selected ?? ''));
  let replacement = $state('');
  let text = $state('');
  let preview = $state.raw<{ plan: Plan; result: WritePreview }>();
  let busy = $state(false);
  let problem = $state('');
  let ctl = new AbortController();
  let live = true;
  onDestroy(() => {
    live = false;
    ctl.abort();
  });
  async function check() {
    if (busy || readonly || !etag) return;
    problem = '';
    busy = true;
    preview = undefined;
    try {
      const plan = {
        target,
        commit,
        etag,
        body: refactorBody(graph, op, source.trim(), replacement.trim(), text),
      };
      const result = await refactor(plan, true, ctl.signal);
      if (!isPreview(result) || (result.wouldCommit && result.head !== plan.commit))
        throw new Error('The preview did not confirm this revision. Refresh the ontology.');
      preview = { plan, result };
    } catch (e) {
      problem = api.errorMessage(e);
    } finally {
      busy = false;
    }
  }
  async function apply() {
    if (
      busy ||
      readonly ||
      !preview ||
      preview.plan.etag !== etag ||
      preview.result.outcome !== 'commit' ||
      !preview.result.wouldCommit
    )
      return;
    busy = true;
    problem = '';
    const { plan } = preview;
    try {
      const answer = await refactor(plan, false);
      const receipt = api.receiptOf(answer);
      if (!receipt) throw new Error('No commit receipt was returned. Refresh before retrying.');
      const action = plan.body.refactor;
      if (live)
        committed(
          receipt.committed ? receipt.commit.seq : null,
          `Refactor · ${action.op}`,
          action.op === 'rename' || action.op === 'merge' ? (action.replacement ?? null) : null,
        );
    } catch (e) {
      problem = api.errorMessage(e);
    } finally {
      busy = false;
      preview = undefined;
    }
  }
</script>

<h2>Refactor the selected graph</h2>
{#if readonly}<p>Refactoring requires write access and a complete read view.</p>{/if}
<form
  onsubmit={(e) => {
    e.preventDefault();
    void check();
  }}
>
  <fieldset disabled={readonly || busy || !!preview}>
    <label
      >Operation<select class="select" bind:value={op}>
        <option value="rename">Rename</option><option value="merge">Merge</option>
        <option value="deprecate">Deprecate</option><option value="delete">Delete</option><option
          value="move">Move axioms</option
        >
      </select></label
    >
    {#if op !== 'move'}<label
        >Source IRI<input class="input mono" required bind:value={source} /></label
      >{/if}
    {#if op !== 'delete'}<label
        >{op === 'move' ? 'Target graph IRI or default' : 'Replacement IRI'}<input
          class="input mono"
          required
          bind:value={replacement}
        /></label
      >{/if}
    {#if op === 'move'}<label
        >Axioms in functional syntax, one per line<textarea
          class="input mono"
          rows="6"
          required
          bind:value={text}></textarea></label
      >{/if}
    {#if op === 'delete'}<p>
        Deletion is refused if another statement uses this entity as a predicate or object.
      </p>{/if}
    <button class="btn primary" disabled={!etag}>Preview refactoring</button>
  </fieldset>
</form>
{#if preview}
  {@const p = preview.result}
  <p role="status">
    Commit {preview.plan.commit} · {p.outcome} · +{p.commit?.inserted ?? 0} −{p.commit?.deleted ??
      0}
  </p>
  {#if p.changes}<DiffLines
      quads={p.changes.quads}
      total={p.changes.total}
      label="Triples the edit would change"
      maxHeight={280}
      ds={target}
    />{/if}
  {#if p.head !== preview.plan.commit}
    <p class="warn-text">
      The server is at commit {p.head}. Refresh before making another preview.
    </p>
    <button class="btn" onclick={refresh}>Refresh ontology</button>
  {/if}
  {#if p.validation}
    <details>
      <summary
        >Write validation · {p.validation.status ?? 'checked'}{p.validation.blocking != null
          ? ' · ' + p.validation.blocking + ' blocking'
          : ''}</summary
      >
      <pre>{JSON.stringify(p.validation, null, 2)}</pre>
    </details>
  {/if}
  {#if p.error}<p role="alert">{p.error}</p>{/if}
  <div>
    <button class="btn" disabled={busy} onclick={() => (preview = undefined)}>Back to edit</button>
    <button
      class="btn primary"
      disabled={busy ||
        readonly ||
        etag !== preview.plan.etag ||
        !p.wouldCommit ||
        p.outcome !== 'commit'}
      onclick={apply}>Apply refactoring</button
    >
  </div>
{/if}
{#if problem}<p role="alert" class="error-box">{problem}</p>
  <button class="btn" onclick={refresh}>Refresh ontology</button>{/if}

<style>
  pre {
    max-height: 20rem;
    overflow: auto;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  fieldset,
  label {
    display: grid;
    gap: var(--sp-2);
    min-width: 0;
  }
  fieldset {
    border: 0;
    padding: 0;
    gap: var(--sp-3);
  }
  button {
    justify-self: start;
  }
  textarea {
    height: auto;
  }
</style>
