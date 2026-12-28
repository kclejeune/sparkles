import { load, save, saveRaw } from './storage';
import type { TabQuestion } from './ask';

export type QTab = { id: string; title: string; query: string; stored?: string; ask?: TabQuestion };
export type Drafts = { tabs: QTab[]; active: string; closed: QTab[] };
export const draftKey = (dataset: string | null, branch: string, caller = 'local') =>
  caller === 'local'
    ? 'sparkles.queryTabs.v1.' + JSON.stringify([dataset, branch])
    : 'sparkles.queryTabs.v2.' + JSON.stringify([caller, dataset, branch]);

function validTabs(value: unknown): QTab[] {
  if (!Array.isArray(value)) return [];
  const ids = new Set<string>();
  return value.filter((t) => {
    if (
      !t ||
      typeof t.id !== 'string' ||
      !t.id ||
      ids.has(t.id) ||
      typeof t.title !== 'string' ||
      typeof t.query !== 'string'
    )
      return false;
    ids.add(t.id);
    return true;
  });
}

// Bind the old unscoped tabs once, and only to the dataset they were left on.
export function readDrafts(key: string, legacy = false): Drafts {
  const old = 'sparkles.queryTabs';
  const saved = load<Partial<Drafts> | null>(key, null);
  const source = saved ?? (legacy ? load<Partial<Drafts> | null>(old, null) : null);
  const tabs = validTabs(source?.tabs);
  const active = tabs.find((t) => t.id === source?.active)?.id ?? tabs[0]?.id ?? '';
  const result = { tabs, active, closed: validTabs(source?.closed).slice(0, 10) };
  if (legacy && !saved && tabs.length) {
    save(key, result);
    if (load(key, null)) saveRaw(old, null);
  }
  return result;
}

export function closeDraft(closed: QTab[], tab: QTab) {
  return tab.query.trim() ? [tab, ...closed.filter((t) => t.id !== tab.id)].slice(0, 10) : closed;
}
