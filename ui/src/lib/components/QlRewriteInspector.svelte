<script lang="ts">
  import { fmtCompact, fmtInt, fmtMs, formatSse } from '$lib/format';
  import type { QlRewriteSummary } from '$lib/reasoning-ux';
  import Icon from './Icon.svelte';

  let {
    summary,
    explaining = false,
    onexplain,
    initialOpen = false,
  }: {
    summary: QlRewriteSummary;
    /** True while an Explain request is in flight. */
    explaining?: boolean;
    /** Trigger `POST /{ds}/explain` with the active reasoning settings. */
    onexplain?: () => void;
    initialOpen?: boolean;
  } = $props();

  let toggled = $state<boolean | null>(null);
  const open = $derived(toggled ?? initialOpen);

  const formattedAlgebra = $derived.by(() => {
    if (!summary.algebraText) return null;
    const t = summary.algebraText.trim();
    if (t.startsWith('(')) return formatSse(t);
    return t;
  });
</script>

{#if summary.hasReasoningOps}
  <section
    class="ql-inspector"
    aria-label="QL Rewrite and Query Reasoning Inspector"
    data-testid="ql-rewrite-inspector"
  >
    <div class="bar">
      <button type="button" class="toggle" aria-expanded={open} onclick={() => (toggled = !open)}>
        <span class="caret" class:open>▸</span>
        <Icon name="layers" size={13} />
        <strong
          >{summary.isQlRewrite ? 'QL Rewrite Inspector' : 'Query-Time Reasoning Inspector'}</strong
        >
      </button>
      <div class="chips">
        {#if summary.isQlRewrite}
          <span class="badge iri">OWL 2 QL</span>
        {/if}
        {#if summary.totalBranches > 0}
          <span class="badge mono" data-testid="ql-branches">
            {fmtInt(summary.totalBranches)}
            {summary.totalBranches === 1 ? 'branch' : 'branches'}
          </span>
        {/if}
        {#if summary.derivation}
          <span class="badge mono" data-testid="ql-derivation">
            {summary.derivation.mode} · {fmtCompact(summary.derivation.derived)} derived ·
            {summary.derivation.cached}/{summary.derivation.tables} cached
          </span>
        {/if}
        {#if summary.owlQl && !summary.owlQl.error}
          {#if (summary.owlQl.outsideCount ?? 0) > 0}
            <span
              class="badge warn"
              title="{summary.owlQl
                .outsideCount} axiom(s) outside OWL 2 QL are ignored during rewriting"
            >
              {fmtInt(summary.owlQl.outsideCount)} outside QL
            </span>
          {:else if (summary.owlQl.axioms ?? 0) > 0}
            <span class="badge ok">{fmtInt(summary.owlQl.axioms)} QL axioms</span>
          {/if}
        {/if}
      </div>
      <span class="spacer"></span>
      {#if !formattedAlgebra && onexplain}
        <button
          type="button"
          class="btn xs ghost"
          disabled={explaining}
          onclick={onexplain}
          title="Run EXPLAIN with the active reasoning mode to inspect the rewritten algebra"
        >
          {#if explaining}<span class="spinner"></span>{:else}<Icon name="zap" size={12} />{/if}
          Inspect rewrite
        </button>
      {/if}
    </div>

    {#if open}
      <div class="body">
        {#if summary.operators.length > 0}
          <div class="block">
            <h4 class="subhead">Reasoning & rewrite operators</h4>
            <ul class="ops">
              {#each summary.operators as op (op.id)}
                <li>
                  <span class="badge mono">{op.op}</span>
                  <span class="desc">{op.description || 'Query-time reasoning step'}</span>
                  <span class="stats faint mono small">
                    {#if op.branches != null}{fmtInt(op.branches)} branches{/if}
                    {#if op.derived != null}
                      {op.branches != null ? ' · ' : ''}{fmtCompact(op.derived)} derived
                    {/if}
                    {#if op.tables != null}
                      {' · '}{op.cached ?? 0}/{op.tables} tables cached
                    {/if}
                    {#if op.timeMs != null}
                      {' · '}{fmtMs(op.timeMs)}
                    {/if}
                  </span>
                </li>
              {/each}
            </ul>
          </div>
        {/if}

        {#if summary.owlQl}
          <div class="block">
            <h4 class="subhead">OWL 2 QL ontology profile coverage</h4>
            {#if summary.owlQl.error}
              <p class="error-text small">{summary.owlQl.error}</p>
            {:else}
              <p class="small faint">
                Checked {fmtInt(summary.owlQl.axioms ?? 0)} axioms
                {#if summary.owlQl.checkedAt != null}at commit {summary.owlQl.checkedAt}{/if}
                {#if (summary.owlQl.outsideCount ?? 0) > 0}
                  — <strong>{fmtInt(summary.owlQl.outsideCount)} outside OWL 2 QL</strong> (ignored during
                  query rewriting).
                {:else}
                  — all axioms are within OWL 2 QL.
                {/if}
              </p>
              {#if summary.owlQl.outside && summary.owlQl.outside.length > 0}
                <ul class="outside-list mono small">
                  {#each summary.owlQl.outside.slice(0, 10) as ax, i (i)}
                    <li>
                      <code>{ax.ofn ?? ax.type ?? 'Axiom'}</code>
                      {#if ax.message}<span class="faint"> — {ax.message}</span>{/if}
                    </li>
                  {/each}
                </ul>
              {/if}
            {/if}
          </div>
        {/if}

        {#if formattedAlgebra}
          <div class="block">
            <h4 class="subhead">
              Rewritten algebra
              {#if summary.unionCount > 0}
                <span class="faint"
                  >({fmtInt(summary.unionCount)} union {summary.unionCount === 1
                    ? 'operator'
                    : 'operators'})</span
                >
              {/if}
            </h4>
            <pre class="algebra mono">{formattedAlgebra}</pre>
          </div>
        {:else}
          <p class="faint small">
            Run <strong>Inspect rewrite</strong> (or click <strong>Explain</strong>) to fetch the
            rewritten SPARQL algebra and physical plan for this query.
          </p>
        {/if}
      </div>
    {/if}
  </section>
{/if}

<style>
  .ql-inspector {
    border-top: 1px solid var(--border);
    border-bottom: 1px solid var(--border);
    background: color-mix(in srgb, var(--iri) 3%, var(--surface));
    font-size: var(--fs-sm);
  }
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    padding: 6px 12px;
  }
  .toggle {
    border: 0;
    background: none;
    padding: 0;
    color: var(--text);
    font-size: var(--fs-sm);
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }
  .caret {
    display: inline-block;
    transition: transform 0.12s ease;
    color: var(--text-2);
  }
  .caret.open {
    transform: rotate(90deg);
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 5px;
  }
  .body {
    padding: 8px 12px 12px;
    border-top: 1px solid var(--border);
    display: grid;
    gap: 10px;
  }
  .subhead {
    margin: 0 0 5px;
    font-size: var(--fs-xs);
    font-weight: 600;
    color: var(--text-2);
  }
  .ops,
  .outside-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 4px;
  }
  .ops li {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    padding: 4px 8px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface);
  }
  .desc {
    color: var(--text);
    font-size: var(--fs-xs);
  }
  .algebra {
    margin: 0;
    padding: 8px 10px;
    max-height: 220px;
    overflow: auto;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface);
    font-size: 11px;
    line-height: 1.45;
  }
</style>
