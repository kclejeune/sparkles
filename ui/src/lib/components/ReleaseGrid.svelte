<script lang="ts">
  // The release board's grid: one table for each gate suite, then the answers no suite pins.
  // Each state is a button that opens the answer's evidence. The arrow keys, Home and End
  // move between the buttons of the whole board.
  import { STATUS_LABEL, type CellStatus, type Group } from '$lib/release-board';

  let {
    groups,
    selected,
    onopen,
    gatesKnown,
  }: {
    groups: Group[];
    selected: string | null;
    onopen: (key: string) => void;
    /** Every check of the required suites was read, so the other answers are known to be ungated. */
    gatesKnown: boolean;
  } = $props();

  let root = $state<HTMLDivElement>();

  const TONE: Record<CellStatus, string> = {
    unchanged: 'ok',
    changed: 'warn',
    blocked: 'danger',
    unavailable: '',
    unsupported: '',
    pending: '',
    comparing: '',
  };

  const buttons = () => [...(root?.querySelectorAll<HTMLButtonElement>('button[data-cell]') ?? [])];

  /** Focus an answer's state again. False when the board no longer lists it. */
  export function focusCell(key: string): boolean {
    const b = buttons().find((x) => x.dataset.cell === key);
    b?.focus();
    return !!b;
  }

  function onkeydown(e: KeyboardEvent) {
    if (e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
    const all = buttons();
    const i = all.indexOf(e.currentTarget as HTMLButtonElement);
    const to = { ArrowDown: i + 1, ArrowUp: i - 1, Home: 0, End: all.length - 1 }[e.key];
    if (to === undefined) return;
    e.preventDefault();
    all[Math.min(Math.max(to, 0), all.length - 1)]?.focus();
  }

  function gateState(g: Group): { text: string; tone: string } {
    if (g.verdict?.error) return { text: `Not judged: ${g.verdict.error}`, tone: 'danger' };
    if (g.verdict)
      return g.verdict.passed
        ? { text: 'Passes', tone: 'ok' }
        : { text: 'Refuses the merge', tone: 'danger' };
    return { text: 'No verdict', tone: '' };
  }
</script>

<div class="groups" bind:this={root}>
  {#each groups as g, gi (g.suite ?? '')}
    <section class="panel" aria-labelledby="release-group-{gi}">
      <div class="panel-head">
        <h2 id="release-group-{gi}" class:mono={g.suite != null}>
          {g.suite ?? (gatesKnown ? 'Answers without a gate' : 'Answers with no known gate')}
        </h2>
        {#if g.suite != null}
          {@const s = gateState(g)}
          <span class="badge {s.tone}">{s.text}</span>
          {#if g.required && g.required.state !== 'current'}
            <span class="badge warn">Suite {g.required.state} on the target</span>
          {/if}
        {/if}
      </div>
      {#if g.cells.length}
        <div class="table-scroll">
          <table class="data">
            <thead>
              <tr>
                <th scope="col">Answer</th>
                <th scope="col">Audience</th>
                <th scope="col">Version</th>
                <th scope="col">State</th>
                <th scope="col">Detail</th>
              </tr>
            </thead>
            <tbody>
              {#each g.cells as c (c.key)}
                <tr class:selected={selected === c.key}>
                  <th scope="row">
                    <span class="mono">{c.title}</span>
                    {#if c.description}<span class="faint sub">{c.description}</span>{/if}
                  </th>
                  <td>{c.audience}</td>
                  <td class="mono">
                    {c.read?.version ?? '—'}
                    {#if c.currentVersion != null}
                      <span class="faint sub">latest {c.currentVersion}</span>
                    {/if}
                  </td>
                  <td>
                    <button
                      class="badge state {TONE[c.status]}"
                      data-cell={c.key}
                      data-status={c.status}
                      aria-expanded={selected === c.key}
                      aria-controls="release-evidence"
                      aria-label="{c.title}: {STATUS_LABEL[c.status]}"
                      onclick={() => onopen(c.key)}
                      {onkeydown}
                    >
                      {#if c.status === 'comparing'}<span class="spinner"></span>{/if}
                      {STATUS_LABEL[c.status]}
                    </button>
                  </td>
                  <td class="detail">{c.reason}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
      {#if g.suite != null && (g.otherChecks || g.unlistedChecks || !g.cells.length)}
        <p class="faint note">
          {#if g.otherChecks}{g.otherChecks}
            {g.otherChecks === 1 ? 'other check pins' : 'other checks pin'} no stored answer and
            {g.otherChecks === 1 ? 'does' : 'do'} not block the merge.
          {/if}
          {#if g.unlistedChecks}{g.unlistedChecks}
            {g.unlistedChecks === 1 ? 'check does' : 'checks do'} not block the merge, but the board could
            not read what {g.unlistedChecks === 1 ? 'it pins' : 'they pin'}.
          {/if}
          {#if !g.otherChecks && !g.unlistedChecks}No checks of this suite could be listed.{/if}
        </p>
      {/if}
    </section>
  {/each}
</div>

<style>
  .groups {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--gap);
    min-width: 0;
  }
  .panel-head h2.mono {
    font-size: var(--fs-sm);
    overflow-wrap: anywhere;
  }
  table.data {
    font-size: var(--fs-sm);
  }
  table.data :is(th, td) {
    vertical-align: top;
  }
  tbody th {
    min-width: 140px;
  }
  .sub {
    display: block;
    font-size: var(--fs-xs);
    font-weight: 400;
    font-family: var(--font-ui);
  }
  .detail {
    color: var(--text-2);
    min-width: 200px;
    overflow-wrap: anywhere;
  }
  table.data tr.selected > * {
    background: var(--surface-2);
  }
  .state {
    cursor: pointer;
    border: 1px solid currentcolor;
    white-space: nowrap;
  }
  .note {
    margin: 0;
    padding: 8px 14px;
    font-size: var(--fs-sm);
  }
</style>
