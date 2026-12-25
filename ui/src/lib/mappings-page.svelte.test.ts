import { describe, expect, it, vi } from 'vitest';
import { ApiError } from './api';
import { KINDS, type StoredMapping } from './mappings';
import { MappingsPageState, type MappingsDeps } from './mappings-page.svelte';

const mapping = (name: string, version = 1, text = `text of ${name}`) =>
  ({
    name,
    kind: 'rml',
    text,
    version: { version, created: '', digest: '' },
  }) as StoredMapping;

function setup(over: Partial<MappingsDeps> = {}) {
  const deps = {
    list: vi.fn(async () => ({ mappings: [mapping('a'), mapping('b')] })),
    get: vi.fn(async (_: string, name: string, o: { version?: number } = {}) =>
      mapping(name, o.version ?? 3, o.version ? `old ${o.version}` : undefined),
    ),
    versions: vi.fn(async () => []),
    put: vi.fn(async (_: string, d: { name: string; kind: string }) => ({
      ...mapping(d.name, 4),
      kind: d.kind,
      changed: true,
    })),
    remove: vi.fn(async () => {}),
    history: vi.fn(async () => ({ runs: [], scanned: 200, before: 5 })),
    ...over,
  };
  return { deps, s: new MappingsPageState(deps as never) };
}

describe('the Mappings page', () => {
  it('lists the mappings of the dataset, and only the last answer counts', async () => {
    const answers: ((v: unknown) => void)[] = [];
    const { s } = setup({ list: (() => new Promise((r) => answers.push(r))) as never });
    const one = s.setDataset('one');
    const two = s.setDataset('two');
    answers[1]({ mappings: [mapping('two')], warning: 'w' });
    answers[0]({ mappings: [mapping('one')] });
    await Promise.all([one, two]);
    expect(s.mappings.map((m) => m.name)).toEqual(['two']);
    expect(s.warning).toBe('w');
  });

  it('starts a new mapping from its kind, and checks the name', async () => {
    const { s, deps } = setup();
    await s.setDataset('org');
    s.startNew();
    expect(s.dirty).toBe(false);
    s.setKind('yarrrml');
    expect(s.draft?.text).toBe(KINDS.yarrrml.starter);
    s.edit({ text: 'mine' });
    s.setKind('csvw');
    expect(s.draft?.text).toBe('mine');
    expect(s.invalid).toMatch(/name/i);
    s.edit({ name: 'a' });
    expect(s.invalid).toMatch(/exists/);
    s.edit({ name: 'c' });
    expect(s.invalid).toBeNull();
    await s.save();
    expect(deps.put).toHaveBeenCalledWith('org', expect.objectContaining({ name: 'c' }), null);
    expect(s.open?.name).toBe('c');
    expect(s.dirty).toBe(false);
  });

  it('saves on the version it opened, and keeps the draft after a conflict', async () => {
    const put = vi.fn(async () => {
      throw new ApiError(412, 'changed');
    });
    const { s } = setup({ put: put as never });
    await s.setDataset('org');
    await s.show('a');
    expect(s.invalid).toMatch(/nothing to save/);
    s.edit({ text: 'mine' });
    expect(await s.save()).toBeNull();
    expect(put).toHaveBeenCalledWith('org', expect.anything(), 3);
    expect(s.conflict).toBe(true);
    expect(s.draft?.text).toBe('mine');
    s.revert();
    expect(s.dirty).toBe(false);
  });

  it('keeps what was typed while a save ran', async () => {
    const { s } = setup({
      put: (async (_: string, d: { name: string }) => {
        s.edit({ text: 'second' });
        return { ...mapping(d.name, 4), changed: true };
      }) as never,
    });
    await s.setDataset('org');
    await s.show('a');
    s.edit({ text: 'first' });
    await s.save();
    expect(s.open?.text).toBe('first');
    expect(s.draft?.text).toBe('second');
    expect(s.dirty).toBe(true);
  });

  it('puts an older version in the editor as a draft of the current one', async () => {
    const { s } = setup();
    await s.setDataset('org');
    await s.show('a');
    await s.restore(1);
    expect(s.draft).toMatchObject({ text: 'old 1', message: 'Restore version 1' });
    expect(s.open?.version.version).toBe(3);
    expect(s.dirty).toBe(true);
  });

  it('deletes the version on the screen', async () => {
    const { s, deps } = setup();
    await s.setDataset('org');
    await s.show('a');
    expect(await s.remove()).toBe(true);
    expect(deps.remove).toHaveBeenCalledWith('org', 'a', 3);
    expect(s.open).toBeNull();
    expect(deps.list).toHaveBeenCalledTimes(2);
  });

  it('scans the run history page by page and starts again for another branch', async () => {
    const { s, deps } = setup();
    await s.setDataset('org');
    await s.show('a');
    await s.loadHistory('org');
    await s.loadHistory('org', true);
    expect(deps.history).toHaveBeenLastCalledWith('org', 'a', 5);
    expect(s.history.scanned).toBe(400);
    await s.loadHistory('org@dev');
    expect(deps.history).toHaveBeenLastCalledWith('org@dev', 'a', undefined);
    expect(s.history.scanned).toBe(200);
  });
});
