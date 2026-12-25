import { expect, it } from 'vitest';
import { render } from 'svelte/server';
import LoadFiles from './components/LoadFiles.svelte';
import type { LoadFile } from './upload';

const shown: LoadFile[] = [
  { name: 'same.nt', state: 'done', percent: 100, detail: 'Done · 1.2M quads' },
  { name: 'same.nt', state: 'parsing', percent: 42, detail: '42% · ~9s remaining' },
  { name: 'stream.nt', state: 'parsing', percent: null, detail: '2.0 KiB' },
  { name: 'later.nt', state: 'pending', percent: 0, detail: 'Waiting' },
  { name: '<b>.nt', state: 'failed', percent: null, detail: 'Failed' },
];
const show = (count: number, done: number) =>
  render(LoadFiles, { props: { files: { shown, count, done } } }).body;

it('shows a bar for each file that is parsed or being parsed', () => {
  const body = show(5, 1);
  expect(body).toContain('1 of 5 files parsed');
  expect(body.match(/<li/g)).toHaveLength(5);
  expect(body.match(/role="progressbar"/g)).toHaveLength(3);
  expect(body.match(/aria-valuenow/g)).toHaveLength(2);
  expect(body).toContain('aria-valuenow="42"');
  expect(body).toContain('width: 42%');
  expect(body).toContain('42% · ~9s remaining');
  expect(body).toContain('Waiting');
  expect(body).toContain('Failed');
  expect(body).toContain('&lt;b>.nt');
  expect(body).not.toContain('not shown');
});

it('says how many files the server left out', () => {
  expect(show(120, 90)).toContain('90 of 120 files parsed');
  expect(show(120, 90)).toContain('115 more files not shown');
});
