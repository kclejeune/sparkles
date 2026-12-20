<script lang="ts">
  import { explainKeptClause, type KeptClause } from '$lib/classification-read';
  let { clause }: { clause: KeptClause } = $props();
  let support = $state<string[] | null>(null);
  let error = $state('');
  $effect(() => {
    const abort = new AbortController();
    support = null;
    error = '';
    void explainKeptClause(clause, abort.signal)
      .then((rows) => {
        if (!abort.signal.aborted) support = rows;
      })
      .catch((e) => {
        if (!abort.signal.aborted) error = e.message || 'No verified support is available.';
      });
    return () => abort.abort();
  });
</script>

<section aria-label="Classification justification">
  <p>Commit {clause.view.commit} · Classification {clause.source.resultId}</p>
  <p>{clause.about} · {clause.part} · {clause.iri}</p>
  {#if error}<p role="alert">{error}</p>
  {:else if support}
    <h3>Verified support</h3>
    <ul>
      {#each support as axiom}<li><code>{axiom}</code></li>{/each}
    </ul>
    {#if !support.length}<p>This clause holds without additional axioms.</p>{/if}
  {:else}<p role="status">Checking support…</p>{/if}
</section>

<style>
  section {
    overflow-wrap: anywhere;
    padding: 0.75rem;
  }
</style>
