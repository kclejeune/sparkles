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
      await settle(40);

      const input = host.querySelector<HTMLInputElement>('input[role="combobox"]')!;
      expect(input).toBeTruthy();
      expect(launcher.open).toBe(true);

      const options = [...host.querySelectorAll<HTMLElement>('[role="option"]')];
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
      await settle(200);
      const filtered = [...host.querySelectorAll<HTMLElement>('[role="option"]')];
      expect(filtered[0]?.textContent).toContain('Run update on scratch');
      expect(filtered[0]?.getAttribute('aria-selected')).toBe('false');

      input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
      await settle(30);
      expect(dispatched).toEqual([]);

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
  it('styles Explore Branch with .select and wraps tabs cleanly on phones', () => {
    const src = readFileSync(resolvePath(process.cwd(), 'src/routes/explore/+page.svelte'), 'utf8');
    expect(src).toMatch(/class="form-row branch-pick"[\s\S]*?<select\s+class="select sm"/);
    expect(src).toMatch(/\.bar\s*>\s*\.tabs\s*\{[\s\S]*?flex:\s*1 0 100%/);
  });

  it('pins the Query + new-tab button outside the scrollable tablist', () => {
    const src = readFileSync(resolvePath(process.cwd(), 'src/routes/query/+page.svelte'), 'utf8');
    expect(src).toContain('<div class="qtabs-bar">');
    expect(src).toContain('<div class="qtabs-end">');
    expect(src).toMatch(/scrollIntoView\(\{\s*block:\s*'nearest',\s*inline:\s*'nearest'\s*\}\)/);
  });
});
