import type {
  Dashboard,
  DashboardTarget,
  DashboardPanel,
  DashboardTime,
  DashboardBindings,
  Term,
  SparklesResult,
  ViewStatus,
} from '../api';
export const initialTime = { from: 'now-1h', to: 'now', timezone: 'utc' };
export function instant(text: string, now: number, local = false) {
  if (text === 'now') return now;
  if (text === 'now/d') {
    const d = new Date(now);
    return local ? d.setHours(0, 0, 0, 0) : d.setUTCHours(0, 0, 0, 0);
  }
  const match = /^now-(\d+)([smhdw])$/.exec(text);
  if (!match) return Date.parse(text);
  const units: Record<string, number> = { s: 1, m: 60, h: 3600, d: 86400, w: 604800 };
  return now - Number(match[1]) * 1000 * units[match[2]];
}
export function bindings(
  time: DashboardTime,
  params: Dashboard['parameters'],
  inputs: Record<string, string>,
  now = Date.now(),
): DashboardBindings {
  const from = instant(time.from, now, time.timezone === 'local'),
    to = instant(time.to, now, time.timezone === 'local');
  if (!(from < to)) throw Error('Choose a start before the end of the time window.');
  const values: Record<string, unknown> = {
    __from: new Date(from).toISOString(),
    __to: new Date(to).toISOString(),
    __intervalMs: Math.ceil((to - from) / 600),
  };
  const parameters: Record<string, unknown> = {
    __from: { type: 'dateTime' },
    __to: { type: 'dateTime' },
    __intervalMs: { type: 'integer' },
  };
  for (const p of params ?? []) {
    const value = Object.hasOwn(inputs, p.name) ? inputs[p.name] : p.default;
    if (value == null || value === '') continue;
    parameters[p.name] = {
      type: ['dataset', 'branch', 'tag'].includes(p.type) ? 'string' : p.type,
      datatype: p.datatype,
      list: p.multi ?? false,
      enum: p.options,
    };
    values[p.name] = p.multi
      ? String(value)
          .split(',')
          .map((s) => s.trim())
      : value;
  }
  return { parameters, values };
}
/**
 * The state that `target` reads, from its own pin or else the dashboard's, with `?__commit`
 * bound to that same state.
 */
export function pinned(
  target: DashboardTarget,
  at: string | undefined,
  { parameters, values }: DashboardBindings,
): { at?: string; bindings: DashboardBindings } {
  const pin = target.at || at || undefined;
  if (!pin) return { bindings: { parameters, values } };
  return {
    at: pin,
    bindings: {
      parameters: { ...parameters, __commit: { type: 'string' } },
      values: { ...values, __commit: pin },
    },
  };
}
const builtIn = ['__from', '__to', '__intervalMs', '__commit'];
const covers = (glob: string, branch: string) =>
  new RegExp(
    '^' +
      glob
        .split('*')
        .map((s) => s.replace(/[\\^$.+?()[\]{}|]/g, '\\$&'))
        .join('.*') +
      '$',
  ).test(branch);
/**
 * The target that reads `view` in place of the SPARQL `target` it was created from, with the
 * same branch, dataset and pin. Answers the reason instead when the view's rows would differ
 * from the target's. `parameters` names the parameters of the dashboard, and `at` is its pin,
 * which a target without its own pin reads.
 */
export function viewTarget(
  target: DashboardTarget,
  view: Pick<ViewStatus, 'name' | 'definition'>,
  branch: string,
  parameters: string[] = [],
  at?: string,
): { target: DashboardTarget; reason?: undefined } | { target?: undefined; reason: string } {
  const query = target.query ?? '';
  // A name in a comment or a string counts too, which at worst keeps the original query.
  const names = new Set(Array.from(query.matchAll(/[?$]([\p{L}\p{N}_]+)/gu), (m) => m[1]));
  const used = [...builtIn, ...parameters].filter((name) => names.has(name));
  if (used.length)
    return {
      reason:
        'The view has no dashboard parameters, so the panel would no longer filter by ' +
        used.map((name) => '?' + name).join(', ') +
        '.',
    };
  if (view.definition.query?.trim() !== query.trim())
    return { reason: 'The view was created from a different query than the panel has.' };
  if (!(view.definition.branches ?? ['main']).some((glob) => covers(glob, branch)))
    return { reason: 'The view is not maintained on the branch ' + branch + '.' };
  // A graph view is read from its output graph, which a commit after its creation fills.
  const pin = target.at || at;
  if (pin && view.definition.mode === 'graph')
    return {
      reason:
        'The panel is pinned to ' +
        pin +
        ', and the output graph of the view is only filled by a later commit, so the panel ' +
        'would be empty.',
    };
  const { query: _, ...rest } = target;
  return { target: { ...rest, kind: 'view', name: view.name } };
}
export function panelFor(
  target: DashboardTarget,
  kind: DashboardPanel['kind'] = 'table',
): DashboardPanel {
  return {
    id:
      'p-' +
      Array.from(crypto.getRandomValues(new Uint32Array(4)), (n) => n.toString(36)).join('-'),
    title: target.name || 'New panel',
    kind,
    targets: [target],
    grid: { x: 0, y: 0, w: 12, h: 8 },
    options: {},
  };
}
export type Frame = { cols: string[]; rows: (Term | null)[][] };
export const text = (t: Term | null | undefined) =>
  !t ? '' : t.type === 'triple' ? JSON.stringify(t.value) : t.value;
const literal = (value: unknown): Term => ({ type: 'literal', value: String(value) });
export function frame(r: Pick<SparklesResult, 'vars' | 'rows' | 'boolean' | 'triples'>): Frame {
  if (r.boolean != null) return { cols: ['answer'], rows: [[literal(r.boolean)]] };
  if (r.triples) return { cols: ['s', 'p', 'o'], rows: r.triples };
  return { cols: r.vars ?? [], rows: r.rows ?? [] };
}
export function infer(f: Frame | undefined): DashboardPanel['kind'] {
  if (!f?.rows.length) return 'table';
  const numeric = f.rows[0].some(
    (t) => t?.type === 'literal' && text(t) !== '' && Number.isFinite(Number(text(t))),
  );
  if (numeric && f.cols.length === 1 && f.rows.length === 1) return 'stat';
  if (numeric && f.rows[0].some((t) => t?.type === 'literal' && t.datatype?.endsWith('#dateTime')))
    return 'timeseries';
  return 'table';
}
export function transform(f: Frame, steps: DashboardPanel['transforms']): Frame {
  let { cols, rows } = f;
  for (const step of steps ?? []) {
    const i = cols.indexOf(step.field ?? '');
    if (step.kind === 'limit') rows = rows.slice(0, step.count);
    if (step.kind === 'sortBy' && i >= 0)
      rows = [...rows].sort(
        (a, b) =>
          text(a[i]).localeCompare(text(b[i]), undefined, { numeric: true }) *
          (step.descending ? -1 : 1),
      );
    if (step.kind === 'filterFields') {
      const indices = (step.fields ?? []).map((c) => cols.indexOf(c)).filter((n) => n >= 0);
      cols = indices.map((n) => cols[n]);
      rows = rows.map((r) => indices.map((n) => r[n]));
    }
    if (step.kind === 'calculateField') {
      const l = cols.indexOf(step.left ?? ''),
        r = cols.indexOf(step.right ?? '');
      cols = [...cols, step.alias ?? 'result'];
      rows = rows.map((row) => {
        const a = Number(text(row[l])),
          b = Number(text(row[r]));
        const n =
          step.operator === '+'
            ? a + b
            : step.operator === '-'
              ? a - b
              : step.operator === '*'
                ? a * b
                : a / b;
        return [...row, Number.isFinite(n) && row[l] && row[r] ? literal(n) : null];
      });
    }
    if (step.kind === 'groupBy' && i >= 0) {
      const groups = new Map<string, { key: Term | null; values: number[] }>();
      const j = cols.indexOf(step.right ?? '');
      for (const row of rows) {
        const key = text(row[i]);
        const group = groups.get(key) ?? { key: row[i], values: [] as number[] };
        group.values.push(Number(text(row[j])));
        groups.set(key, group);
      }
      cols = [cols[i], step.alias ?? step.aggregate ?? 'count'];
      rows = [...groups.values()].map(({ key, values }) => {
        const sum = values.reduce((a, b) => a + b, 0);
        const value = (
          {
            sum,
            avg: sum / values.length,
            min: Math.min(...values),
            max: Math.max(...values),
            last: values.at(-1),
            count: values.length,
          } as Record<string, number>
        )[step.aggregate ?? 'count'];
        return [key, literal(value)];
      });
    }
  }
  return { cols, rows };
}
let pending: { panel: DashboardPanel; ds: string; id: string; tenure: AbortSignal } | undefined;
export function pin(panel: DashboardPanel, ds: string, id: string, tenure: AbortSignal) {
  pending = { panel, ds, id, tenure };
  tenure.addEventListener(
    'abort',
    () => {
      if (pending?.tenure === tenure) pending = undefined;
    },
    { once: true },
  );
}
export function takePin(ds: string, id: string) {
  const p = pending;
  pending = undefined;
  if (p && !p.tenure.aborted && ds === p.ds && id === p.id) return p.panel;
}
