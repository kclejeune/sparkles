<script lang="ts">
  // What rests on the write: the verdict of the target's required checks, and for each fact
  // the write removes a preview of removing that fact alone on a draft branch.
  import { tick } from 'svelte';
  import type { SupportFact } from '$lib/api';
  import { splitTarget } from '$lib/branches';
  import { removedFact, statementOf, type Impact } from '$lib/consequences';
  import { fmtInt } from '$lib/format';
  import type { GateVerdict } from '$lib/merge-gate';
  import type { PrefixMap } from '$lib/rdf';
  import ReviewPage from './ReviewPage.svelte';
  import SupportRemovalPreview from './SupportRemovalPreview.svelte';

  let {
    impact,
    ds,
    commit,
    prefixes,
    profile = '',
    canWrite = false,
  }: {
    impact: Impact;
    /** The write's target, as `name@branch` on a branch. */
    ds: string;
    commit: number;
    prefixes: PrefixMap;
    profile?: string;
    canWrite?: boolean;
  } = $props();

  const source = $derived(splitTarget(ds));
  let removal = $state<{ fact: SupportFact; opener: HTMLElement } | null>(null);

  async function closed() {
    const opener = removal?.opener;
    removal = null;
    await tick();
    opener?.focus();
  }
</script>

{#snippet checks(label: string, gate: GateVerdict, refused = 'Blocked')}
  <section aria-label={label}>
    <h3>{label}</h3>
    <ul>
      {#each gate.suites as s (s.suite)}
        <li>
          <span class="badge {s.passed ? 'ok' : 'danger'}">{s.passed ? 'Passed' : refused}</span>
          <span class="mono">{s.suite}</span>
          {#if s.error}<span>{s.error}</span>{/if}
          {#if s.blocked.length}
            <span>{fmtInt(s.blocked.length)} blocking: {s.blocked.join(', ')}</span>
          {/if}
        </li>
      {:else}<li class="faint">The verdict names no suites.</li>
      {/each}
    </ul>
  </section>
{/snippet}

{#if impact.gate}{@render checks('Required checks', impact.gate)}{/if}
{#if impact.overridden}
  <p class="faint">
    The merge gate refused this candidate. This preview overrides the checks that blocked it.
  </p>
  {#if impact.overridden.overridden}
    <p>Reason for the override: {impact.overridden.overridden.reason}</p>
  {/if}
  {@render checks('Overridden refusal', impact.overridden, 'Overridden')}
{/if}
<section aria-label="Removed support">
  <h3>
    Removed support
    {#if impact.removed}<span class="count-badge"
        >{fmtInt(impact.removed.length)}{impact.removalsComplete ? '' : ' listed'}</span
      >{/if}
  </h3>
  {#if !impact.removed}
    <p class="faint">The preview does not list the facts this write removes.</p>
  {:else if !impact.removed.length}
    <p class="faint">
      {impact.removalsComplete
        ? 'The write removes no facts.'
        : 'No removal is among the listed changes.'}
    </p>
  {:else}
    <p class="faint">
      An inference that rests on a removed fact can be lost. Previewing one removal creates a draft
      branch and shows what that removal alone changes.
    </p>
    {#if !impact.removalsComplete}
      <p>The write can remove more facts than the {fmtInt(impact.removed.length)} listed here.</p>
    {/if}
    <ReviewPage items={impact.removed} label="Removed support">
      {#snippet children(visible)}
        <ul>
          {#each visible as q, i (i)}
            {@const fact = removedFact(q)}
            <li>
              <span class="mono">{statementOf(q)}</span>
              {#if canWrite && fact}
                <button
                  type="button"
                  class="btn sm"
                  aria-label="Preview removing {statementOf(q)}"
                  onclick={(e) => (removal = { fact, opener: e.currentTarget })}
                  >Preview removal</button
                >
              {/if}
            </li>
          {/each}
        </ul>
      {/snippet}
    </ReviewPage>
    {#if !canWrite}<p class="faint">Previewing a removal needs write access.</p>{/if}
  {/if}
</section>
{#if removal}
  <SupportRemovalPreview
    name={source.name}
    source={source.branch}
    {commit}
    fact={removal.fact}
    initialProfile={profile}
    {prefixes}
    onclose={closed}
  />
{/if}

<style>
  section {
    display: grid;
    gap: var(--sp-2);
  }
  h3 {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
  }
  p {
    margin: 0;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 6px;
  }
  li {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px var(--sp-2);
    overflow-wrap: anywhere;
  }
  .mono {
    min-width: 0;
    font-size: var(--fs-sm);
  }
</style>
