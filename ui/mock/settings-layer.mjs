// Shared RFC 7396 merge-patch, dotted-path, and layered-settings helpers for the mock
// server's `models` and `notifications` settings kinds. Endpoint routes, validation
// checks, and HTTP error responses remain explicit in each mock module.

export const isObj = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
export const clone = (v) => (v === undefined ? v : JSON.parse(JSON.stringify(v)));
export const esc = (k) => k.replace(/\\/g, '\\\\').replace(/\./g, '\\.');
export const pathOf = (p) => p.map(esc).join('.');

export function parse(s) {
  const out = [];
  let cur = '';
  for (let i = 0; i < s.length; i++) {
    if (s[i] === '\\' && i + 1 < s.length) cur += s[++i];
    else if (s[i] === '.') (out.push(cur), (cur = ''));
    else cur += s[i];
  }
  out.push(cur);
  return out;
}

export function merge(target, patch) {
  if (!isObj(patch)) return clone(patch);
  const out = isObj(target) ? { ...target } : {};
  for (const [k, v] of Object.entries(patch)) {
    if (v === null) delete out[k];
    else out[k] = merge(out[k], v);
  }
  return out;
}

export function prune(v) {
  if (!isObj(v)) return v;
  const out = {};
  for (const [k, x] of Object.entries(v)) {
    const p = prune(x);
    if (!(isObj(p) && Object.keys(p).length === 0)) out[k] = p;
  }
  return out;
}

export const at = (v, p) => p.reduce((c, k) => (isObj(c) ? c[k] : undefined), v);

export function setAt(v, p, x) {
  let c = v;
  p.forEach((k, i) => {
    if (i === p.length - 1) c[k] = x;
    else c = c[k] = isObj(c[k]) ? c[k] : {};
  });
}

export function removeAt(v, p) {
  const parent = at(v, p.slice(0, -1));
  if (isObj(parent)) delete parent[p[p.length - 1]];
}

export function covers(layer, p) {
  let c = layer;
  for (const k of p) {
    if (!isObj(c)) return c !== undefined;
    if (!(k in c)) return false;
    c = c[k];
  }
  return true;
}

export function leaves(v, base = [], isLeaf) {
  if (!isObj(v) || Object.keys(v).length === 0) return [base];
  if (isLeaf?.(v, base)) return [base];
  return Object.entries(v).flatMap(([k, x]) => leaves(x, [...base, k], isLeaf));
}

/** The merge patch that turns `from` into `to`, as the server's `diff`, or undefined. */
export function diff(from, to) {
  if (isObj(from) && isObj(to)) {
    const out = {};
    for (const [k, v] of Object.entries(to)) {
      if (!(k in from)) out[k] = clone(v);
      else {
        const d = diff(from[k], v);
        if (d !== undefined) out[k] = d;
      }
    }
    for (const k of Object.keys(from)) if (!(k in to)) out[k] = null;
    return Object.keys(out).length ? out : undefined;
  }
  return JSON.stringify(from) === JSON.stringify(to) ? undefined : clone(to);
}

export class Refused extends Error {
  constructor(field, message) {
    super(message);
    this.field = field;
  }
}

export function readBody(req) {
  return new Promise((resolve) => {
    let b = '';
    req.on('data', (c) => (b += c));
    req.on('end', () => resolve(b));
  });
}

/** The effective object of a runtime layer: `base`, then `runtime`, then `locked` from `declared`. */
export function effectiveLayer({ base, declared, locked, runtime }) {
  const eff = merge(clone(base), runtime);
  for (const l of locked) {
    const p = parse(l);
    const v = at(declared, p);
    if (v !== undefined) setAt(eff, p, clone(v));
  }
  return eff;
}

/** Keep explicit `null` tombstones in `next` for declared entries removed in `patch[section]`. */
export function keepRemovedDeclared(next, patch, declared, section) {
  for (const [name, v] of Object.entries(patch?.[section] ?? {}))
    if (v === null && declared?.[section]?.[name]) setAt(next, [section, name], null);
}

/** Build the `ServerSettingsKind` payload for a mock layered settings kind. */
export function buildSettingsKind({
  kind,
  effective,
  declared,
  runtime,
  locked,
  version,
  check,
  isLeaf,
  fallbackSource = 'default',
  removedSection,
  skipLockedOverrides = false,
}) {
  const sources = {};
  for (const p of leaves(effective, [], isLeaf)) {
    const key = pathOf(p);
    sources[key] = locked.some((l) => key === l || key.startsWith(`${l}.`))
      ? 'locked'
      : covers(runtime, p)
        ? 'runtime'
        : fallbackSource === 'declared' || at(declared, p) !== undefined
          ? 'declared'
          : 'default';
  }
  const overrides = [];
  for (const p of leaves(runtime, [], isLeaf)) {
    const key = pathOf(p);
    if (skipLockedOverrides && locked.includes(key)) continue;
    const d = at(declared, p);
    const r = at(runtime, p);
    // a removed section entry is listed once below
    if (r === null) continue;
    if (d !== undefined && JSON.stringify(d) !== JSON.stringify(r))
      overrides.push({ path: key, declared: d, runtime: r });
  }
  if (removedSection) {
    for (const [name, v] of Object.entries(runtime[removedSection] ?? {}))
      if (v === null)
        overrides.push({
          path: pathOf([removedSection, name]),
          declared: declared[removedSection]?.[name],
          runtime: null,
        });
  }
  let status = { valid: true };
  try {
    check(effective);
  } catch (e) {
    status = { valid: false, error: e.message };
  }
  return {
    scope: 'server',
    kind,
    effective,
    declared: clone(declared),
    runtime: clone(runtime),
    sources,
    locked,
    overridden: [],
    overrides,
    status,
    etag: `"mock-${kind}-${version}"`,
  };
}
