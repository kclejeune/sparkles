import { mount, unmount } from 'svelte';
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import type { Dashboard, DashboardTarget } from '$lib/api';
import { auth } from '$lib/auth.svelte';
import Grid from './Grid.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));

// Svelte reads the choice of a menu as its `:checked` option, a selector that happy-dom knows
// only for inputs.
const find = HTMLSelectElement.prototype.querySelector;
HTMLSelectElement.prototype.querySelector = function (this: HTMLSelectElement, query: string) {
  return query === ':checked'
    ? ([...this.options].find((o) => o.selected) ?? null)
    : find.call(this, query);
} as typeof find;

const QUERY = 'SELECT ?team WHERE { ?team a <urn:Team> }';
let component: object | undefined;
beforeEach(() => {
  vi.stubGlobal('confirm', () => true);
  vi.spyOn(auth, 'confirmed').mockReturnValue(true);
  vi.stubGlobal('fetch', async (url: string, init?: RequestInit) => {
    if (url.includes('/view-explain'))
      return Response.json({
        canManage: true,
        kind: 'select',
        plan: { operator: 'scan', mode: 'incremental', vars: ['team'] },
      });
    if (init?.method === 'PUT')
      return Response.json({
        name: decodeURIComponent(url.split('/').at(-1)!.split('?')[0]),
        state: 'building',
        columns: [],
        definition: JSON.parse(String(init.body)),
      });
    return Response.json({ diagnostics: [] });
  });
});
afterEach(async () => {
  if (component) await unmount(component);
  component = undefined;
  document.body.replaceChildren();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const button = (text: string) =>
  [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === text);

/**
 * Open the panel of `target` in the editor and create the view `teams` from its query, on a
 * dashboard that is pinned to `at`.
 */
async function promote(
  target: DashboardTarget,
  { at, mode = 'table' }: { at?: string; mode?: 'table' | 'graph' } = {},
) {
  const doc = $state<Dashboard>({
    version: 1,
    id: 'ops',
    title: 'Operations',
    scope: 'dataset',
    defaultDataset: 'ds',
    parameters: [{ name: 'region', type: 'string' }],
    panels: [
      {
        id: 'p',
        title: 'Teams',
        kind: 'table',
        grid: { x: 0, y: 0, w: 12, h: 8 },
        targets: [target],
      },
    ],
  });
  component = mount(Grid, {
    target: document.body,
    props: {
      doc,
      edit: true,
      ds: 'ds',
      branch: 'main',
      bindings: { values: {}, parameters: {} },
      at,
      local: false,
    },
  });
  await vi.waitFor(() => expect(button('Edit')).toBeDefined());
  button('Edit')!.click();
  await vi.waitFor(() => expect(button('Promote to incremental view')).toBeDefined());
  button('Promote to incremental view')!.click();
  await vi.waitFor(() => expect(button('Create view')).toBeDefined());
  const name = [...document.querySelectorAll('label')]
    .find((l) => l.textContent?.trim() === 'View name')!
    .querySelector('input')!;
  name.value = 'teams';
  name.dispatchEvent(new Event('input', { bubbles: true }));
  const select = [...document.querySelectorAll('label')]
    .find((l) => l.textContent?.trim().startsWith('Mode'))!
    .querySelector('select')!;
  select.value = mode;
  select.dispatchEvent(new Event('change', { bubbles: true }));
  await vi.waitFor(() =>
    expect(document.body.textContent?.includes('Output graph')).toBe(mode === 'graph'),
  );
  await vi.waitFor(() => expect(button('Create view')!.disabled).toBe(false), 3000);
  button('Create view')!.click();
  await vi.waitFor(() => expect(button('Use view in panel')).toBeDefined());
  return () => $state.snapshot(doc.panels[0].targets[0]);
}

test('a pinned panel keeps its query until the author asks for the view, and then its pin', async () => {
  const pinned: DashboardTarget = { kind: 'sparql', refId: 'A', query: QUERY, at: 'commit:7' };
  const current = await promote({ ...pinned });
  expect(current()).toEqual(pinned);
  expect(document.body.textContent).toContain('The panel still reads its original query.');
  button('Use view in panel')!.click();
  expect(current()).toEqual({ kind: 'view', refId: 'A', name: 'teams', at: 'commit:7' });
});

test.each(['?region', '$__from'])(
  'a panel filtered by %s keeps its query and cannot read the view',
  async (variable) => {
    const query = QUERY.replace('}', `. FILTER(?team != ${variable}) }`);
    const filtered: DashboardTarget = { kind: 'sparql', refId: 'A', query };
    const current = await promote({ ...filtered });
    const rebind = button('Use view in panel')!;
    expect(rebind.disabled).toBe(true);
    expect(document.querySelector('[role=note]')?.textContent).toContain(
      variable.replace('$', '?'),
    );
    rebind.click();
    expect(current()).toEqual(filtered);
  },
);

const CONSTRUCT = 'CONSTRUCT { ?team a <urn:Team> } WHERE { ?team <urn:lead> ?lead }';
test.each([
  ['its own pin', { at: 'commit:7' }, undefined, 'commit:7'],
  ["the dashboard's pin", {}, 'commit:3', 'commit:3'],
])('a CONSTRUCT panel with %s cannot read the new graph view', async (_, own, at, pin) => {
  const target: DashboardTarget = { kind: 'sparql', refId: 'A', query: CONSTRUCT, ...own };
  const current = await promote({ ...target }, { at, mode: 'graph' });
  const rebind = button('Use view in panel')!;
  expect(rebind.disabled).toBe(true);
  expect(document.querySelector('[role=note]')?.textContent).toContain('pinned to ' + pin);
  rebind.click();
  expect(current()).toEqual(target);
});

test('a CONSTRUCT panel without a pin can read the new graph view', async () => {
  const current = await promote(
    { kind: 'sparql', refId: 'A', query: CONSTRUCT },
    { mode: 'graph' },
  );
  button('Use view in panel')!.click();
  expect(current()).toEqual({ kind: 'view', refId: 'A', name: 'teams' });
});
