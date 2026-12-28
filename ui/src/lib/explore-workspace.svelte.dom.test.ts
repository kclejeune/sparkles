import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/vitest';
import { expect, test, vi } from 'vitest';
import { auth } from './auth.svelte';
import { button, reply, simOptions, type } from './auth-sim';
import { openWorkspace, useWorkspace, WorkspaceServer } from './workspace-sim';
import Layout from '../routes/explore/+layout.svelte';
import Page from '../routes/explore/+page.svelte';

const route = $state({ url: new URL('http://localhost/ui/explore') });
vi.mock('$app/navigation', () => ({
  goto: async (path: string) => {
    route.url = new URL(path, route.url);
  },
}));
vi.mock('$app/state', () => ({
  page: {
    get url() {
      return route.url;
    },
  },
}));
// happy-dom has no canvas. Exercise GraphView's fallback to the real drawn-node list.
vi.mock('cytoscape', () => ({
  default: Object.assign(
    () => {
      throw new Error('no canvas');
    },
    { use: () => {} },
  ),
}));
useWorkspace();

const uri = (value: string) => ({ type: 'uri', value });
const literal = (value: string) => ({ type: 'literal', value });
const rows = (vars: string[], ...rows: unknown[][]) => ({ queryType: 'SELECT', vars, rows });

function schema(marker: string) {
  const iri = 'urn:' + marker;
  return {
    classes: {
      items: [
        {
          iri,
          declared: {
            types: [],
            superClasses: [],
            labels: [],
            comments: [],
            equivalentClasses: [],
            disjointWith: [],
          },
          observed: { instances: 1 },
        },
      ],
    },
    predicates: { items: [] },
    hierarchy: { roots: [iri], cycles: [] },
    ontology: [],
    totals: { classes: 1, predicates: 0, triples: 1 },
    snapshot: { computedAt: '2026-01-01', generation: 1, version: 1 },
  };
}

type Kind = 'detail' | 'edge' | 'schema' | 'sample' | 'search' | 'labels';
type Read = {
  kind: Kind;
  marker: string;
  target: string;
  caller: string;
  signal: AbortSignal | null;
  text: string;
  answer: (status: number) => void;
};
class ExploreServer extends WorkspaceServer {
  heldPage: Read[] = [];
  readsOfPage: Read[] = [];
  refusal?: number;

  read(url: URL, text: string, signal: AbortSignal | null) {
    const hold = (kind: Kind, make: (marker: string) => unknown) => {
      const marker = 'proof' + this.readsOfPage.length + 'end';
      const target = url.pathname.endsWith('/schema')
        ? url.pathname.split('/')[4] +
          (url.searchParams.has('branch') ? '@' + url.searchParams.get('branch') : '')
        : url.pathname.split('/')[1];
      return new Promise<Response>((resolve) => {
        const item = {
          kind,
          marker,
          signal,
          text,
          target,
          caller: this.caller.name,
          answer: (status: number) =>
            resolve(status === 200 ? reply(make(marker)) : reply({ error: 'refused' }, status)),
        };
        this.readsOfPage.push(item);
        if (this.refusal) item.answer(this.refusal);
        else this.heldPage.push(item);
      });
    };
    if (url.pathname.endsWith('/schema')) return hold('schema', schema);
    if (url.pathname.endsWith('/indexes/text'))
      return Promise.resolve(reply({ enabled: true, state: 'ready', config: { predicates: [] } }));
    if (!url.pathname.endsWith('/sparql')) return;
    if (text.startsWith('SELECT ?p ?o WHERE'))
      return hold('detail', (m) => rows(['p', 'o'], [uri('urn:prop'), literal(m)]));
    if (text.includes('GROUP BY ?p ?o'))
      return hold('edge', (m) =>
        rows(['p', 'o', 'label'], [uri('urn:link'), uri('urn:child'), literal(m)]),
      );
    if (text.startsWith('SELECT ?s WHERE'))
      return hold('sample', (m) => rows(['s'], [uri('urn:' + m)]));
    if (text.includes('text:query'))
      return hold('search', (m) =>
        rows(['s', 'score', 'literal'], [uri('urn:hit'), literal('1'), literal(m)]),
      );
    if (text.includes('SELECT ?s ?l WHERE'))
      return hold('labels', (m) => rows(['s', 'l'], [uri('urn:hit'), literal(m)]));
    return Promise.resolve(reply(rows([])));
  }

  async answerOne(item: Read, status = 200) {
    expect(this.heldPage).toContain(item);
    this.heldPage.splice(this.heldPage.indexOf(item), 1);
    item.answer(status);
    await this.settle();
  }
  find(kind: Kind) {
    return this.heldPage.findLast((r) => r.kind === kind)!;
  }
}

function navigate(name = 'wiki', branch = '', iri = 'urn:root', tab = '') {
  const url = new URL('http://localhost/ui/explore');
  url.searchParams.set('ds', name);
  if (iri) url.searchParams.set('iri', iri);
  if (branch) url.searchParams.set('branch', branch);
  if (tab) url.searchParams.set('tab', tab);
  route.url = url;
}

async function open(tab = '', refusal?: number, server = new ExploreServer()) {
  server.caller = { name: 'alice', grant: 'server-admin' };
  server.refusal = refusal;
  navigate('wiki', '', tab ? '' : 'urn:root', tab);
  const close = await openWorkspace(Layout, Page, server);
  return { server, close };
}

const body = () => document.body.textContent ?? '';

test('a replaced focus cancels both reads and cannot restart details when its edges arrive', async () => {
  const { server, close } = await open();
  try {
    const old = [...server.heldPage];
    expect(old.map((r) => r.kind).sort()).toEqual(['detail', 'edge']);
    navigate('wiki', 'dev');
    await server.settle();
    const detail = server.find('detail'),
      edge = server.find('edge');
    expect(detail.target).toBe('wiki@dev');
    expect(edge.target).toBe('wiki@dev');
    for (const item of old) await server.answerOne(item);
    expect(server.heldPage).toEqual([detail, edge]);
    await server.answerOne(edge);
    expect(detail.signal?.aborted).toBe(false);
    await server.answerOne(detail);
    expect(body()).toContain(detail.marker);
    expect(body()).toContain(edge.marker);
    for (const item of old) {
      expect(item.signal?.aborted).toBe(true);
      expect(body()).not.toContain(item.marker);
    }
  } finally {
    await close();
  }
});

test.each([
  '/api/v1/datasets/wiki/indexes/vector-projections',
  '/api/v1/datasets/wiki/forms?focus=urn%3Aroot',
])('a retired %s lookup cannot interrupt a new branch with a late 401', async (path) => {
  const server = new ExploreServer();
  const old = server.holdNext(path);
  const { close } = await open('', undefined, server);
  try {
    expect(old.signal?.aborted).toBe(false);
    navigate('wiki', 'dev');
    await server.settle();
    const next = server.find('detail');
    expect(next.target).toBe('wiki@dev');
    old.response.resolve(reply({ error: 'refused' }, 401));
    await server.settle();
    expect(old.signal?.aborted).toBe(true);
    expect(server.heldReads).toHaveLength(0);
    expect(next.signal?.aborted).toBe(false);
    await server.answerOne(next);
    expect(body()).toContain(next.marker);
  } finally {
    await close();
  }
});

test('a superseded schema 401 cannot interrupt the new dataset', async () => {
  const { server, close } = await open('schema');
  try {
    const old = server.find('schema');
    navigate('notes', '', '', 'schema');
    await server.settle();
    const next = server.find('schema');
    expect(next.target).toBe('notes');
    expect(old.signal?.aborted).toBe(true);
    await server.answerOne(old, 401);
    expect(server.heldReads).toHaveLength(0);
    expect(next.signal?.aborted).toBe(false);
    await server.answerOne(next);
    expect(body()).toContain(next.marker);
  } finally {
    await close();
  }
});

test('a late schema cannot replace the filtered classes of another branch', async () => {
  const { server, close } = await open('schema');
  try {
    const old = server.find('schema');
    navigate('wiki', 'dev', '', 'schema');
    await server.settle();
    const current = server.find('schema');
    const filter = document.querySelector<HTMLInputElement>('[placeholder="Filter classes"]');
    type(filter, 'absent');
    await server.answerOne(current);
    expect(body()).not.toContain(current.marker);
    type(filter, '');
    await server.settle();
    expect(body()).toContain(current.marker);
    await server.answerOne(old);
    expect(old.signal?.aborted).toBe(true);
    expect(body()).not.toContain(old.marker);
    expect(body()).toContain(current.marker);
  } finally {
    await close();
  }
});

test('a branch switch retires the selected class form before the new schema arrives', async () => {
  const { server, close } = await open('schema');
  try {
    const first = server.find('schema');
    await server.answerOne(first);
    const old = server.holdNext('/api/v1/datasets/wiki/forms?class=urn%3A' + first.marker);
    document.querySelector<HTMLButtonElement>('.tree .label')!.click();
    await server.settle();
    expect(old.signal?.aborted).toBe(false);
    navigate('wiki', 'dev', '', 'schema');
    await server.settle();
    const next = server.find('schema');
    expect(next.target).toBe('wiki@dev');
    expect(old.signal?.aborted).toBe(true);
    old.response.resolve(reply({ error: 'refused' }, 401));
    await server.settle();
    expect(server.heldReads).toHaveLength(0);
    expect(next.signal?.aborted).toBe(false);
    await server.answerOne(next);
    expect(body()).toContain(next.marker);
    const form = server.holdNext(
      '/api/v1/datasets/wiki/forms?class=urn%3A' + next.marker + '&branch=dev',
    );
    document.querySelector<HTMLButtonElement>('.tree .label')!.click();
    await server.settle();
    expect(form.signal?.aborted).toBe(false);
    form.response.resolve(reply({ editable: true, fields: [{ editable: true, values: [] }] }));
    await server.settle();
    const link = document.querySelector<HTMLAnchorElement>('.side-actions a[href*="?class="]')!;
    const params = new URL(link.href).searchParams;
    expect(params.get('class')).toBe('urn:' + next.marker);
    expect(params.get('branch')).toBe('dev');
  } finally {
    await close();
  }
});

test('a schema sample cannot refocus a different dataset', async () => {
  const { server, close } = await open('schema');
  try {
    await server.answerOne(server.find('schema'));
    document.querySelector<HTMLButtonElement>('.tree .label')!.click();
    await server.settle();
    button('Explore an instance')!.click();
    await server.settle();
    const sample = server.find('sample');
    navigate('notes', '', 'urn:other');
    await server.settle();
    await server.answerOne(sample);
    expect(route.url.searchParams.get('iri')).toBe('urn:other');
    expect(sample.signal?.aborted).toBe(true);
    expect(body()).not.toContain(sample.marker);
  } finally {
    await close();
  }
});

test('changing the search cancels its pending label read', async () => {
  const { server, close } = await open('search');
  try {
    const field = document.querySelector<HTMLInputElement>('.text-search-field');
    type(field, 'first');
    vi.advanceTimersByTime(350);
    await server.settle();
    const search = server.find('search');
    await server.answerOne(search);
    expect(body()).toContain(search.marker);
    const labels = server.find('labels');
    type(field, 'second');
    await server.settle();
    expect(labels.signal?.aborted).toBe(true);
    await server.answerOne(labels);
    expect(body()).not.toContain(search.marker);
    expect(body()).not.toContain(labels.marker);
  } finally {
    await close();
  }
});

test.each([401, 403])(
  'persistent %i on schema reads cannot spin or retry after revocation',
  async (status) => {
    const { server, close } = await open('schema', status);
    try {
      if (status === 401) {
        expect(server.heldReads).toHaveLength(1);
        await server.confirm();
        expect(server.heldReads).toHaveLength(1);
        await server.confirm();
        expect(auth.reader).toBeNull();
        vi.advanceTimersByTime(999);
        await server.settle();
        expect(server.readsOfPage).toHaveLength(2);
        vi.advanceTimersByTime(1);
        await server.settle();
        expect(server.readsOfPage).toHaveLength(3);
        await server.confirm();
        vi.advanceTimersByTime(1999);
        await server.settle();
        expect(server.readsOfPage).toHaveLength(3);
      } else {
        vi.advanceTimersByTime(60000);
        await server.settle();
        expect(server.readsOfPage).toHaveLength(1);
        expect(body()).toContain('Could not load the schema');
      }
      const before = server.readsOfPage.length;
      server.caller = { name: 'alice', grant: 'none' };
      await server.recheck();
      await server.confirm();
      vi.advanceTimersByTime(60000);
      await server.settle();
      expect(server.readsOfPage).toHaveLength(before);
      expect(server.heldReads).toHaveLength(0);
    } finally {
      await close();
    }
  },
);

test('switching callers retires an expanded graph, including details still on the wire', async () => {
  const { server, close } = await open();
  try {
    const edge = server.find('edge');
    await server.answerOne(edge);
    const child = button(edge.marker, document.querySelector('table.list')!)!;
    child.click();
    await server.settle();
    button('Expand')!.click();
    await server.settle();
    const reads = [...server.heldPage];
    expect(server.find('edge').text).toContain('urn:child');
    expect(server.find('detail').text).toContain('urn:child');
    server.caller = { name: 'bob', grant: 'read' };
    await server.recheck();
    expect(body()).not.toContain(edge.marker);
    await server.confirm();
    for (const r of reads.reverse()) {
      expect(r.signal?.aborted).toBe(true);
      await server.answerOne(r);
      expect(body()).not.toContain(r.marker);
    }
    const fresh = server.find('detail');
    await server.answerOne(fresh);
    expect(body()).toContain(fresh.marker);
  } finally {
    await close();
  }
});

test('a branch grant can disappear while main remains readable', async () => {
  const { server, close } = await open();
  try {
    navigate('wiki', 'dev');
    await server.settle();
    const edge = server.find('edge');
    await server.answerOne(edge);
    expect(body()).toContain(edge.marker);
    server.caller = { name: 'alice', grant: 'read' };
    server.branches.dev = 'none';
    await server.recheck();
    const count = server.readsOfPage.length;
    await server.confirm();
    expect(server.branchReads).toBe(1);
    expect(body()).toContain('No read access');
    expect(body()).not.toContain(edge.marker);
    expect(server.readsOfPage).toHaveLength(count);
  } finally {
    await close();
  }
});

const steps = gen.array(
  gen.constantFrom(
    'edge',
    'detail',
    'oldest',
    'latest',
    'latest',
    'refuse',
    'timeout',
    'select',
    'expand',
    'focus',
    'focus',
    'schema',
    'filter',
    'search',
    'search',
    'dataset',
    'branch',
    'recheck',
    'bob',
    'revoke',
    'confirm',
    'confirm',
  ),
  { minLength: 8, maxLength: 32 },
);

propTest(
  'Explore shows only the current graph, schema and search across caller and target changes',
  { ...simOptions, maxRuns: 45 },
  property(steps, async (sequence, cx) => {
    const { server, close } = await open();
    let dataset = 'wiki',
      branch = '',
      iri = 'urn:root';
    let version = 0;
    // The model forgets every marker on target or caller change. Within a target,
    // refocusing replaces the drawn graph, and typing replaces hits and labels.
    const allowed = new Set<Read>();
    const retired = new Set<Read>();
    const forget = (...kinds: Kind[]) => {
      for (const r of server.readsOfPage)
        if (!kinds.length || kinds.includes(r.kind)) {
          allowed.delete(r);
          retired.add(r);
        }
    };
    try {
      for (const action of sequence) {
        const pending = server.heldPage;
        const before = server.readsOfPage.length;
        switch (action) {
          case 'dataset':
          case 'branch':
          case 'focus':
            if (action === 'focus') {
              iri = iri === 'urn:root' ? 'urn:next' : 'urn:root';
              forget('detail', 'edge', 'search', 'labels');
            } else {
              if (action === 'dataset') dataset = dataset === 'wiki' ? 'notes' : 'wiki';
              else branch = branch ? '' : 'dev';
              forget();
            }
            navigate(dataset, branch, iri);
            break;
          case 'schema':
            button('Schema')?.click();
            forget('search', 'labels');
            break;
          case 'filter':
            type(
              document.querySelector('[placeholder="Filter classes"]'),
              ++version % 2 ? 'absent' : '',
            );
            break;
          case 'search':
            button('Text search')?.click();
            await server.settle();
            forget('search', 'labels');
            type(document.querySelector('.text-search-field'), 'term' + ++version);
            vi.advanceTimersByTime(350);
            break;
          case 'select':
            document.querySelectorAll<HTMLButtonElement>('table.list .name')[1]?.click();
            break;
          case 'expand':
            button('Expand')?.click();
            break;
          case 'bob':
          case 'revoke':
          case 'recheck':
            if (action !== 'recheck')
              server.caller = { name: 'bob', grant: action === 'bob' ? 'read' : 'none' };
            forget();
            await server.recheck(action !== 'recheck');
            break;
          case 'confirm':
            await server.confirm();
            break;
          default: {
            const item =
              action === 'edge' || action === 'detail'
                ? server.find(action)
                : action === 'oldest'
                  ? pending[0]
                  : pending.at(-1);
            if (!item) break;
            const status = action === 'refuse' ? 403 : action === 'timeout' ? 504 : 200;
            if (status === 200 && !retired.has(item) && !item.signal?.aborted) allowed.add(item);
            if (retired.has(item)) cx.collect('late');
            await server.answerOne(item, status);
          }
        }
        await server.settle();
        const target = dataset + (branch ? '@dev' : '');
        for (const item of server.readsOfPage.slice(before)) {
          expect(item.target, item.text).toBe(target);
          expect(item.caller).toBe(server.confirmed?.name);
        }
        for (const item of pending)
          if (retired.has(item)) expect(item.signal?.aborted, item.marker).toBe(true);
        for (const marker of body().match(/proof\d+end/g) ?? []) {
          cx.collect('shown');
          const item = server.readsOfPage.find((r) => r.marker === marker)!;
          expect(allowed.has(item), marker).toBe(true);
          expect(item.target).toBe(target);
          expect(item.caller).toBe(server.confirmed?.name);
        }
        expect(server.faults).toEqual([]);
      }
    } finally {
      await close();
      const before = server.readsOfPage.length;
      for (const r of server.heldPage) {
        expect(r.signal?.aborted, r.marker).toBe(true);
        r.answer(200);
      }
      await server.settle();
      expect(server.readsOfPage.length).toBe(before);
    }
  })
    .cover('late', 1)
    .cover('shown', 1),
);
