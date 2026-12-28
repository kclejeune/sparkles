// Phase 0 regression tests:
// - P0-1: Ctrl+K followed by Enter with a SPARQL update in the editor never dispatches a write.
// - P0-2: Explore's Branch control uses `.select` and responsive layout so mobile tabs stay visible.
// - P1-1: ReadWorkspace renders styled error/status surfaces instead of bare paragraphs.
// - P1-2: PanelBoundary isolates a crashing panel with an inline Retry action.
// - P1-4: Query tab strip keeps the new-tab button pinned outside the horizontal scroller.

import { createRawSnippet, flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { resolve as resolvePath } from 'node:path';
import PanelBoundary from './components/PanelBoundary.svelte';
import ReadWorkspace from './components/ReadWorkspace.svelte';
import ScopeSearch from './components/ScopeSearch.svelte';
import { app } from './app.svelte';
import { auth } from './auth.svelte';
import { keymap } from './keymap';
import { launcher } from './launcher.svelte';
import { queryKind } from './rdf';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/paths', () => ({ resolve: (p: string) => `/ui${p === '/' ? '' : p}` }));

async function settle(ms = 20) {
  await new Promise((r) => setTimeout(r, ms));
  flushSync();
}

async function waitForOptions(host: HTMLElement, predicate: (opts: HTMLElement[]) => boolean) {
  const deadline = Date.now() + 2000;
  while (Date.now() < deadline) {
    flushSync();
    const opts = [...host.querySelectorAll<HTMLElement>('[role="option"]')];
    if (predicate(opts) && !host.querySelector('.results.stale')) return opts;
    await new Promise((r) => setTimeout(r, 15));
  }
  flushSync();
  return [...host.querySelectorAll<HTMLElement>('[role="option"]')];
}

describe('P0-1: command launcher never preselects or commits a write on Ctrl+K -> Enter', () => {
  beforeEach(() => {
    document.body.innerHTML = '';
    localStorage.clear();
    launcher.close();
    launcher.query = '';
    app.current = 'scratch';
    app.datasets = [{ name: 'scratch', quads: 1 } as (typeof app.datasets)[number]];
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => new Response(JSON.stringify({ results: [] }), { status: 200 })),
    );
  });

  afterEach(() => {
    launcher.close();
    launcher.query = '';
    vi.unstubAllGlobals();
  });

  it('does not dispatch an UPDATE on Ctrl+K then Enter, and requires explicit selection', async () => {
    let editorQuery = 'INSERT DATA { <http://example.org/s> <http://example.org/p> "v" }';
    const dispatched: string[] = [];

    const off = launcher.command([
      {
        id: 'query.run',
        label: () => (queryKind(editorQuery) === 'UPDATE' ? 'Run update on scratch' : 'Run query'),
        icon: 'play',
        shortcut: keymap['query.run'],
        keywords: ['execute', 'update'],
        writes: () => queryKind(editorQuery) === 'UPDATE',
        run: () => {
          dispatched.push(editorQuery);
        },
      },
      {
        id: 'query.format',
        label: 'Format query',
        icon: 'wand',
        shortcut: keymap['query.format'],
        run: () => {},
      },
    ]);

    const host = document.createElement('div');
    document.body.appendChild(host);
    const comp = mount(ScopeSearch, { target: host });
    flushSync();

    try {
      // Open via Ctrl+K
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true }),
      );
      const options = await waitForOptions(host, (opts) => opts.length > 0);

      const input = host.querySelector<HTMLInputElement>('input[role="combobox"]')!;
      expect(input).toBeTruthy();
      expect(launcher.open).toBe(true);

      expect(options.length).toBeGreaterThan(0);
      expect(options[0].textContent).toContain('Run update on scratch');
      expect(options[0].textContent).toContain('write');
      // Never preselected!
      expect(options[0].getAttribute('aria-selected')).toBe('false');
      expect(input.getAttribute('aria-activedescendant')).toBeNull();

      // Pressing Enter immediately must NOT dispatch the update
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      await settle(30);
      expect(dispatched).toEqual([]);
      expect(launcher.open).toBe(true);

      // Even after typing >run, the write row is still not preselected
      launcher.query = '>run';
      flushSync();
      const filtered = await waitForOptions(
        host,
        (opts) =>
          opts.length > 0 && opts[0].textContent?.includes('Run update on scratch') === true,
      );
      expect(filtered[0]?.textContent).toContain('Run update on scratch');
      expect(filtered[0]?.getAttribute('aria-selected')).toBe('false');

      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      await settle(30);
      expect(dispatched).toEqual([]);

      // Hovering the write row highlights it without authorizing Enter dispatch
      filtered[0]!.dispatchEvent(new MouseEvent('mouseenter', { bubbles: true }));
      flushSync();
      expect(filtered[0]?.getAttribute('aria-selected')).toBe('false');
      expect(filtered[0]?.classList.contains('hovered')).toBe(true);
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      await settle(30);
      expect(dispatched).toEqual([]);
      expect(launcher.open).toBe(true);

      // Explicit ArrowDown selects the write row, and then Enter runs it
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
      flushSync();
      expect(filtered[0]?.getAttribute('aria-selected')).toBe('true');

      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      await settle(30);
      expect(dispatched).toEqual([editorQuery]);
    } finally {
      unmount(comp);
      off();
    }
  });

  it('invalidates stale results across dismiss/reopen and revalidates live writes at dispatch', async () => {
    let editorQuery = 'SELECT * WHERE { ?s ?p ?o }';
    const dispatched: string[] = [];

    const off = launcher.command([
      {
        id: 'query.run',
        label: () => (queryKind(editorQuery) === 'UPDATE' ? 'Run update on scratch' : 'Run query'),
        icon: 'play',
        writes: () => queryKind(editorQuery) === 'UPDATE',
        run: () => {
          dispatched.push(editorQuery);
        },
      },
    ]);

    const host = document.createElement('div');
    document.body.appendChild(host);
    const comp = mount(ScopeSearch, { target: host });
    flushSync();

    try {
      // Open with SELECT, filter to >run so Run query is preselected, then dismiss via Escape
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true }),
      );
      await settle(40);
      const input = host.querySelector<HTMLInputElement>('input[role="combobox"]')!;
      launcher.query = '>run';
      flushSync();
      await settle(200);
      expect(host.querySelector('[role="option"]')?.getAttribute('aria-selected')).toBe('true');

      // Dismiss without clearing query
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      flushSync();
      expect(launcher.open).toBe(false);
      expect(host.querySelectorAll('[role="option"]')).toHaveLength(0);

      // Mutate editor text to an UPDATE before reopening
      editorQuery = 'CLEAR ALL';
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true }),
      );
      flushSync();
      // Immediate Enter before refreshed search arrives must not execute the update
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      await settle(220);
      expect(dispatched).toEqual([]);
      expect(launcher.open).toBe(true);
      expect(host.querySelector('.spinner')).toBeNull();
      expect(host.querySelector('[role="option"]')?.getAttribute('aria-selected')).toBe('false');

      // Even if a live writes predicate flips while the launcher is open with a preselected row,
      // Enter refuses dispatch without explicit selection of the write row.
      editorQuery = 'SELECT * WHERE { ?s ?p ?o }';
      launcher.query = '';
      flushSync();
      await settle(40);
      expect(host.querySelector('[role="option"]')?.getAttribute('aria-selected')).toBe('true');

      editorQuery = 'DROP ALL';
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      await settle(40);
      expect(dispatched).toEqual([]);
    } finally {
      unmount(comp);
      off();
    }
  });

  it('resets busy on debounced Enter for a write and preserves explicit selection when remote results arrive', async () => {
    let resolveRemote!: (items: { id: string; title: string }[]) => void;
    const remotePromise = new Promise<{ id: string; title: string }[]>((r) => {
      resolveRemote = r;
    });
    const dispatched: string[] = [];

    const offCmd = launcher.command([
      {
        id: 'query.run',
        label: 'Run update on scratch',
        writes: true,
        run: () => {
          dispatched.push('update');
        },
      },
    ]);
    const offProv = launcher.register({
      id: 'slow-remote',
      label: 'Slow remote',
      order: 40,
      search: async (q) => (q ? remotePromise : []),
    });

    const host = document.createElement('div');
    document.body.appendChild(host);
    const comp = mount(ScopeSearch, { target: host });
    flushSync();

    try {
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true }),
      );
      await settle(30);
      const input = host.querySelector<HTMLInputElement>('input[role="combobox"]')!;

      // Type a query and press Enter before debounce resolves
      launcher.query = 'update';
      flushSync();
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      await settle(180);

      // Partial local write result is shown and refused; explicitly select it with ArrowDown
      const optBefore = host.querySelector<HTMLElement>('[role="option"]')!;
      expect(optBefore.textContent).toContain('Run update on scratch');
      expect(optBefore.getAttribute('aria-selected')).toBe('false');
      expect(dispatched).toEqual([]);

      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
      flushSync();
      expect(optBefore.getAttribute('aria-selected')).toBe('true');

      // Remote results arrive: busy must clear AND explicit write selection must survive
      resolveRemote([{ id: 'r1', title: 'Remote match' }]);
      await settle(40);
      expect(host.querySelector('.spinner')).toBeNull();
      const optsAfter = [...host.querySelectorAll<HTMLElement>('[role="option"]')];
      expect(optsAfter[0]?.textContent).toContain('Run update on scratch');
      expect(optsAfter[0]?.getAttribute('aria-selected')).toBe('true');

      // Pressing Enter now dispatches the explicitly selected write
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      await settle(30);
      expect(dispatched).toEqual(['update']);
    } finally {
      unmount(comp);
      offProv();
      offCmd();
    }
  });

  it('rejects stale read-to-write transitions on both click and keyboard Enter, including during close()', async () => {
    let editorQuery = 'SELECT * WHERE { ?s ?p ?o }';
    let flipOnReturnFocus = false;
    const dispatched: string[] = [];

    const off = launcher.command([
      {
        id: 'query.run',
        label: () => (queryKind(editorQuery) === 'UPDATE' ? 'Run update on scratch' : 'Run query'),
        icon: 'play',
        writes: () => queryKind(editorQuery) === 'UPDATE',
        run: () => {
          dispatched.push(editorQuery);
        },
      },
    ]);

    const returnTarget = document.createElement('button');
    returnTarget.textContent = 'Editor host';
    returnTarget.addEventListener('focus', () => {
      if (flipOnReturnFocus) {
        flipOnReturnFocus = false;
        editorQuery = 'DROP ALL';
      }
    });
    const host = document.createElement('div');
    document.body.appendChild(returnTarget);
    document.body.appendChild(host);
    const comp = mount(ScopeSearch, { target: host });
    flushSync();

    try {
      // 1. Stale read-to-write BEFORE click: row rendered as read, live writes flips true -> click refuses.
      returnTarget.focus();
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true }),
      );
      const [readOpt1] = await waitForOptions(
        host,
        (opts) => opts.length > 0 && opts[0].textContent?.includes('Run query') === true,
      );
      expect(readOpt1.textContent).toContain('Run query');
      expect(readOpt1.textContent).not.toContain('write');

      editorQuery = 'CLEAR ALL';
      readOpt1.click();
      await settle(40);
      expect(dispatched).toEqual([]);
      expect(launcher.open).toBe(true);

      // Dismiss and reset back to read query.
      launcher.close();
      flushSync();
      editorQuery = 'SELECT * WHERE { ?s ?p ?o }';

      // 2. Stale read-to-write DURING await close(true) on click:
      //    focus restoration on returnTarget flips editorQuery to DROP ALL right before run().
      returnTarget.focus();
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true }),
      );
      const [readOpt2] = await waitForOptions(
        host,
        (opts) => opts.length > 0 && opts[0].textContent?.includes('Run query') === true,
      );
      expect(readOpt2.textContent).toContain('Run query');
      flipOnReturnFocus = true;
      readOpt2.click();
      await settle(40);
      expect(editorQuery).toBe('DROP ALL');
      expect(dispatched).toEqual([]);

      // 3. Stale read-to-write DURING await close(true) on keyboard Enter (even after explicit ArrowDown):
      editorQuery = 'SELECT * WHERE { ?s ?p ?o }';
      returnTarget.focus();
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true }),
      );
      await waitForOptions(host, (opts) => opts.length > 0);
      const input = host.querySelector<HTMLInputElement>('input[role="combobox"]')!;
      launcher.query = '>run';
      flushSync();
      await waitForOptions(
        host,
        (opts) => opts.length === 1 && opts[0].textContent?.includes('Run query') === true,
      );
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }));
      flushSync();
      const selectedOpt = host.querySelector<HTMLElement>('[role="option"][aria-selected="true"]')!;
      expect(selectedOpt.textContent).toContain('Run query');
      flipOnReturnFocus = true;
      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      await settle(40);
      expect(editorQuery).toBe('DROP ALL');
      expect(dispatched).toEqual([]);

      // 4. Clicking a row that IS visibly rendered as a write still executes normally.
      launcher.query = '';
      flushSync();
      returnTarget.focus();
      window.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true }),
      );
      const [writeOpt] = await waitForOptions(
        host,
        (opts) =>
          opts.length > 0 && opts[0].textContent?.includes('Run update on scratch') === true,
      );
      expect(writeOpt.textContent).toContain('Run update on scratch');
      expect(writeOpt.textContent).toContain('write');
      writeOpt.click();
      await settle(40);
      expect(dispatched).toEqual(['DROP ALL']);
    } finally {
      unmount(comp);
      off();
    }
  });
});

describe('P1-1: ReadWorkspace styled server-error surface', () => {
  afterEach(() => {
    auth.error = null;
    auth.who = null;
  });

  it('renders a styled error panel with technical disclosure and normal Retry button', () => {
    auth.error = '502 Bad Gateway';
    const host = document.createElement('div');
    document.body.appendChild(host);
    const comp = mount(ReadWorkspace, {
      target: host,
      props: {
        name: 'foaf',
        branch: null,
        children: createRawSnippet(() => ({ render: () => '<div>workspace</div>' })),
      },
    });
    flushSync();
    try {
      const panel = host.querySelector('.page-container .panel.workspace-state[role="alert"]');
      expect(panel).toBeTruthy();
      expect(panel!.textContent).toContain('The server is not responding');
      expect(panel!.querySelector('details.disclosure')?.textContent).toContain('502 Bad Gateway');
      expect(panel!.querySelector('.state-actions button.btn')?.textContent?.trim()).toBe('Retry');
    } finally {
      unmount(comp);
    }
  });
});

describe('P1-2: PanelBoundary isolates failing panels', () => {
  it('catches a child render error, renders an inline Retry card, and recovers on Retry', () => {
    let shouldFail = true;
    const host = document.createElement('div');
    document.body.appendChild(host);

    const faultyChild = createRawSnippet(() => ({
      render: () => {
        if (shouldFail) throw new Error('boom: missing status');
        return '<div class="recovered">Recovered panel</div>';
      },
    }));

    const comp = mount(PanelBoundary, {
      target: host,
      props: { title: 'Prefixes', children: faultyChild },
    });
    flushSync();
    try {
      const errPanel = host.querySelector('.panel-boundary-error');
      expect(errPanel).toBeTruthy();
      expect(errPanel!.textContent).toContain('Prefixes');
      expect(errPanel!.textContent).toContain('This panel could not be shown.');
      expect(errPanel!.textContent).toContain('boom: missing status');

      shouldFail = false;
      const retry = errPanel!.querySelector<HTMLButtonElement>('button');
      expect(retry?.textContent?.trim()).toBe('Retry');
      retry!.click();
      flushSync();
      expect(host.querySelector('.recovered')?.textContent).toBe('Recovered panel');
    } finally {
      unmount(comp);
    }
  });
});

describe('P0-2 & P1-4: Explore branch picker and Query tab strip contracts', () => {
  it('styles Explore Branch with .select and constrains long branch names on phones', () => {
    const src = readFileSync(resolvePath(process.cwd(), 'src/routes/explore/+page.svelte'), 'utf8');
    expect(src).toMatch(/class="form-row branch-pick"[\s\S]*?<select\s+class="select sm"/);
    expect(src).toMatch(/\.bar\s*>\s*\.tabs\s*\{[\s\S]*?flex:\s*1 0 100%/);
    expect(src).toMatch(
      /\.branch-pick\s+\.select\s*\{[\s\S]*?min-width:\s*0;[\s\S]*?max-width:\s*100%/,
    );
  });

  it('keys Communities PanelBoundary by dataset and branch', () => {
    const src = readFileSync(
      resolvePath(process.cwd(), 'src/routes/datasets/[name]/+page.svelte'),
      'utf8',
    );
    expect(src).toMatch(
      /\{#key JSON\.stringify\(\[name, branch\]\)\}\s*<PanelBoundary title="Communities">/,
    );
  });

  it('marks Start session commands as writes across Browse, Ontology, and Thesaurus', () => {
    for (const rel of [
      'src/routes/browse/+page.svelte',
      'src/routes/workbench/ontology/+page.svelte',
      'src/routes/workbench/thesaurus/+page.svelte',
    ]) {
      const src = readFileSync(resolvePath(process.cwd(), rel), 'utf8');
      expect(src, rel).toMatch(/label:\s*'Start session'[\s\S]{0,220}writes:\s*true/);
    }
  });

  it('pins the Query + new-tab button outside the scrollable tablist', () => {
    const src = readFileSync(resolvePath(process.cwd(), 'src/routes/query/+page.svelte'), 'utf8');
    expect(src).toContain('<div class="qtabs-bar">');
    expect(src).toContain('<div class="qtabs-end">');
    expect(src).toMatch(/scrollIntoView\(\{\s*block:\s*'nearest',\s*inline:\s*'nearest'\s*\}\)/);
  });
});
