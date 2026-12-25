// The pattern of a query for the visual query builder (spec U08). The browser module of
// sparkles-fmt answers `pattern(text)` with the query's graph pattern and the UTF-16 range
// of every part (§3.2). This module turns that answer into what the Pattern pane draws,
// gives every element the identity its layout is kept under (§4.4), and computes canvas
// edits as splices of the text (§4.3): lists of `{from, to, insert}` that the editor
// applies as one transaction, so every byte an edit does not name stays as it was.
//
// The text is the only source of truth. Nothing here keeps a model of the query beyond
// one answer, and an edit is a function of the answer, the text and the action.

/** UTF-16 offsets into the text, as CodeMirror counts them. */
export type Range = { from: number; to: number };

export type Term = {
  kind: 'var' | 'iri' | 'bnode' | 'literal';
  /** as written */
  text: string;
  /** a variable's name, a full IRI, a blank node label, or a literal as written */
  value: string;
  range: Range;
};

export type PathExpr =
  | { kind: 'iri'; text: string; iri: string }
  | { kind: 'seq' | 'alt'; items: PathExpr[] }
  | { kind: 'inv'; item: PathExpr }
  | { kind: 'mod'; op: string; item: PathExpr };

export type Pred = {
  kind: 'iri' | 'var' | 'path';
  text: string;
  value: string;
  path: PathExpr | null;
};

export type Triple = {
  type: 'triple';
  s: Term;
  p: Pred;
  o: Term;
  /** the whole statement's range, shared by the triples of a `;` or `,` list */
  range: Range;
  sRange: Range;
  pRange: Range;
  oRange: Range;
  /** the statement's number in the query, and the triple's place in it */
  stmt: number;
  entry: number;
  object: number;
  /** the property list entry with the `;`s after it, the object with its `,` */
  entryRange: Range;
  objectRange: Range;
};

export type FilterForm = { op: string; var: string; args: string[] };

/** One occurrence of a variable: its name and the range of its token, `?` included. */
export type VarRef = { name: string; range: Range };

export type Filter = {
  type: 'filter';
  /** the form the canvas understands, or null for a locked chip */
  expr: FilterForm | null;
  vars: string[];
  /** every variable token in it, for a rename */
  varRefs?: VarRef[];
  text: string;
  range: Range;
  /** the `.` that follows it in its group */
  dot?: Range | null;
};

export type Locked = {
  kind: string;
  vars: string[];
  /** the variables it binds for the rest of its group (none for `MINUS` or a modifier) */
  binds?: string[];
  /** every variable token in it, for a rename the person confirms */
  varRefs?: VarRef[];
  /** exactly the text at `range`, which runs over a comment that ends its line */
  text: string;
  range: Range;
  /** the end of its last token, before that comment */
  end?: number;
  /** the `.` that follows it in its group (a `triples` statement keeps its own inside) */
  dot?: Range | null;
};

/** The groups the canvas edits. A `union` holds its branches, and a nested group is a
 * union of one branch. */
export type GroupKind =
  | 'group'
  | 'optional'
  | 'graph'
  | 'union'
  | 'union-branch'
  | 'minus'
  | 'not-exists';

export type Group = {
  kind: GroupKind;
  range: Range;
  /** between the braces (a union has none of its own, so its whole range) */
  inner: Range;
  items: Item[];
  /** the IRI or variable of a GRAPH */
  graph?: Term;
  /** the `UNION` before a branch, null for the first */
  keyword?: Range | null;
};

/** An inline `VALUES` of one variable. */
export type Values = {
  type: 'values';
  var: string;
  varRange: Range;
  /** written `VALUES (?x) { (…) }`: the range of a term covers its brackets */
  rows: boolean;
  terms: Term[];
  text: string;
  range: Range;
  /** between the braces of its data */
  inner: Range;
  dot?: Range | null;
};

export type Item =
  | Triple
  | Filter
  | (Group & { type: 'group'; dot?: Range | null })
  | Values
  | (Locked & { type: 'locked' });

export type PatternOk = {
  ok: true;
  form: 'select' | 'ask' | 'construct' | 'describe';
  /** the last BASE, against which IRIs and prefixes are already resolved */
  prologue: {
    base?: string | null;
    prefixes: { prefix: string; iri: string; range: Range }[];
  };
  /** the WHERE group; null for a DESCRIBE without one */
  root: Group | null;
  projection: {
    vars: string[];
    star: boolean;
    distinct: boolean;
    locked: boolean;
    range: Range;
    /** the `SELECT` keyword, `DISTINCT` (or `REDUCED`) and `*` */
    keyword?: Range;
    distinctRange?: Range | null;
    starRange?: Range | null;
    /** a plain variable or an `(expression AS ?v)`, in order */
    items?: { var: string; expression: boolean; range: Range; varRefs: VarRef[] }[];
  } | null;
  limit?: { value: number; range: Range };
  offset?: { value: number; range: Range };
  /** GROUP BY, HAVING, ORDER BY and a trailing VALUES */
  modifiers: Locked[];
  /** FROM clauses, a CONSTRUCT template, the terms of DESCRIBE */
  locked: Locked[];
  /** where the query form starts, after the prologue */
  queryStart?: number;
};

export type PatternError = {
  ok: false;
  /** `syntax`, `update` (an update request) or `bad-request` */
  code: string;
  error: string;
  line: number;
  column: number;
};

export type PatternAnswer = PatternOk | PatternError;

/** One text change, in the coordinates of the text before the edit. */
export type Change = { from: number; to: number; insert: string };

// ------------------------------------------------------------------ the walk ------

/** A triple with the groups around it: `path[0]` is the root, the last its own group.
 * `index` is its place in its group's items, `order` its place in `triplesOf`. */
export type Placed = {
  triple: Triple;
  path: Group[];
  index: number;
  order: number;
};

/** Visit every item of the pattern in text order, with the groups around it. */
export function walk(p: PatternOk, visit: (item: Item, path: Group[], index: number) => void) {
  const into = (g: Group, path: Group[]) => {
    const here = [...path, g];
    g.items.forEach((item, index) => {
      visit(item, here, index);
      if (item.type === 'group') into(item, here);
    });
  };
  if (p.root) into(p.root, []);
}

/** The group a path ends in. */
export const last = (path: Group[]): Group => path[path.length - 1];

/** Whether a path is inside a `MINUS` or a `NOT EXISTS`, which bind nothing outside. */
export const negated = (path: Group[]): boolean =>
  path.some((g) => g.kind === 'minus' || g.kind === 'not-exists');

/** Whether a path ends in an `OPTIONAL`. */
export const isOptional = (path: Group[]): boolean => last(path).kind === 'optional';

/** Every triple of the pattern in text order, with its groups. */
export function triplesOf(p: PatternOk): Placed[] {
  const out: Placed[] = [];
  walk(p, (item, path, index) => {
    if (item.type === 'triple') out.push({ triple: item, path, index, order: out.length });
  });
  return out;
}

/** Every locked block of the pattern's groups in text order, with its groups. */
export function lockedPlaced(
  p: PatternOk,
): { block: Locked & { type: 'locked' }; path: Group[] }[] {
  const out: { block: Locked & { type: 'locked' }; path: Group[] }[] = [];
  walk(p, (item, path) => {
    if (item.type === 'locked') out.push({ block: item, path });
  });
  return out;
}

/** Every locked block of the pattern's groups in text order. */
export const lockedOf = (p: PatternOk): Locked[] => lockedPlaced(p).map((x) => x.block);

/** Every filter of the pattern in text order, with its group and the groups around it. */
export function filtersOf(p: PatternOk): { filter: Filter; group: Group; path: Group[] }[] {
  const out: { filter: Filter; group: Group; path: Group[] }[] = [];
  walk(p, (item, path) => {
    if (item.type === 'filter') out.push({ filter: item, group: last(path), path });
  });
  return out;
}

/** Every inline `VALUES` in text order, with its key: its variable and its index among the
 * blocks of that variable, so an edit of its terms keeps its place. */
export function valuesOf(p: PatternOk): { key: string; values: Values; path: Group[] }[] {
  const out: { key: string; values: Values; path: Group[] }[] = [];
  const seen = new Map<string, number>();
  walk(p, (item, path) => {
    if (item.type !== 'values') return;
    const n = seen.get(item.var) ?? 0;
    seen.set(item.var, n + 1);
    out.push({ key: `vs:${item.var}:${n}`, values: item, path });
  });
  return out;
}

export type PlacedGroup = {
  key: string;
  group: Group & { type: 'group'; dot?: Range | null };
  /** the groups from the root to this one */
  path: Group[];
};

/** Every group inside the root in text order, with its key: its kind and its index among
 * the groups of that kind. */
export function groupsOf(p: PatternOk): PlacedGroup[] {
  const out: PlacedGroup[] = [];
  const seen = new Map<string, number>();
  walk(p, (item, path) => {
    if (item.type !== 'group') return;
    const n = seen.get(item.kind) ?? 0;
    seen.set(item.kind, n + 1);
    out.push({ key: `g:${item.kind}:${n}`, group: item, path: [...path, item] });
  });
  return out;
}

/**
 * Whether the key of a group or a VALUES names the same one before and after typing. A key
 * counts the elements before it, so the groups must have the same places in both. Reordering
 * alike groups keeps their places, so the element and each group around it must also have
 * the text they had, or all others in the same place must. Typing inside one group changes
 * its text alone, while a swap of two changes both.
 */
export function keyStays(
  before: { p: PatternOk; text: string },
  after: { p: PatternOk; text: string },
  key: string,
): boolean {
  const a = keyTexts(before.p, before.text, key);
  const b = keyTexts(after.p, after.text, key);
  if (!a || !b || a.shape !== b.shape) return false;
  return a.levels.every(({ at, texts }, k) => {
    const now = b.levels[k].texts;
    return texts[at] === now[at] || texts.every((t, i) => i === at || t === now[i]);
  });
}

/** For `keyStays`: the places of all groups and VALUES, and for the element and each group
 * around it, the texts of the elements in its place with its index among them. */
function keyTexts(p: PatternOk, text: string, key: string) {
  const all = [
    ...groupsOf(p).map((x) => ({ key: x.key, item: x.group as Group | Values, path: x.path })),
    ...valuesOf(p).map((x) => ({ key: x.key, item: x.values as Group | Values, path: x.path })),
  ].map((x) => ({
    ...x,
    place: `${placeOf(x.path)}${'var' in x.item ? `|${x.item.var}` : ''}`,
    text: text.slice(x.item.range.from, x.item.range.to),
  }));
  const own = all.find((x) => x.key === key);
  if (!own) return null;
  const chain = new Set<Group | Values>([own.item, ...own.path.slice(1)]);
  const levels = all
    .filter((x) => chain.has(x.item))
    .map((x) => {
      const peers = all.filter((y) => y.place === x.place);
      return { at: peers.indexOf(x), texts: peers.map((y) => y.text) };
    });
  return { shape: all.map((x) => `${x.key} ${x.place}`).join('\n'), levels };
}

/** The kinds of the groups around an item, with the name of each GRAPH: `graph(?g)/minus`.
 * Two branches of a union have the same place. */
export const placeOf = (path: Group[]): string =>
  path
    .slice(1)
    .map((g) => (g.graph ? `${g.kind}(${g.graph.text})` : g.kind))
    .join('/');

/** What a group is called on the canvas: `GRAPH ex:g`, `UNION · 1 of 2`, `MINUS`. */
export function groupLabel(path: Group[]): string {
  const g = last(path);
  switch (g.kind) {
    case 'graph':
      return `GRAPH ${g.graph!.text}`;
    case 'union-branch': {
      const union = path[path.length - 2];
      return union.items.length === 1
        ? 'GROUP'
        : `UNION · ${union.items.indexOf(g as Item) + 1} of ${union.items.length}`;
    }
    case 'not-exists':
      return 'NOT EXISTS';
    default:
      return g.kind.toUpperCase();
  }
}

/**
 * The group each variable, IRI and blank node label belongs to, by its key: where its node
 * is drawn, and where a new triple or filter on it goes. It is the innermost group around
 * all of its uses. A term of two branches of a union belongs to the group around the union,
 * one of two GRAPHs to the group around both, and one that only several OPTIONALs of a
 * group use to the first of them. A locked block uses the variables it binds. A use in a
 * locked `OPTIONAL` counts only when there is no other, and then one in a `MINUS` or a
 * `NOT EXISTS`.
 */
export function owners(p: PatternOk): Map<string, Group[]> {
  const strong = new Map<string, Group[][]>();
  const weak = new Map<string, Group[][]>();
  const blocks = new Map<string, Group[][]>();
  const add = (to: Map<string, Group[][]>, key: string, path: Group[]) => {
    const list = to.get(key);
    if (list) list.push(path);
    else to.set(key, [path]);
  };
  walk(p, (item, path) => {
    const to = negated(path) ? weak : strong;
    if (item.type === 'triple') {
      for (const t of [item.s, item.o]) if (t.kind !== 'literal') add(to, termKey(t), path);
      if (item.p.kind === 'var') add(to, `v:${item.p.value}`, path);
    } else if (item.type === 'values') add(to, `v:${item.var}`, path);
    else if (item.type === 'group' && item.graph?.kind === 'var')
      add(to, termKey(item.graph), path);
    else if (item.type === 'locked')
      for (const v of item.binds ?? item.vars)
        add(item.kind === 'OPTIONAL' ? blocks : strong, `v:${v}`, path);
  });
  const out = new Map<string, Group[]>();
  for (const from of [strong, blocks, weak])
    for (const [key, uses] of from) if (!out.has(key)) out.set(key, common(uses));
  return out;
}

/** The innermost group around the uses of a term, as `owners` says. */
function common(uses: Group[][]): Group[] {
  let left = uses;
  for (let depth = 1; ; depth++) {
    const at = left.find((u) => u.length === depth);
    if (at) return at;
    const same = left.filter((u) => u[depth] === left[0][depth]);
    if (same.length < left.length && !left.every((u) => u[depth].kind === 'optional'))
      return left[0].slice(0, left[0][depth - 1].kind === 'union' ? depth - 1 : depth);
    left = same;
  }
}

// ------------------------------------------------------------- identity (§4.4) ------

export const RDF_TYPE = 'http://www.w3.org/1999/02/22-rdf-syntax-ns#type';

/** The layout key of a subject or an object that is not a literal. */
export function termKey(t: Term): string {
  switch (t.kind) {
    case 'var':
      return `v:${t.value}`;
    case 'bnode':
      return `b:${t.value}`;
    default:
      return `i:${t.value}`;
  }
}

/** A short, stable hash (FNV-1a, 32 bits) as 8 hex digits. */
export function hash(s: string): string {
  let h = 0x811c9dc5;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return (h >>> 0).toString(16).padStart(8, '0');
}

/** A locked block's text with its whitespace collapsed, for its key. */
export const normalized = (text: string) => text.replace(/\s+/g, ' ').trim();

/** The keys of the locked blocks, in order: kind, hash of the text, and the index among
 * blocks with that hash. */
export function lockedKeys(blocks: Locked[]): string[] {
  const seen = new Map<string, number>();
  return blocks.map((b) => {
    const h = `${b.kind}:${hash(normalized(b.text))}`;
    const n = seen.get(h) ?? 0;
    seen.set(h, n + 1);
    return `k:${h}:${n}`;
  });
}

// --------------------------------------------------------------- the drawing ------

export type PNodeKind =
  | 'var'
  | 'iri'
  | 'literal'
  | 'bnode'
  | 'locked'
  | 'chip'
  /** an inline VALUES */
  | 'values'
  /** the handle of a GRAPH, a branch of a UNION, a MINUS or a NOT EXISTS in its hull */
  | 'group';

export type PNode = {
  /** the layout key */
  id: string;
  kind: PNodeKind;
  label: string;
  /** classes from `?x a C`, and filter chips, under the label */
  subtitle: string[];
  /** the full name, for the panel and the screen reader */
  title: string;
  /** the hull it sits in, when only that group holds it */
  parent?: string;
  /** where the element starts in the text, for text order */
  at: number;
  /** a locked block's or chip's kind and text */
  locked?: Locked;
  /** a variable that only a locked block mentions */
  fromLocked?: boolean;
  /** the keys of the filters drawn as chips under it (§2.2), or of the chip node itself */
  filters?: string[];
  /** added on the canvas and not yet used by a triple: dimmed until an edge uses it */
  waiting?: boolean;
  /** a locked block that uses a variable nothing binds now (§4.2 rule 4) */
  warn?: boolean;
  /** the kind of the group a handle stands for */
  groupKind?: GroupKind;
};

export type PEdge = {
  id: string;
  source: string;
  target: string;
  label: string;
  /** a variable predicate is dashed, a link to a locked block dotted */
  style: 'solid' | 'dashed' | 'dotted';
  optional: boolean;
  /** the GRAPH, union branch, MINUS or NOT EXISTS around it, innermost first */
  group?: { kind: GroupKind; label: string; lane?: number };
  triple?: Placed;
  at: number;
};

export type PHull = {
  id: string;
  /** `OPTIONAL`; empty for a group whose handle names it */
  label: string;
  at: number;
  kind: GroupKind;
  /** a branch's place in its union, for the tints of its lanes */
  lane?: number;
  /** the hull around it */
  parent?: string;
};

export type Drawing = {
  nodes: PNode[];
  edges: PEdge[];
  hulls: PHull[];
  /** the number of separate parts, apart from locked blocks */
  parts: number;
  triples: number;
};

/** The shortest form of an IRI under the query's prefixes: `ex:Person`, else `<…>`. */
export function compact(iri: string, prefixes: { prefix: string; iri: string }[]): string {
  let best: { prefix: string; iri: string } | undefined;
  for (const p of prefixes)
    if (iri.startsWith(p.iri) && (!best || p.iri.length > best.iri.length)) best = p;
  if (best) {
    const local = iri.slice(best.iri.length);
    if (/^[\p{L}\p{N}_][\p{L}\p{N}_.-]*$/u.test(local) || local === '') {
      if (!local.endsWith('.')) return `${best.prefix}:${local}`;
    }
  }
  return iri === RDF_TYPE ? 'a' : `<${iri}>`;
}

/** A filter form as a chip: `starts with "A"`, `> 2020`. */
export function chipText(f: FilterForm): string {
  const a = f.args.join(', ');
  switch (f.op) {
    case 'contains':
      return `contains ${a}`;
    case 'strstarts':
      return `starts with ${a}`;
    case 'strends':
      return `ends with ${a}`;
    case 'regex':
      return `matches ${a}`;
    case 'langmatches':
      return `language ${a}`;
    case 'bound':
      return 'bound';
    case 'isIRI':
      return 'is an IRI';
    case 'isLiteral':
      return 'is a literal';
    default:
      return `${f.op} ${a}`;
  }
}

const first = (s: string, n = 60) => {
  const line = s.split('\n')[0];
  return line.length > n ? line.slice(0, n - 1) + '…' : line;
};

/** The place of the branch a path ends in among those of its union. */
const laneOf = (path: Group[]): { lane?: number } =>
  last(path).kind === 'union-branch'
    ? { lane: path[path.length - 2].items.indexOf(last(path) as Item) }
    : {};

/** A `VALUES` block's terms in a line: the first three, and how many more there are. */
function valuesText(v: Values, prefixes: Prefixes): string {
  if (!v.terms.length) return 'no values';
  const some = v.terms
    .slice(0, 3)
    .map((t) => first(t.kind === 'iri' ? compact(t.value, prefixes) : t.text, 24))
    .join(', ');
  return v.terms.length > 3 ? `${some} and ${v.terms.length - 3} more` : some;
}

/**
 * The drawing of a pattern (§2.1): a node per variable, IRI, blank node label and
 * literal, an edge per triple, classes as subtitles, understood filters as chips on
 * their variable, other filters, VALUES and locked blocks as boxes joined to the variables
 * they share, and a hull per OPTIONAL, GRAPH, union branch, MINUS and NOT EXISTS around the
 * nodes only it holds. The hulls beyond OPTIONAL also hold a handle, a node that names the
 * group, so that a group whose nodes all sit outside it is still drawn and can be chosen.
 */
export function drawing(p: PatternOk): Drawing {
  const prefixes = p.prologue.prefixes;
  const nodes = new Map<string, PNode>();
  const edges: PEdge[] = [];
  const hulls: PHull[] = [];
  const placed = triplesOf(p);
  const owner = owners(p);
  const groups = groupsOf(p);
  // the nearest hull around the items of each group; an OPTIONAL without a triple has none
  // of its own
  const hullOf = new Map<Group, string | undefined>();
  const own = new Set<Group>();
  for (const { group, path } of groups) {
    const around = hullOf.get(path[path.length - 2]);
    if (
      group.kind === 'union' ||
      (group.kind === 'optional' && !group.items.some((i) => i.type === 'triple'))
    ) {
      hullOf.set(group, around);
      continue;
    }
    const id = `h:${hulls.length}`;
    hulls.push({
      id,
      label: group.kind === 'optional' ? 'OPTIONAL' : '',
      at: group.range.from,
      kind: group.kind,
      ...laneOf(path),
      ...(around ? { parent: around } : {}),
    });
    hullOf.set(group, id);
    own.add(group);
  }
  const literalCount = new Map<string, number>();
  const ensure = (key: string, term: Term, at: number, path: Group[]) => {
    if (nodes.has(key)) return nodes.get(key)!;
    const label =
      term.kind === 'var'
        ? `?${term.value}`
        : term.kind === 'iri'
          ? compact(term.value, prefixes)
          : term.kind === 'bnode'
            ? `_:${term.value}`
            : term.text;
    const hull = hullOf.get(last(owner.get(key) ?? path));
    const n: PNode = {
      id: key,
      kind: term.kind,
      label,
      subtitle: [],
      title: term.kind === 'iri' ? term.value : label,
      at,
      ...(hull ? { parent: hull } : {}),
    };
    nodes.set(key, n);
    return n;
  };
  const classes = new Map<string, string[]>();
  // the edges between the same two nodes with the same predicate, for the edge ids
  const seen = new Map<string, number>();
  // the nodes that a VALUES or a GRAPH names, until a triple uses them too
  const named = new Set<string>();
  // the ends of the triples of each group that has a handle
  const ends = new Map<Group, Set<string>>();
  const valueKeys = new Map(valuesOf(p).map((x) => [x.values, x.key]));
  let order = 0;
  walk(p, (item, path) => {
    if (item.type === 'values') {
      const v = `v:${item.var}`;
      const text = `?${item.var}`;
      if (!nodes.has(v)) named.add(v);
      ensure(
        v,
        { kind: 'var', text, value: item.var, range: item.varRange },
        item.varRange.from,
        path,
      );
      const id = valueKeys.get(item)!;
      const hull = hullOf.get(last(path));
      nodes.set(id, {
        id,
        kind: 'values',
        label: `VALUES ${text}`,
        subtitle: [valuesText(item, prefixes)],
        title: item.text,
        at: item.range.from,
        ...(hull ? { parent: hull } : {}),
      });
      edges.push(dotted(id, v, item.range.from));
      return;
    }
    if (item.type === 'group' && item.graph?.kind === 'var') {
      const g = termKey(item.graph);
      if (!nodes.has(g)) named.add(g);
      ensure(g, item.graph, item.graph.range.from, path);
      return;
    }
    if (item.type !== 'triple') return;
    const triple = item;
    const t = placed[order++];
    const s = termKey(triple.s);
    let o: string;
    if (triple.o.kind === 'literal') {
      const base = `${s}|${triple.p.value}`;
      const n = literalCount.get(base) ?? 0;
      literalCount.set(base, n + 1);
      o = `l:${base}|${n}`;
    } else o = termKey(triple.o);
    named.delete(s);
    named.delete(o);
    // `?x a C` in the required part: a class under the node, not an edge
    if (
      path.length === 1 &&
      triple.p.kind === 'iri' &&
      triple.p.value === RDF_TYPE &&
      triple.o.kind === 'iri'
    ) {
      ensure(s, triple.s, triple.sRange.from, path);
      const list = classes.get(s) ?? [];
      list.push(compact(triple.o.value, prefixes));
      classes.set(s, list);
      return;
    }
    ensure(s, triple.s, triple.sRange.from, path);
    ensure(o, triple.o, triple.oRange.from, path);
    const label =
      triple.p.kind === 'iri'
        ? compact(triple.p.value, prefixes)
        : triple.p.kind === 'var'
          ? `?${triple.p.value}`
          : triple.p.text;
    const occurrence = `${s}|${triple.p.text}|${o}`;
    const n = seen.get(occurrence) ?? 0;
    seen.set(occurrence, n + 1);
    // the innermost group with a handle
    let k = path.length - 1;
    while (k > 0 && (path[k].kind === 'optional' || path[k].kind === 'union')) k--;
    for (const g of path) {
      const list = ends.get(g) ?? new Set();
      ends.set(g, list.add(s).add(o));
    }
    edges.push({
      id: `e:${occurrence}|${n}`,
      source: s,
      target: o,
      label,
      style: triple.p.kind === 'var' ? 'dashed' : 'solid',
      optional: isOptional(path),
      ...(k > 0
        ? {
            group: {
              kind: path[k].kind,
              label: groupLabel(path.slice(0, k + 1)),
              ...laneOf(path.slice(0, k + 1)),
            },
          }
        : {}),
      triple: t,
      at: triple.pRange.from,
    });
  });
  for (const [k, list] of classes) nodes.get(k)!.subtitle.push(...list);
  const varNode = (v: string) => nodes.get(`v:${v}`);
  const placedBlocks = lockedPlaced(p);
  const inner = placedBlocks.map((x) => x.block);
  // the blocks of the WHERE group, then FROM, a CONSTRUCT template and DESCRIBE's terms
  const blocks = [...inner, ...p.locked];
  lockedKeys(blocks).forEach((id, i) => {
    const b = blocks[i];
    const hull = i < inner.length ? hullOf.get(last(placedBlocks[i].path)) : undefined;
    // a block that binds variables (a BIND, a subquery, VALUES …) gets nodes for them, so
    // the reader sees where `?y` comes from; a MINUS binds nothing outside itself, and a
    // clause outside the WHERE group only uses the variables drawn already
    if (b.kind !== 'MINUS' && i < inner.length)
      for (const v of b.vars)
        if (!varNode(v)) {
          const home = owner.get(`v:${v}`);
          const around = home ? hullOf.get(last(home)) : hull;
          nodes.set(`v:${v}`, {
            id: `v:${v}`,
            kind: 'var',
            label: `?${v}`,
            subtitle: [],
            title: `?${v}`,
            at: b.range.from,
            fromLocked: true,
            ...(around ? { parent: around } : {}),
          });
        }
    nodes.set(id, {
      id,
      kind: 'locked',
      label: `locked · ${b.kind}`,
      subtitle: [first(b.text)],
      title: b.text,
      at: b.range.from,
      locked: b,
      ...(hull ? { parent: hull } : {}),
    });
    for (const v of b.vars) if (varNode(v)) edges.push(dotted(id, `v:${v}`, b.range.from, v));
  });
  // filters: a chip on the node, or a chip node joined to every variable it mentions. A
  // filter keeps its scope: it goes on a variable only when the variable sits in the same
  // hull (or in none, for a filter of the root), else it is a node in its OPTIONAL's hull
  const chips = new Map<string, number>();
  // the key of each filter among all filters, as the filter edits name it
  const filterSeen = new Map<string, number>();
  for (const { filter, group } of filtersOf(p)) {
    const fh = hash(normalized(filter.text));
    const fn = filterSeen.get(fh) ?? 0;
    filterSeen.set(fh, fn + 1);
    const key = `f:${fh}:${fn}`;
    const optional = group.kind === 'optional';
    const hull = hullOf.get(group);
    // an OPTIONAL without a hull has nothing of its own to hold the chip
    const loose = optional && !own.has(group);
    const n = filter.expr ? varNode(filter.expr.var) : undefined;
    if (filter.expr && n && !n.fromLocked && n.parent === hull && !loose) {
      n.subtitle.push(chipText(filter.expr));
      (n.filters ??= []).push(key);
      continue;
    }
    const h = hash(normalized(filter.text));
    const k = chips.get(h) ?? 0;
    chips.set(h, k + 1);
    const id = `c:${h}:${k}`;
    const label = first(filter.text, 40);
    nodes.set(id, {
      id,
      kind: 'chip',
      label: loose ? `OPTIONAL · ${label}` : label,
      subtitle: [],
      title: filter.text,
      at: filter.range.from,
      filters: [key],
      ...(hull ? { parent: hull } : {}),
      locked: {
        kind: 'FILTER',
        vars: filter.vars,
        text: filter.text,
        range: filter.range,
      },
    });
    for (const v of filter.vars)
      if (varNode(v)) edges.push(dotted(id, `v:${v}`, filter.range.from, v));
  }
  // the handles: a group whose nodes all sit outside it is joined to them, and a GRAPH to
  // the variable that names it
  const held = new Set([...nodes.values()].map((n) => n.parent));
  for (const { key, group, path } of groups) {
    if (!own.has(group) || group.kind === 'optional') continue;
    const hull = hullOf.get(group)!;
    const label = groupLabel(path);
    nodes.set(key, {
      id: key,
      kind: 'group',
      label,
      subtitle: [],
      title: label,
      at: group.range.from,
      parent: hull,
      groupKind: group.kind,
      // a filter that the plan may name, as its chip was before the group was drawn
      ...(group.kind === 'not-exists' ? { filters: [key] } : {}),
    });
    const to = new Set(held.has(hull) ? [] : (ends.get(group) ?? []));
    if (group.graph?.kind === 'var') to.add(termKey(group.graph));
    for (const x of to) if (nodes.has(x)) edges.push(dotted(key, x, group.range.from));
  }
  // an OPTIONAL whose nodes the required part binds has no hull: its edges stay dashed
  const used = new Set([...nodes.values()].map((n) => n.parent));
  for (const h of [...hulls].reverse()) if (used.has(h.id)) used.add(h.parent);
  return {
    nodes: [...nodes.values()],
    edges,
    hulls: hulls.filter((h) => used.has(h.id)),
    parts: parts(p, nodes, owner, named, edges),
    triples: placed.length,
  };
}

/** A dotted link from a box to a node it uses. */
function dotted(source: string, target: string, at: number, name = target): PEdge {
  return {
    id: `d:${source}|${name}`,
    source,
    target,
    label: '',
    style: 'dotted',
    optional: false,
    at,
  };
}

/**
 * The number of separate parts whose solutions multiply. Boxes and the variables that only a
 * box names are not parts of their own, and neither is what a `MINUS` or a `NOT EXISTS`
 * holds. The branches of a union are alternatives, so they count as one part, and the
 * variable of a GRAPH joins everything inside it.
 */
function parts(
  p: PatternOk,
  nodes: Map<string, PNode>,
  owner: Map<string, Group[]>,
  named: Set<string>,
  edges: PEdge[],
): number {
  const up = new Map<string, string>();
  const root = (k: string): string => {
    let r = k;
    while ((up.get(r) ?? r) !== r) r = up.get(r)!;
    up.set(k, r);
    return r;
  };
  const join = (a: string, b: string) => up.set(root(a), root(b));
  for (const e of edges)
    if (e.triple && !negated(e.triple.path)) {
      join(e.source, e.target);
      for (const g of e.triple.path) if (g.graph?.kind === 'var') join(e.source, termKey(g.graph));
    }
  walk(p, (item) => {
    if (item.type !== 'group' || item.kind !== 'union') return;
    const firsts = item.items
      .map((branch) => edges.find((e) => e.triple?.path.includes(branch as Group))?.source)
      .filter((x) => x !== undefined);
    for (const x of firsts.slice(1)) join(firsts[0], x);
  });
  const out = new Set<string>();
  for (const n of nodes.values()) {
    if (['locked', 'chip', 'values', 'group'].includes(n.kind)) continue;
    if (n.fromLocked || named.has(n.id)) continue;
    const home = owner.get(n.id);
    if (home && negated(home)) continue;
    // a literal belongs to the triple it is the object of
    if (n.kind === 'literal') continue;
    out.add(root(n.id));
  }
  return out.size;
}

/** The elements of a drawing in text order, for the keyboard and the list (§2.5). */
export function textOrder(d: Drawing): ({ node: PNode } | { edge: PEdge })[] {
  const all: { at: number; el: { node: PNode } | { edge: PEdge } }[] = [
    ...d.nodes.map((node) => ({ at: node.at, el: { node } })),
    ...d.edges.filter((e) => e.style !== 'dotted').map((edge) => ({ at: edge.at, el: { edge } })),
  ];
  return all.sort((a, b) => a.at - b.at).map((x) => x.el);
}

/** How an element is announced: "edge ex:worksFor from ?person to ?org, optional". */
export function describe(el: { node: PNode } | { edge: PEdge }, d: Drawing): string {
  if ('edge' in el) {
    const e = el.edge;
    const label = (id: string) => d.nodes.find((n) => n.id === id)?.label ?? id;
    return `edge ${e.label} from ${label(e.source)} to ${label(e.target)}${e.optional ? ', optional' : ''}${e.group ? `, in ${e.group.label}` : ''}`;
  }
  const n = el.node;
  const tail = n.waiting ? ', waiting for an edge' : '';
  switch (n.kind) {
    case 'locked':
      return `locked ${n.locked!.kind}: ${first(n.locked!.text)}${n.warn ? `, ${n.subtitle.at(-1)}` : ''}`;
    case 'chip':
      return `locked filter: ${first(n.title)}${n.warn ? `, ${n.subtitle.at(-1)}` : ''}`;
    case 'var':
      return `variable ${n.label}${n.subtitle.length ? `, ${n.subtitle.join(', ')}` : ''}${tail}`;
    case 'literal':
      return `literal ${n.label}`;
    case 'values':
      return `values ${n.label.slice(7)}: ${n.subtitle[0]}`;
    case 'group':
      return `group ${n.label}`;
    case 'bnode':
      return `blank node ${n.label}`;
    default:
      return `IRI ${n.label}${n.subtitle.length ? `, ${n.subtitle.join(', ')}` : ''}${tail}`;
  }
}

/**
 * A variable renamed in the editor (§4.4): when exactly one variable key disappeared and
 * one appeared, and the two have the same incident edges (by predicate and the keys of
 * the other ends), every key that moves: the variable's, and those of the literals it is
 * the subject of, whose keys hold the subject's (`l:v:x|…`), and those of its VALUES. Null when there is no rename.
 */
export function renamed(before: Drawing, after: Drawing): [string, string][] | null {
  const r = renamedVar(before, after);
  if (!r) return null;
  const [o, n] = r;
  const out: [string, string][] = [[o, n]];
  const have = new Set(after.nodes.map((x) => x.id));
  for (const x of before.nodes)
    if (x.id.startsWith(`l:${o}|`)) {
      const moved = `l:${n}|${x.id.slice(o.length + 3)}`;
      if (have.has(moved)) out.push([x.id, moved]);
    } else if (x.id.startsWith(`vs:${o.slice(2)}:`)) {
      const moved = `vs:${n.slice(2)}:${x.id.slice(o.length + 2)}`;
      if (have.has(moved)) out.push([x.id, moved]);
    }
  return out;
}

function renamedVar(before: Drawing, after: Drawing): [string, string] | null {
  const vars = (d: Drawing) => new Set(d.nodes.filter((n) => n.kind === 'var').map((n) => n.id));
  const a = vars(before);
  const b = vars(after);
  const gone = [...a].filter((k) => !b.has(k));
  const added = [...b].filter((k) => !a.has(k));
  if (gone.length !== 1 || added.length !== 1) return null;
  const [o, n] = [gone[0], added[0]];
  const sig = (d: Drawing, k: string, swap: (x: string) => string) =>
    d.edges
      .filter((e) => e.style !== 'dotted' && (e.source === k || e.target === k))
      .map((e) =>
        e.source === k ? `out ${e.label} ${swap(e.target)}` : `in ${e.label} ${swap(e.source)}`,
      )
      .sort()
      .join('\n');
  // a literal's key holds its subject's
  const same = (x: string) =>
    x === o ? n : x.startsWith(`l:${o}|`) ? `l:${n}|${x.slice(o.length + 3)}` : x;
  return sig(before, o, same) === sig(after, n, (x) => x) ? [o, n] : null;
}

// ----------------------------------------------------------- splices (§4.3) ------

/** Apply changes (in the old text's coordinates, not overlapping) to `text`. */
export function applyChanges(text: string, changes: Change[]): string {
  const sorted = [...changes].sort((a, b) => a.from - b.from || a.to - b.to);
  let out = '';
  let at = 0;
  for (const c of sorted) {
    if (c.from < at) throw new Error('overlapping changes');
    out += text.slice(at, c.from) + c.insert;
    at = c.to;
  }
  return out + text.slice(at);
}

/** The indentation of the line `offset` is on. */
export function indentAt(text: string, offset: number): string {
  const start = text.lastIndexOf('\n', offset - 1) + 1;
  return /^[ \t]*/.exec(text.slice(start))![0];
}

/** The end of the spaces and the `#` comment that end the line at `offset`, if any. */
export function lineTail(text: string, offset: number): number {
  const m = /^[ \t]*#[^\r\n]*/.exec(text.slice(offset));
  return m ? offset + m[0].length : offset;
}

/** Whether only spaces precede `offset` on its line; then the offset of the line break
 * before it (or the start of the text). */
export function blankBefore(text: string, offset: number): number | null {
  const nl = text.lastIndexOf('\n', offset - 1);
  const before = text.slice(nl + 1, offset);
  if (!/^[ \t]*$/.test(before)) return null;
  // the `\r` of a CRLF goes with its `\n`
  return nl > 0 && text[nl - 1] === '\r' ? nl - 1 : Math.max(nl, 0);
}

/** The indentation for an item inside `g`. */
export function itemIndent(text: string, g: Group): string {
  const first = g.items[0];
  if (first) {
    const r = itemRange(first);
    if (blankBefore(text, r.from) !== null) return indentAt(text, r.from);
  }
  return indentAt(text, g.range.from) + '  ';
}

const itemRange = (i: Item): Range => i.range;

/** The variables a triple binds. */
export function bindsOf(s: Term, p: { kind: string; value: string }, o: Term): Set<string> {
  const v = new Set<string>();
  if (s.kind === 'var') v.add(s.value);
  if (p.kind === 'var') v.add(p.value);
  if (o.kind === 'var') v.add(o.value);
  return v;
}

/** Every variable an item mentions. */
function varsOf(item: Item): string[] {
  switch (item.type) {
    case 'triple':
      return [...bindsOf(item.s, item.p, item.o)];
    case 'values':
      return [item.var];
    case 'group':
      return [
        ...(item.graph?.kind === 'var' ? [item.graph.value] : []),
        ...item.items.flatMap(varsOf),
      ];
    default:
      return item.vars;
  }
}

/**
 * Where a new item goes in group `g` (§4.2 rule 2): after the last editable item, and
 * after any locked block that follows it and uses a variable the new item binds. A `MINUS`
 * counts as a locked block here, since it takes away from what stands before it. The
 * items of `skip` (being moved away) do not count. Returns the item it follows, or null
 * for the start of the group.
 */
export function anchor(g: Group, binds: Set<string>, skip: Set<Item> = new Set()): Item | null {
  const items = g.items.filter((i) => !skip.has(i));
  const fixed = (i: Item) => i.type === 'locked' || (i.type === 'group' && i.kind === 'minus');
  let end = -1;
  items.forEach((i, n) => {
    if (!fixed(i)) end = n;
  });
  let at = end;
  for (let n = end + 1; n < items.length; n++)
    if (varsOf(items[n]).some((v) => binds.has(v))) at = n;
  return at >= 0 ? items[at] : null;
}

/** The variables an item gives the solutions of its group. A filter, a `MINUS` and a
 * `NOT EXISTS` give none. */
export function gives(item: Item): string[] {
  switch (item.type) {
    case 'triple':
      return [...bindsOf(item.s, item.p, item.o)];
    case 'values':
      return [item.var];
    case 'locked':
      return item.binds ?? item.vars;
    case 'group':
      if (item.kind === 'minus' || item.kind === 'not-exists') return [];
      return [
        ...(item.graph?.kind === 'var' ? [item.graph.value] : []),
        ...item.items.flatMap(gives),
      ];
    default:
      return [];
  }
}

/** The locked blocks that only join with what stands before them. The others, such as a
 * `BIND`, read it. */
const JOINS: ReadonlySet<string> = new Set([
  'triples',
  'group',
  'subquery',
  'UNION',
  'GRAPH',
  'VALUES',
]);

/** Whether an item works on the solutions of the items before it, so that its place in the
 * group counts. */
const ordered = (i: Item): boolean =>
  (i.type === 'locked' && !JOINS.has(i.kind)) ||
  (i.type === 'group' && (i.kind === 'minus' || i.kind === 'optional'));

/** How surely a variable is bound: 2 in every solution, 1 in some. One that is missing is
 * bound in none. */
type Levels = Map<string, 1 | 2>;

/** `to` joined with `more`, the variables of which hold at `cap` at most. */
function join(to: Levels, more: Levels, cap: 1 | 2 = 2) {
  for (const [v, l] of more)
    if (l === 2 && cap === 2) to.set(v, 2);
    else if (!to.has(v)) to.set(v, 1);
}

/** What an item gives the solutions of its group, and how surely. A locked block other than
 * a triples statement may leave a variable unbound, as an `UNDEF` or a failed `BIND` does.
 * The triple `weak` counts as one of an OPTIONAL. */
function levelsOf(item: Item, weak?: Triple): Levels {
  const out: Levels = new Map();
  if (item.type === 'group' && item.kind === 'union') {
    const branches = item.items.map((b) => levelsOf(b, weak));
    for (const v of new Set(branches.flatMap((b) => [...b.keys()])))
      out.set(v, branches.every((b) => b.get(v) === 2) ? 2 : 1);
  } else if (item.type === 'group' && item.kind !== 'minus' && item.kind !== 'not-exists') {
    if (item.graph?.kind === 'var') out.set(item.graph.value, 2);
    const cap = item.kind === 'optional' ? 1 : 2;
    for (const i of item.items) join(out, levelsOf(i, weak), cap);
  } else {
    const sure = item !== weak && (item.type !== 'locked' || item.kind === 'triples');
    for (const v of gives(item)) out.set(v, sure ? 2 : 1);
  }
  return out;
}

/** An item that reads the solutions of others, with how surely each of its variables is
 * bound where it reads them. */
type Reader = { key: string; label: string; levels: Map<string, 0 | 1 | 2> };

/**
 * Every item of the pattern that depends on its place or its scope, in text order: a
 * `MINUS`, an `OPTIONAL` or a locked block such as a `BIND` reads what stands before it in
 * its group, and a filter or a `NOT EXISTS` reads its whole group, with what stands before
 * the group too in an `OPTIONAL`. The key is what the item says without the triple `moved`.
 */
function readers(p: PatternOk, moved?: Triple, weak?: Triple): Reader[] {
  const out: Reader[] = [];
  const into = (g: Group, path: Group[], left: Levels) => {
    const own: Levels = new Map();
    const whole = new Map(left);
    for (const item of g.items) join(whole, levelsOf(item, weak));
    for (const item of g.items) {
      const here = [...path, item as Group];
      const before = new Map(left);
      join(before, own);
      const scoped =
        item.type === 'filter' || (item.type === 'group' && item.kind === 'not-exists');
      if (scoped || ordered(item)) {
        // what stays of a group that holds the moved triple, and so what it still reads
        const parts = item.type === 'group' ? item.items.filter((i) => i !== moved) : [item];
        const says = parts.map((i) => (i.type === 'triple' ? signature(i.s, i.p, i.o) : textOf(i)));
        const sees = scoped ? whole : before;
        // a group that only held the moved triple goes with it
        if (says.length > 0)
          out.push({
            key: [item.type === 'group' ? item.kind : item.type, ...says].join('\n'),
            label:
              item.type === 'filter'
                ? 'A filter'
                : item.type === 'locked'
                  ? `The locked ${item.kind}`
                  : `The ${groupLabel(here)}`,
            levels: new Map(parts.flatMap(varsOf).map((v) => [v, sees.get(v) ?? 0])),
          });
      }
      if (item.type === 'group' && !negated(here))
        into(item, here, item.kind === 'optional' ? before : new Map());
      join(own, levelsOf(item, weak));
    }
  };
  if (p.root) into(p.root, [p.root], new Map());
  return out;
}

const textOf = (i: Item): string =>
  i.type === 'filter' || i.type === 'locked' || i.type === 'values' ? normalized(i.text) : '';

/**
 * Refuse a move of a triple after which something that stays reads a variable less surely
 * than before: a `MINUS` that no longer shares one removes nothing, and a filter or a
 * `BIND` fails without it. With `optional` the triple becomes optional, which may leave its
 * own variables unbound, but no more than an OPTIONAL in its place would.
 */
export function checkReaders(
  before: PatternOk,
  after: PatternOk,
  { triple }: Placed,
  optional = false,
) {
  const now = readers(after);
  for (const r of readers(before, triple, optional ? triple : undefined)) {
    const k = now.findIndex((x) => x.key === r.key);
    const levels = k < 0 ? undefined : now.splice(k, 1)[0].levels;
    for (const [v, l] of r.levels)
      if ((levels?.get(v) ?? 0) < l)
        throw new EditError(
          `${r.label} needs ?${v} from the edge where it stands. Move or delete that first`,
        );
  }
}

/** The item that a replacement of a triple in its own place follows: the rest of its
 * statement, or the item before it. */
export function placeAt({ triple, path, index }: Placed): Item | null {
  const g = last(path);
  return (
    g.items.findLast((i) => i.type === 'triple' && i.stmt === triple.stmt && i !== triple) ??
    g.items[index - 1] ??
    null
  );
}

/** The GRAPH of a triple's group that the triple joins when it moves into the graph `name`:
 * one with no item between them that uses a variable of the triple and depends on its
 * place. */
export function graphFor({ triple, path, index }: Placed, name: string) {
  const g = last(path);
  const binds = bindsOf(triple.s, triple.p, triple.o);
  return g.items.find((i, n): i is Item & { type: 'group' } => {
    if (i.type !== 'group' || i.graph?.text !== name) return false;
    const between = g.items.slice(Math.min(n, index) + 1, Math.max(n, index));
    return !between.some((x) => ordered(x) && varsOf(x).some((v) => binds.has(v)));
  });
}

/** Whether an item is a triples statement, editable or locked, without its `.`. */
function undotted(text: string, item: Item | undefined): boolean {
  if (!item || !(item.type === 'triple' || (item.type === 'locked' && item.kind === 'triples')))
    return false;
  const end = item.type === 'locked' ? (item.end ?? item.range.to) : item.range.to;
  return !text.slice(item.range.from, end).trimEnd().endsWith('.');
}

/**
 * The changes that put `fragment` (an item, such as `?s ex:p ?o .`) into group `g` on its
 * own line, after `after` (an item of `g`) or at the start of the group. A triple
 * statement before it without its `.` gets one, since triples need a `.` between them.
 */
export function insertItem(
  text: string,
  g: Group,
  after: Item | null,
  fragment: string,
  isTriple: boolean,
): Change[] {
  const indent = itemIndent(text, g);
  const changes: Change[] = [];
  let at: number;
  if (after) {
    let end = itemRange(after).to;
    if (after.type === 'triple' || (after.type === 'locked' && after.kind === 'triples')) {
      // a statement that ends without its `.` (which it holds), before a triple statement
      const token = after.type === 'locked' ? (after.end ?? end) : end;
      if (isTriple && undotted(text, after)) {
        if (token === end) changes.push({ from: end, to: end, insert: ' .' });
        // a locked statement's range runs over its trailing comment, which no byte may be
        // written into, so the `.` opens the new item's line instead
        else fragment = `. ${fragment}`;
      }
    } else if (after.dot) {
      // the `.` that follows another element, maybe after a comment or a line break
      end = after.dot.to;
    }
    at = lineTail(text, end);
  } else {
    at = lineTail(text, g.inner.from);
  }
  // what follows on the same line (another item, or the closing brace) goes on a line of
  // its own after the new item
  const line = /^[^\r\n]*/.exec(text.slice(at))![0];
  let after_ = '';
  if (line.trim() !== '') {
    const closing = at + line.length - line.trimStart().length >= g.inner.to;
    after_ = `\n${closing ? indentAt(text, g.range.from) : indent}`;
  }
  changes.push({ from: at, to: at, insert: `\n${indent}${fragment}${after_}` });
  return changes;
}

/** The range a triple's removal deletes from its statement (R2's named range). */
export function removalRange(text: string, placed: Placed): Range {
  const { triple, path } = placed;
  const g = path[path.length - 1];
  const siblings = g.items.filter(
    (i): i is Triple => i.type === 'triple' && i.stmt === triple.stmt,
  );
  if (siblings.length === 1) {
    // the whole statement, with its line when it is alone on it
    const r = triple.range;
    const end = lineTail(text, r.to);
    const start = blankBefore(text, r.from);
    if (start !== null && /^[ \t]*(\r?\n|$)/.test(text.slice(end))) return { from: start, to: end };
    return { from: r.from, to: r.to };
  }
  const entry = siblings.filter((t) => t.entry === triple.entry);
  if (entry.length > 1) {
    // one object of a `,` list
    const k = entry.indexOf(triple);
    if (k < entry.length - 1)
      return {
        from: triple.objectRange.from,
        to: entry[k + 1].objectRange.from,
      };
    return { from: entry[k - 1].oRange.to, to: triple.objectRange.to };
  }
  // one entry of a `;` list
  const entries = [...new Set(siblings.map((t) => t.entry))];
  const k = entries.indexOf(triple.entry);
  if (k < entries.length - 1) {
    const next = siblings.find((t) => t.entry === entries[k + 1])!;
    return { from: triple.entryRange.from, to: next.entryRange.from };
  }
  // the last entry: from the end of the one before (before its `;`)
  const prev = siblings.filter((t) => t.entry === entries[k - 1]);
  return {
    from: prev[prev.length - 1].objectRange.to,
    to: triple.entryRange.to,
  };
}

/** The text of a triple pattern as a statement on its own. */
export const statement = (s: string, p: string, o: string) => `${s} ${p} ${o} .`;

/** The edit that adds a triple, and the group it goes in. */
export type AddTriple = {
  kind: 'add';
  s: string;
  p: string;
  o: string;
  /** PREFIX lines to add first, for prefixed names the query does not declare */
  declare?: { prefix: string; iri: string }[];
  /** the key of the group it goes in, instead of its subject's */
  group?: string;
};

/** The edit that deletes a triple, or toggles OPTIONAL on it. The triple is named by the
 * id of its edge, which is resolved against the drawing of the text being edited, so an
 * edit never lands on another triple when the text moved since the selection. */
export type TripleEdit = { kind: 'delete' | 'optional'; edge: string };

export type Edit = AddTriple | TripleEdit;

/** Why an edit cannot be made. */
export class EditError extends Error {}

const IRIREF = String.raw`<[^<>"{}|^${'`'}\\\s]*>`;
// a prefixed name as SPARQL writes it: dots inside the prefix and the local part, not at
// their ends; escapes and odd characters are left to the strict parse of the result
const PNAME = String.raw`(?:[\p{L}](?:[\p{L}\p{N}_.\-]*[\p{L}\p{N}_\-])?)?:(?:[\p{L}\p{N}_:%\-](?:[\p{L}\p{N}_:%.\-]*[\p{L}\p{N}_:%\-])?)?`;
const TAG = String.raw`(@[a-zA-Z]+(-[a-zA-Z0-9]+)*|\^\^(${IRIREF}|${PNAME}))?`;
const IRI_RE = new RegExp(`^${IRIREF}$`);
const PNAME_RE = new RegExp(`^${PNAME}$`, 'u');
const DQ_RE = new RegExp(String.raw`^"([^"\\\n\r]|\\.)*"${TAG}$`, 'u');
const SQ_RE = new RegExp(String.raw`^'([^'\\\n\r]|\\.)*'${TAG}$`, 'u');

/** A term as it is written in a triple, checked: a variable, an IRI, a prefixed name, a
 * labelled blank node, `a` for a predicate, or a literal for an object, whose datatype is
 * exactly one IRI or prefixed name. */
export function checkTerm(text: string, role: 's' | 'p' | 'o'): string {
  const t = text.trim();
  const ok =
    /^[?$][\p{L}\p{N}_]+$/u.test(t) ||
    IRI_RE.test(t) ||
    PNAME_RE.test(t) ||
    (role !== 'p' && /^_:[\p{L}\p{N}_]+$/u.test(t)) ||
    (role === 'p' && t === 'a') ||
    (role === 'o' &&
      (DQ_RE.test(t) ||
        SQ_RE.test(t) ||
        /^[+-]?(\d+\.?\d*([eE][+-]?\d+)?|\.\d+([eE][+-]?\d+)?)$/.test(t) ||
        t === 'true' ||
        t === 'false'));
  if (!ok) {
    const what = role === 's' ? 'subject' : role === 'p' ? 'predicate' : 'object';
    throw new EditError(`"${t}" cannot be used as a ${what}`);
  }
  return t;
}

export type Prefixes = { prefix: string; iri: string }[];

/**
 * The dataset's prefixes a picked IRI may be written under: those whose names the query
 * does not declare, since the query's declaration of a name wins in its text.
 */
export function effectivePrefixes(query: Prefixes, dataset: Record<string, string>): Prefixes {
  const own = new Set(query.map((x) => x.prefix));
  return Object.entries(dataset)
    .filter(([prefix]) => !own.has(prefix))
    .map(([prefix, iri]) => ({ prefix, iri }));
}

/** The prefix of a prefixed name, or null for another term. */
export const prefixOf = (t: string): string | null =>
  !/^[?$_<"'+\-.\d]/.test(t) && PNAME_RE.test(t) ? t.slice(0, t.indexOf(':')) : null;

/** The prefixes a checked term uses: its own, or its datatype's (`"1"^^xsd:int`). */
export function prefixesIn(term: string): string[] {
  const own = prefixOf(term);
  if (own !== null) return [own];
  const dt = /\^\^([^<].*)$/u.exec(term)?.[1];
  const p = dt !== undefined ? prefixOf(dt) : null;
  return p !== null ? [p] : [];
}

/**
 * The PREFIX lines an add needs for its terms: each prefix they use that the query does
 * not declare and the dataset does, the empty prefix of `:p` included, once.
 */
export function missingPrefixes(
  terms: string[],
  p: PatternOk,
  dataset: Record<string, string>,
): Prefixes {
  const declared = new Set(p.prologue.prefixes.map((x) => x.prefix));
  const out: Prefixes = [];
  for (const t of terms)
    for (const prefix of prefixesIn(t.trim()))
      if (
        !declared.has(prefix) &&
        Object.hasOwn(dataset, prefix) &&
        !out.some((x) => x.prefix === prefix)
      )
        out.push({ prefix, iri: dataset[prefix] });
  return out;
}

/** The parts of an IRI reference (RFC 3986 §3), without normalization. */
function iriParts(iri: string) {
  const m =
    /^(?:([a-zA-Z][a-zA-Z0-9+.-]*):)?(?:\/\/([^/?#]*))?([^?#]*)(?:\?([^#]*))?(?:#(.*))?$/u.exec(
      iri,
    )!;
  return { scheme: m[1], authority: m[2], path: m[3], query: m[4], fragment: m[5] };
}

/** RFC 3986 §5.2.4. */
function removeDots(path: string): string {
  let input = path;
  let out = '';
  while (input) {
    if (input.startsWith('../')) input = input.slice(3);
    else if (input.startsWith('./')) input = input.slice(2);
    else if (input.startsWith('/./')) input = input.slice(2);
    else if (input === '/.') input = '/';
    else if (input.startsWith('/../') || input === '/..') {
      input = '/' + input.slice(input === '/..' ? 3 : 4);
      out = out.slice(0, Math.max(out.lastIndexOf('/'), 0));
    } else if (input === '.' || input === '..') input = '';
    else {
      const m = /^\/?[^/]*/.exec(input)![0];
      out += m;
      input = input.slice(m.length);
    }
  }
  return out;
}

/**
 * An IRI resolved against the query's BASE as the parser resolves it (RFC 3986 §5.2, as
 * oxiri does): no percent-encoding and no normalization of the host or port, which the
 * WHATWG `URL` would add.
 */
export function resolveIri(iri: string, base: string | null | undefined): string {
  if (!base) return iri;
  const r = iriParts(iri);
  if (r.scheme !== undefined) return iri;
  const b = iriParts(base);
  // a BASE that is not absolute resolves nothing, as in the reader
  if (b.scheme === undefined) return iri;
  let authority = b.authority;
  let path: string;
  let query = r.query;
  if (r.authority !== undefined) {
    authority = r.authority;
    path = removeDots(r.path);
  } else if (r.path === '') {
    path = b.path;
    if (query === undefined) query = b.query;
  } else if (r.path.startsWith('/')) path = removeDots(r.path);
  else {
    const merged =
      b.authority !== undefined && b.path === ''
        ? `/${r.path}`
        : b.path.slice(0, b.path.lastIndexOf('/') + 1) + r.path;
    path = removeDots(merged);
  }
  return (
    `${b.scheme}:` +
    (authority !== undefined ? `//${authority}` : '') +
    path +
    (query !== undefined ? `?${query}` : '') +
    (r.fragment !== undefined ? `#${r.fragment}` : '')
  );
}

/**
 * A checked term as the parse gives it: a variable's name, a blank node's label, a full
 * IRI (a prefixed name expanded under the query's prefixes and then `extra`, an IRI
 * resolved against BASE, `a` as rdf:type), or a literal as written.
 */
export function resolveTerm(t: string, p: PatternOk, extra: Prefixes = []): Term {
  const range = { from: 0, to: 0 };
  if (/^[?$]/.test(t)) return { kind: 'var', text: t, value: t.slice(1), range };
  if (t.startsWith('_:')) return { kind: 'bnode', text: t, value: t.slice(2), range };
  if (t === 'a') return { kind: 'iri', text: t, value: RDF_TYPE, range };
  if (t.startsWith('<'))
    return {
      kind: 'iri',
      text: t,
      value: resolveIri(t.slice(1, -1), p.prologue.base),
      range,
    };
  const prefix = prefixOf(t);
  if (prefix !== null) {
    // a later declaration of the same prefix wins, as in the parser
    const ns = [...p.prologue.prefixes, ...extra].filter((x) => x.prefix === prefix).pop();
    const local = t.slice(prefix.length + 1);
    return {
      kind: 'iri',
      text: t,
      value: (ns?.iri ?? `${prefix}:`) + local,
      range,
    };
  }
  return { kind: 'literal', text: t, value: t, range };
}

/**
 * The changes an edit makes to `text`, whose pattern is `p`:
 *
 * - `add` puts `s p o .` on a new line in the group that holds the subject's patterns
 *   (the root when none does), or in the group it names, after the last editable item and after a following locked
 *   block that uses a variable it binds (§4.2 rule 2);
 * - `delete` removes the triple from its statement: the object of a `,` list, the entry
 *   of a `;` list, or the statement with its line. A GRAPH, a branch of a UNION, a MINUS
 *   or a NOT EXISTS goes with its last triple, since an empty one means something else;
 * - `optional` moves the triple into `OPTIONAL { s p o . }` in its group, placed like a
 *   new triple but before a MINUS or a locked block that needs it, or back out of its
 *   OPTIONAL to right before it in the group around it, deleting the OPTIONAL when nothing
 *   else is left in it.
 */
export function edit(text: string, p: PatternOk, e: Edit): Change[] {
  if (!p.root) throw new EditError('this query has no WHERE group to edit');
  if (e.kind === 'add') {
    const s = checkTerm(e.s, 's');
    const pr = checkTerm(e.p, 'p');
    const o = checkTerm(e.o, 'o');
    const declare = declarations(p, e);
    // a prefixed name needs its prefix declared by the query or by the edit
    for (const prefix of [s, pr, o].flatMap(prefixesIn))
      if (
        !p.prologue.prefixes.some((x) => x.prefix === prefix) &&
        !declare.some((x) => x.prefix === prefix)
      )
        throw new EditError(`The prefix "${prefix}:" is not declared`);
    const subject = resolveTerm(s, p, declare);
    const binds = bindsOf(subject, resolveTerm(pr, p, declare), resolveTerm(o, p, declare));
    const g = last(targetOf(p, s, declare, e.group));
    const changes = insertItem(text, g, anchor(g, binds), statement(s, pr, o), true);
    for (const { prefix, iri } of declare)
      changes.push({ from: 0, to: 0, insert: `PREFIX ${prefix}: <${iri}>\n` });
    return changes;
  }
  const placed = resolveEdit(p, e.edge);
  if (!placed) throw new EditError('The pattern changed. Select the edge again');
  const { triple, path } = placed;
  const g = last(path);
  if (e.kind === 'delete') return removeTriple(text, placed);
  if (g.kind === 'optional') return moveOut(text, placed);
  if (negated(path)) throw new EditError(`Take the edge out of the ${groupLabel(path)} first`);
  const binds = bindsOf(triple.s, triple.p, triple.o);
  const words = statement(triple.s.text, triple.p.text, triple.o.text);
  const rest = new Set<Item>([triple]);
  let after = anchor(g, binds, rest);
  // the first item after it that reads a variable no other item before it surely binds
  const needs = g.items.find((item, n) => {
    if (n <= placed.index || !ordered(item)) return false;
    const given: Levels = new Map();
    for (const i of g.items.slice(0, n)) if (i !== triple) join(given, levelsOf(i));
    return varsOf(item).some((v) => binds.has(v) && given.get(v) !== 2);
  });
  if (needs) {
    // before what reads it, which nothing that joins with it may follow
    const n = g.items.indexOf(needs);
    if (g.items.slice(n + 1).some((i) => !ordered(i) && gives(i).some((v) => binds.has(v))))
      throw new EditError('A part that needs the edge stands before the rest of the pattern');
    after = g.items.slice(0, n).findLast((i) => i !== triple) ?? null;
  }
  // into an OPTIONAL at the end of its group
  return replaceIn(text, placed, after, `OPTIONAL { ${words} }`);
}

/** Move a triple out of the statement that holds it into `fragment`, an element of the same
 * group that follows `after`, another item of it, or starts the group. */
export function replaceIn(
  text: string,
  placed: Placed,
  after: Item | null,
  fragment: string,
): Change[] {
  const g = last(placed.path);
  return merge(removeTriple(text, placed, g), insertItem(text, g, after, fragment, false));
}

/** Move a triple out of its group into the one around it (around the union, for a branch),
 * with the group when nothing else is left in it. It takes the group's place or stands
 * right after it, so a `MINUS` that follows the group still sees it, but right before an
 * `OPTIONAL`, which reads what stands before it. */
export function moveOut(text: string, placed: Placed): Change[] {
  const { triple, path } = placed;
  const parentPath = path.slice(0, last(path).kind === 'union-branch' ? -2 : -1);
  const parent = last(parentPath);
  const child = path[parentPath.length] as Item & { type: 'group' };
  const empty = path.slice(parentPath.length).every((g) => g.items.length === 1);
  const after =
    empty || isOptional(path) ? (parent.items[parent.items.indexOf(child) - 1] ?? null) : child;
  const words = statement(triple.s.text, triple.p.text, triple.o.text);
  const changes = insertItem(text, parent, after, words, true);
  const dels = empty ? dropItem(text, parent, child, after) : removeTriple(text, placed, parent);
  return merge(dels, changes);
}

// -------------------------------------------------------------- removals ------

/** An item that is not a triple. */
type Element = Exclude<Item, Triple>;

/**
 * The deletions that remove an element from its group: its range, with its line when it is
 * alone on it, and the `.` after it. A statement before it that has no `.` gets one when a
 * statement follows, unless `after`, the item an insertion of the same edit follows, is
 * that statement.
 */
export function dropItem(text: string, g: Group, item: Element, after?: Item | null): Change[] {
  const out = optionalRemoval(text, item.range, item.dot);
  const k = g.items.indexOf(item);
  const prev = g.items[k - 1];
  const next = g.items[k + 1];
  const statementNext =
    next && (next.type === 'triple' || (next.type === 'locked' && next.kind === 'triples'));
  if (statementNext && undotted(text, prev) && prev !== after) {
    const to = prev.range.to;
    // no byte is written into a locked statement's range, which may end in a comment
    if (prev.type === 'locked' && (prev.end ?? to) !== to)
      out.push({ from: next.range.from, to: next.range.from, insert: '. ' });
    else out.unshift({ from: to, to, insert: ' .' });
  }
  return out;
}

/** The deletions that remove a branch from a union that keeps others, with the `UNION`
 * between it and its neighbour. Comments around the keyword stay. */
function dropBranch(text: string, union: Group, branch: Group): Change[] {
  const k = union.items.indexOf(branch as Item);
  const blank = (a: number, b: number) => /^\s*$/.test(text.slice(a, b));
  if (k > 0) {
    const word = branch.keyword!;
    const prev = union.items[k - 1].range.to;
    const from = blank(prev, word.from) ? prev : word.from;
    if (blank(word.to, branch.range.from)) return [{ from, to: branch.range.to, insert: '' }];
    return [
      { from, to: word.to, insert: '' },
      { ...branch.range, insert: '' },
    ];
  }
  const next = union.items[1] as Group;
  const word = next.keyword!;
  const to = blank(word.to, next.range.from) ? next.range.from : word.to;
  if (blank(branch.range.to, word.from)) return [{ from: branch.range.from, to, insert: '' }];
  return [
    { ...branch.range, insert: '' },
    { from: word.from, to, insert: '' },
  ];
}

/** The groups that go with their last item: an empty one is not neutral, since
 * `NOT EXISTS { }` never holds and an empty branch or GRAPH has solutions of its own. */
const HOLLOW: ReadonlySet<GroupKind> = new Set([
  'graph',
  'union',
  'union-branch',
  'minus',
  'not-exists',
]);

/** The deletions `own` that remove the item of the group `path` ends in, or those that
 * remove the group when the item is its last. The group `keep` stays. */
function removeFrom(text: string, path: Group[], own: () => Change[], keep?: Group): Change[] {
  const g = last(path);
  return g.items.length === 1 && g !== keep && HOLLOW.has(g.kind)
    ? removeGroup(text, path, keep)
    : own();
}

/** The deletions that remove the group a path ends in, with the groups it leaves empty. */
export function removeGroup(text: string, path: Group[], keep?: Group): Change[] {
  const around = path.slice(0, -1);
  const g = last(path);
  return removeFrom(
    text,
    around,
    () =>
      g.kind === 'union-branch'
        ? dropBranch(text, last(around), g)
        : dropItem(text, last(around), g as Element),
    keep,
  );
}

/** The deletions that remove an element, with the groups it leaves empty. */
export const removeElement = (text: string, path: Group[], item: Element): Change[] =>
  removeFrom(text, path, () => dropItem(text, last(path), item));

/** The deletions that remove a triple, with the groups it leaves empty but `keep`. */
export const removeTriple = (text: string, placed: Placed, keep?: Group): Change[] =>
  removeFrom(text, placed.path, () => [{ ...removalRange(text, placed), insert: '' }], keep);

/** The PREFIX lines an add makes: its declarations the query lacks, each prefix once. */
export function declarations(p: PatternOk, e: { declare?: Prefixes }): Prefixes {
  const out: Prefixes = [];
  for (const d of e.declare ?? [])
    if (
      !p.prologue.prefixes.some((x) => x.prefix === d.prefix) &&
      !out.some((x) => x.prefix === d.prefix)
    )
      out.push(d);
  return out;
}

/**
 * Whether an edge id taken from drawing `before` still names the same triple in `after`,
 * the drawing of the text after typing: the id must be in both, unambiguous in both (its
 * occurrence number moves when another copy of the same triple changes), and in the same
 * kind of group. Otherwise the selection is dropped and an edit is refused.
 */
export function stillNames(before: Drawing, after: Drawing, edge: string): boolean {
  const base = edge.slice(0, edge.lastIndexOf('|') + 1);
  const copies = (d: Drawing) => d.edges.filter((x) => x.id.startsWith(base) && x.triple);
  const a = copies(before);
  const b = copies(after);
  if (a.length !== 1 || b.length !== 1) return false;
  const place = (x: PEdge) => placeOf(x.triple!.path);
  return a[0].id === edge && b[0].id === edge && place(a[0]) === place(b[0]);
}

/**
 * The group an add goes in, as the path to it: the one that owns its subject (`owners`),
 * or null when nothing mentions it. A term matches when it resolves to the same term, or
 * when it is written the same way, which needs no resolution and so holds even for a
 * prefix only the add declares.
 */
export function homeOf(p: PatternOk, s: string, declare: Prefixes): Group[] | null {
  const own = owners(p);
  const home = own.get(termKey(resolveTerm(s, p, declare)));
  if (home) return home;
  for (const { triple } of triplesOf(p))
    for (const t of [triple.s, triple.o])
      if (t.kind !== 'literal' && t.text === s) return own.get(termKey(t)) ?? null;
  return null;
}

/** The group a new triple goes in: the one an edit names, else its subject's, else the
 * root. */
export function targetOf(p: PatternOk, s: string, declare: Prefixes, group?: string): Group[] {
  if (group === undefined) return homeOf(p, s, declare) ?? [p.root!];
  const named = groupsOf(p).find((x) => x.key === group);
  if (!named || named.group.kind === 'union')
    throw new EditError('The pattern changed. Select the group again');
  return named.path;
}

/** The triple whose edge has this id in the drawing of `p`. */
export function resolveEdit(p: PatternOk, edge: string): Placed | undefined {
  return drawing(p).edges.find((x) => x.id === edge)?.triple;
}

/** The deletions that remove an OPTIONAL: its range, with its line when alone on it and no
 * `.` follows on that line, and the `.` after it in its group as a deletion of its own,
 * which keeps a comment or line break between the two. */
export function optionalRemoval(text: string, r: Range, dot: Range | null | undefined): Change[] {
  const out: Change[] = [];
  const to = lineTail(text, r.to);
  const start = blankBefore(text, r.from);
  const dotOnLine = !!dot && !/[\r\n]/.test(text.slice(r.to, dot.from));
  if (dotOnLine) {
    // `OPTIONAL { … } .` with its line, or just the two
    const end = lineTail(text, dot!.to);
    if (start !== null && /^[ \t]*(\r?\n|$)/.test(text.slice(end)))
      out.push({ from: start, to: end, insert: '' });
    else out.push({ from: r.from, to: dot!.to, insert: '' });
    return out;
  }
  if (start !== null && /^[ \t]*(\r?\n|$)/.test(text.slice(to)))
    out.push({ from: start, to, insert: '' });
  else out.push({ from: r.from, to: r.to, insert: '' });
  if (dot) out.push({ from: dot.from, to: dot.to, insert: '' });
  return out;
}

/**
 * Deletions and insertions as one list of non-overlapping changes: an insertion inside a
 * deleted range moves to its end, where the deleted text was.
 */
export function merge(dels: Change | Change[], inserts: Change[]): Change[] {
  const list = Array.isArray(dels) ? dels : [dels];
  return [
    ...list,
    ...inserts.map((c) => {
      const d = list.find((d) => c.from > d.from && c.from < d.to);
      return d ? { ...c, from: d.to, to: d.to } : c;
    }),
  ];
}

/**
 * A triple by its terms as written, for comparing two parses (R3). The splices never
 * rewrite a term, and the only prologue change is a PREFIX line for a prefix the query did
 * not declare, so the same text means the same term on both sides, while resolved values
 * would differ for exactly the names that line declares.
 */
export function signature(s: { text: string }, p: { text: string }, o: { text: string }): string {
  return `${s.text} ${p.text} ${o.text}`;
}

/** The items of `a` beyond those of `b`, counting repeats. */
export function minus(a: string[], b: string[]): string[] {
  const left = new Map<string, number>();
  for (const x of b) left.set(x, (left.get(x) ?? 0) + 1);
  const out: string[] = [];
  for (const x of a) {
    const n = left.get(x) ?? 0;
    if (n > 0) left.set(x, n - 1);
    else out.push(x);
  }
  return out;
}

/** The triples of a pattern as `s p o|place`, for comparing two parses. With `exact`, the
 * place is the key of the group, which tells two branches of a union apart and stays the
 * same under an edit that adds or removes no group. */
export function tripleBag(p: PatternOk, exact = false): string[] {
  const keys = new Map(exact ? groupsOf(p).map((x) => [x.group as Group, x.key]) : []);
  return triplesOf(p)
    .map(({ triple: t, path }) => {
      const at = exact ? (keys.get(last(path)) ?? '') : placeOf(path);
      return `${signature(t.s, t.p, t.o)}|${at}`;
    })
    .sort();
}

/** The groups inside the root by their places. */
export const groupBag = (p: PatternOk): string[] =>
  groupsOf(p)
    .map((x) => placeOf(x.path))
    .sort();

/** The key of the group a path ends in, or `''` for the root. */
export const keyOfPath = (p: PatternOk, path: Group[]): string =>
  groupsOf(p).find((x) => x.group === last(path))?.key ?? '';

/**
 * Whether the parse after an edit agrees with the edit (R3): after `add` exactly one more
 * triple, with the edit's terms, in the group it goes in; after `delete` exactly that
 * triple fewer; after `optional` the same triples with that one moved in or out of an
 * OPTIONAL. The pane refuses an edit whose result does not agree.
 */
export function agrees(before: PatternOk, e: Edit, after: PatternOk): boolean {
  if (e.kind === 'add') {
    const s = e.s.trim();
    const want = signature({ text: s }, { text: e.p.trim() }, { text: e.o.trim() });
    const target = targetOf(before, s, declarations(before, e), e.group);
    const a = tripleBag(before, true);
    const b = tripleBag(after, true);
    const added = minus(b, a);
    return (
      minus(a, b).length === 0 &&
      added.length === 1 &&
      added[0] === `${want}|${keyOfPath(before, target)}` &&
      groupBag(before).join() === groupBag(after).join()
    );
  }
  const placed = resolveEdit(before, e.edge);
  if (!placed) return false;
  const a = tripleBag(before);
  const b = tripleBag(after);
  const added = minus(b, a);
  const removed = minus(a, b);
  const sig = signature(placed.triple.s, placed.triple.p, placed.triple.o);
  const place = placeOf(placed.path);
  if (removed.length !== 1 || removed[0] !== `${sig}|${place}`) return false;
  const grown = minus(groupBag(after), groupBag(before));
  if (e.kind === 'delete') return added.length === 0 && grown.length === 0;
  const optional = isOptional(placed.path);
  const now = optional
    ? placeOf(placed.path.slice(0, -1))
    : place
      ? `${place}/optional`
      : 'optional';
  return (
    added.length === 1 && added[0] === `${sig}|${now}` && grown.join() === (optional ? '' : now)
  );
}

/** The nodes and edges of a drawing, as an announcement ends. */
export const countsOf = (d: Drawing): string =>
  `${d.nodes.filter((n) => n.kind !== 'chip' && n.kind !== 'group').length} nodes, ${d.edges.filter((x) => x.style !== 'dotted').length} edges`;

/** What an edit is announced as: "Added ?person ex:worksFor ?org, 3 nodes, 2 edges". */
export function announcement(e: Edit, p: PatternOk, after: Drawing): string {
  const counts = countsOf(after);
  if (e.kind === 'add') return `Added ${e.s.trim()} ${e.p.trim()} ${e.o.trim()}, ${counts}`;
  const t = resolveEdit(p, e.edge)?.triple;
  const words = t ? `${t.s.text} ${t.p.text} ${t.o.text}` : 'the triple';
  if (e.kind === 'delete') return `Deleted ${words}, ${counts}`;
  return `Toggled optional on ${words}, ${counts}`;
}

/** The drawing caps of §4.6: above them the pane lists the patterns instead. */
export const CAPS = { triples: 300, locked: 100, nodes: 400 };

/** The texts the pane parses at most on every change (§4.6). */
export const MAX_TEXT = 256 * 1024;

/** Whether a drawing is over the caps. */
export function overCaps(p: PatternOk, d: Drawing): boolean {
  return (
    d.triples > CAPS.triples || lockedOf(p).length > CAPS.locked || d.nodes.length > CAPS.nodes
  );
}
