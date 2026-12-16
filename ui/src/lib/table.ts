// Result-table sorting (kept out of ResultTable.svelte so it can be unit-tested).
import type { Term } from './api';
import { displayTerm, toSparql, type PrefixMap } from './rdf';

export type SortSpec = { col: number; dir: 1 | -1 };

const NUMERIC =
  /#(integer|decimal|double|float|long|int|short|byte|nonNegativeInteger|positiveInteger|unsignedInt|unsignedLong)$/;

/** Sort key of a cell: numbers for numeric literals, display text otherwise, null if unbound. */
export function sortKey(
  t: Term | null,
  prefixes: PrefixMap,
  entity?: (iri: string) => string,
): number | string | null {
  if (!t) return null;
  if (t.type === 'literal' && t.datatype && NUMERIC.test(t.datatype)) {
    const n = Number(t.value);
    if (!Number.isNaN(n)) return n;
  }
  return t.type === 'uri'
    ? displayTerm(t, prefixes, entity)
    : t.type === 'triple'
      ? toSparql(t)
      : t.value;
}

/** Row indices in display order. Unbound cells sort last in both directions; ties keep row order. */
export function sortedOrder(
  rows: (Term | null)[][],
  sort: SortSpec | null,
  prefixes: PrefixMap,
  entity?: (iri: string, row: number) => string,
): number[] {
  const idx = Array.from({ length: rows.length }, (_, i) => i);
  if (!sort) return idx;
  const { col, dir } = sort;
  const keys = rows.map((r, i) =>
    sortKey(r[col] ?? null, prefixes, entity && ((iri) => entity(iri, i))),
  );
  const coll = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });
  idx.sort((a, b) => {
    const ka = keys[a];
    const kb = keys[b];
    if (ka === kb) return a - b;
    if (ka == null) return 1;
    if (kb == null) return -1;
    if (typeof ka === 'number' && typeof kb === 'number') return (ka - kb) * dir;
    // Mixing numeric comparison with text collation can create cycles for negative values.
    if (typeof ka === 'number') return -dir;
    if (typeof kb === 'number') return dir;
    return coll.compare(ka, kb) * dir || a - b;
  });
  return idx;
}

export function moveCell(
  row: number,
  col: number,
  rows: number,
  cols: number,
  key: string,
  page: number,
  ctrl: boolean,
) {
  if (!rows || !cols) return null;
  switch (key) {
    case 'ArrowUp':
      row--;
      break;
    case 'ArrowDown':
      row++;
      break;
    case 'ArrowLeft':
      col--;
      break;
    case 'ArrowRight':
      col++;
      break;
    case 'PageUp':
      row -= page;
      break;
    case 'PageDown':
      row += page;
      break;
    case 'Home':
      col = 0;
      if (ctrl) row = 0;
      break;
    case 'End':
      col = cols - 1;
      if (ctrl) row = rows - 1;
      break;
    default:
      return null;
  }
  return { row: Math.max(0, Math.min(rows - 1, row)), col: Math.max(0, Math.min(cols - 1, col)) };
}
