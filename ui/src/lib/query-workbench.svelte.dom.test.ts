import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/vitest';
import { afterNavigate } from '$app/navigation';
import { EditorView } from '@codemirror/view';
import { expect, test, vi } from 'vitest';
import { normalizeResult, storedQuery, type SparklesResult } from './api';
import { encodeHandoff } from './handoff';
import { LIVE_AFTER_MS } from './live-run.svelte';
import { app } from './app.svelte';
import { auth } from './auth.svelte';
import { draftKey, readDrafts } from './query-drafts';
import { button, choose, reply, simOptions } from './auth-sim';
import { openWorkspace, useWorkspace, WorkspaceServer } from './workspace-sim';
import Layout from '../routes/query/+layout.svelte';
import Page from '../routes/query/+page.svelte';

vi.mock('$app/navigation', () => ({
  afterNavigate: vi.fn(),
  goto: vi.fn(),
  // A shallow replacement changes the address bar but leaves page.url alone.
  replaceState: async (url: URL) => {
    history.replaceState({}, '', url);
  },
}));
const route = $state({ url: new URL('http://localhost/ui/query') });
vi.mock('$app/state', () => ({
  page: {
    get url() {
      return route.url;
    },
  },
}));
useWorkspace();

// The transport can still deliver a whole response, a suffix or an error after abort.
class Run {
  readonly opened = Promise.withResolvers<Response>();
  stream?: ReadableStreamDefaultController<Uint8Array>;
  done = false;
  constructor(
    readonly marker: string,
    readonly signal: AbortSignal,
    readonly text: string,
    readonly path: string,
  ) {}

  chunk() {
    if (this.stream || this.done) return;
    const body = new ReadableStream<Uint8Array>({
      start: (c) => {
        this.stream = c;
      },
    });
    this.opened.resolve(new Response(body, { headers: { 'Sparkles-Query-Digest': 'digest' } }));
    this.stream!.enqueue(
      new TextEncoder().encode(
        `{"queryType":"SELECT","vars":["x"],"rows":[[{"type":"literal","value":"${this.marker}"}]]`,
      ),
    );
  }

  finish(status = 200) {
    if (this.done) return;
    if (status === 200) {
      this.chunk();
      this.stream!.enqueue(new TextEncoder().encode(',"meta":{"sentRows":1,"totalRows":1}}'));
      this.stream!.close();
    } else if (this.stream) this.stream.error(new Error('interrupted'));
    else this.opened.resolve(reply({ error: 'failed-' + this.marker }, status));
    this.done = true;
  }
}

class QueryServer extends WorkspaceServer {
  runs: Run[] = [];
  catalogStatus?: number;
  catalogReads = 0;
  saved = Promise.withResolvers<number>();
  progress = Promise.withResolvers<Response>();
  progressSignal?: AbortSignal | null;
  definitions = 0;
  checks: string[] = [];
  holdDefinition = false;
  definitionSignal?: AbortSignal | null;
  read(url: URL, text: string, signal: AbortSignal | null) {
    if (url.pathname.endsWith('/check')) {
      this.checks.push(url.pathname + url.search);
      return Promise.resolve(reply({ issues: [] }));
    }
    if (url.pathname.startsWith('/api/v1/server/queries/') && signal) {
      this.progressSignal = signal;
      return this.progress.promise;
    }
    if (url.pathname.endsWith('/branches'))
      return Promise.resolve(
        reply({
          branches: [
            { name: 'main', head: 1 },
            { name: 'dev', head: 2 },
          ],
        }),
      );
    if (
      /^\/[^$/]+\/sparql$/.test(url.pathname) ||
      /^\/api\/v1\/datasets\/[^/]+\/stored-queries\/[^/]+\/run$/.test(url.pathname)
    ) {
      const run = new Run('row-' + (this.runs.length + 1) + '-end', signal!, text, url.pathname);
      this.runs.push(run);
      return run.opened.promise;
    }
    if (/^\/api\/v1\/datasets\/[^/]+\/stored-queries(?:\/[^/]+)?$/.test(url.pathname)) {
      const saved = {
        name: 'private-' + this.caller.name,
        query: `SELECT * { <urn:${this.caller.name}> ?p ?o }`,
        kind: 'SELECT',
        parameters: {},
        version: { version: 1, digest: 'digest' },
      };
      if (url.pathname.endsWith('/stored-queries')) {
        this.catalogReads++;
        return Promise.resolve(
          this.catalogStatus
            ? reply({ error: 'refused' }, this.catalogStatus)
            : reply({ queries: [saved] }),
        );
      }
      this.definitions++;
      this.definitionSignal = signal;
      return this.holdDefinition
        ? this.saved.promise.then((status) => reply(saved, status))
        : Promise.resolve(reply(saved));
    }
  }
}

function edit(text: string) {
  const editor = EditorView.findFromDOM(document.querySelector('.cm-content')!)!;
  editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: text } });
}
const results = () => document.querySelector('.results')?.textContent ?? '';
const runButton = () => document.querySelector<HTMLButtonElement>('button.primary:has(.kbd)');
const add = () =>
  document.querySelector<HTMLButtonElement>('[aria-label="New query tab"]')!.click();

async function open(params = '', server = new QueryServer(), beforeMount?: () => void) {
  history.replaceState({}, '', '/ui/query' + params);
  route.url = new URL(location.href);
  const close = await openWorkspace(Layout, Page, server, beforeMount);
  return { server, close };
}

test('Cancel retires a streaming result even when the response ignores abort', async () => {
  const { server, close } = await open();
  try {
    edit('SELECT * WHERE { ?s ?p ?o }');
    await server.settle();
    runButton()!.click();
    await server.settle();
    const [run] = server.runs;
    run.chunk();
    await server.settle();
    button('Cancel')!.click();
    await server.settle();
    expect(run.signal.aborted).toBe(true);
    run.finish();
    await server.settle();
    expect(results()).not.toContain(run.marker);
    expect(runButton()?.disabled).toBe(false);
  } finally {
    await close();
  }
});

test('a recheck clears saved results, including inactive tabs and closed private drafts', async () => {
  const { server, close } = await open();
  try {
    button('Library')!.click();
    await server.settle();
    const saved = [...document.querySelectorAll('button')].find((b) =>
      b.textContent?.includes('private-alice'),
    )!;
    saved.click();
    await server.settle();
    button('Run saved query')!.click();
    await server.settle();
    expect(server.runs[0].path).toBe('/api/v1/datasets/wiki/stored-queries/private-alice/run');
    server.runs[0].finish();
    await server.settle();
    expect(results()).toContain(server.runs[0].marker);
    add();
    await server.settle();
    edit('SELECT * { <urn:private-note> ?p ?o }');
    await server.settle();
    document.querySelector<HTMLButtonElement>('.qtab.active .qtab-x')!.click();
    await server.settle();
    server.caller = { name: 'bob', grant: 'read' };
    await server.recheck();
    expect(results()).not.toContain(server.runs[0].marker);
    await server.confirm();
    button('Library')!.click();
    await server.settle();
    expect(document.body.textContent).toContain('private-bob');
    expect(document.body.innerHTML).not.toMatch(/private-alice|private-note|urn:alice/);
  } finally {
    await close();
  }
});

test('losing access aborts the background tab and retires its late failure', async () => {
  const { server, close } = await open();
  try {
    runButton()!.click();
    await server.settle();
    add();
    await server.settle();
    server.caller = { name: 'alice', grant: 'none' };
    await server.recheck();
    await server.confirm();
    expect(server.runs[0].signal.aborted).toBe(true);
    server.runs[0].finish(403);
    await server.settle();
    expect(runButton()).toBeNull();
    expect(document.body.textContent).not.toContain('failed-row');
  } finally {
    await close();
  }
});

test('finishing two tabs in reverse order keeps each result and the mid-run edit', async () => {
  const { server, close } = await open();
  try {
    edit('SELECT ?x WHERE { ?x ?p ?o }');
    await server.settle();
    const btn = runButton()!;
    btn.click();
    btn.click();
    await server.settle();
    expect(server.runs).toHaveLength(1);
    const [first] = server.runs;
    first.chunk();
    edit('SELECT ?y WHERE { ?y ?p ?o }');
    await server.settle();
    add();
    await server.settle();
    edit('SELECT ?z WHERE { ?z ?p ?o }');
    await server.settle();
    runButton()!.click();
    await server.settle();
    const second = server.runs[1];
    second.finish();
    await server.settle();
    first.finish();
    await server.settle();
    expect(results()).toContain(second.marker);
    expect(results()).not.toContain(first.marker);
    document.querySelector<HTMLButtonElement>('.qtab-btn')!.click();
    await server.settle();
    expect(results()).toContain(first.marker);
    expect(first.text).toContain('SELECT ?x');
    expect(document.querySelector('.cm-content')?.textContent).toContain('SELECT ?y');
  } finally {
    await close();
  }
});

test('a late refusal of a cancelled request cannot interrupt a replacement run', async () => {
  const { server, close } = await open();
  try {
    runButton()!.click();
    await server.settle();
    button('Cancel')!.click();
    await server.settle();
    runButton()!.click();
    await server.settle();
    server.runs[0].finish(401);
    await server.settle();
    expect(server.heldReads).toHaveLength(0);
    expect(server.runs[1].signal.aborted).toBe(false);
    server.runs[1].finish();
    await server.settle();
    expect(results()).toContain(server.runs[1].marker);
  } finally {
    await close();
  }
});

test.each([200, 401])('a delayed saved definition (%i) ends with its caller', async (status) => {
  const server = new QueryServer();
  server.holdDefinition = true;
  const { close } = await open('?saved=private-alice', server);
  try {
    expect(server.definitionSignal?.aborted).toBe(false);
    server.caller = { name: 'bob', grant: 'read' };
    await server.recheck();
    expect(server.definitionSignal?.aborted).toBe(true);
    expect(route.url.searchParams.get('saved')).toBe('private-alice');
    expect(new URL(location.href).searchParams.has('saved')).toBe(false);
    await server.confirm();
    runButton()!.click();
    await server.settle();
    server.saved.resolve(status);
    await server.settle();
    expect(server.heldReads).toHaveLength(0);
    expect(server.runs[0].signal.aborted).toBe(false);
    server.runs[0].finish();
    await server.settle();
    expect(document.body.innerHTML).not.toMatch(/private-alice|urn:alice/);
  } finally {
    await close();
  }
});

test.each(['close', 'revision', 'edit', 'switch'])(
  'a saved definition loses its draft on %s before a replacement run',
  async (change) => {
    const server = new QueryServer();
    const old = server.holdNext('/api/v1/datasets/wiki/stored-queries/private-alice');
    const { close } = await open('?saved=private-alice', server);
    try {
      expect(old.signal?.aborted).toBe(false);
      if (change === 'close')
        document.querySelector<HTMLButtonElement>('.qtab.active .qtab-x')!.click();
      if (change === 'revision') app.queryAt = 'commit:2';
      if (change === 'edit') edit('SELECT ?edited {}');
      if (change === 'switch') add();
      await server.settle();
      expect(old.signal?.aborted).toBe(true);
      if (change === 'switch') {
        document.querySelector<HTMLButtonElement>('.qtab-btn')!.click();
        await server.settle();
      }
      runButton()!.click();
      await server.settle();
      const [next] = server.runs;
      expect(next.path).toBe('/wiki/sparql');
      old.response.resolve(reply({ error: 'refused' }, 401));
      await server.settle();
      expect(server.heldReads).toHaveLength(0);
      expect(next.signal.aborted).toBe(false);
      next.finish();
      await server.settle();
      expect(results()).toContain(next.marker);
    } finally {
      await close();
    }
  },
);

test('a definition without a local abort signal still ends with the caller', async () => {
  const { server, close } = await open();
  try {
    server.holdDefinition = true;
    const read = storedQuery('wiki', 'private-alice');
    await server.settle();
    expect(server.definitions).toBe(1);
    server.caller = { name: 'bob', grant: 'read' };
    await server.recheck();
    await server.confirm();
    server.saved.resolve(401);
    await expect(read).rejects.toMatchObject({ status: 401 });
    await server.settle();
    expect(server.heldReads).toHaveLength(0);
    expect(runButton()).toBeTruthy();
  } finally {
    await close();
  }
});

test('a saved link is consumed once across a same-caller recheck', async () => {
  const { server, close } = await open('?ds=wiki&saved=private-alice');
  try {
    expect(server.definitions).toBe(1);
    expect(document.querySelectorAll('.qtab')).toHaveLength(1);
    expect(route.url.searchParams.has('saved')).toBe(true);
    expect(new URL(location.href).searchParams.has('saved')).toBe(false);
    await server.recheck();
    await server.confirm();
    expect(document.querySelectorAll('.qtab')).toHaveLength(1);
    expect(button('Run saved query')).toBeTruthy();
    expect(server.definitions).toBe(2); // only the restored tab's definition
  } finally {
    await close();
  }
});

test.each(['stream', 'poll'])(
  'a cancelled live plan cannot recheck the caller when its %s answers 401',
  async (source) => {
    const { server, close } = await open('', new QueryServer(), () =>
      localStorage.setItem('sparkles.lint', 'false'),
    );
    try {
      const poll = server.holdNext('/api/v1/server/queries?dataset=wiki');
      runButton()!.click();
      await server.settle();
      vi.advanceTimersByTime(LIVE_AFTER_MS);
      await server.settle();
      const signal = source === 'poll' ? poll.signal : server.progressSignal;
      expect(signal?.aborted).toBe(false);
      button('Cancel')!.click();
      await server.settle();
      expect(signal?.aborted).toBe(true);
      runButton()!.click();
      await server.settle();
      poll.response.resolve(source === 'poll' ? reply({ error: 'refused' }, 401) : reply([]));
      server.progress.resolve(reply({ error: 'refused' }, source === 'stream' ? 401 : 404));
      await server.settle();
      expect(server.heldReads).toHaveLength(0);
      expect(server.runs[1].signal.aborted).toBe(false);
      server.runs[1].finish();
      server.runs[0].finish();
      await server.settle();
      expect(results()).toContain(server.runs[1].marker);
    } finally {
      await close();
    }
  },
);

test.each([
  ['assistant', '/api/v1/datasets/wiki/settings/assistant'],
  ['definition', '/api/v1/datasets/wiki/stored-queries/private-alice'],
  ['Ask history', '/api/v1/datasets/wiki/ai/asks?limit=50'],
])('a retired %s 401 cannot interrupt a run on the next dataset', async (kind, path) => {
  const server = new QueryServer();
  if (kind === 'Ask history')
    server
      .holdNext('/api/v1/datasets/wiki/settings/assistant')
      .response.resolve(reply({ status: { historyDays: 7 } }));
  const old = server.holdNext(path);
  const { close } = await open(kind === 'definition' ? '?saved=private-alice' : '', server);
  try {
    if (kind === 'Ask history') {
      button('Library')!.click();
      await server.settle();
    }
    expect(old.signal?.aborted).toBe(false);
    app.setDataset('notes');
    await server.settle();
    runButton()!.click();
    await server.settle();
    const [next] = server.runs;
    expect(next.path).toBe('/notes/sparql');
    old.response.resolve(reply({ error: 'refused' }, 401));
    await server.settle();
    expect(old.signal?.aborted).toBe(true);
    expect(server.heldReads).toHaveLength(0);
    expect(next.signal.aborted).toBe(false);
    next.finish();
    await server.settle();
    expect(results()).toContain(next.marker);
  } finally {
    await close();
  }
});

function queueTurn() {
  app.queryBranch = 'dev';
  const query = 'SELECT ?privateAlice {}';
  app.pendingQuery = {
    query,
    question: { question: 'private Alice question', original: query },
    result: normalizeResult({
      queryType: 'SELECT',
      vars: ['privateAlice'],
      rows: [[{ type: 'literal', value: 'private Alice row' }]],
    } as SparklesResult),
  };
}

test('a pending Ask result belongs to the caller awaiting branch confirmation', async () => {
  const server = new QueryServer();
  server.holding = true;
  server.honorsAbort = false;
  const { close } = await open('?ds=wiki&branch=dev', server, queueTurn);
  try {
    expect(server.branchReads).toBe(1);
    expect(runButton()).toBeNull();
    server.caller = { name: 'bob', grant: 'read' };
    await server.recheck();
    await server.confirm();
    server.releaseAll();
    await server.settle();
    expect(runButton()).toBeTruthy();
    expect(document.body.textContent).not.toContain('private Alice');
    expect(localStorage.getItem(draftKey('wiki', 'dev', auth.caller!))).not.toContain(
      'privateAlice',
    );
    expect(app.pendingQuery).toBeNull();
  } finally {
    await close();
  }
});

test('a handoff with no URL selectors waits for the branch it will open', async () => {
  const server = new QueryServer();
  server.holding = true;
  const { close } = await open('', server, queueTurn);
  try {
    expect(server.branchReads).toBe(1);
    expect(runButton()).toBeNull();
    server.releaseAll();
    await server.settle();
    expect(results()).toContain('private Alice row');
  } finally {
    await close();
  }
});

test('a fragment handoff checks its branch before sending its query for validation', async () => {
  const server = new QueryServer();
  server.holding = true;
  const link = encodeHandoff({ dataset: 'wiki', branch: 'dev', query: 'SELECT ?fromLink {}' });
  const { close } = await open('?ds=wiki#ask=' + link, server);
  try {
    expect(server.branchReads).toBe(1);
    expect(server.checks).toEqual([]);
    expect(runButton()).toBeNull();
    server.releaseAll();
    await server.settle();
    expect(server.checks).toEqual(['/api/v1/datasets/wiki/sparql/check?branch=dev']);
    expect(document.querySelector('.cm-content')?.textContent).toContain('fromLink');
    expect(location.hash).toBe('');
    expect(server.runs).toHaveLength(0);
  } finally {
    await close();
  }
});

test('checking the same caller never runs a fragment handoff with a historical selector', async () => {
  const link = encodeHandoff({ dataset: 'wiki', query: 'SELECT ?fromLink {}', atCommit: 2 });
  const { server, close } = await open('?ds=wiki&at=commit:2#ask=' + link);
  try {
    expect(server.checks).toEqual(['/api/v1/datasets/wiki/sparql/check']);
    expect(location.hash).toBe('');
    expect(server.runs).toHaveLength(0);
    await server.recheck();
    await server.confirm();
    expect(document.querySelector('.cm-content')?.textContent).toContain('fromLink');
    expect(server.runs).toHaveLength(0);
  } finally {
    await close();
  }
});

test('checking the same caller never resubmits a pinned Ask result', async () => {
  const { server, close } = await open('?ds=wiki&branch=dev&at=commit:2', new QueryServer(), () => {
    app.queryAt = 'commit:2';
    queueTurn();
  });
  try {
    expect(results()).toContain('private Alice row');
    expect(server.runs).toHaveLength(0);
    await server.recheck();
    await server.confirm();
    expect(document.querySelector('.cm-content')?.textContent).toContain('privateAlice');
    expect(app.queryAt).toBe('commit:2');
    expect(server.runs).toHaveLength(0);
  } finally {
    await close();
  }
});

test('a history link runs once per navigation and a recheck leaves an edited draft unsubmitted', async () => {
  const { server, close } = await open('?ds=wiki&at=commit:2');
  try {
    expect(server.runs).toHaveLength(1);
    server.runs[0].finish();
    await server.settle();
    document.querySelector<HTMLButtonElement>('.options-toggle')!.click();
    await server.settle();
    document.querySelector<HTMLButtonElement>('[aria-label="Read the head"]')!.click();
    edit('SELECT ?unsent {}');
    await server.settle();
    expect(route.url.searchParams.has('at')).toBe(true);
    expect(new URL(location.href).searchParams.has('at')).toBe(false);
    await server.recheck();
    await server.confirm();
    expect(document.querySelector('.cm-content')?.textContent).toContain('unsent');
    expect(app.queryAt).toBe('');
    expect(server.runs).toHaveLength(1);

    // A real same-route navigation can request the same historical selector again.
    const from = route.url;
    history.replaceState({}, '', from);
    route.url = new URL(location.href);
    await server.settle();
    const onNavigation = vi.mocked(afterNavigate).mock.calls.at(-1)![0];
    const id = '/query';
    onNavigation({
      from: { route: { id }, url: from },
      to: { route: { id }, url: route.url },
    } as Parameters<typeof onNavigation>[0]);
    await server.settle();
    expect(app.queryAt).toBe('commit:2');
    expect(server.runs).toHaveLength(2);
    server.runs[1].finish();
    await server.settle();
    await server.recheck();
    await server.confirm();
    expect(server.runs).toHaveLength(2);
  } finally {
    await close();
  }
});

test('a handoff for another branch cannot populate main', async () => {
  const { close } = await open('?ds=wiki', new QueryServer(), queueTurn);
  try {
    expect(app.queryBranch).toBe('');
    expect(runButton()).toBeTruthy();
    expect(document.body.textContent).not.toContain('private Alice');
    expect(app.pendingQuery).toBeNull();
  } finally {
    await close();
  }
});

test('the branch selector and a recheck both require the selected branch grant', async () => {
  const { server, close } = await open('?ds=wiki');
  try {
    document.querySelector<HTMLButtonElement>('.options-toggle')!.click();
    await server.settle();
    server.holding = true;
    choose(document.querySelector('select[aria-label="Branch"]'), 1);
    await server.settle();
    expect(server.branchReads).toBe(1);
    expect(runButton()).toBeNull();
    server.releaseAll();
    await server.settle();
    expect(app.queryBranch).toBe('dev');
    expect(route.url.searchParams.get('branch')).toBeNull();
    expect(new URL(location.href).searchParams.get('branch')).toBe('dev');
    edit('SELECT ?privateBranch {}');
    await server.settle();
    server.branches.dev = 'none';
    await server.recheck();
    await server.confirm();
    expect(server.branchReads).toBe(2);
    expect(document.body.textContent).toContain('No read access');
    expect(document.body.textContent).not.toContain('privateBranch');
    expect(runButton()).toBeNull();
  } finally {
    await close();
  }
});

test('repeated refusals of the saved catalog respect reader backoff and stop on grant loss', async () => {
  const server = new QueryServer();
  server.catalogStatus = 401;
  const { close } = await open('', server);
  try {
    await server.confirm();
    await server.confirm();
    expect(server.catalogReads).toBe(2);
    vi.advanceTimersByTime(999);
    await server.settle();
    expect(server.catalogReads).toBe(2);
    vi.advanceTimersByTime(1);
    await server.settle();
    expect(server.catalogReads).toBe(3);
    server.caller = { name: 'alice', grant: 'none' };
    await server.recheck(true);
    await server.confirm();
    vi.advanceTimersByTime(60_000);
    await server.settle();
    expect(server.catalogReads).toBe(3);
  } finally {
    await close();
  }
});

test('cancelling a historical read restores its completed rows and selector despite a late error', async () => {
  const { server, close } = await open('?ds=wiki&at=commit:2');
  try {
    const [initial] = server.runs;
    initial.finish();
    await server.settle();
    expect(results()).toContain(initial.marker);
    app.queryAt = 'commit:1';
    await server.settle();
    runButton()!.click();
    await server.settle();
    const next = server.runs[1];
    next.chunk();
    await server.settle();
    button('Cancel')!.click();
    await server.settle();
    expect(next.signal.aborted).toBe(true);
    expect(app.queryAt).toBe('commit:2');
    next.finish(504);
    await server.settle();
    expect(results()).toContain(initial.marker);
    expect(results()).not.toContain('interrupted');
  } finally {
    await close();
  }
});

const texts = [
  'SELECT * WHERE { ?s ?p ?o }',
  'SELECT ?x WHERE { VALUES ?x { "edited" } }',
  // The workbench submits even non-SPARQL drafts to the SPARQL endpoint.
  'MATCH (n) RETURN n',
  'SELECT name FROM people',
];

const actions = gen.array(
  gen.constantFrom(
    'run',
    'run',
    'double',
    'cancel',
    'chunk',
    'chunk',
    'finish',
    'finish',
    'oldest',
    'timeout',
    '401',
    '403',
    'edit',
    'edit',
    'add',
    'switch',
    'switch',
    'close',
    'branch',
    'dataset',
    'alice',
    'bob',
    'revoke',
    'confirm',
  ),
  { minLength: 8, maxLength: 30 },
);

// Keep tab state independently of the page. Each run belongs to the tab at dispatch.
// A branch switch may keep already displayed, labelled history, never a pending reply.
type Tab = { pending?: Run; shown?: string; last?: string };
propTest(
  'only the owning tab can publish a query response',
  { ...simOptions, maxRuns: 40 },
  property(actions, gen.int(0, 3), async (steps, start, cx) => {
    const { server, close } = await open();
    // Read only the ids from the draft store. The expected results and the
    // ownership of pending requests come entirely from the actions below.
    const states = new Map<string, Tab>();
    const drafts = () => readDrafts(draftKey(app.current, app.queryBranch, auth.caller!));
    let nextText = start;
    try {
      for (const action of ['edit', 'double', ...steps]) {
        const ready = !!document.querySelector('.qtabs');
        const { active, tabs } = drafts();
        const tab = states.get(active) ?? {};
        if (ready) states.set(active, tab);
        const previous = server.runs.length;
        const waiting = server.runs.filter((r) => !r.done);
        const run = action === 'oldest' ? waiting[0] : waiting.at(-1);
        let submitted: string | undefined;
        if (action === 'confirm') {
          await server.confirm();
        } else if (action === 'alice' || action === 'bob' || action === 'revoke') {
          server.caller =
            action === 'revoke'
              ? { name: 'alice', grant: 'none' }
              : { name: action, grant: 'read' };
          await server.recheck(true);
          states.clear();
        } else if (action === 'chunk') run?.chunk();
        else if (['finish', 'oldest', 'timeout', '401', '403'].includes(action) && run) {
          const owner = [...states.values()].find((t) => t.pending === run);
          const status = action === 'timeout' ? 504 : Number(action) || 200;
          if (owner) {
            delete owner.pending;
            if (status === 200) {
              owner.shown = owner.last = run.marker;
              cx.collect('published');
            } else {
              delete owner.last;
              if (status === 401 && !run.stream) states.clear();
            }
          }
          run.finish(status);
        } else if (ready) {
          switch (action) {
            case 'run':
            case 'double': {
              if (tab.pending) break;
              const btn = runButton()!;
              submitted = EditorView.findFromDOM(
                document.querySelector('.cm-content')!,
              )!.state.doc.toString();
              btn.click();
              if (action === 'double') btn.click();
              break;
            }
            case 'edit':
              edit(texts[nextText++ % texts.length]);
              break;
            case 'cancel':
              if (tab.pending) {
                button('Cancel')!.click();
                delete tab.pending;
                cx.collect('cancelled');
              }
              break;
            case 'add':
              add();
              break;
            case 'switch': {
              const index = (tabs.findIndex((t) => t.id === active) + 1) % tabs.length;
              document.querySelectorAll<HTMLButtonElement>('.qtab-btn')[index].click();
              break;
            }
            case 'close':
              document.querySelector<HTMLButtonElement>('.qtab.active .qtab-x')!.click();
              states.delete(active);
              break;
            case 'dataset':
              app.setDataset(app.current === 'wiki' ? 'notes' : 'wiki');
              states.clear();
              break;
            case 'branch':
              // Entering dev unmounts the workspace during its grant check.
              if (!app.queryBranch) states.clear();
              for (const t of states.values())
                if (t.pending) {
                  delete t.pending;
                  t.shown = t.last;
                }
              app.queryBranch = app.queryBranch ? '' : 'dev';
              break;
          }
        }
        await server.settle();
        expect(server.runs.length).toBe(previous + Number(submitted !== undefined));
        if (submitted !== undefined) {
          const sent = server.runs[previous];
          expect(sent.text).toBe(submitted);
          expect(sent.path).toBe('/' + app.current + (app.queryBranch ? '@dev' : '') + '/sparql');
          tab.pending = sent;
          delete tab.shown;
        }
        if (!document.querySelector('.qtabs')) {
          expect(results()).toBe('');
          states.clear();
        }
        for (const r of server.runs)
          if (!r.done)
            expect(r.signal.aborted, r.marker).toBe(
              ![...states.values()].some((t) => t.pending === r),
            );
        const current = states.get(drafts().active);
        const shown = results().match(/(?<!failed-)row-\d+-end/g) ?? [];
        expect(shown).toEqual(current?.shown ? [current.shown] : []);
        expect(!!button('Cancel')).toBe(!!current?.pending);
      }
    } finally {
      await close();
      for (const run of server.runs.filter((r) => !r.done)) {
        expect(run.signal.aborted).toBe(true);
        run.finish();
      }
      await server.settle();
    }
  })
    .cover('published', 1)
    .cover('cancelled', 1),
);
