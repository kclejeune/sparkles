<script lang="ts">
  // The vocabulary lock changes a release carries: each proposal's old and new locks pin by
  // pin with their digests, its catalog checks, and what the board says of the gates and the
  // answers on the same two commits.
  import {
    comparePins,
    countCells,
    PROPOSAL_LIMIT,
    STATUS_LABEL,
    type Group,
    type Loaded,
    type LockProposals,
    type PinChange,
  } from '$lib/release-board';

  let {
    proposals,
    groups,
    source,
    target,
    gatesKnown,
    onopen,
  }: {
    proposals: Loaded<LockProposals> | null;
    groups: Group[];
    source: string;
    target: string;
    /** Every check of the required suites was read. */
    gatesKnown: boolean;
    onopen: (key: string) => void;
  } = $props();

  const CHANGE: Record<PinChange['change'], { text: string; tone: string }> = {
    version: { text: 'New version', tone: 'warn' },
    content: { text: 'New digest', tone: 'danger' },
    added: { text: 'Added', tone: 'warn' },
    removed: { text: 'Removed', tone: 'warn' },
    same: { text: 'Same', tone: '' },
  };

  const affected = $derived(
    groups.flatMap((g) => g.cells).filter((c) => c.status === 'changed' || c.status === 'blocked'),
  );
</script>

{#snippet lock(side: PinChange['before'])}
  {#if side}<span class="mono">{side.version}</span><code class="digest">{side.sha256}</code
    >{:else}<span class="faint">Not pinned</span>{/if}
{/snippet}

{#if !proposals || proposals.state === 'loading'}
  <p class="faint row"><span class="spinner"></span> Reading the lock proposals…</p>
{:else if proposals.state !== 'ready'}
  <div class="error-box" role="alert" data-state={proposals.state}>
    <strong
      >{proposals.state === 'unauthorized'
        ? 'You may not read the lock proposals.'
        : proposals.state === 'unsupported'
          ? 'This server has no lock proposals.'
          : 'The lock proposals could not be read.'}</strong
    >
    <span class="muted">{proposals.message}</span>
  </div>
{:else}
  {@const v = proposals.value}
  {#if v.truncated}
    <p class="note" role="status">
      {source} records more proposals than the {PROPOSAL_LIMIT} read here, so others may be new to
      {target}.{#if !v.proposals.length && !v.unreadable}{' '}{target} has all of those read.{/if}
    </p>
  {/if}
  {#if v.unreadable}
    <p class="note" role="status">
      {v.unreadable}
      {v.unreadable === 1 ? 'proposal has' : 'proposals have'} a format this page cannot read.
    </p>
  {/if}
  {#each v.proposals as p (p.id)}
    {@const pins = comparePins(p.base, p.proposed)}
    {@const moved = pins.filter((x) => x.change !== 'same')}
    <section class="panel" aria-labelledby="lock-{p.id}">
      <div class="panel-head">
        <h2 id="lock-{p.id}">
          {p.proposed.root.pin.resource}
          {p.base.root.pin.version} to {p.proposed.root.pin.version}
        </h2>
        <span class="badge {p.gates.lockVerified ? 'ok' : 'danger'}"
          >{p.gates.lockVerified ? 'Lock verified' : 'Lock not verified'}</span
        >
        <span class="badge {p.gates.termsAccepted ? 'ok' : 'danger'}"
          >{p.gates.termsAccepted ? 'Terms accepted' : 'Terms not accepted'}</span
        >
        <span
          class="badge {p.gates.redistribution === 'allow'
            ? 'ok'
            : p.gates.redistribution === 'warn'
              ? 'warn'
              : 'danger'}">Redistribution: {p.gates.redistribution}</span
        >
      </div>
      <div class="table-scroll">
        <table class="data" aria-label="Locks of {p.proposed.root.pin.resource}">
          <thead>
            <tr>
              <th scope="col">Vocabulary</th>
              <th scope="col">Old lock</th>
              <th scope="col">New lock</th>
              <th scope="col">Change</th>
            </tr>
          </thead>
          <tbody>
            {#each moved as x (x.resource)}
              <tr>
                <th scope="row" class="mono"
                  >{x.resource}{#if x.root}<span class="faint sub">upgraded vocabulary</span
                    >{/if}</th
                >
                <td>{@render lock(x.before)}</td>
                <td>{@render lock(x.after)}</td>
                <td><span class="badge {CHANGE[x.change].tone}">{CHANGE[x.change].text}</span></td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      {#if pins.length > moved.length}
        <p class="faint note">
          {pins.length - moved.length}
          {pins.length - moved.length === 1 ? 'pin is' : 'pins are'} the same in both locks.
        </p>
      {/if}
    </section>
  {:else}
    {#if !v.unreadable && !v.truncated}
      <p class="empty">
        {source} records no vocabulary lock proposal that {target} lacks, among the graphs you can read.
      </p>
    {/if}
  {/each}

  {#if v.proposals.length}
    <section class="panel" aria-labelledby="impact-title">
      <div class="panel-head"><h2 id="impact-title">Impact on gates and answers</h2></div>
      <div class="panel-body">
        <p class="muted">
          A proposal records the locks and loads no vocabulary. The impact below covers every change
          of {source}, which the server cannot split by proposal.
        </p>
      </div>
      <div class="table-scroll">
        <table class="data" aria-label="Impact by gate">
          <thead>
            <tr>
              <th scope="col">Gate</th>
              <th scope="col">Verdict</th>
              <th scope="col" class="num">Blocked</th>
              <th scope="col" class="num">Changed</th>
              <th scope="col" class="num">Unchanged</th>
              <th scope="col" class="num">Unknown</th>
            </tr>
          </thead>
          <tbody>
            {#each groups as g (g.suite ?? '')}
              {@const n = countCells([g])}
              <tr>
                <th scope="row" class:mono={g.suite != null}
                  >{g.suite ?? (gatesKnown ? 'No gate' : 'No known gate')}</th
                >
                <td
                  >{g.suite == null
                    ? '—'
                    : !g.verdict
                      ? 'No verdict'
                      : g.verdict.error
                        ? `Not judged: ${g.verdict.error}`
                        : g.verdict.passed
                          ? 'Passes'
                          : 'Refuses the merge'}</td
                >
                <td class="num">{n.blocked}</td>
                <td class="num">{n.changed}</td>
                <td class="num">{n.unchanged}</td>
                <td class="num">{n.unavailable + n.unsupported + n.open}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      {#if affected.length}
        <ul class="affected" aria-label="Affected answers">
          {#each affected as c (c.key)}
            <li>
              <button class="btn sm" onclick={() => onopen(c.key)}
                >{c.title}: {STATUS_LABEL[c.status]}</button
              >
            </li>
          {/each}
        </ul>
      {/if}
    </section>
  {/if}
{/if}

<style>
  table.data {
    font-size: var(--fs-sm);
  }
  table.data :is(th, td) {
    vertical-align: top;
  }
  .digest,
  .sub {
    display: block;
    font-size: var(--fs-xs);
    overflow-wrap: anywhere;
  }
  .digest {
    color: var(--text-3);
    max-width: 34ch;
  }
  .note {
    margin: 0;
    padding: 8px 14px;
    font-size: var(--fs-sm);
  }
  .affected {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    margin: 0;
    padding: 10px 14px;
    list-style: none;
  }
</style>
