<script lang="ts">
  // Why a previewed write would entail a triple. No commit holds the candidate state, so the
  // proof is a derivation the server verified on the state before the write plus missing
  // facts, shown only when the write adds every one of those facts to the inputs of the
  // program that compared the inferences.
  import * as api from '$lib/api';
  import { candidateDerivation, statementOf, type Facts } from '$lib/consequences';
  import { explanationProgram } from '$lib/explanation-program';
  import type { PrefixMap } from '$lib/rdf';
  import { explainMissing, how, type Derivation, type WhyTriple } from '$lib/why';
  import TermView from './TermView.svelte';

  let {
    ds,
    triple,
    commit,
    facts,
    profile,
    prefixes,
  }: {
    ds: string;
    triple: WhyTriple;
    /** The commit the preview read. */
    commit: number;
    facts: Facts;
    /** The comparison's profile, or '' for the recorded program. */
    profile: string;
    prefixes: PrefixMap;
  } = $props();

  type Found = ReturnType<typeof candidateDerivation>;
  type Result = { found: Found } | { message: string };
  let result = $state.raw<Result | null>(null);

  async function search(at: number, listed: Facts, signal: AbortSignal): Promise<Result> {
    const program = await explanationProgram(ds, profile, signal);
    if (!program.ok) return { message: program.message };
    const r = await explainMissing(ds, triple, signal, {
      maxMissing: 4,
      maxHypotheses: 100,
      profile: program.profile,
    });
    if (r.commit !== at)
      return {
        message: `The branch changed after commit ${at}. Refresh the preview to explain this inference.`,
      };
    if (r.entailed)
      return {
        message: `The proof cannot be verified, because explanations already derive this triple at commit ${at}.`,
      };
    return { found: candidateDerivation(r, listed, program.inputs) };
  }

  $effect(() => {
    const ctl = new AbortController();
    result = null;
    search(commit, facts, ctl.signal).then(
      (r) => {
        if (!ctl.signal.aborted) result = r;
      },
      (e) => {
        if (!ctl.signal.aborted) result = { message: api.errorMessage(e) };
      },
    );
    return () => ctl.abort();
  });
</script>

{#snippet line(t: WhyTriple)}
  <span class="mono"
    ><TermView term={t.s} {prefixes} />
    <TermView term={t.p} {prefixes} />
    <TermView term={t.o} {prefixes} /></span
  >
{/snippet}
{#snippet node(d: Derivation)}
  <li>
    {@render line(d.triple)}
    <span class="faint">{d.missing ? 'added by this write' : how(d)}</span>
    {#if d.premises?.length}<ul>
        {#each d.premises as p, i (i)}{@render node(p)}{/each}
      </ul>{/if}
  </li>
{/snippet}

<section aria-label="Proof in the previewed state">
  <p>{@render line(triple)}</p>
  {#if !result}
    <p class="faint" role="status"><span class="spinner"></span> Searching for a derivation…</p>
  {:else if 'message' in result}
    <p class="error-box" role="status">{result.message}</p>
  {:else if result.found.ok}
    <p>This inference follows from commit {commit} and these facts that the write adds.</p>
    <ul>
      {#each result.found.uses as q, i (i)}<li class="mono added">+ {statementOf(q)}</li>{/each}
    </ul>
    <h3>Derivation</h3>
    <ul aria-label="Derivation">{@render node(result.found.tree)}</ul>
  {:else}
    <p role="status">
      {#if result.found.unverified}
        The proof cannot be verified. The search found a derivation from added facts, but it is
        incomplete, or it rests on graphs or facts that the write can change.
      {:else}
        No derivation was found from the listed changes within the search limits.
      {/if}
      The inference is still part of the preview, and its full proof is available once the write commits.
    </p>
  {/if}
</section>

<style>
  section {
    display: grid;
    gap: var(--sp-3);
    padding: 12px 16px;
  }
  p {
    margin: 0;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  ul ul {
    margin-left: 9px;
    padding-left: 12px;
    border-left: 1px solid var(--border);
  }
  li {
    padding: 2px 6px;
    overflow-wrap: anywhere;
  }
  .added {
    background: var(--added-soft);
    border-radius: var(--r-sm);
  }
</style>
