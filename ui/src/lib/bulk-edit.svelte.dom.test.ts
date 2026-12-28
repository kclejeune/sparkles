// Randomized action sequences over the ontology editor's Bulk edits tab, while the commit, the
// branch and the caller change and the server answers late (`auth-sim.ts`).
//
// Every annotation the server returns names its branch, commit and caller, so a plan shows
// what it was read from.

import { gen, property } from '@anomaly/tear/pbt';
import { propTest } from '@anomaly/tear/pbt/vitest';
import { mount, unmount } from 'svelte';
import { afterAll, beforeAll, beforeEach, expect, test, vi } from 'vitest';
import { auth } from './auth.svelte';
import {
  buttons,
  choose,
  reply,
  settle,
  signIn,
  simActions,
  simOptions,
  SimServer,
  simulate,
  type,
  type Request,
  type SimAction,
} from './auth-sim';
import BulkEdit from './components/BulkEdit.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/state', () => ({ page: { params: {}, url: new URL('http://localhost/ui/') } }));

const LABEL = 'http://www.w3.org/2000/01/rdf-schema#label';
let view = $state({ target: 'onto', commit: 4 });
/** What the plan on the screen has to have been read from. */
const source = () => `${view.target} ${view.commit} ${server.confirmed?.name}`;

class OntologyServer extends SimServer {
  edits: string[] = [];
  log: string[] = [];
  searches: string[] = [];

  constructor() {
    super(['onto']);
  }

  protected answer({ method, path, url }: Request): Response {
    const by = this.confirmed?.name;
    const [, , , , name, kind, what] = path.split('/');
    const branch = url.searchParams.get('branch');
    const target = branch ? `${name}@${branch}` : name;
    if (kind !== 'ontology' || what !== 'axioms') {
      this.searches.push(`${path}${url.search}`);
      return reply({ results: [{ iri: `urn:hit-${by}`, label: `hit-${by}`, kinds: ['class'] }] });
    }
    const at = url.searchParams.get('at');
    this.log.push(`${path} ${at}`);
    if (!by) this.faults.push(`${method} ${path} for nobody`);
    if (`${target} ${at}` !== `${view.target} commit:${view.commit}`)
      this.faults.push(`${method} ${path} at ${at} from ${source()}`);
    const value = { '@value': `old ${target} ${view.commit} ${by}` };
    const axiom = { type: 'AnnotationAssertion', property: LABEL, subject: 'urn:a', value };
    const axioms = [{ type: axiom.type, ofn: 'Annotation', axiom }];
    return reply({ commit: view.commit, axioms, total: 1, next: null });
  }
}

let server = new OntologyServer();
beforeAll(async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] });
  vi.stubGlobal('fetch', (path: string, init?: RequestInit) => server.fetch(path, init));
  const first = auth.ensure();
  await settle(server);
  server.answerRead();
  await first;
});
afterAll(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});
beforeEach(() => document.body.replaceChildren());

async function open() {
  server = new OntologyServer();
  view = { target: 'onto', commit: 4 };
  await signIn(server);
  const timers = vi.getTimerCount();
  const component = mount(BulkEdit, {
    target: document.body,
    props: {
      get target() {
        return view.target;
      },
      get commit() {
        return view.commit;
      },
      graph: null,
      readonly: false,
      prefixes: {},
      onedit: (op: unknown) => {
        server.edits.push(JSON.stringify(op));
        if (!JSON.stringify(op).includes(`old ${source()}`))
          server.faults.push(`${JSON.stringify(op)} from ${source()}`);
      },
    },
  });
  type(document.querySelector<HTMLInputElement>('input[required]'), 'old');
  await settle(server);
  let mounted = true;
  const close = async () => {
    if (mounted) await unmount(component);
    mounted = false;
  };
  return {
    close,
    async end() {
      await close();
      const { requests } = server;
      server.releaseAll();
      await settle(server);
      vi.advanceTimersByTime(60_000);
      await settle(server);
      document.body.replaceChildren();
      return { requests: server.requests - requests, timers: vi.getTimerCount() - timers };
    },
  };
}
const planned = () => document.querySelector('.plan .del')?.textContent;

type Action =
  | SimAction
  | { do: 'find' | 'preview' | 'commit' | 'branch' | 'replace' }
  | { do: 'list'; text: string };
const actions = gen.array(
  gen.frequency([
    ...simActions(['admin', 'write', 'write', 'read']),
    [8, gen.constant({ do: 'find' })],
    [6, gen.constant({ do: 'preview' })],
    [2, gen.constant({ do: 'commit' })],
    [2, gen.constant({ do: 'branch' })],
    [1, gen.constant({ do: 'replace' })],
    [1, gen.record({ do: gen.constant('list'), text: gen.constantFrom('urn:a', 'urn:b') })],
  ] as [number, ReturnType<typeof gen.constant<Action>>][]),
  { minLength: 1, maxLength: 40 },
);

async function step(action: Action) {
  switch (action.do) {
    case 'find':
      // the form starts over with its caller
      type(document.querySelector<HTMLInputElement>('input[required]'), 'old');
      await settle(server);
      buttons('Find')[0]?.click();
      break;
    case 'preview':
      buttons('Preview the edit')[0]?.click();
      break;
    case 'commit':
      view.commit++;
      break;
    case 'branch':
      view.target = view.target === 'onto' ? 'onto@dev' : 'onto';
      break;
    case 'replace':
      type(document.querySelectorAll<HTMLInputElement>('form input')[1], `new ${view.commit}`);
      break;
    case 'list':
      type(document.querySelector<HTMLTextAreaElement>('textarea') as never, `<${action.text}>`);
      await settle(server);
      buttons('Add pasted')[0]?.click();
      break;
    default:
      await simulate(server, action);
  }
  await settle(server);
}

propTest(
  'a bulk edit is planned and offered only from what the present caller read here',
  { ...simOptions, maxRuns: 80 },
  property(actions, gen.bool(0.7), async (sequence, honorsAbort, cx) => {
    const tab = await open();
    server.honorsAbort = honorsAbort;
    try {
      for (const action of sequence) {
        await step(action);
        expect(server.faults).toEqual([]);
        const plan = planned();
        if (plan) cx.collect('planned');
        if (plan && server.confirmed) expect(plan).toContain(`old ${source()}`);
        // nobody confirmed is offered the edit
        if (!server.confirmed) expect(buttons('Preview the edit')).toEqual([]);
      }
      if (server.edits.length) cx.collect('edited');
      const left = await tab.end();
      expect(left.requests, 'requests after the tab closed').toBe(0);
      expect(left.timers, 'timers after the tab closed').toBeLessThanOrEqual(0);
    } finally {
      await tab.end();
    }
  }).cover('edited', 1),
);

test('another caller is offered neither the plan nor the entities of the last one', async () => {
  const tab = await open();
  await step({ do: 'list', text: 'urn:a' });
  await step({ do: 'find' });
  expect(planned()).toContain('old onto 4 alice');
  void auth.recheck();
  await settle(server);
  expect(buttons('Preview the edit')).toEqual([]);
  server.answerRead();
  await settle(server);
  expect(document.querySelector('.chips')).not.toBeNull();
  server.caller = { name: 'bob', grant: 'write' };
  void auth.recheck();
  await settle(server);
  server.answerRead();
  await settle(server);
  expect(planned()).toBeUndefined();
  expect(document.querySelector('.chips')).toBeNull();
  const find = document.querySelector<HTMLInputElement>('input[required]');
  expect(find?.value).toBe('');
  type(find, 'old');
  await step({ do: 'find' });
  await step({ do: 'preview' });
  expect(server.edits.join()).toContain('old onto 4 bob');
  expect(server.faults).toEqual([]);
  await tab.end();
});

test('a read that fails late does not discard the one that replaced it', async () => {
  const reads = () => server.log.length;
  const tab = await open();
  server.honorsAbort = false;
  server.holding = true;
  await step({ do: 'find' });
  await step({ do: 'commit' });
  await step({ do: 'find' });
  expect(reads()).toBe(2);
  server.release(0);
  server.release(0, 500);
  server.holding = false;
  await settle(server);
  expect(planned()).toContain('old onto 5 alice');
  await step({ do: 'replace' });
  await step({ do: 'find' });
  expect(planned()).toContain('old onto 5 alice');
  expect(reads(), 'the axioms of a commit are read once').toBe(2);
  await tab.end();
});

test('the entity pickers start over with another caller', async () => {
  const picker = (id: string) => document.querySelector<HTMLInputElement>(`#${id}`)!;
  const enter = (id: string, text: string) => {
    picker(id).dispatchEvent(new Event('focus'));
    type(picker(id), text);
  };
  const become = async (name: 'alice' | 'bob') => {
    server.caller = { name, grant: 'write' };
    void auth.recheck();
    await settle(server);
    server.answerRead();
    await settle(server);
  };
  const tab = await open();
  server.honorsAbort = false;
  enter('bulk-add-entity', 'something');
  vi.advanceTimersByTime(300);
  await settle(server);
  expect(document.body.textContent).toContain('hit-alice');
  await become('alice');
  expect(picker('bulk-add-entity').value).toBe('something');
  // one search is answered late, and one waits for its delay
  server.holding = true;
  enter('bulk-add-entity', 'something else');
  vi.advanceTimersByTime(300);
  enter('bulk-subtree', 'secret class');
  await settle(server);
  expect(server.searches).toHaveLength(2);
  server.caller = { name: 'bob', grant: 'write' };
  void auth.recheck();
  await settle(server);
  server.answerRead();
  await settle(server);
  expect(picker('bulk-add-entity').value).toBe('');
  expect(picker('bulk-subtree').value).toBe('');
  server.releaseAll();
  vi.advanceTimersByTime(300);
  await settle(server);
  expect(document.body.textContent).not.toContain('hit-alice');
  expect(server.searches).toHaveLength(2);
  await tab.end();
});

test('another caller finds every form as it opens', async () => {
  const MODES = ['Find and replace', 'Set annotation', 'Remove annotation', 'Move classes'];
  const fields = () =>
    [...document.querySelectorAll<HTMLInputElement | HTMLSelectElement>('form input, form select')]
      // the parent picker is not part of the form's own state
      .filter((f) => f.id !== 'bulk-parent');
  const pressed = () => document.querySelector('[aria-pressed=true]')?.textContent?.trim();
  const go = async (mode: string) => {
    [...document.querySelectorAll<HTMLButtonElement>('button[aria-pressed]')]
      .find((b) => b.textContent?.trim() === mode)
      ?.click();
    await settle(server);
  };
  /** The state of every field of every form. */
  const forms = async () => {
    const all: Record<string, unknown[]> = {};
    for (const mode of MODES) {
      await go(mode);
      all[mode] = fields().map((f) =>
        f instanceof HTMLSelectElement
          ? f.selectedIndex
          : f.type === 'checkbox'
            ? f.checked
            : f.value,
      );
    }
    return all;
  };
  const tab = await open();
  type(document.querySelector<HTMLInputElement>('input[required]'), '');
  const fresh = await forms();
  expect(Object.values(fresh).every((f) => f.length > 0)).toBe(true);
  // a choice can show more fields, so the last pass fills those in as well
  for (const mode of [...MODES, ...MODES]) {
    await go(mode);
    for (const f of fields()) {
      if (f instanceof HTMLSelectElement) choose(f, f.options.length - 1);
      else if (f.type !== 'checkbox') type(f, 'urn:alice:property');
      else if (!f.checked && !f.disabled) f.click();
      await settle(server);
    }
  }
  const filled = await forms();
  for (const mode of MODES) expect(filled[mode]).not.toEqual(fresh[mode]);
  await go('Set annotation');
  server.caller = { name: 'bob', grant: 'write' };
  void auth.recheck();
  await settle(server);
  server.answerRead();
  await settle(server);
  expect(pressed()).toBe('Find and replace');
  expect(await forms()).toEqual(fresh);
  await tab.end();
});
