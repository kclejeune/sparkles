import { expect, it } from 'vitest';
import type { Branch, DatasetQuota } from './api';
import { branchesBySize, capped, indexText, inMemory, quotaUse, sizeText } from './dataset-storage';

const quota = (over: Partial<DatasetQuota> = {}): DatasetQuota => ({
  maxBytes: 1000,
  source: 'dataset',
  defaultMaxBytes: null,
  usedBytes: 250,
  ...over,
});
const branch = (name: string, over: Partial<Branch> = {}) =>
  ({
    name,
    upstream: name === 'main' ? null : 'main',
    storage: { linked: false, ownBytes: 0, heldBytes: 0 },
    ...over,
  }) as Branch;

it('keeps an absent size apart from zero', () => {
  expect(sizeText(undefined)).toBe('Not reported');
  expect(sizeText(null)).toBe('Not reported');
  expect(sizeText(0)).toBe('0 B');
});

it('measures the use of a quota', () => {
  expect(quotaUse({ quota: quota() })).toMatchObject({ share: 25, full: false });
  expect(quotaUse({ quota: quota({ usedBytes: 1000 }) })).toMatchObject({ share: 100, full: true });
  expect(quotaUse({ quota: quota({ maxBytes: null }) })).toMatchObject({
    limit: 'No quota',
    share: null,
    full: false,
  });
  expect(quotaUse({ quota: null })).toBeNull();
  expect(quotaUse({})).toBeNull();
});

it('knows an in-memory dataset from one that the server says nothing about', () => {
  expect(inMemory('mem', null)).toBe(true);
  expect(inMemory('persistent', { quota: null })).toBe(false);
  expect(inMemory(undefined, { quota: null })).toBe(true);
  expect(inMemory(undefined, { quota: quota() })).toBe(false);
  expect(inMemory(undefined, {})).toBeNull();
  expect(inMemory(undefined, null)).toBeNull();
});

it('cuts a long list with a count', () => {
  expect(capped([1, 2, 3], false, 2)).toEqual({ rows: [1, 2], hidden: 1 });
  expect(capped([1, 2, 3], true, 2)).toEqual({ rows: [1, 2, 3], hidden: 0 });
  expect(capped([1, 2], false, 2)).toEqual({ rows: [1, 2], hidden: 0 });
});

it('orders main first, then by own bytes, with broken branches last', () => {
  const sized = (name: string, ownBytes: number, broken = false) =>
    branch(name, { broken, storage: { linked: true, ownBytes, heldBytes: 0 } });
  const list = [sized('a', 5), sized('bad', 99, true), sized('b', 50), sized('main', 1)];
  expect(branchesBySize(list).map((b) => b.name)).toEqual(['main', 'b', 'a', 'bad']);
});

it('says where a branch reads its index from', () => {
  expect(indexText(branch('dev'))).toBe('Its own files');
  expect(indexText(branch('dev', { storage: { linked: true, ownBytes: 0, heldBytes: 0 } }))).toBe(
    'Shares files of main',
  );
  expect(indexText(branch('dev', { broken: true }))).toBe('Unreadable');
  expect(indexText({ upstream: 'main' } as Branch)).toBe('Not reported');
});
