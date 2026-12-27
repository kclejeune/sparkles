import { flushSync, mount, tick, unmount } from 'svelte';
import { afterEach, expect, it, vi } from 'vitest';
import { auth } from './auth.svelte';
import CloneDialog from './components/CloneDialog.svelte';
import DatasetDialogs from './components/DatasetDialogs.svelte';
import DemoDatasetDialog from './components/DemoDatasetDialog.svelte';
import RestoreDialog from './components/RestoreDialog.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$lib/dataset-create.svelte', () => ({
  useDatasetCreateRecovery: () => {
    const recovery = new Map();
    return () => recovery;
  },
}));
vi.mock('$lib/api', async (original) => ({
  ...(await original<typeof import('./api')>()),
  cachedServerInfo: async () => ({ readOnly: false }),
}));

const target = document.body;
const time = '2026-01-01T00:00:00Z';
const dialogs = {
  create: () => mount(DatasetDialogs, { target, props: { createOpen: true } }),
  clone: () =>
    mount(CloneDialog, { target, props: { open: true, source: 'wiki', hasInferences: false } }),
  restore: () =>
    mount(RestoreDialog, {
      target,
      props: {
        backup: {
          name: 'snapshot',
          repository: 'local',
          dataset: { name: 'wiki', id: '1' },
          commit: { seq: 1, timestamp: time, quads: 1, ref: 'main' },
          created: time,
          completed: time,
          millis: 1,
          logicalBytes: 1,
          addedBytes: 1,
          policy: null,
          run: null,
          note: null,
        },
      },
    }),
  demo: () => mount(DemoDatasetDialog, { target, props: { open: true } }),
};

afterEach(() => {
  auth.who = null;
});

it.each(Object.entries(dialogs))(
  '%s follows catalog valid_name and check_new_name',
  async (_, open) => {
    auth.who = {
      authEnabled: true,
      principal: { kind: 'user', name: 'alice' },
      method: 'session',
      server: ['server-admin'],
      datasets: {},
      canMintTokens: false,
      logout: true,
    };
    const component = open();
    try {
      flushSync();
      await tick();
      const input = target.querySelector<HTMLInputElement>('dialog[open] input.input')!;
      const submit = target.querySelector<HTMLButtonElement>('dialog[open] button.primary')!;
      const valid = ['a', 'UI', 'Storage', 'storage.1', '-a', '_', '0._-Z', 'a'.repeat(64)];
      const invalid = ['storage', 'ui', '$', '', '.', '.hidden', 'a/b', 'a b', 'é', 'a'.repeat(65)];
      for (const name of [...valid, ...invalid]) {
        input.value = name;
        input.dispatchEvent(new Event('input', { bubbles: true }));
        flushSync();
        expect(submit.disabled, name).toBe(invalid.includes(name));
      }
    } finally {
      await unmount(component);
    }
  },
);
