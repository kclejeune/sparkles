<script lang="ts">
  import { fmtInt } from '$lib/format';
  import { displayIri, type PrefixMap } from '$lib/rdf';
  import type { UnsatClusterReport } from '$lib/reasoning-ux';
  import ReviewPage from './ReviewPage.svelte';
  import Icon from './Icon.svelte';

  let {
    report,
    prefixes = {},
    nameOf,
    onopen,
    onjustify,
    compact = false,
  }: {
    report: UnsatClusterReport;
    prefixes?: PrefixMap;
    /** Optional friendly label resolver (defaults to displayIri). */
    nameOf?: (iri: string) => string;
    /** Jump to a class in the ontology tree or browse view. */
    onopen?: (iri: string) => void;
    /** Open the Why? / Justification Drawer for a class IRI. */
    onjustify?: (iri: string, role: 'root' | 'downstream', opener: HTMLButtonElement) => void;
    compact?: boolean;
  } = $props();

  let showDownstream = $state(false);
  let filterRoot = $state<string | null>(null);
  let search = $state('');

  const label = (iri: string) => nameOf?.(iri) ?? displayIri(iri, prefixes);

  const visibleDownstream = $derived.by(() => {
    let list = report.downstream;
    if (filterRoot) {
      list = list.filter((d) => d.causedBy.includes(filterRoot!));
    }
    const q = search.trim().toLowerCase();
    if (q) {
      list = list.filter(
        (d) => d.iri.toLowerCase().includes(q) || label(d.iri).toLowerCase().includes(q),
      );
    }
    return list;
  });
</script>

{#if report.total > 0}
  <section
    class="unsat-debugger"
    class:compact
    aria-label="Unsatisfiable classes"
    data-testid="unsat-debugger"
  >
    <div class="head">
      <div class="title">
        <Icon name="alert" size={14} />
        <strong>Unsatisfiability debugger</strong>
      </div>
      <div class="pills" role="status">
        {#if report.clustered === false}
          <span class="badge danger" data-testid="unsat-unclustered-count">
            {fmtInt(report.total)} unsatisfiable
          </span>
        {:else}
          <span class="badge danger" data-testid="unsat-root-count">
            {fmtInt(report.roots.length)} hierarchy {report.roots.length === 1 ? 'root' : 'roots'}
          </span>
          {#if report.downstream.length > 0}
            <span class="badge warn" data-testid="unsat-downstream-count">
              {fmtInt(report.downstream.length)} propagated
            </span>
          {/if}
          <span class="faint small">{fmtInt(report.total)} total</span>
        {/if}
      </div>
    </div>

    {#if report.clustered === false}
      <div class="section">
        <p class="faint small unclustered-note">
          {report.unclusteredReason ??
            'The asserted hierarchy is incomplete. These classes cannot be grouped reliably.'}
        </p>
        <ReviewPage items={report.unclustered ?? []} label="Unsatisfiable classes"
          >{#snippet children(rows)}<ul class="root-list" data-testid="unsat-unclustered-list">
              {#each rows as iri (iri)}
                <li class="root-item">
                  <div class="item-main">
                    {#if onopen}
                      <button
                        type="button"
                        class="iri-link"
                        title={iri}
                        onclick={() => onopen(iri)}
                      >
                        {label(iri)}
                      </button>
                    {:else}
                      <span class="mono" title={iri}>{label(iri)}</span>
                    {/if}
                  </div>
                  {#if onjustify}
                    <button
                      type="button"
                      class="btn xs ghost"
                      onclick={(e) => onjustify(iri, 'root', e.currentTarget)}
                      title="Find minimal asserted axioms explaining why {label(
                        iri,
                      )} is unsatisfiable"
                    >
                      <Icon name="info" size={12} /> Why?
                    </button>
                  {/if}
                </li>
              {/each}
            </ul>{/snippet}</ReviewPage
        >
      </div>
    {:else}
      <div class="section">
        <h4 class="subhead">
          Hierarchy roots
          <span class="faint"
            >— position in the hierarchy does not prove a cause. Check the asserted supports.</span
          >
        </h4>
        <ReviewPage items={report.roots} label="Hierarchy roots"
          >{#snippet children(rows)}<ul class="root-list" data-testid="unsat-root-list">
              {#each rows as root (root.iri)}
                <li class="root-item" class:filtered={filterRoot === root.iri}>
                  <div class="item-main">
                    {#if onopen}
                      <button
                        type="button"
                        class="iri-link"
                        title={root.iri}
                        onclick={() => onopen(root.iri)}
                      >
                        {label(root.iri)}
                      </button>
                    {:else}
                      <span class="mono" title={root.iri}>{label(root.iri)}</span>
                    {/if}
                    {#if root.members.length > 1}
                      <span
                        class="badge"
                        title="Cyclic or equivalent root classes: {root.members.join(', ')}"
                      >
                        cycle · {root.members.length} classes
                      </span>
                      <details>
                        <summary>Other members</summary>
                        <ReviewPage
                          items={root.members.filter((iri) => iri !== root.iri)}
                          label="Cycle members"
                        >
                          {#snippet children(members)}
                            {#each members as member (member)}
                              <div>
                                {label(member)}
                                {#if onjustify}<button
                                    class="btn xs"
                                    onclick={(e) => onjustify(member, 'root', e.currentTarget)}
                                    >Why?</button
                                  >{/if}
                              </div>
                            {/each}
                          {/snippet}
                        </ReviewPage>
                      </details>
                    {/if}
                    {#if root.downstreamCount > 0}
                      <button
                        type="button"
                        class="blast-btn"
                        aria-pressed={filterRoot === root.iri}
                        title="Filter subclasses under {label(root.iri)}"
                        onclick={() => {
                          if (filterRoot === root.iri) {
                            filterRoot = null;
                          } else {
                            filterRoot = root.iri;
                            showDownstream = true;
                          }
                        }}
                      >
                        above {fmtInt(root.downstreamCount)}{' '}{root.downstreamCount === 1
                          ? 'subclass'
                          : 'subclasses'}
                      </button>
                    {:else}
                      <span class="faint small">isolated</span>
                    {/if}
                  </div>
                  {#if onjustify}
                    <button
                      type="button"
                      class="btn xs ghost"
                      onclick={(e) => onjustify(root.iri, 'root', e.currentTarget)}
                      title="Find minimal asserted axioms explaining why {label(
                        root.iri,
                      )} is unsatisfiable"
                    >
                      <Icon name="info" size={12} /> Why?
                    </button>
                  {/if}
                </li>
              {/each}
            </ul>{/snippet}</ReviewPage
        >
      </div>

      {#if report.downstream.length > 0}
        <div class="section downstream">
          <div class="downstream-head">
            <button
              type="button"
              class="toggle-btn"
              aria-expanded={showDownstream}
              onclick={() => (showDownstream = !showDownstream)}
            >
              <span class="caret" class:open={showDownstream}>▸</span>
              Downstream / propagated unsatisfiable ({fmtInt(visibleDownstream.length)}
              {#if filterRoot}
                of {fmtInt(report.downstream.length)} under {label(filterRoot)}
              {/if})
            </button>
            {#if filterRoot}
              <button type="button" class="btn xs ghost" onclick={() => (filterRoot = null)}>
                Show all
              </button>
            {/if}
          </div>
          {#if showDownstream}
            {#if report.downstream.length > 6}
              <input
                type="search"
                class="input sm filter-input"
                placeholder="Filter propagated classes…"
                aria-label="Filter propagated unsatisfiable classes"
                bind:value={search}
              />
            {/if}
            <ReviewPage items={visibleDownstream} label="Downstream classes"
              >{#snippet children(rows)}<ul
                  class="downstream-list"
                  data-testid="unsat-downstream-list"
                >
                  {#each rows as item (item.iri)}
                    <li class="ds-item">
                      <div class="ds-main">
                        {#if onopen}
                          <button
                            type="button"
                            class="iri-link"
                            title={item.iri}
                            onclick={() => onopen(item.iri)}
                          >
                            {label(item.iri)}
                          </button>
                        {:else}
                          <span class="mono" title={item.iri}>{label(item.iri)}</span>
                        {/if}
                        {#if item.chain.length > 1}
                          <span class="chain faint small" title="Asserted path to hierarchy root">
                            {#each item.chain.slice(1) as hop, idx (hop)}
                              <span aria-hidden="true">⊑</span>
                              {#if onopen}
                                <button
                                  type="button"
                                  class="hop-link"
                                  class:root-hop={idx === item.chain.length - 2}
                                  title={hop}
                                  onclick={() => onopen(hop)}
                                >
                                  {label(hop)}
                                </button>
                              {:else}
                                <span class:root-hop={idx === item.chain.length - 2}
                                  >{label(hop)}</span
                                >
                              {/if}
                            {/each}
                          </span>
                        {/if}
                      </div>
                      {#if onjustify}
                        <button
                          type="button"
                          class="btn xs ghost"
                          onclick={(e) => onjustify(item.iri, 'downstream', e.currentTarget)}
                        >
                          Why?
                        </button>
                      {/if}
                    </li>
                  {/each}
                </ul>{/snippet}</ReviewPage
            >
          {/if}
        </div>
      {/if}
    {/if}
  </section>
{/if}

<style>
  .unsat-debugger {
    max-height: 40vh;
    overflow: auto;
    border: 1px solid color-mix(in srgb, var(--danger) 35%, var(--border));
    background: color-mix(in srgb, var(--danger) 4%, var(--surface));
    border-radius: var(--r);
    padding: 10px 12px;
    display: grid;
    gap: 10px;
    font-size: var(--fs-sm);
  }
  .unsat-debugger.compact {
    padding: 8px 10px;
    gap: 8px;
  }
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .title {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    color: var(--danger);
  }
  .pills {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
  }
  .subhead {
    margin: 0 0 6px;
    font-size: var(--fs-xs);
    font-weight: 600;
    color: var(--text);
  }
  .subhead .faint {
    font-weight: 400;
  }
  .unclustered-note {
    margin: 0 0 6px;
  }
  .root-list,
  .downstream-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 5px;
  }
  .root-item,
  .ds-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 5px 8px;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r);
  }
  .root-item.filtered {
    border-color: var(--danger);
  }
  .item-main,
  .ds-main {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .iri-link {
    border: 0;
    background: none;
    padding: 0;
    color: var(--iri);
    cursor: pointer;
    font-weight: 500;
    text-align: left;
    word-break: break-word;
  }
  .iri-link:hover {
    text-decoration: underline;
  }
  .blast-btn {
    border: 1px solid color-mix(in srgb, var(--warn) 40%, var(--border));
    background: color-mix(in srgb, var(--warn) 10%, transparent);
    color: var(--warn);
    border-radius: 999px;
    padding: 1px 7px;
    font-size: var(--fs-xs);
    cursor: pointer;
  }
  .blast-btn[aria-pressed='true'] {
    background: var(--warn);
    color: var(--surface);
  }
  .downstream-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .toggle-btn {
    border: 0;
    background: none;
    padding: 2px 0;
    color: var(--text-2);
    font-size: var(--fs-xs);
    font-weight: 600;
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }
  .caret {
    display: inline-block;
    transition: transform 0.12s ease;
  }
  .caret.open {
    transform: rotate(90deg);
  }
  .filter-input {
    margin: 6px 0;
    max-width: 280px;
  }
  .chain {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px;
  }
  .hop-link {
    border: 0;
    background: none;
    padding: 0;
    color: var(--text-2);
    font-size: var(--fs-xs);
    cursor: pointer;
  }
  .hop-link:hover {
    text-decoration: underline;
  }
  .root-hop {
    color: var(--danger);
    font-weight: 600;
  }
</style>
