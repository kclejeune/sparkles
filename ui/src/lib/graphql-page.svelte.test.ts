// The GraphQL page's state and requests: what a run sends, answers that carry errors with a
// status, a mutation's preview and its condition on the head, lost replies, and saving a
// configuration over the version it was opened on.
import { render } from 'svelte/server';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { apiSdl, WORLD_SDL } from '../../mock/graphql.mjs';
import GraphqlConfigPanel from './components/GraphqlConfigPanel.svelte';
import GraphqlResult from './components/GraphqlResult.svelte';
import GraphqlSchemaBrowser from './components/GraphqlSchemaBrowser.svelte';
import { parseSchema } from './graphql';
import { principalKey, type Whoami } from './auth';
import { previewMutation, runGraphql } from './graphql-api';
import { draftOptions, GraphqlConfigState } from './graphql-config.svelte';
import { GraphqlPageState, type Shown } from './graphql-page.svelte';
import { reasoningPref } from './reasoning-pref.svelte';

const ID = '11111111-1111-4111-8111-111111111111';
const DEV = '22222222-2222-4222-8222-222222222222';
const ME = 'local';
const revision = { datasetId: ID, branchId: ID, commit: 7 };

type Sent = { url: URL; init: RequestInit; headers: Headers; body: Record<string, unknown> };
let sent: Sent[];
let answer: (s: Sent) => Response | Promise<Response>;
const reply = (body: unknown, status = 200, headers: Record<string, string> = {}) =>
  new Response(typeof body === 'string' ? body : JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json', ...headers },
  });

/** A server with the mock's schema, and version 1 of its configuration. */
const installed = ({ url }: Sent) =>
  url.pathname.endsWith('/graphql/schema')
    ? new Response(apiSdl(WORLD_SDL, true))
    : url.pathname.endsWith('/versions')
      ? reply({ versions: [{ version: 1, created: '2026-01-01T00:00:00Z' }] })
      : reply({ version: 1, created: '2026-01-01T00:00:00Z', config: { sdl: WORLD_SDL } });

beforeEach(() => {
  sent = [];
  answer = installed;
  const store = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => void store.set(k, v),
    removeItem: (k: string) => void store.delete(k),
  });
  vi.stubGlobal(
    'fetch',
    vi.fn((path: string, init: RequestInit = {}) => {
      const s: Sent = {
        url: new URL(path, 'http://localhost'),
        init,
        headers: new Headers(init.headers),
        body: typeof init.body === 'string' ? JSON.parse(init.body) : {},
      };
      sent.push(s);
      return Promise.resolve(answer(s));
    }),
  );
});
afterEach(() => {
  reasoningPref.mode = '';
  vi.unstubAllGlobals();
});

const runs = () => sent.filter((s) => s.init.method === 'POST');
async function opened(target = 'world') {
  const ctrl = new GraphqlPageState();
  ctrl.setTarget(target, ME);
  await vi.waitFor(() => expect(ctrl.schema.status).toBe('ready'));
  await vi.waitFor(() => expect(ctrl.config).not.toBeNull());
  return ctrl;
}

describe('running a document', () => {
  it('sends the chosen operation, its variables and the options on the branch', async () => {
    const ctrl = await opened('world@dev');
    ctrl.query = 'query A { a } query B($n: Int) { b }';
    ctrl.variables = '{"n": 2}';
    expect(ctrl.problem).toMatch(/Choose the operation/);
    await ctrl.run();
    expect(runs()).toHaveLength(0);
    expect(ctrl.failure).toMatch(/Choose the operation/);
    ctrl.operationName = 'B';
    reasoningPref.mode = 'false';
    ctrl.explain = true;
    answer = () => reply({ data: { b: 1 }, extensions: { sparkles: { commit: 4 } } });
    const a = await ctrl.run();
    const [s] = runs();
    expect(s.url.pathname).toBe('/api/v1/datasets/world/graphql');
    expect(Object.fromEntries(s.url.searchParams)).toEqual({
      reasoning: 'false',
      explain: 'true',
      branch: 'dev',
    });
    expect(s.body).toEqual({ query: ctrl.query, operationName: 'B', variables: { n: 2 } });
    expect(s.headers.get('If-Match')).toBeNull();
    expect(a).toMatchObject({ commit: 4, errors: [], operation: { name: 'B' } });
    expect(ctrl.failure).toBeNull();
  });

  it('leaves the reasoning to a configuration that fixes it', async () => {
    const ctrl = await opened();
    reasoningPref.mode = 'materialized';
    answer = () => reply({ data: {} });
    await ctrl.run();
    expect(runs()[0].url.searchParams.get('reasoning')).toBe('true');
    ctrl.config = { ...ctrl.config!, config: { sdl: '', reasoning: false } };
    await ctrl.run();
    expect(runs()[1].url.searchParams.has('reasoning')).toBe(false);
  });

  it('reads with the shared mode, and leaves out one that derives while it reads', async () => {
    const ctrl = await opened();
    answer = () => reply({ data: {} });
    const sentWith = async () => {
      await ctrl.run();
      return runs().at(-1)!.url.searchParams.get('reasoning');
    };
    expect(await sentWith()).toBeNull();
    reasoningPref.mode = 'false';
    expect(await sentWith()).toBe('false');
    for (const mode of ['demand', 'auto'] as const) {
      reasoningPref.mode = mode;
      expect(ctrl.reasoning).toBe('');
      expect(await sentWith()).toBeNull();
    }
    expect(reasoningPref.mode).toBe('auto');
  });

  it('shows refused requests as answers, and other failures as failures', async () => {
    const ctrl = await opened();
    answer = () =>
      reply(
        {
          errors: [
            {
              message: 'no field x',
              locations: [{ line: 1, column: 3 }],
              extensions: { code: 'GRAPHQL_VALIDATION_FAILED' },
            },
          ],
        },
        422,
      );
    expect(await ctrl.run()).toMatchObject({
      status: 422,
      errors: [{ message: 'no field x', line: 1, column: 3, code: 'GRAPHQL_VALIDATION_FAILED' }],
    });
    answer = () => reply({ error: 'no access' }, 403);
    expect(await ctrl.run()).toBeNull();
    expect(ctrl.answer).toBeNull();
    expect(ctrl.failure).toBe('no access');
  });

  it('says that a mutation without a reply may have committed', async () => {
    const ctrl = await opened();
    ctrl.query = 'mutation { deletePerson(id: "x") }';
    answer = () => Promise.reject(new TypeError('network'));
    await ctrl.run();
    expect(ctrl.failure).toMatch(/may have been committed/);
    ctrl.query = '{ a }';
    await ctrl.run();
    expect(ctrl.failure).not.toMatch(/committed/);
  });

  it('says so too when a successful reply cannot be read', async () => {
    const ctrl = await opened();
    ctrl.query = 'mutation { deletePerson(id: "x") }';
    const broken = () =>
      new Response(
        new ReadableStream({
          start(c) {
            c.enqueue(new TextEncoder().encode('{"data": {'));
            c.error(new TypeError('terminated'));
          },
        }),
      );
    const lost = [
      broken,
      () => reply('{"data": {"deletePerson": '),
      () => reply(''),
      () => reply('null'),
      () => reply('<h1>Bad gateway</h1>', 502),
      () => reply({ errors: [{ message: 'upstream closed' }] }, 502),
      () => reply({ data: null, errors: [{ message: 'upstream timed out' }] }, 504),
    ];
    for (const a of lost) {
      answer = a;
      expect(await ctrl.run()).toBeNull();
      expect(ctrl.answer).toBeNull();
      expect(ctrl.failure).toMatch(/may have been committed/);
    }
    // a refusal is certain, and a query commits nothing
    answer = () => reply({ error: 'no access' }, 403);
    await ctrl.run();
    expect(ctrl.failure).toBe('no access');
    ctrl.query = '{ a }';
    for (const a of lost) {
      answer = a;
      await ctrl.run();
      expect(ctrl.failure).toBeTruthy();
      expect(ctrl.failure).not.toMatch(/committed/);
    }
  });

  it('drops the reply of a stopped run and of another target', async () => {
    const ctrl = await opened();
    let release: (r: Response) => void = () => {};
    answer = () => new Promise<Response>((r) => (release = r));
    const first = ctrl.run();
    await vi.waitFor(() => expect(runs()).toHaveLength(1));
    ctrl.stop();
    expect(ctrl.running).toBe(false);
    release(reply({ data: { late: 1 } }));
    expect(await first).toBeNull();
    expect(ctrl.answer).toBeNull();
    expect(ctrl.failure).toBe('Stopped.');
    const second = ctrl.run();
    await vi.waitFor(() => expect(runs()).toHaveLength(2));
    const releaseSecond = release;
    answer = installed;
    ctrl.setTarget('foaf', ME);
    releaseSecond(reply({ data: { late: 2 } }));
    expect(await second).toBeNull();
    expect(ctrl.answer).toBeNull();
    expect(ctrl.running).toBe(false);
  });

  it('keeps a draft per target and starts an empty one from the schema', async () => {
    const ctrl = await opened('a');
    expect(ctrl.query).toContain('allPerson(first: 10)');
    ctrl.query = '{ mine }';
    ctrl.persist();
    ctrl.setTarget('b', ME);
    await vi.waitFor(() => expect(ctrl.query).toContain('allPerson'));
    ctrl.setTarget('a', ME);
    expect(ctrl.query).toBe('{ mine }');
  });

  it('shows another caller neither the draft nor the answer', async () => {
    const who = (name: string, tokenId?: string) =>
      principalKey({ authEnabled: true, principal: { kind: 'user', name }, tokenId } as Whoami);
    const alice = who('alice');
    const ctrl = new GraphqlPageState();
    ctrl.setTarget('world', alice);
    await vi.waitFor(() => expect(ctrl.schema.status).toBe('ready'));
    ctrl.query = '{ secret }';
    ctrl.variables = '{"ssn": 1}';
    ctrl.persist();
    answer = () => reply({ data: { secret: 1 } });
    await ctrl.run();
    expect(ctrl.answer).not.toBeNull();
    let release: (r: Response) => void = () => {};
    answer = () => new Promise<Response>((r) => (release = r));
    const late = ctrl.run();
    await vi.waitFor(() => expect(runs()).toHaveLength(2));
    const reply2 = release;
    answer = installed;
    ctrl.setTarget('world', who('bob'));
    expect([ctrl.query, ctrl.variables, ctrl.answer, ctrl.running]).toEqual(['', '', null, false]);
    reply2(reply({ data: { secret: 2 } }));
    expect(await late).toBeNull();
    await vi.waitFor(() => expect(ctrl.query).toContain('allPerson'));
    expect(ctrl.answer).toBeNull();
    // an unknown caller's draft is not kept at all
    ctrl.setTarget('world', null);
    ctrl.query = '{ nobody }';
    ctrl.persist();
    ctrl.setTarget('world', alice);
    expect([ctrl.query, ctrl.variables]).toEqual(['{ secret }', '{"ssn": 1}']);
    ctrl.setTarget('world', null);
    expect(ctrl.query).toBe('');
    // sessions of one principal share its drafts, and its tokens do not
    expect(who('alice')).toBe(alice);
    expect(who('alice', 't1')).not.toBe(alice);
    expect(principalKey(null)).toBeNull();
  });

  it('tells a dataset without a schema from one that cannot be read', async () => {
    const ctrl = new GraphqlPageState();
    answer = () => reply({ error: 'none' }, 404);
    ctrl.setTarget('a', ME);
    await vi.waitFor(() => expect(ctrl.schema.status).toBe('missing'));
    answer = () => reply({ error: 'broken' }, 500);
    await ctrl.loadSchema();
    expect(ctrl.schema).toEqual({ status: 'error', error: 'broken' });
  });
});

describe('a mutation', () => {
  const req = { query: 'mutation { deletePerson(id: "x") }' };
  const report = {
    dryRun: true,
    dataset: 'world',
    datasetId: ID,
    branch: 'dev',
    branchId: DEV,
    committed: false,
    wouldCommit: true,
    outcome: 'commit',
    head: 7,
    commit: { seq: 8, parent: 7, inserted: 0, deleted: 1 },
    changes: {
      total: 1,
      limit: 200,
      truncated: false,
      quads: [{ op: '-', subject: '<x>', predicate: '<p>', object: '"o"', graph: null }],
    },
  };
  const headers = {
    'Sparkles-Commit': '7',
    'Sparkles-Dataset-Id': ID,
    'Sparkles-Branch': 'dev',
    'Sparkles-Branch-Id': DEV,
    'Sparkles-Dry-Run': 'true',
    'Sparkles-Dry-Run-Outcome': 'commit',
  };
  const dev = { datasetId: ID, branchId: DEV, commit: 7 };

  it('previews on the reviewed head and commits only there', async () => {
    answer = () => reply(report, 200, headers);
    await expect(previewMutation('world@dev', req, dev)).resolves.toMatchObject({
      canApply: true,
      report: { outcome: 'commit' },
    });
    expect(sent[0].url.pathname).toBe('/api/v1/datasets/world/graphql');
    expect(sent[0].url.searchParams.get('branch')).toBe('dev');
    expect(sent[0].url.searchParams.get('dryRun')).toBe('true');
    expect(sent[0].headers.get('Sparkles-Dry-Run')).toBe('true');
    expect(sent[0].headers.get('If-Match')).toBe(`W/"${DEV}:7:ttl"`);
    expect(sent[0].init.redirect).toBe('error');
    answer = () =>
      reply({ errors: [{ message: 'moved', extensions: { code: 'PRECONDITION_FAILED' } }] }, 412);
    await expect(runGraphql('world@dev', req, { revision: dev })).resolves.toMatchObject({
      status: 412,
      errors: [{ code: 'PRECONDITION_FAILED' }],
      receipt: null,
    });
    expect(sent[1].headers.get('If-Match')).toBe(`W/"${DEV}:7:ttl"`);
  });

  it('is previewed with the reasoning that its commit sends', async () => {
    const ctrl = await opened('world@dev');
    ctrl.query = req.query;
    reasoningPref.mode = 'materialized';
    const reviewed = ctrl.input;
    answer = () => reply(report, 200, headers);
    await previewMutation('world@dev', ctrl.request, dev, { reasoning: ctrl.reads });
    answer = () => reply({ data: {} });
    await ctrl.run(dev);
    expect(runs().map((s) => s.url.searchParams.get('reasoning'))).toEqual(['true', 'true']);
    // another choice outdates the preview
    reasoningPref.mode = 'false';
    expect(ctrl.input).not.toBe(reviewed);
    expect(ctrl.reads).toBe(false);
    // a configuration that fixes the reasoning leaves nothing to send
    ctrl.config = { ...ctrl.config!, config: { sdl: '', reasoning: true } };
    expect(ctrl.reads).toBeUndefined();
  });

  it('refuses a preview of another head, and one the server did not mark', async () => {
    answer = () => reply({ ...report, head: 9 }, 200, { ...headers, 'Sparkles-Commit': '9' });
    await expect(previewMutation('world@dev', req, dev)).rejects.toThrow(/changed/);
    // a server that ran the mutation instead answers without the preview's marks
    answer = () =>
      reply({ data: { deletePerson: 'x' } }, 200, { ...headers, 'Sparkles-Dry-Run': '' });
    await expect(previewMutation('world@dev', req, dev)).rejects.toThrow();
  });

  it('gives the reason of a mutation refused before its commit', async () => {
    for (const status of [200, 422]) {
      answer = () =>
        reply(
          { data: null, errors: [{ message: 'not a member', extensions: { code: 'NOT_FOUND' } }] },
          status,
        );
      await expect(previewMutation('world', req, revision)).rejects.toMatchObject({
        message: 'not a member',
        code: 'NOT_FOUND',
      });
    }
  });
});

describe('the configuration', () => {
  async function config(target: string) {
    const c = new GraphqlConfigState();
    c.setTarget(target, ME);
    await vi.waitFor(() => expect(c.loading).toBe(false));
    return c;
  }

  it('saves over the version it was opened on, and keeps edits after a conflict', async () => {
    const c = await config('c1@dev');
    expect(c.dirty).toBe(false);
    expect(sent[0].url.pathname + sent[0].url.search).toBe(
      '/api/v1/datasets/c1/graphql/config?branch=dev',
    );
    c.form.mutations = true;
    c.message = ' with mutations ';
    answer = () => reply({ error: 'version 2 is installed' }, 412);
    expect(await c.save()).toBe(false);
    const put = sent.at(-1)!;
    expect(put.init.method).toBe('PUT');
    expect(put.headers.get('If-Match')).toBe('"v1"');
    expect(put.body).toMatchObject({ message: 'with mutations', config: { mutations: {} } });
    expect(c.conflict).toBe(true);
    expect(c.form.mutations).toBe(true);
    answer = installed;
    await c.load(true);
    expect(c.conflict).toBe(false);
    expect(c.dirty).toBe(false);
  });

  it('keeps unsaved edits for the caller who made them', async () => {
    const c = await config('c9');
    c.form.sdl = 'type Secret { a: String }';
    c.drafting.graph = 'http://example.org/secret';
    c.setTarget('c9', 'bob');
    expect(c.form.sdl).not.toContain('Secret');
    expect(c.drafting.graph).toBe('');
    await vi.waitFor(() => expect(c.loading).toBe(false));
    expect(c.dirty).toBe(false);
    // the page was closed and opened by someone else, and then by the first caller again
    c.destroy();
    const other = new GraphqlConfigState();
    other.setTarget('c9', 'bob');
    await vi.waitFor(() => expect(other.loading).toBe(false));
    expect(other.dirty).toBe(false);
    const again = await config('c9');
    expect(again.form.sdl).toContain('Secret');
  });

  it('drafts from the graph, classes and counts asked for', async () => {
    const c = await config('c10');
    answer = () => reply({ source: 'observed', sdl: 'type A { b: String }' });
    Object.assign(c.drafting, {
      shapesGraph: ' http://example.org/shapes ',
      data: 'graph',
      graph: 'http://example.org/g',
      classes: 'http://example.org/A\n\n<http://example.org/B>\n',
      minInstances: '5',
      support: '0.9',
      reasoning: true,
    });
    expect(await c.draft('observed')).toBe(true);
    expect([...sent.at(-1)!.url.searchParams]).toEqual([
      ['source', 'observed'],
      ['format', 'json'],
      ['graph', 'http://example.org/g'],
      ['reasoning', 'true'],
      ['class', 'http://example.org/A'],
      ['class', '<http://example.org/B>'],
      ['minInstances', '5'],
      ['support', '0.9'],
    ]);
    expect(await c.draft('shapes')).toBe(true);
    expect([...sent.at(-1)!.url.searchParams]).toEqual([
      ['source', 'shapes'],
      ['format', 'json'],
      ['shapesGraph', 'http://example.org/shapes'],
    ]);
    const n = sent.length;
    c.drafting.minInstances = '-1';
    expect(await c.draft('observed')).toBe(false);
    expect(c.error?.message).toMatch(/whole number/);
    c.drafting.graph = ' ';
    expect(draftOptions('observed', c.drafting).error).toMatch(/Name the graph/);
    expect(sent).toHaveLength(n);
  });

  it('installs the first version only where there is none', async () => {
    answer = ({ url }) =>
      url.pathname.endsWith('/versions') ? reply({ versions: [] }) : reply({ error: 'none' }, 404);
    const c = await config('c2');
    expect(c.base).toBeNull();
    c.form.sdl = 'type A { b: String }';
    answer = () =>
      reply(
        {
          version: 1,
          created: '2026-01-01T00:00:00Z',
          config: { sdl: 'type A { b: String }', reasoning: null },
          changed: true,
          warnings: ['A.b is not unique'],
        },
        201,
      );
    expect(await c.save()).toBe(true);
    expect(sent.at(-1)!.headers.get('If-None-Match')).toBe('*');
    expect(c.dirty).toBe(false);
    expect(c.note).toEqual({ text: 'Version 1 is installed.', details: ['A.b is not unique'] });
    expect(c.versions.map((v) => v.version)).toEqual([1]);
  });

  it('shows the lines of a schema that does not compile', async () => {
    const c = await config('c3');
    c.form.sdl = 'type A';
    answer = () =>
      reply({ error: 'invalid schema', errors: [{ message: 'expected {', line: 1 }] }, 400);
    await c.save();
    const html = render(GraphqlConfigPanel, {
      props: { ctrl: c, canAdmin: true, onchanged: () => {} },
    }).body;
    expect(html).toContain('expected {');
    expect(html).toContain('Line 1');
  });

  it('keeps unsaved edits of a target, and notices a version installed meanwhile', async () => {
    const c = await config('c4');
    c.form.introspection = false;
    c.setTarget('c5', ME);
    await vi.waitFor(() => expect(c.loading).toBe(false));
    expect(c.form.introspection).toBe(true);
    answer = (s) =>
      s.url.pathname.endsWith('/versions')
        ? installed(s)
        : reply({ version: 2, created: '2026-01-01T00:00:00Z', config: { sdl: 'type B' } });
    c.setTarget('c4', ME);
    await vi.waitFor(() => expect(c.loading).toBe(false));
    expect(c.form.introspection).toBe(false);
    expect(c.form.sdl).toBe(WORLD_SDL);
    expect(c.conflict).toBe(true);
  });

  it('puts a draft in the form and gives the earlier text back', async () => {
    const c = await config('c6');
    answer = () => reply({ source: 'observed', sdl: 'type Drafted', skipped: ['p'] });
    c.drafting.support = '0.5';
    await c.draft('observed');
    expect(Object.fromEntries(sent.at(-1)!.url.searchParams)).toEqual({
      source: 'observed',
      format: 'json',
      graph: 'default',
      minInstances: '1',
      support: '0.5',
    });
    expect(c.form.sdl).toBe('type Drafted');
    expect(c.note?.details).toEqual(['p']);
    c.undoDraft();
    expect(c.form.sdl).toBe(WORLD_SDL);
  });

  it('offers a reader no action', async () => {
    const c = await config('c7');
    const html = render(GraphqlConfigPanel, {
      props: { ctrl: c, canAdmin: false, onchanged: () => {} },
    }).body;
    expect(html).toContain('needs admin access');
    expect(html).not.toContain('Save new version');
    expect(html).not.toContain('Draft from data');
    expect(html).toContain('Open version 1');
  });
});

describe('the components', () => {
  const shown = (over: Partial<Shown>): Shown => ({
    status: 200,
    body: {},
    data: null,
    errors: [],
    commit: null,
    receipt: null,
    plan: null,
    timing: null,
    ms: 3,
    operation: { kind: 'mutation', name: null, from: 0 },
    target: 'world@dev',
    ...over,
  });
  const result = (over: Partial<Shown>) =>
    render(GraphqlResult, { props: { answer: shown(over), onlocate: () => {} } }).body;

  it('says that a mutation committed although its reads failed', () => {
    const html = result({
      errors: [{ message: 'too many rows', code: 'BUDGET_EXCEEDED' }],
      receipt: { branch: 'dev', commit: { seq: 8, inserted: 2, deleted: 1 } },
    });
    expect(html).toContain('Commit 8 on dev: 2 added, 1 removed.');
    expect(html).toMatch(/do not run\s+the mutation again/);
    expect(html).toContain('?commit=8&amp;branch=dev');
  });

  it('leaves out counts the caller may not see, and says when nothing changed', () => {
    expect(result({ receipt: { commit: { seq: 8 } } })).toContain('Commit 8 on dev.');
    expect(result({})).toContain('The request changed nothing.');
    expect(result({ errors: [{ message: 'no' }] })).toContain('Nothing was committed.');
  });

  it('escapes the response', () => {
    expect(result({ body: { data: '<img src=x>' } })).not.toContain('<img src=x>');
  });

  it('offers to try the roots of a schema', () => {
    const sdl = apiSdl(WORLD_SDL, true);
    const html = render(GraphqlSchemaBrowser, {
      props: { sdl, schema: parseSchema(sdl), name: 'world', ontry: () => {} },
    }).body;
    expect(html).toContain('Try allPerson in the playground');
    expect(html).toContain('PersonCreateInput');
  });
});
