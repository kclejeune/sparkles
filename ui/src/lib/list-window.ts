// Keep the DOM bounded even when a renderer's entire sample is searchable.
export function listWindow<T>(
  rows: readonly T[],
  query: string,
  requested: number,
  size: number,
  text: (row: T) => string,
) {
  const needle = query.trim().toLowerCase();
  const matches = needle ? rows.filter((row) => text(row).toLowerCase().includes(needle)) : rows;
  const last = Math.max(0, Math.ceil(matches.length / size) - 1);
  const page = Math.max(0, Math.min(last, requested));
  const start = page * size;
  return { rows: matches.slice(start, start + size), total: matches.length, start, page, last };
}
