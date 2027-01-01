<script lang="ts">
  import type { Dashboard, DashboardBindings, DashboardPanel } from '$lib/api';
  import Modal from '../Modal.svelte';
  import Panel from './Panel.svelte';
  import Editor from './Editor.svelte';
  let {
    doc = $bindable(),
    edit,
    ds,
    branch,
    bindings,
    at,
    local,
  }: {
    doc: Dashboard;
    edit: boolean;
    ds: string;
    branch: string;
    bindings: DashboardBindings;
    at?: string;
    local: boolean;
  } = $props();
  let selected = $state(''),
    grid: HTMLDivElement;
  let drag:
    | { id: string; x: number; y: number; resize: boolean; start: DashboardPanel['grid'] }
    | undefined;
  function adjust(
    panel: DashboardPanel,
    g: DashboardPanel['grid'],
    dx: number,
    dy: number,
    resize: boolean,
  ) {
    const clamp = (n: number, min: number, max: number) => Math.max(min, Math.min(max, n));
    panel.grid = resize
      ? { ...g, w: clamp(g.w + dx, 2, 24 - g.x), h: clamp(g.h + dy, 2, 48) }
      : { ...g, x: clamp(g.x + dx, 0, 24 - g.w), y: Math.max(0, g.y + dy) };
  }
  function pointer(e: PointerEvent, p: DashboardPanel, resize: boolean) {
    (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    drag = { id: p.id, x: e.clientX, y: e.clientY, resize, start: { ...p.grid } };
  }
  function move(e: PointerEvent, p: DashboardPanel) {
    if (!drag || drag.id !== p.id) return;
    adjust(
      p,
      drag.start,
      Math.round(((e.clientX - drag.x) * 24) / grid.clientWidth),
      Math.round((e.clientY - drag.y) / 44),
      drag.resize,
    );
  }
  function key(e: KeyboardEvent, p: DashboardPanel, resize: boolean) {
    const m: Record<string, number[]> = {
      ArrowUp: [0, -1],
      ArrowDown: [0, 1],
      ArrowLeft: [-1, 0],
      ArrowRight: [1, 0],
    };
    if (!m[e.key]) return;
    e.preventDefault();
    const [x, y] = m[e.key];
    adjust(p, p.grid, x, y, resize);
  }
</script>

<div class="grid" bind:this={grid}>
  {#each doc.panels as p, i (p.id)}
    {@const g = p.grid}
    <article
      style:--x={g.x + 1}
      style:--w={g.w}
      style:--y={g.y + 1}
      style:--h={g.h}
      style:--mx={Math.floor(g.x / 2) + 1}
      style:--mw={Math.ceil(g.w / 2)}
    >
      <header class="row">
        <strong>{p.title}</strong><span class="spacer"></span>
        {#if edit}
          {#each [false, true] as resize}
            <button
              class="btn ghost sm handle"
              title="Drag or use arrow keys"
              onpointerdown={(e) => pointer(e, p, resize)}
              onpointermove={(e) => move(e, p)}
              onlostpointercapture={() => (drag = undefined)}
              onkeydown={(e) => key(e, p, resize)}>{resize ? 'Resize' : 'Move'}</button
            >
          {/each}
          <button
            class="btn sm"
            onclick={() => {
              selected = p.id;
              p.options ??= {};
            }}>Edit</button
          >
          <button class="btn sm danger" onclick={() => doc.panels.splice(i, 1)}>Remove</button>
        {/if}
      </header>
      {#if !edit || selected !== p.id}<Panel panel={p} {ds} {branch} {bindings} {at} {local} />{/if}
    </article>
    {#if edit && selected === p.id}
      <Modal open={true} width={800} title={p.title} onclose={() => (selected = '')}>
        <Panel panel={p} {ds} {branch} {bindings} {at} {local} />
        <Editor
          bind:panel={doc.panels[i]}
          {ds}
          {branch}
          server={doc.scope === 'server'}
          parameters={doc.parameters?.map((p) => p.name)}
          {at}
          close={() => (selected = '')}
        />
      </Modal>
    {/if}
  {/each}
</div>

<style>
  .grid {
    display: grid;
    grid-template-columns: repeat(24, minmax(0, 1fr));
    grid-auto-rows: 34px;
    gap: var(--sp-2-5);
    margin-top: var(--sp-4);
  }
  article {
    grid-column: var(--x) / span var(--w);
    grid-row: var(--y) / span var(--h);
    overflow: auto;
    min-width: 0;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    padding: var(--sp-3);
  }
  .row {
    flex-wrap: wrap;
    margin-bottom: var(--sp-1-5);
  }
  .handle {
    cursor: move;
    touch-action: none;
  }
  @media (max-width: 1199px) {
    .grid {
      grid-template-columns: repeat(12, minmax(0, 1fr));
    }
    article {
      grid-column: var(--mx) / span var(--mw);
    }
  }
  @media (max-width: 760px) {
    .grid {
      display: flex;
      flex-direction: column;
    }
    article {
      max-height: 75vh;
    }
  }
</style>
