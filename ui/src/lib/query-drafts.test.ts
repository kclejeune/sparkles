import { afterEach, it, expect, vi } from 'vitest';
import { readDrafts, draftKey, closeDraft } from './query-drafts';
import { save } from './storage';

afterEach(() => vi.unstubAllGlobals());

it('migrates once, isolates branch and dataset, and restores an edited closed tab', () => {
  const store = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (k: string) => store.get(k),
    setItem: (k: string, v: string) => store.set(k, v),
    removeItem: (k: string) => store.delete(k),
  });
  const tab = { id: 't', title: 'mine', query: 'SELECT * { ?s ?p ?o }' };
  save('sparkles.queryTabs', { tabs: [tab], active: 't' });
  const key = draftKey('d', '');
  expect(readDrafts(key, true).tabs).toEqual([tab]);
  expect(readDrafts(draftKey('other', ''), true).tabs).toEqual([]);
  expect(readDrafts(draftKey('d', 'dev'), true).tabs).toEqual([]);
  const closed = closeDraft([], tab);
  save(key, { tabs: [], closed });
  expect(readDrafts(key).closed).toEqual([tab]);
  expect(closeDraft(closed, { ...tab, query: 'ASK {}' })).toEqual([{ ...tab, query: 'ASK {}' }]);
  expect(closeDraft(closed, { ...tab, query: '  ' })).toEqual(closed);
});

it('bounds closed history and tolerates unavailable storage', () => {
  const tabs = Array.from({ length: 20 }, (_, i) => ({
    id: String(i),
    query: 'ASK {}',
    title: 'q',
  }));
  expect(closeDraft(tabs, tabs[17])).toHaveLength(10);
  vi.stubGlobal('localStorage', {
    getItem() {
      throw new Error('unavailable');
    },
  });
  expect(readDrafts('key', true)).toEqual({ tabs: [], closed: [], active: '' });
});
