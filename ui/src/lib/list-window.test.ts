import { expect, it } from 'vitest';
import { listWindow } from './list-window';
it('searches beyond the current page and clamps after a sample shrinks', () => {
  const rows = Array.from({ length: 603 }, (_, i) => ({ id: 'urn:Point' + i }));
  const read = (q: string, p: number) => listWindow(rows, q, p, 200, (r) => r.id);
  expect(read('', 3).rows).toEqual(rows.slice(600));
  expect(read(' POINT602 ', 3)).toMatchObject({ rows: [rows[602]], page: 0, total: 1 });
  expect(read('missing', 2)).toMatchObject({ rows: [], page: 0, last: 0 });
});
