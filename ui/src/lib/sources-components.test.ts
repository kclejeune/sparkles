// What each tier sees of the Sources pages. The server renders the markup, so the controls
// can be compared without a browser.
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import Layout from '../routes/sources/+layout.svelte';
import Index from '../routes/sources/+page.svelte';
import MirrorDialog from './components/sources/MirrorDialog.svelte';
import SourceDetail from './components/sources/SourceDetail.svelte';
import SourceTaskCard from './components/sources/SourceTaskCard.svelte';
import VersionDetail from './components/sources/VersionDetail.svelte';
import { sourceCatalog } from './source-catalog.svelte';
import { navItems } from './shell';
import { removeVersion, retireVersion } from './sources-api';
import { list, readOnly, resource, sourceTask } from './sources-fixture';
import { routes, versionOfSegment } from './routes';

vi.mock('$app/state', () => ({
  page: { url: new URL('http://localhost/ui/sources'), params: {} },
}));
vi.mock('$app/navigation', () => ({ goto: vi.fn() }));

let answer: { status: number; body: unknown };
beforeEach(() => {
  sourceCatalog.reset();
  vi.stubGlobal('fetch', async () => new Response(JSON.stringify(answer.body), answer));
});
const see = async (status: number, body: unknown) => {
  answer = { status, body };
  await sourceCatalog.refresh();
};

const go = resource('obo-go');
/** The labels of the buttons in `html`. */
const buttons = (html: string) =>
  [...html.matchAll(/<button[^>]*>([\s\S]*?)<\/button>/g)].map((m) =>
    m[1]
      .replace(/<[^>]*>/g, '')
      .replace(/\s+/g, ' ')
      .trim(),
  );
const CHANGES =
  /Edit|Delete|Load|Add version|Fetch|Retire|Remove|Check now|mirror|Promote|Register|Accept|Withdraw|Reload/i;

describe('the pages of a hidden catalog', () => {
  it('render the not-found view and name no source', async () => {
    await see(404, { error: 'no such resource', code: 'no-such-resource' });
    const html = render(Layout, { props: { children: (() => 'SECRET') as never } }).body;
    expect(html).toContain('Page not found');
    expect(html).not.toMatch(/SECRET|source|catalog/i);
  });

  it('have no entry in the navigation', () => {
    const hrefs = (sources: boolean) => navItems({ sources }).map((i) => i.href);
    expect(hrefs(false)).not.toContain('/sources');
    expect(hrefs(true)).toContain('/sources');
    expect(navItems().map((i) => i.href)).not.toContain('/sources');
  });
});

describe('a reader', () => {
  beforeEach(() => see(200, list([readOnly(go)], [])));

  it('sees the list without a control that changes it', () => {
    const html = render(Index).body;
    expect(html).toContain('Title of obo-go');
    expect(html).toContain('read-only');
    expect(buttons(html).filter((b) => CHANGES.test(b))).toEqual([]);
  });

  it('sees every section of a record and no mutating control', () => {
    const r = readOnly(go);
    const html = render(SourceDetail, { props: { resource: r } }).body;
    for (const title of ['Record', 'Versions', 'Upstream', 'Usage and storage', 'Mirrors'])
      expect(html).toContain(`>${title}</h2>`);
    expect(buttons(html).filter((b) => CHANGES.test(b))).toEqual([]);
    const version = render(VersionDetail, { props: { resource: r, version: r.versions[0] } }).body;
    expect(version).toContain('https://example.org/obo-go-1.nt');
    expect(buttons(version).filter((b) => CHANGES.test(b))).toEqual([]);
  });

  it('sees the progress of a task without a control', () => {
    const html = render(SourceTaskCard, { props: { task: sourceTask() } }).body;
    expect(html).toContain('1.0 KiB of 4.0 KiB received');
    expect(buttons(html)).toEqual([]);
  });
});

describe('a writer', () => {
  beforeEach(() => see(200, list([go], ['obo-*'])));

  it('gets the controls that the record lists', () => {
    const html = render(SourceDetail, { props: { resource: go } }).body;
    const shown = buttons(html);
    for (const label of ['Edit', 'Delete', 'Add version', 'Check now', 'Create mirror'])
      expect(shown).toContain(label);
    expect(shown.filter((b) => b === 'Retire version')).toHaveLength(2);
    // the terms are a server administrator's to accept
    expect(shown.join()).not.toMatch(/Accept terms/);
    expect(buttons(render(Index).body)).toContain('Register source');
  });

  it('gets no load, fetch or promotion of a retired version', () => {
    const version = { ...go.versions[0], retired: { at: go.created.at, by: 'user:ana' } };
    const r = { ...go, versions: [version] };
    const shown = buttons(render(VersionDetail, { props: { resource: r, version } }).body);
    expect(shown.filter((b) => CHANGES.test(b))).toEqual(['Remove version…']);
  });

  it('may cancel a running transfer, which shows its bytes and resumed offset', () => {
    const task = sourceTask({ progress: { resumedFrom: 512 } });
    const html = render(SourceTaskCard, { props: { task, cancellable: true } }).body;
    expect(buttons(html)).toEqual(['Cancel']);
    expect(html).toContain('aria-valuenow="25"');
    expect(html).toContain('Resumed at 512 B');
    const done = sourceTask({ state: 'cancelled', cancellable: false });
    const again = render(SourceTaskCard, {
      props: { task: done, retry: async () => done },
    }).body;
    expect(buttons(again)).toEqual(['Retry']);
    expect(again).toContain('without a commit');
  });
});

it('escapes the ids and versions of an address', () => {
  expect(routes.sourceVersion('obo-go', '1.0+a')).toMatch(/\/sources\/obo-go\/versions\/1\.0%2Ba$/);
  // a browser would resolve these, escaped or not
  for (const v of ['.', '..']) {
    const { pathname } = new URL(routes.sourceVersion('obo-go', v), 'http://localhost');
    const segment = pathname.split('/versions/')[1];
    expect(versionOfSegment(decodeURIComponent(segment))).toBe(v);
  }
  expect(routes.sources({ view: null })).toMatch(/\/sources$/);
});

it('sends no request about a version that a path cannot name', async () => {
  const fetched = vi.fn();
  vi.stubGlobal('fetch', fetched);
  expect(() => removeVersion('obo-go', '..')).toThrow('cannot name');
  expect(() => retireVersion('obo-go', '.')).toThrow('cannot name');
  expect(fetched).not.toHaveBeenCalled();
  const version = { ...go.versions[0], version: '..' };
  const r = { ...go, versions: [version] };
  await see(200, list([r]));
  const shown = buttons(render(VersionDetail, { props: { resource: r, version } }).body);
  expect(shown.filter((b) => CHANGES.test(b))).toEqual(['Load…']);
});

it('offers a mirror only for the versions that a path can name', async () => {
  const [one, two] = go.versions;
  const dots = {
    ...go,
    versions: [
      { ...one, version: '.' },
      { ...two, version: '..' },
    ],
  };
  await see(200, list([dots]));
  const shown = buttons(render(SourceDetail, { props: { resource: dots } }).body);
  expect(shown).toContain('Add version');
  expect(shown.join()).not.toMatch(/mirror|Promote/i);

  const mixed = { ...go, versions: [one, ...dots.versions] };
  await see(200, list([mixed]));
  expect(buttons(render(SourceDetail, { props: { resource: mixed } }).body)).toContain(
    'Create mirror',
  );
  const html = render(MirrorDialog, { props: { resource: mixed, onclose: () => {} } }).body;
  const options = [...html.matchAll(/<option value="([^"]*)"/g)].map((m) => m[1]);
  expect(options).toContain('1');
  expect(options).not.toContain('.');
  expect(options).not.toContain('..');
});

it('offers a bundle only with a grant on every import', async () => {
  const skos = resource('skos', { kind: 'vocabulary' });
  const root = resource('vocab', { kind: 'vocabulary' });
  root.versions[0].imports = [{ resource: 'skos', version: '1' }];
  const shown = () =>
    buttons(render(VersionDetail, { props: { resource: root, version: root.versions[0] } }).body);
  await see(200, list([root, skos]));
  expect(shown()).toContain('Install bundle…');
  await see(200, list([root, readOnly(skos)]));
  expect(shown()).not.toContain('Install bundle…');
  expect(shown()).toContain('Load…');
});
