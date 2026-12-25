// The canvas edits of U08 beyond the splice core in `pattern.ts`: changing a predicate or
// its path, filters, renames, deleting a node or a locked block, several triples at once,
// the projection and modifiers, and the groups (GRAPH, UNION, MINUS, FILTER NOT EXISTS)
// and inline VALUES. Every edit is a function of the text,
// its pattern and the action, and gives a list of changes in the coordinates of the text
// before the edit, which the editor applies as one transaction (§4.3). `agreesWith` checks
// R3 for every kind on the parse of the result.

import { ChangeSet } from '@codemirror/state';
import {
  agrees,
  anchor,
  applyChanges,
  bindsOf,
  checkTerm,
  declarations,
  drawing,
  edit as coreEdit,
  EditError,
  filtersOf,
  groupBag,
  groupLabel,
  groupsOf,
  hash,
  checkReaders,
  gives,
  graphFor,
  homeOf,
  placeAt,
  insertItem,
  isOptional,
  itemIndent,
  keyOfPath,
  last,
  lockedKeys,
  lockedOf,
  lockedPlaced,
  merge,
  minus,
  moveOut,
  negated,
  normalized,
  owners,
  placeOf,
  prefixesIn,
  removeElement,
  removeGroup,
  removeTriple,
  replaceIn,
  resolveEdit,
  resolveTerm,
  signature,
  statement,
  targetOf,
  termKey,
  tripleBag,
  triplesOf,
  valuesOf,
  walk,
  type Change,
  type Edit,
  type Filter,
  type Group,
  type Item,
  type Locked,
  type PatternAnswer,
  type PatternOk,
  type Placed,
  type PlacedGroup,
  type Prefixes,
  type Range,
  type Triple,
} from './pattern';

/** A triple written by an edit, as its three terms. */
export type Words = { s: string; p: string; o: string };

export type Phase2Edit =
  /** the predicate of a triple replaced, by an IRI, a variable or a simple path */
  | { kind: 'predicate'; edge: string; p: string; declare?: Prefixes }
  /**
   * several triples added together, such as `?x a C` and the edge that uses `?x`; with
   * `root` they go to the WHERE group itself rather than the group of their subject, and
   * with `group` to the group of that key
   */
  | { kind: 'add-many'; triples: Words[]; declare?: Prefixes; root?: boolean; group?: string }
  /** `FILTER(expr)` after the last triple that binds `var` */
  | { kind: 'filter-add'; var: string; expr: string; declare?: Prefixes }
  | { kind: 'filter-edit'; filter: string; expr: string; declare?: Prefixes }
  | { kind: 'filter-delete'; filter: string }
  /** every occurrence of `?from` in the editable subset, and in locked blocks with `locked` */
  | { kind: 'rename'; from: string; to: string; locked: boolean }
  /** every triple that touches a node, and the filters left without a bound variable */
  | { kind: 'delete-node'; node: string }
  /** a locked block, after the person confirmed its text */
  | { kind: 'delete-locked'; block: string }
  | { kind: 'projection'; var: string; on: boolean }
  | { kind: 'distinct'; on: boolean }
  | { kind: 'limit' | 'offset'; value: number | null }
  /**
   * `VALUES ?var { … }` at the start of the WHERE group (U11 §2.4, **Use in query**), or
   * with `own` at the start of the group that owns the variable, where literals and
   * prefixed names are terms too
   */
  | { kind: 'values-add'; var: string; terms: string[]; own?: boolean; declare?: Prefixes };

/** The edits of the groups and of inline VALUES (Phase 3). */
export type Phase3Edit =
  /**
   * a triple moved into a `MINUS`, a `FILTER NOT EXISTS` or the `GRAPH` of a name in its
   * group, or `out` of its group into the one around it
   */
  | { kind: 'move'; edge: string; to: 'minus' | 'not-exists' | 'out' }
  | { kind: 'move'; edge: string; to: 'graph'; graph: string; declare?: Prefixes }
  /** a triple turned into `{ s p o . } UNION { s p2 o . }`, or a branch more beside it */
  | { kind: 'alternative'; edge: string; p: string; declare?: Prefixes }
  /** another branch beside the branch of a handle, with triples in it */
  | { kind: 'branch'; group: string; triples: Words[]; declare?: Prefixes }
  /** the IRI or variable of a GRAPH */
  | { kind: 'graph-name'; group: string; graph: string; declare?: Prefixes }
  /** a group with everything in it; one that holds a locked block is refused */
  | { kind: 'delete-group'; group: string }
  /** terms added to a VALUES, or the one at an index removed */
  | { kind: 'values-edit'; values: string; add: string[]; declare?: Prefixes }
  | { kind: 'values-edit'; values: string; remove: number }
  | { kind: 'values-delete'; values: string };

export type AnyEdit = Edit | Phase2Edit | Phase3Edit;

/** Parse a text, as the browser module does. */
export type Parse = (text: string) => PatternAnswer;

// ----------------------------------------------------------------- identities ------

/** The keys of the filters of a pattern in text order: `f:` a hash of the text and the
 * index among filters with that hash. */
export function filterKeys(
  p: PatternOk,
): { key: string; filter: Filter; group: Group; path: Group[] }[] {
  const seen = new Map<string, number>();
  return filtersOf(p).map(({ filter, group, path }) => {
    const h = hash(normalized(filter.text));
    const n = seen.get(h) ?? 0;
    seen.set(h, n + 1);
    return { key: `f:${h}:${n}`, filter, group, path };
  });
}

/** The locked blocks of the WHERE group with their keys, as the drawing keys them. */
export function lockedBlocks(
  p: PatternOk,
): { key: string; block: Locked & { type: 'locked' }; path: Group[] }[] {
  const inner = lockedPlaced(p);
  const keys = lockedKeys([...inner.map((x) => x.block), ...p.locked]);
  return inner.map((x, i) => ({ key: keys[i], ...x }));
}

/** The variables an item binds by itself, which one in a filter does not. */
function itemBinds(item: Item): string[] {
  switch (item.type) {
    case 'triple':
      return [...bindsOf(item.s, item.p, item.o)];
    case 'values':
      return [item.var];
    case 'group':
      return item.graph?.kind === 'var' ? [item.graph.value] : [];
    default:
      return [];
  }
}

/** The variables of the pattern in the order they first appear: in triples, in VALUES, as
 * the name of a GRAPH, and those locked blocks bind. A variable that only a MINUS or a NOT
 * EXISTS holds is not bound outside it, so it is not among them. */
export function patternVars(p: PatternOk): string[] {
  const out: string[] = [];
  const add = (v: string) => {
    if (!out.includes(v)) out.push(v);
  };
  const at: { at: number; v: string }[] = [];
  walk(p, (item, path) => {
    if (negated(path)) return;
    if (item.type === 'triple') {
      if (item.s.kind === 'var') at.push({ at: item.sRange.from, v: item.s.value });
      if (item.p.kind === 'var') at.push({ at: item.pRange.from, v: item.p.value });
      if (item.o.kind === 'var') at.push({ at: item.oRange.from, v: item.o.value });
    } else for (const v of itemBinds(item)) at.push({ at: item.range.from, v });
  });
  for (const b of lockedOf(p)) for (const v of b.binds ?? b.vars) at.push({ at: b.range.from, v });
  at.sort((a, b) => a.at - b.at).forEach((x) => add(x.v));
  return out;
}

/** The variables `SELECT *` projects: those of the pattern, then those a trailing
 * `VALUES` binds. */
export function starVars(p: PatternOk): string[] {
  const out = patternVars(p);
  for (const m of p.modifiers)
    if (m.kind === 'VALUES') for (const v of m.binds ?? m.vars) if (!out.includes(v)) out.push(v);
  return out;
}

const VARCHAR = /[\p{L}\p{N}_\u00B7\u0300-\u036F\u203F-\u2040]/u;
const IRIREF = /^<[^<>"{}|^`\\\s]*>/;

/**
 * The variable tokens of a text, with their ranges, and the text with its comments,
 * string literals and IRIs blanked out to spaces of the same length, so a search for
 * keywords or braces in the mask sees SPARQL tokens only. A variable is `?x` or `$x`
 * outside those, so `"?x"` or `# ?x` is not one.
 */
function scan(text: string): { vars: { name: string; from: number; to: number }[]; mask: string } {
  const vars: { name: string; from: number; to: number }[] = [];
  const mask = text.split('');
  const blank = (a: number, b: number) => {
    for (let k = a; k < Math.min(b, text.length); k++) if (mask[k] !== '\n') mask[k] = ' ';
  };
  let i = 0;
  // one code point at a time, so a letter beyond the BMP is part of a name, with the
  // offsets in UTF-16 units as the editor's are
  const at = (k: number) => String.fromCodePoint(text.codePointAt(k) ?? 0);
  while (i < text.length) {
    const c = text[i];
    if (c === '\\') {
      // an escape in a prefixed name, such as `ex:a\#b`, is not a comment
      blank(i, i + 2);
      i += 2;
    } else if (c === '#') {
      const a = i;
      while (i < text.length && text[i] !== '\n') i++;
      blank(a, i);
    } else if (c === '"' || c === "'") {
      const a = i;
      const long = text.startsWith(c.repeat(3), i);
      const close = long ? c.repeat(3) : c;
      i += close.length;
      while (i < text.length && !text.startsWith(close, i)) {
        if (text[i] === '\\') i++;
        else if (!long && text[i] === '\n') break;
        i++;
      }
      i += close.length;
      blank(a, i);
    } else if (c === '<') {
      const m = IRIREF.exec(text.slice(i, i + 4096));
      if (m) blank(i, i + m[0].length);
      i += m ? m[0].length : 1;
    } else if ((c === '?' || c === '$') && i + 1 < text.length && VARCHAR.test(at(i + 1))) {
      let j = i + 1;
      while (j < text.length && VARCHAR.test(at(j))) j += at(j).length;
      vars.push({ name: text.slice(i + 1, j), from: i, to: j });
      i = j;
    } else i++;
  }
  return { vars, mask: mask.join('') };
}

/** The variable tokens of a text, with their ranges (see `scan`). */
export function varTokens(text: string): { name: string; from: number; to: number }[] {
  return scan(text).vars;
}

/**
 * The variables of a filter's text outside its `EXISTS` and `NOT EXISTS` patterns: those it
 * reads from the solutions, where a variable inside such a pattern may be its own. The
 * keyword and the braces are found among SPARQL tokens, past comments and literals.
 */
export function outerFilterVars(text: string): string[] {
  const { vars, mask } = scan(text);
  const inner: [number, number][] = [];
  const re = /\bEXISTS\s*\{/giu;
  for (let m = re.exec(mask); m; m = re.exec(mask)) {
    let depth = 1;
    let j = m.index + m[0].length;
    for (; j < mask.length && depth > 0; j++)
      if (mask[j] === '{') depth++;
      else if (mask[j] === '}') depth--;
    inner.push([m.index, j]);
    re.lastIndex = j;
  }
  const out: string[] = [];
  for (const t of vars)
    if (!inner.some(([a, b]) => t.from >= a && t.from < b) && !out.includes(t.name))
      out.push(t.name);
  return out;
}

/** A text with the variable `from` renamed to `to`, as a token, nowhere else. */
function swapVar(text: string, from: string, to: string): string {
  let out = '';
  let at = 0;
  for (const t of varTokens(text))
    if (t.name === from) {
      out += text.slice(at, t.from + 1) + to;
      at = t.to;
    }
  return out + text.slice(at);
}

/** The variables triples, VALUES, GRAPHs or locked blocks bind, outside of MINUS and NOT
 * EXISTS. */
export function boundVars(p: PatternOk): Set<string> {
  const out = new Set<string>();
  walk(p, (item, path) => {
    if (!negated(path)) for (const v of itemBinds(item)) out.add(v);
  });
  for (const b of lockedOf(p)) for (const v of b.binds ?? b.vars) out.add(v);
  return out;
}

/**
 * The variables a locked block uses that nothing binds (§4.2 rule 4): mentioned by the
 * block, not bound by it, by a triple, a VALUES, a GRAPH or another block. A deletion on the canvas may
 * leave a block in this state, which the drawing marks.
 */
export function unboundUses(p: PatternOk, block: Locked): string[] {
  const own = new Set(block.binds ?? block.vars);
  const others = new Set<string>();
  walk(p, (item, path) => {
    if (!negated(path)) for (const v of itemBinds(item)) others.add(v);
  });
  for (const b of [...lockedOf(p), ...p.modifiers, ...p.locked])
    if (b !== block) for (const v of b.binds ?? []) others.add(v);
  for (const item of p.projection?.items ?? []) if (item.expression) others.add(item.var);
  return block.vars.filter((v) => !own.has(v) && !others.has(v));
}

// ---------------------------------------------------------------- checks ------

const VARNAME = /^[\p{L}\p{N}_][\p{L}\p{N}_·̀-ͯ‿-⁀]*$/u;

/** A variable name as a person types it, with or without `?`, checked. */
export function checkVarName(name: string): string {
  const n = name.trim().replace(/^[?$]/, '');
  if (!VARNAME.test(n)) throw new EditError(`"${name.trim()}" is not a variable name`);
  return n;
}

const PATH_STEP = String.raw`\^?(?:<[^<>"{}|^\x60\\\s]*>|(?:[\p{L}](?:[\p{L}\p{N}_.\-]*[\p{L}\p{N}_\-])?)?:(?:[\p{L}\p{N}_:%\-](?:[\p{L}\p{N}_:%.\-]*[\p{L}\p{N}_:%\-])?)?|a)(?:[+*?]|\{\d+(?:,\d*)?\})?`;
const PATH_RE = new RegExp(`^${PATH_STEP}(?:\\s*[/|]\\s*${PATH_STEP})*$`, 'u');

/** A predicate as the person types it: a term of `checkTerm`, or a simple path of IRIs
 * with `^`, `+`, `*`, `?`, `{n,m}`, `/` and `|`. Whether the canvas still edits the path
 * is left to the parse of the result (R3). */
export function checkPredicate(text: string): string {
  const t = text.trim();
  try {
    return checkTerm(t, 'p');
  } catch (e) {
    if (PATH_RE.test(t)) return t;
    throw e;
  }
}

/** The path forms of an IRI predicate the panel offers (§2.2 Path). */
export function pathForms(p: string): { label: string; text: string }[] {
  const base = p.replace(/^\^/, '').replace(/(?:[+*?]|\{\d+(?:,\d*)?\})$/, '');
  return [
    { label: 'one step', text: base },
    { label: 'one or more', text: `${base}+` },
    { label: 'zero or more', text: `${base}*` },
    { label: 'zero or one', text: `${base}?` },
    { label: 'inverse', text: `^${base}` },
  ];
}

/** The prefixes the terms of an edit use that neither the query nor its declarations
 * declare, refused with the first. */
function checkPrefixes(p: PatternOk, terms: string[], declare: Prefixes) {
  for (const prefix of terms.flatMap(prefixesIn).concat(terms.flatMap(pathPrefixes)))
    if (
      !p.prologue.prefixes.some((x) => x.prefix === prefix) &&
      !declare.some((x) => x.prefix === prefix)
    )
      throw new EditError(`The prefix "${prefix}:" is not declared`);
}

/** The prefixes of the prefixed names in a path or a filter's expression. */
export function pathPrefixes(text: string): string[] {
  const out: string[] = [];
  // strings and IRIs hold no prefixed names
  const bare = text.replace(/"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|<[^<>\s]*>/g, ' ');
  for (const m of bare.matchAll(
    /(?<![\p{L}\p{N}_?$:.-])([\p{L}](?:[\p{L}\p{N}_.-]*[\p{L}\p{N}_-])?)?:(?=[\p{L}\p{N}_:%]|\s|$)/gu,
  ))
    if (!out.includes(m[1] ?? '')) out.push(m[1] ?? '');
  return out;
}

const prefixLines = (declare: Prefixes): Change[] =>
  declare.map(({ prefix, iri }) => ({ from: 0, to: 0, insert: `PREFIX ${prefix}: <${iri}>\n` }));

// ------------------------------------------------------------------ edits ------

/**
 * The changes an edit makes to `text`, whose pattern is `p`. The kinds of the splice core
 * go to `edit` in `pattern.ts`. Deleting a node needs `parse`, since it deletes one triple
 * at a time and reads the pattern again between them, and the steps are composed into one
 * list of changes in the coordinates of `text`. With `parse`, an edit that moves an edge is
 * refused when something that stays would read the edge's variables less surely.
 */
export function editAny(text: string, p: PatternOk, e: AnyEdit, parse?: Parse): Change[] {
  const changes = changesOf(text, p, e, parse);
  if (parse && (e.kind === 'move' || e.kind === 'optional' || e.kind === 'alternative')) {
    const placed = resolveEdit(p, e.edge);
    const after = parse(applyChanges(text, changes));
    if (placed && after.ok)
      checkReaders(p, after, placed, e.kind === 'optional' && !isOptional(placed.path));
  }
  return changes;
}

function changesOf(text: string, p: PatternOk, e: AnyEdit, parse?: Parse): Change[] {
  switch (e.kind) {
    case 'add':
    case 'delete':
    case 'optional':
      return coreEdit(text, p, e);
    case 'add-many':
      return addMany(text, p, e);
    case 'predicate':
      return predicate(text, p, e);
    case 'filter-add':
      return filterAdd(text, p, e);
    case 'filter-edit': {
      const f = filterKeys(p).find((x) => x.key === e.filter);
      if (!f) throw new EditError('The pattern changed. Select the filter again');
      const declare = declarations(p, e);
      for (const prefix of pathPrefixes(e.expr)) checkDeclared(p, prefix, declare);
      return [
        { from: f.filter.range.from, to: f.filter.range.to, insert: `FILTER(${e.expr.trim()})` },
        ...prefixLines(declare),
      ];
    }
    case 'filter-delete': {
      const f = filterKeys(p).find((x) => x.key === e.filter);
      if (!f) throw new EditError('The pattern changed. Select the filter again');
      return removeElement(text, f.path, f.filter as Filter & { type: 'filter' });
    }
    case 'rename':
      return rename(text, p, e);
    case 'delete-locked': {
      const b = lockedBlocks(p).find((x) => x.key === e.block);
      if (!b) throw new EditError('The pattern changed. Select the block again');
      return removeElement(text, b.path, b.block);
    }
    case 'delete-node':
      if (!parse) throw new Error('deleting a node needs the parser');
      return deleteNode(text, p, e.node, parse);
    case 'projection':
      return projection(text, p, e.var, e.on);
    case 'distinct':
      return distinct(text, p, e.on);
    case 'limit':
    case 'offset':
      return modifier(text, p, e.kind, e.value);
    case 'values-add':
      return valuesAdd(text, p, e);
    case 'move':
      return move(text, p, e);
    case 'alternative':
      return alternative(text, p, e);
    case 'branch': {
      const union = unionOf(groupAt(p, e.group));
      const declare = declarations(p, e);
      const words = e.triples
        .map((t) => checkWords(p, t, declare))
        .map((w) => statement(w.s, w.p, w.o));
      if (words.length === 0) throw new EditError('nothing to add');
      return [...addBranch(union, `{ ${words.join(' ')} }`), ...prefixLines(declare)];
    }
    case 'graph-name': {
      const { group } = groupAt(p, e.group);
      if (!group.graph) throw new EditError('Only a GRAPH has a name');
      const declare = declarations(p, e);
      const name = checkGraph(p, e.graph, declare);
      if (name === group.graph.text) throw new EditError(`The graph is ${name} already`);
      const r = group.graph.range;
      return [{ from: r.from, to: r.to, insert: name }, ...prefixLines(declare)];
    }
    case 'delete-group': {
      const { group, path } = groupAt(p, e.group);
      if (lockedPlaced(p).some((x) => x.path.includes(group)))
        throw new EditError(`The ${groupLabel(path)} holds a locked block. Delete the block first`);
      if (filtersOf(p).some((x) => !x.filter.expr && x.path.includes(group)))
        throw new EditError(
          `The ${groupLabel(path)} holds a locked filter. Delete the filter first`,
        );
      return removeGroup(text, path);
    }
    case 'values-edit':
      return valuesEdit(text, p, e);
    case 'values-delete': {
      const { values, path } = valuesAt(p, e.values);
      return removeElement(text, path, values as Item & { type: 'values' });
    }
  }
}

// ----------------------------------------------------------- groups (Phase 3) ------

/** The group with a key. */
function groupAt(p: PatternOk, key: string): PlacedGroup {
  const g = groupsOf(p).find((x) => x.key === key);
  if (!g) throw new EditError('The pattern changed. Select the group again');
  return g;
}

function valuesAt(p: PatternOk, key: string) {
  const v = valuesOf(p).find((x) => x.key === key);
  if (!v) throw new EditError('The pattern changed. Select the values again');
  return v;
}

/** The union a branch belongs to. */
function unionOf({ path }: PlacedGroup): Group {
  if (last(path).kind !== 'union-branch') throw new EditError('Only a UNION has branches');
  return path[path.length - 2];
}

/** The terms of a new triple, checked. */
function checkWords(p: PatternOk, t: Words, declare: Prefixes): Words {
  const w = { s: checkTerm(t.s, 's'), p: checkPredicate(t.p), o: checkTerm(t.o, 'o') };
  checkPrefixes(p, [w.s, w.o], declare);
  for (const x of pathPrefixes(w.p)) checkDeclared(p, x, declare);
  return w;
}

/** The name of a GRAPH as the person types it, checked. */
function checkGraph(p: PatternOk, name: string, declare: Prefixes): string {
  const n = name.trim();
  try {
    checkTerm(n, 's');
  } catch {
    throw new EditError(`"${n}" cannot name a graph`);
  }
  if (n.startsWith('_:')) throw new EditError('A blank node cannot name a graph');
  checkPrefixes(p, [n], declare);
  return n;
}

const addBranch = (union: Group, branch: string): Change[] => [
  { from: union.range.to, to: union.range.to, insert: ` UNION ${branch}` },
];

function move(text: string, p: PatternOk, e: Phase3Edit & { kind: 'move' }): Change[] {
  const placed = resolveEdit(p, e.edge);
  if (!placed) throw new EditError('The pattern changed. Select the edge again');
  const { triple, path } = placed;
  const g = last(path);
  if (e.to === 'out') {
    if (path.length === 1) throw new EditError('The edge is in the WHERE group already');
    return moveOut(text, placed);
  }
  if (negated(path) || isOptional(path))
    throw new EditError(`Take the edge out of the ${groupLabel(path)} first`);
  const binds = bindsOf(triple.s, triple.p, triple.o);
  const words = statement(triple.s.text, triple.p.text, triple.o.text);
  if (e.to === 'graph') {
    if (path.some((x) => x.kind === 'graph')) throw new EditError('The edge is in a GRAPH already');
    const declare = declarations(p, e);
    const name = checkGraph(p, e.graph, declare);
    const there = graphFor(placed, name);
    const changes = there
      ? merge(
          removeTriple(text, placed, g),
          insertItem(text, there, anchor(there, binds), words, true),
        )
      : replaceIn(text, placed, placeAt(placed), `GRAPH ${name} { ${words} }`);
    return [...changes, ...prefixLines(declare)];
  }
  const word = e.to === 'minus' ? 'MINUS' : 'NOT EXISTS';
  const others = g.items.filter((i) => i !== triple);
  const given = new Set(others.flatMap(gives));
  // without a shared variable a MINUS removes nothing, and a NOT EXISTS keeps or removes
  // every solution at once
  if (![...binds].some((v) => given.has(v)))
    throw new EditError(`${word} needs a variable that the rest of the pattern binds too`);
  return e.to === 'minus'
    ? // it takes away from what stands before it, so it goes last
      replaceIn(text, placed, others.at(-1) ?? null, `MINUS { ${words} }`)
    : replaceIn(
        text,
        placed,
        anchor(g, binds, new Set([triple])),
        `FILTER NOT EXISTS { ${words} }`,
      );
}

function alternative(
  text: string,
  p: PatternOk,
  e: { edge: string; p: string; declare?: Prefixes },
): Change[] {
  const placed = resolveEdit(p, e.edge);
  if (!placed) throw new EditError('The pattern changed. Select the edge again');
  const { triple, path } = placed;
  const declare = declarations(p, e);
  const w = checkWords(p, { s: triple.s.text, p: e.p, o: triple.o.text }, declare);
  if (w.p === triple.p.text) throw new EditError(`The predicate is ${w.p} already`);
  const other = `{ ${statement(w.s, w.p, w.o)} }`;
  if (negated(path) || isOptional(path))
    throw new EditError(`Take the edge out of the ${groupLabel(path)} first`);
  const g = last(path);
  if (g.kind === 'union-branch') {
    if (g.items.length > 1)
      throw new EditError(
        'The branch holds more than this edge. Add another branch from its handle instead',
      );
    return [...addBranch(path[path.length - 2], other), ...prefixLines(declare)];
  }
  if (path.some((x) => x.kind === 'union'))
    throw new EditError('The canvas does not nest a UNION in a UNION');
  const own = `{ ${statement(triple.s.text, triple.p.text, triple.o.text)} }`;
  return [
    ...replaceIn(text, placed, placeAt(placed), `${own} UNION ${other}`),
    ...prefixLines(declare),
  ];
}

// ----------------------------------------------------------- VALUES (Phase 3) ------

/** The most terms of a VALUES the canvas edits: a longer one is a locked block. */
export const MAX_VALUES = 1000;

/** The terms of a VALUES as the person types them, checked. */
function checkValues(p: PatternOk, terms: string[], declare: Prefixes): string[] {
  const out = terms.map((t) => t.trim());
  for (const t of out) {
    try {
      checkTerm(t, 'o');
    } catch {
      throw new EditError(`"${t}" cannot be a value`);
    }
    if (/^(?:[?$]|_:)/.test(t)) throw new EditError(`"${t}" cannot be a value`);
  }
  checkPrefixes(p, out, declare);
  return out;
}

function valuesEdit(text: string, p: PatternOk, e: Phase3Edit & { kind: 'values-edit' }): Change[] {
  const { values } = valuesAt(p, e.values);
  const { terms, rows, inner } = values;
  if ('remove' in e) {
    const term = terms[e.remove];
    if (!term) throw new EditError('The pattern changed. Select the values again');
    if (terms.length === 1)
      throw new EditError('A VALUES without values matches nothing. Delete the block instead');
    // with the spaces to its neighbour; a comment between them stays
    const { from, to } = term.range;
    const near =
      e.remove > 0 ? { from: terms[e.remove - 1].range.to, to } : { from, to: terms[1].range.from };
    const gap = text.slice(near.from, from) + text.slice(to, near.to);
    return [{ ...(/^\s*$/.test(gap) ? near : { from, to }), insert: '' }];
  }
  if (e.add.length === 0) throw new EditError('nothing to add');
  if (terms.length + e.add.length > MAX_VALUES)
    throw new EditError(`The canvas edits a VALUES of ${MAX_VALUES} terms at most`);
  const declare = declarations(p, e);
  const add = checkValues(p, e.add, declare).map((t) => (rows ? `(${t})` : t));
  const at = terms.at(-1)?.range.to ?? inner.from;
  return [{ from: at, to: at, insert: ` ${add.join(' ')}` }, ...prefixLines(declare)];
}

/** Terms a line of a written `VALUES` block holds. */
const VALUES_PER_LINE = 6;

/** The text of a `VALUES` block over `terms`, a line per few terms in a long one. */
export function valuesBlock(v: string, terms: string[], indent: string): string {
  if (terms.length <= VALUES_PER_LINE) return `VALUES ?${v} { ${terms.join(' ')} }`;
  const lines: string[] = [];
  for (let i = 0; i < terms.length; i += VALUES_PER_LINE)
    lines.push(`${indent}  ${terms.slice(i, i + VALUES_PER_LINE).join(' ')}`);
  return `VALUES ?${v} {\n${lines.join('\n')}\n${indent}}`;
}

/** The group a new VALUES goes in: the WHERE group, or with `own` the variable's. */
function valuesHome(p: PatternOk, e: { var: string; own?: boolean }): Group[] {
  const root = [p.root!];
  return e.own ? (owners(p).get(`v:${e.var.trim().replace(/^[?$]/, '')}`) ?? root) : root;
}

function valuesAdd(
  text: string,
  p: PatternOk,
  e: { var: string; terms: string[]; own?: boolean; declare?: Prefixes },
): Change[] {
  if (!p.root) throw new EditError('this query has no WHERE group to edit');
  const v = checkVarName(e.var);
  if (e.terms.length === 0) throw new EditError('nothing to add');
  const declare = declarations(p, e);
  if (e.own) checkValues(p, e.terms, declare);
  else
    for (const t of e.terms)
      if (!/^<[^<>"{}|^`\\\s]*>$/.test(t)) throw new EditError(`${t} is not an IRI`);
  if (e.terms.length > MAX_VALUES)
    throw new EditError(`The canvas writes a VALUES of ${MAX_VALUES} terms at most`);
  const path = valuesHome(p, e);
  if (negated(path) || isOptional(path))
    throw new EditError(`The canvas adds no VALUES to a group in ${groupLabel(path)}`);
  // first in the group, so the block seeds the joins of the patterns after it
  const g = last(path);
  const block = valuesBlock(
    v,
    e.terms.map((t) => t.trim()),
    itemIndent(text, g),
  );
  return [...insertItem(text, g, null, block, false), ...prefixLines(declare)];
}

function checkDeclared(p: PatternOk, prefix: string, declare: Prefixes) {
  if (
    !p.prologue.prefixes.some((x) => x.prefix === prefix) &&
    !declare.some((x) => x.prefix === prefix)
  )
    throw new EditError(`The prefix "${prefix}:" is not declared`);
}

/** The group an add of several triples goes in: the one it names, or the group of the first
 * subject that has patterns, as one add would choose, so an edge from a node in an OPTIONAL
 * takes the class triple of a new target with it. */
function manyHome(
  p: PatternOk,
  e: { triples: Words[]; root?: boolean; group?: string },
  declare: Prefixes,
): Group[] {
  if (e.group !== undefined) return targetOf(p, '', declare, e.group);
  const home = e.root
    ? undefined
    : e.triples.map((w) => homeOf(p, w.s.trim(), declare)).find((h) => !!h);
  return home ?? [p.root!];
}

function addMany(
  text: string,
  p: PatternOk,
  e: { triples: Words[]; declare?: Prefixes; root?: boolean; group?: string },
): Change[] {
  if (!p.root) throw new EditError('this query has no WHERE group to edit');
  if (e.triples.length === 0) throw new EditError('nothing to add');
  const declare = declarations(p, e);
  const words = e.triples.map((t) => checkWords(p, t, declare));
  const g = last(manyHome(p, e, declare));
  const binds = new Set<string>();
  for (const w of words)
    for (const v of bindsOf(
      resolveTerm(w.s, p, declare),
      w.p.startsWith('?') || w.p.startsWith('$')
        ? { kind: 'var', value: w.p.slice(1) }
        : { kind: 'iri', value: w.p },
      resolveTerm(w.o, p, declare),
    ))
      binds.add(v);
  const lines = words.map((w) => statement(w.s, w.p, w.o));
  const fragment = lines.join(`\n${itemIndent(text, g)}`);
  return [...insertItem(text, g, anchor(g, binds), fragment, true), ...prefixLines(declare)];
}

function predicate(
  text: string,
  p: PatternOk,
  e: { edge: string; p: string; declare?: Prefixes },
): Change[] {
  const placed = resolveEdit(p, e.edge);
  if (!placed) throw new EditError('The pattern changed. Select the edge again');
  const np = checkPredicate(e.p);
  const declare = declarations(p, e);
  for (const x of [...prefixesIn(np), ...pathPrefixes(np)]) checkDeclared(p, x, declare);
  const { triple, path } = placed;
  if (np === triple.p.text) throw new EditError(`The predicate is ${np} already`);
  const g = path[path.length - 1];
  const entry = g.items.filter(
    (i): i is Triple => i.type === 'triple' && i.stmt === triple.stmt && i.entry === triple.entry,
  );
  if (entry.length === 1)
    return [
      { from: triple.pRange.from, to: triple.pRange.to, insert: np },
      ...prefixLines(declare),
    ];
  // one object of a `,` list: it leaves the list and gets an entry of its own after it
  const k = entry.indexOf(triple);
  const del: Change =
    k < entry.length - 1
      ? { from: triple.objectRange.from, to: entry[k + 1].objectRange.from, insert: '' }
      : { from: entry[k - 1].oRange.to, to: triple.objectRange.to, insert: '' };
  const end = entry[entry.length - 1].oRange.to;
  return merge(del, [
    { from: end, to: end, insert: ` ; ${np} ${triple.o.text}` },
    ...prefixLines(declare),
  ]);
}

function filterAdd(
  text: string,
  p: PatternOk,
  e: { var: string; expr: string; declare?: Prefixes },
): Change[] {
  const v = checkVarName(e.var);
  const declare = declarations(p, e);
  for (const x of pathPrefixes(e.expr)) checkDeclared(p, x, declare);
  // after the last item that binds the variable in the group that owns it, where the
  // drawing places the node
  const path = owners(p).get(`v:${v}`);
  const items = path ? last(path).items : [];
  const item =
    items.findLast((i) => i.type !== 'group' && givesVar(i, v)) ??
    items.findLast((i) => givesVar(i, v));
  if (!path || !item)
    throw new EditError(`No triple binds ?${v}, so a filter on it has nothing to test`);
  if (negated(path))
    throw new EditError(`?${v} is only in a ${groupLabel(path)}, which holds triples alone`);
  return [
    ...insertItem(text, last(path), item, `FILTER(${e.expr.trim()})`, false),
    ...prefixLines(declare),
  ];
}

/** Whether an editable item, or an editable item inside it, binds `?v`. */
const givesVar = (item: Item, v: string): boolean =>
  itemBinds(item).includes(v) ||
  (item.type === 'group' &&
    item.kind !== 'minus' &&
    item.kind !== 'not-exists' &&
    item.items.some((i) => givesVar(i, v)));

/** The occurrences a rename changes: those of the editable subset, and with `locked` those
 * in locked blocks, modifiers, the clauses outside WHERE and projection expressions. */
export function renameReach(
  p: PatternOk,
  from: string,
): { editable: Range[]; locked: { text: string; ranges: Range[] }[] } {
  const editable: Range[] = [];
  const add = (r: Range) => {
    if (!editable.some((x) => x.from === r.from)) editable.push(r);
  };
  for (const { triple: t } of triplesOf(p)) {
    if (t.s.kind === 'var' && t.s.value === from) add(t.sRange);
    if (t.o.kind === 'var' && t.o.value === from) add(t.oRange);
    if (t.p.kind === 'var' && t.p.value === from) add(t.pRange);
  }
  walk(p, (item) => {
    if (item.type === 'values' && item.var === from) add(item.varRange);
    if (item.type === 'group' && item.graph?.kind === 'var' && item.graph.value === from)
      add(item.graph.range);
  });
  for (const { filter } of filtersOf(p))
    if (filter.expr) for (const r of filter.varRefs ?? []) if (r.name === from) add(r.range);
  for (const item of p.projection?.items ?? [])
    if (!item.expression && item.var === from) add(item.range);
  const locked: { text: string; ranges: Range[] }[] = [];
  const blocks: { text: string; refs: { name: string; range: Range }[] }[] = [
    ...filtersOf(p)
      .filter(({ filter }) => !filter.expr)
      .map(({ filter }) => ({ text: filter.text, refs: filter.varRefs ?? [] })),
    ...[...lockedOf(p), ...p.modifiers, ...p.locked].map((b) => ({
      text: b.text,
      refs: b.varRefs ?? [],
    })),
    ...(p.projection?.items ?? [])
      .filter((i) => i.expression)
      .map((i) => ({ text: '', refs: i.varRefs })),
  ];
  for (const b of blocks) {
    const ranges = b.refs.filter((r) => r.name === from).map((r) => r.range);
    if (ranges.length) locked.push({ text: b.text, ranges });
  }
  return { editable, locked };
}

function rename(
  text: string,
  p: PatternOk,
  e: { from: string; to: string; locked: boolean },
): Change[] {
  const from = checkVarName(e.from);
  const to = checkVarName(e.to);
  if (from === to) throw new EditError('That is the same name');
  // every variable of the whole query, projection, modifiers and clauses outside WHERE
  // included, since a rename onto any of them would merge two variables
  if (varTokens(text).some((t) => t.name === to))
    throw new EditError(`?${to} is already in the query`);
  const reach = renameReach(p, from);
  const ranges = [...reach.editable, ...(e.locked ? reach.locked.flatMap((b) => b.ranges) : [])];
  if (ranges.length === 0) throw new EditError(`?${from} is not in the pattern`);
  // a token keeps its sigil, `?` or `$`
  return ranges.map((r) => ({ from: r.from + 1, to: r.to, insert: to }));
}

/** The node keys of a triple's ends, as the drawing keys them. */
function touches(t: Placed, node: string, p: PatternOk): boolean {
  if (termKey(t.triple.s) === node) return true;
  if (t.triple.o.kind !== 'literal') return termKey(t.triple.o) === node;
  // a literal's key holds its occurrence: find it through the drawing
  return drawing(p).edges.some((x) => x.triple?.triple === t.triple && x.target === node);
}

function deleteNode(text: string, p: PatternOk, node: string, parse: Parse): Change[] {
  let cur = text;
  let q = p;
  let set: ChangeSet | null = null;
  const step = (changes: Change[]) => {
    const cs = ChangeSet.of(
      changes.map((c) => ({ from: c.from, to: c.to, insert: c.insert })),
      cur.length,
    );
    set = set ? set.compose(cs) : cs;
    cur = applyChanges(cur, changes);
    const a = parse(cur);
    if (!a.ok) throw new EditError(`Deleting the node would break the query: ${a.error}`);
    q = a;
  };
  const v = node.startsWith('v:') ? node.slice(2) : null;
  if (
    v !== null &&
    groupsOf(p).some((g) => g.group.graph?.kind === 'var' && g.group.graph.value === v)
  )
    throw new EditError(`?${v} names a GRAPH. Rename or delete the GRAPH first`);
  const touched = triplesOf(p).filter((t) => touches(t, node, p));
  const values = (q: PatternOk) => valuesOf(q).find((x) => x.values.var === v);
  if (touched.length === 0 && !values(p)) throw new EditError('No triple uses that node');
  if (node.startsWith('l:')) {
    // a literal is the object of one triple, and the keys of the literals after it
    // renumber once it goes, so it is removed once and not looked up again
    step(removeTriple(cur, touched[0]));
  } else {
    for (let i = 0; i < 1000; i++) {
      const t = triplesOf(q).find((x) => touches(x, node, q));
      if (!t) break;
      // the same removal as an edge's, for a class subtitle too
      step(removeTriple(cur, t));
    }
    for (let x = values(q); x; x = values(q))
      step(removeElement(cur, x.path, x.values as Item & { type: 'values' }));
  }
  // the understood filters left testing a variable that the deleted triples bound and
  // nothing binds now; a locked filter stays, for its own confirmed deletion (§4.2)
  const was = boundVars(p);
  for (let i = 0; i < 1000; i++) {
    const bound = boundVars(q);
    const f = filterKeys(q).find(
      ({ filter }) => !!filter.expr && filter.vars.some((x) => was.has(x) && !bound.has(x)),
    );
    if (!f) break;
    step(removeElement(cur, f.path, f.filter as Filter & { type: 'filter' }));
  }
  const out: Change[] = [];
  (set as ChangeSet | null)?.iterChanges((fromA, toA, _fromB, _toB, inserted) =>
    out.push({ from: fromA, to: toA, insert: inserted.toString() }),
  );
  return out;
}

function projection(text: string, p: PatternOk, v: string, on: boolean): Change[] {
  const pr = p.projection;
  if (!pr || !pr.keyword) throw new EditError('Only a SELECT query has a projection to change');
  const name = checkVarName(v);
  if (pr.star) {
    if (on) throw new EditError(`?${name} is already projected by *`);
    const rest = starVars(p).filter((x) => x !== name);
    if (rest.length === 0) throw new EditError('A query projects at least one variable');
    const star = pr.starRange!;
    return [{ from: star.from, to: star.to, insert: rest.map((x) => `?${x}`).join(' ') }];
  }
  const items = pr.items ?? [];
  if (on) {
    if (items.some((i) => i.var === name)) throw new EditError(`?${name} is already projected`);
    const end = items.length
      ? items[items.length - 1].range.to
      : (pr.distinctRange ?? pr.keyword).to;
    return [{ from: end, to: end, insert: ` ?${name}` }];
  }
  const k = items.findIndex((i) => i.var === name && !i.expression);
  if (k < 0) throw new EditError(`?${name} is not projected as a plain variable`);
  if (items.length === 1) throw new EditError('A query projects at least one variable');
  // the item with the whitespace before it, or after it for the first; a comment
  // between items stays, and then only the item and the spaces after it go
  const item = items[k].range;
  const gap =
    k > 0
      ? { from: items[k - 1].range.to, to: item.from }
      : { from: item.to, to: items[1].range.from };
  if (/^\s*$/.test(text.slice(gap.from, gap.to)))
    return [
      k > 0
        ? { from: gap.from, to: item.to, insert: '' }
        : { from: item.from, to: gap.to, insert: '' },
    ];
  const spaces = /^[ \t]*/.exec(text.slice(item.to))![0].length;
  return [{ from: item.from, to: item.to + spaces, insert: '' }];
}

function distinct(text: string, p: PatternOk, on: boolean): Change[] {
  const pr = p.projection;
  if (!pr || !pr.keyword) throw new EditError('Only a SELECT query has DISTINCT');
  if (on) {
    if (pr.distinctRange) throw new EditError('The query is DISTINCT already');
    return [{ from: pr.keyword.to, to: pr.keyword.to, insert: ' DISTINCT' }];
  }
  const r = pr.distinctRange;
  if (!r || !pr.distinct) throw new EditError('The query is not DISTINCT');
  const spaces = /^[ \t]*/.exec(text.slice(r.to))![0].length;
  return [{ from: r.from, to: r.to + spaces, insert: '' }];
}

function modifier(
  text: string,
  p: PatternOk,
  kind: 'limit' | 'offset',
  value: number | null,
): Change[] {
  const word = kind.toUpperCase();
  if (value !== null && (!Number.isSafeInteger(value) || value < 0))
    throw new EditError(`${word} takes a whole number`);
  const cur = p[kind];
  if (cur) {
    if (value === null) {
      // the clause with the spaces or line break before it
      const before = /[ \t]*(\r?\n)?[ \t]*$/.exec(text.slice(0, cur.range.from))![0].length;
      return [{ from: cur.range.from - before, to: cur.range.to, insert: '' }];
    }
    return [{ from: cur.range.from, to: cur.range.to, insert: `${word} ${value}` }];
  }
  if (value === null) throw new EditError(`The query has no ${word}`);
  if (!p.root) throw new EditError('This query has no WHERE group');
  // after the group, GROUP BY, HAVING, ORDER BY and the other number, before a VALUES
  let at = p.root.range.to;
  for (const m of p.modifiers) if (m.kind !== 'VALUES') at = Math.max(at, m.range.to);
  for (const x of [p.limit, p.offset]) if (x) at = Math.max(at, x.range.to);
  return [{ from: at, to: at, insert: `\n${word} ${value}` }];
}

// -------------------------------------------------------------- agreement ------

/**
 * Whether the parse after an edit agrees with it (R3) for every kind: the triples, the
 * filters and the locked blocks are those of the parse before, changed exactly as the
 * edit says, and the projection and modifiers likewise.
 */
export function agreesWith(before: PatternOk, e: AnyEdit, after: PatternOk): boolean {
  // the group of a triple by its key, for the edits that keep every group, and by its place
  // for those that add or remove one
  const triples = (q: PatternOk) => tripleBag(q, true);
  const placed = (q: PatternOk) => tripleBag(q);
  const filters = (q: PatternOk) =>
    filtersOf(q)
      .map(({ filter }) => normalized(filter.text))
      .sort();
  const locked = (q: PatternOk) =>
    lockedOf(q)
      .map((b) => b.text)
      .sort();
  const values = (q: PatternOk) =>
    valuesOf(q)
      .map(({ values: v, path }) =>
        valuesText(
          v.var,
          v.terms.map((t) => t.text),
          path,
        ),
      )
      .sort();
  const eq = (a: string[], b: string[]) => a.length === b.length && a.every((x, i) => x === b[i]);
  const same = (pick: (q: PatternOk) => string[]) => eq(pick(before), pick(after));
  const sameMods = () =>
    eq(
      [before.limit?.value, before.offset?.value].map(String),
      [after.limit?.value, after.offset?.value].map(String),
    ) &&
    eq(
      before.modifiers.map((m) => m.text),
      after.modifiers.map((m) => m.text),
    );
  const sameProj = () =>
    JSON.stringify([
      before.projection?.vars,
      before.projection?.star,
      before.projection?.distinct,
    ]) ===
    JSON.stringify([after.projection?.vars, after.projection?.star, after.projection?.distinct]);
  const rest = () => sameMods() && sameProj();
  // what most edits leave alone
  const others = () => same(filters) && same(locked) && same(values) && rest();
  // the groups an edit adds, and that it removes none
  const grown = (want: string[]) =>
    eq(minus(groupBag(after), groupBag(before)).sort(), [...want].sort()) &&
    minus(groupBag(before), groupBag(after)).length === 0;
  // the triples an edit removes and adds, as `s p o|place`
  const swapped = (old: string[], now: string[]) =>
    eq(minus(placed(before), placed(after)).sort(), [...old].sort()) &&
    eq(minus(placed(after), placed(before)).sort(), [...now].sort());
  const sig = (t: Triple) => signature(t.s, t.p, t.o);
  switch (e.kind) {
    case 'add':
    case 'delete':
    case 'optional':
      return agrees(before, e, after) && sameLocked(before, after) && others();
    case 'add-many': {
      const want = e.triples.map((w) =>
        signature({ text: w.s.trim() }, { text: w.p.trim() }, { text: w.o.trim() }),
      );
      const at = keyOfPath(before, manyHome(before, e, declarations(before, e)));
      return (
        minus(triples(before), triples(after)).length === 0 &&
        eq(minus(triples(after), triples(before)).sort(), want.map((x) => `${x}|${at}`).sort()) &&
        grown([]) &&
        others()
      );
    }
    case 'predicate': {
      const t = resolveEdit(before, e.edge);
      if (!t) return false;
      const at = keyOfPath(before, t.path);
      const now = signature(t.triple.s, { text: e.p.trim() }, t.triple.o);
      return (
        eq(minus(triples(before), triples(after)), [`${sig(t.triple)}|${at}`]) &&
        eq(minus(triples(after), triples(before)), [`${now}|${at}`]) &&
        others()
      );
    }
    case 'filter-add':
    case 'filter-edit':
    case 'filter-delete': {
      const b = filters(before);
      const a = filters(after);
      const text = e.kind === 'filter-delete' ? null : normalized(`FILTER(${e.expr.trim()})`);
      const old =
        e.kind === 'filter-add'
          ? null
          : (filterKeys(before).find((x) => x.key === e.filter)?.filter.text ?? '');
      const removed = minus(b, a);
      const added = minus(a, b);
      const ok =
        eq(removed, old === null ? [] : [normalized(old)]) &&
        eq(added, text === null ? [] : [text]);
      // a new filter sits in the group that owns its variable
      if (e.kind === 'filter-add' && ok) {
        const home = owners(before).get(`v:${e.var.replace(/^[?$]/, '')}`);
        // the filters with their groups, so an older identical filter elsewhere is not
        // taken for the new one
        const scoped = (q: PatternOk) =>
          filtersOf(q).map(
            ({ filter, path }) => `${normalized(filter.text)}|${keyOfPath(q, path)}`,
          );
        const fresh = minus(scoped(after), scoped(before));
        if (!home || !eq(fresh, [`${text}|${keyOfPath(before, home)}`])) return false;
      }
      return (
        (ok ||
          // an edit that writes the same text back changes nothing
          (e.kind === 'filter-edit' && text === normalized(old ?? '') && eq(a, b))) &&
        // a GRAPH or a branch that only held the deleted filter goes with it
        (e.kind === 'filter-delete' ? same(placed) : same(triples)) &&
        same(locked) &&
        same(values) &&
        rest()
      );
    }
    case 'rename': {
      const swap = (s: string) =>
        swapVar(s, e.from.replace(/^[?$]/, ''), e.to.replace(/^[?$]/, ''));
      const lockedNow = e.locked ? locked(before).map(swap).sort() : locked(before);
      return (
        eq(triples(before).map(swap).sort(), triples(after)) &&
        eq(lockedNow, locked(after)) &&
        eq(values(before).map(swap).sort(), values(after)) &&
        filtersOf(before).length === filtersOf(after).length
      );
    }
    case 'delete-node': {
      const gone = triplesOf(before)
        .filter((t) => touches(t, e.node, before))
        .map((t) => `${sig(t.triple)}|${placeOf(t.path)}`);
      const v = valuesOf(before)
        .filter((x) => `v:${x.values.var}` === e.node)
        .map((x) =>
          valuesText(
            x.values.var,
            x.values.terms.map((t) => t.text),
            x.path,
          ),
        );
      return (
        swapped(gone, []) &&
        eq(minus(values(before), values(after)).sort(), v.sort()) &&
        minus(values(after), values(before)).length === 0 &&
        minus(groupBag(after), groupBag(before)).length === 0 &&
        same(locked) &&
        minus(filters(after), filters(before)).length === 0 &&
        // only understood filters go with a node
        minus(filters(before), filters(after)).every((x) =>
          filtersOf(before).some(({ filter }) => !!filter.expr && normalized(filter.text) === x),
        )
      );
    }
    case 'delete-locked': {
      const b = lockedBlocks(before).find((x) => x.key === e.block);
      return (
        !!b &&
        eq(minus(locked(before), locked(after)), [b.block.text]) &&
        minus(locked(after), locked(before)).length === 0 &&
        same(placed) &&
        same(filters) &&
        same(values)
      );
    }
    case 'projection': {
      const name = e.var.replace(/^[?$]/, '');
      const was = before.projection?.star ? starVars(before) : (before.projection?.vars ?? []);
      const want = e.on ? [...was, name] : was.filter((x) => x !== name);
      const now = after.projection?.star ? starVars(after) : (after.projection?.vars ?? []);
      return eq(want, now) && same(triples) && same(filters) && same(locked) && sameMods();
    }
    case 'distinct':
      return (
        after.projection?.distinct === e.on &&
        same(triples) &&
        same(filters) &&
        same(locked) &&
        sameMods()
      );
    case 'values-add': {
      const want = valuesText(
        e.var.replace(/^[?$]/, ''),
        e.terms.map((t) => t.trim()),
        valuesHome(before, e),
      );
      return (
        eq(minus(values(after), values(before)), [want]) &&
        minus(values(before), values(after)).length === 0 &&
        same(triples) &&
        same(filters) &&
        same(locked) &&
        rest()
      );
    }
    case 'values-edit': {
      const v = valuesOf(before).find((x) => x.key === e.values);
      const now = valuesOf(after).find((x) => x.key === e.values);
      if (!v || !now) return false;
      const was = v.values.terms.map((t) => t.text);
      const want =
        'remove' in e
          ? was.filter((_, i) => i !== e.remove)
          : [...was, ...e.add.map((t) => t.trim())];
      return (
        eq(
          now.values.terms.map((t) => t.text),
          want,
        ) &&
        minus(values(before), values(after)).length === 1 &&
        values(before).length === values(after).length &&
        same(triples) &&
        same(filters) &&
        same(locked) &&
        rest()
      );
    }
    case 'values-delete': {
      const v = valuesOf(before).find((x) => x.key === e.values);
      if (!v) return false;
      const old = valuesText(
        v.values.var,
        v.values.terms.map((t) => t.text),
        v.path,
      );
      return (
        eq(minus(values(before), values(after)), [old]) &&
        minus(values(after), values(before)).length === 0 &&
        same(placed) &&
        same(filters) &&
        same(locked) &&
        rest()
      );
    }
    case 'move': {
      const t = resolveEdit(before, e.edge);
      if (!t) return false;
      const at = placeOf(t.path);
      const old = [`${sig(t.triple)}|${at}`];
      if (e.to === 'out') {
        const up = placeOf(t.path.slice(0, last(t.path).kind === 'union-branch' ? -2 : -1));
        return (
          swapped(old, [`${sig(t.triple)}|${up}`]) &&
          minus(groupBag(after), groupBag(before)).length === 0 &&
          others()
        );
      }
      const name = e.to === 'graph' ? e.graph.trim() : null;
      const now = `${at ? `${at}/` : ''}${name === null ? e.to : `graph(${name})`}`;
      const joins = name !== null && !!graphFor(t, name);
      return swapped(old, [`${sig(t.triple)}|${now}`]) && grown(joins ? [] : [now]) && others();
    }
    case 'alternative': {
      const t = resolveEdit(before, e.edge);
      if (!t) return false;
      const at = placeOf(t.path);
      const other = signature(t.triple.s, { text: e.p.trim() }, t.triple.o);
      if (last(t.path).kind === 'union-branch')
        return swapped([], [`${other}|${at}`]) && grown([at]) && others();
      const union = at ? `${at}/union` : 'union';
      const branch = `${union}/union-branch`;
      return (
        swapped([`${sig(t.triple)}|${at}`], [`${sig(t.triple)}|${branch}`, `${other}|${branch}`]) &&
        grown([union, branch, branch]) &&
        others()
      );
    }
    case 'branch': {
      const g = groupsOf(before).find((x) => x.key === e.group);
      if (!g) return false;
      const at = placeOf(g.path);
      const now = e.triples.map(
        (w) =>
          `${signature({ text: w.s.trim() }, { text: w.p.trim() }, { text: w.o.trim() })}|${at}`,
      );
      return swapped([], now) && grown([at]) && others();
    }
    case 'graph-name': {
      const now = groupsOf(after).find((x) => x.key === e.group);
      return (
        now?.group.graph?.text === e.graph.trim() &&
        same(triples) &&
        eq(
          groupsOf(before)
            .map((x) => (x.key === e.group ? e.graph.trim() : x.group.graph?.text))
            .map(String),
          groupsOf(after)
            .map((x) => x.group.graph?.text)
            .map(String),
        ) &&
        same(filters) &&
        same(locked) &&
        rest()
      );
    }
    case 'delete-group': {
      const g = groupsOf(before).find((x) => x.key === e.group);
      if (!g) return false;
      const within = (path: Group[]) => path.includes(g.group);
      return (
        swapped(
          triplesOf(before)
            .filter((t) => within(t.path))
            .map((t) => `${sig(t.triple)}|${placeOf(t.path)}`),
          [],
        ) &&
        minus(groupBag(after), groupBag(before)).length === 0 &&
        eq(
          minus(filters(before), filters(after)).sort(),
          filtersOf(before)
            .filter((f) => within(f.path))
            .map((f) => normalized(f.filter.text))
            .sort(),
        ) &&
        eq(
          minus(values(before), values(after)).sort(),
          valuesOf(before)
            .filter((v) => within(v.path))
            .map((v) =>
              valuesText(
                v.values.var,
                v.values.terms.map((t) => t.text),
                v.path,
              ),
            )
            .sort(),
        ) &&
        same(locked) &&
        rest()
      );
    }
    case 'limit':
    case 'offset': {
      const other = e.kind === 'limit' ? 'offset' : 'limit';
      return (
        (after[e.kind]?.value ?? null) === e.value &&
        before[other]?.value === after[other]?.value &&
        same(triples) &&
        same(filters) &&
        same(locked) &&
        sameProj()
      );
    }
  }
}

/** A VALUES in a comparison of two parses. */
const valuesText = (v: string, terms: string[], path: Group[]) =>
  `?${v} ${JSON.stringify(terms)}|${placeOf(path)}`;

/** The locked blocks are byte-identical. */
function sameLocked(a: PatternOk, b: PatternOk): boolean {
  const x = lockedOf(a).map((l) => l.text);
  const y = lockedOf(b).map((l) => l.text);
  return x.length === y.length && x.every((t, i) => t === y[i]);
}

/** What an edit beyond the splice core is announced as. */
export function describeEdit(e: Phase2Edit | Phase3Edit): string {
  switch (e.kind) {
    case 'predicate':
      return `Changed the predicate to ${e.p.trim()}`;
    case 'add-many':
      return `Added ${e.triples.map((t) => `${t.s} ${t.p} ${t.o}`).join(' and ')}`;
    case 'filter-add':
      return `Added FILTER(${e.expr.trim()})`;
    case 'filter-edit':
      return `Changed the filter to FILTER(${e.expr.trim()})`;
    case 'filter-delete':
      return 'Deleted the filter';
    case 'rename':
      return `Renamed ?${e.from.replace(/^[?$]/, '')} to ?${e.to.replace(/^[?$]/, '')}`;
    case 'delete-node':
      return 'Deleted the node and its triples';
    case 'delete-locked':
      return 'Deleted the locked block';
    case 'projection':
      return `${e.on ? 'Projected' : 'Stopped projecting'} ?${e.var.replace(/^[?$]/, '')}`;
    case 'distinct':
      return e.on ? 'Made the query DISTINCT' : 'Removed DISTINCT';
    case 'limit':
    case 'offset':
      return e.value === null
        ? `Removed ${e.kind.toUpperCase()}`
        : `Set ${e.kind.toUpperCase()} ${e.value}`;
    case 'values-add':
      return `Added VALUES ?${e.var.replace(/^[?$]/, '')} with ${e.terms.length} ${e.own ? (e.terms.length === 1 ? 'value' : 'values') : e.terms.length === 1 ? 'entity' : 'entities'}`;
    case 'move':
      return e.to === 'out'
        ? 'Moved the edge out of its group'
        : e.to === 'graph'
          ? `Moved the edge into GRAPH ${e.graph.trim()}`
          : `Moved the edge into ${e.to === 'minus' ? 'MINUS' : 'NOT EXISTS'}`;
    case 'alternative':
      return `Added ${e.p.trim()} as an alternative`;
    case 'branch':
      return `Added a branch with ${e.triples.map((t) => `${t.s} ${t.p} ${t.o}`).join(' and ')}`;
    case 'graph-name':
      return `Changed the graph to ${e.graph.trim()}`;
    case 'delete-group':
      return 'Deleted the group';
    case 'values-edit':
      return 'remove' in e
        ? 'Removed a value'
        : `Added ${e.add.length} ${e.add.length === 1 ? 'value' : 'values'}`;
    case 'values-delete':
      return 'Deleted the values';
  }
}

/**
 * The query **Count matches** runs (§2.2): the prologue, `SELECT (COUNT(*) AS ?n)`, the
 * dataset clauses and the WHERE group, as written.
 */
export function countQuery(text: string, p: PatternOk): string {
  if (!p.root) throw new EditError('This query has no WHERE group to count');
  const prologue = text.slice(0, p.queryStart ?? 0);
  const from = p.locked
    .filter((b) => b.kind === 'FROM')
    .map((b) => `${b.text}\n`)
    .join('');
  const group = text.slice(p.root.range.from, p.root.range.to);
  // a trailing VALUES restricts the solutions, so it joins inside the counted group,
  // before the aggregate
  const values = p.modifiers.filter((m) => m.kind === 'VALUES').map((m) => `\n  ${m.text}`);
  // the brace on a line of its own, since a VALUES may end in a comment
  const where = values.length ? `{ ${group}${values.join('')}\n}` : group;
  return `${prologue}${prologue && !prologue.endsWith('\n') ? '\n' : ''}SELECT (COUNT(*) AS ?${countAlias(text)})\n${from}WHERE ${where}`;
}

/** The alias of the count: `n`, or the first of `n1`, `n2` … the query does not use. */
export function countAlias(text: string): string {
  const used = new Set(varTokens(text).map((t) => t.name));
  if (!used.has('n')) return 'n';
  for (let i = 1; ; i++) if (!used.has(`n${i}`)) return `n${i}`;
}
