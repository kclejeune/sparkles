// GraphQL for the mock (docs/specs/C03-graphql/SPEC.md): the configuration of each branch
// with its versions and drafts, the API schema generated from the mapping schema, and
// documents with lookups, connections and the generated mutations. It reads the parts of the
// mapping language and of GraphQL that the page's tests use, and answers in the server's
// response and preview formats. Filters, orders, cursors and fragments are not there.
import { randomUUID } from 'node:crypto';
import ox from 'oxigraph';
import { changeJson } from './branches.mjs';

const RDF_TYPE = ox.namedNode('http://www.w3.org/1999/02/22-rdf-syntax-ns#type');
const XSD = 'http://www.w3.org/2001/XMLSchema#';
const SCALARS = { String: null, Int: `${XSD}integer`, Float: `${XSD}double`, Date: `${XSD}date` };

/** The mapping schema that the `world` dataset starts with. */
export const WORLD_SDL = `extend schema
  @rdf(vocab: "http://example.org/world/")
  @prefix(name: "rdfs", iri: "http://www.w3.org/2000/01/rdf-schema#")

"Someone who works for a company"
type Person {
  "The name to show"
  label: String @rdf(iri: "rdfs:label")
  age: Int
  livesIn: City
  worksFor: Company
  knows: [Person!]!
}

type City {
  label: String @rdf(iri: "rdfs:label")
}

type Company {
  label: String @rdf(iri: "rdfs:label")
}
`;

/** One GraphQL error of a refused request. */
class Refused extends Error {
  constructor(status, code, message, at) {
    super(message);
    Object.assign(this, { status, code, at });
  }
}

function lex(text) {
  const out = [];
  const re =
    /[\s,]+|#[^\n]*|("""[^]*?"""|"(?:\\.|[^"\\\n])*")|(-?\d+(?:\.\d+)?)|([A-Za-z_]\w*)|(\.\.\.|[!$&()[\]{}:=@|])|([^])/g;
  for (const m of text.matchAll(re)) {
    const before = text.slice(0, m.index).split('\n');
    const at = { line: before.length, column: before.at(-1).length + 1 };
    if (m[5]) throw new Refused(400, 'GRAPHQL_PARSE_FAILED', `Unexpected character "${m[5]}"`, at);
    const kind = m[1] ? 'string' : m[2] ? 'number' : m[3] ? 'name' : m[4] ? 'punct' : null;
    if (kind) out.push({ kind, text: m[0], at });
  }
  return out;
}

// --- the mapping schema ----------------------------------------------------------------

/** The types of a mapping schema; throws `{errors}` with the line of each mistake. */
function mapping(sdl) {
  const errors = [];
  const prefixes = {};
  let vocab = '';
  for (const m of sdl.matchAll(/@prefix\(name:\s*"([^"]*)",\s*iri:\s*"([^"]*)"\)/g))
    prefixes[m[1]] = m[2];
  vocab = /@rdf\(vocab:\s*"([^"]*)"\)/.exec(sdl)?.[1] ?? '';
  const iriOf = (rest, name) => {
    const text = /@rdf\(iri:\s*"([^"]*)"/.exec(rest)?.[1];
    if (!text) return vocab ? vocab + name : null;
    const [p, local] = text.split(/:(.*)/);
    return prefixes[p] === undefined ? text : prefixes[p] + local;
  };
  const types = [];
  let open = null;
  let description;
  sdl.split('\n').forEach((raw, i) => {
    const line = raw.replace(/#.*$/, (c, at) => (raw.slice(0, at).includes('"') ? c : '')).trim();
    const doc = /^"([^"]*)"$/.exec(line);
    if (doc) return void (description = doc[1]);
    const type = /^type\s+(\w+)([^{]*)\{/.exec(line);
    if (type) {
      open = { name: type[1], iri: iriOf(type[2], type[1]), fields: [], description };
      if (!open.iri) errors.push({ message: `${type[1]} has no class IRI`, line: i + 1 });
      types.push(open);
    } else if (line === '}') open = null;
    else if (open) {
      const f = /^(\w+)\s*:\s*(\[?)(\w+)[\]!]*(.*)$/.exec(line);
      if (f) {
        const field = { name: f[1], list: !!f[2], target: f[3], description, line: i + 1 };
        field.iri = iriOf(f[4], f[1]);
        open.fields.push(field);
      } else if (line) errors.push({ message: `Expected a field, found "${line}"`, line: i + 1 });
    }
    description = undefined;
  });
  for (const t of types)
    for (const f of t.fields)
      if (!(f.target in SCALARS) && !types.some((x) => x.name === f.target))
        errors.push({
          message: `The type ${f.target} of ${t.name}.${f.name} is not defined`,
          line: f.line,
        });
  if (!types.length && !errors.length) errors.push({ message: 'The schema maps no type', line: 1 });
  if (errors.length) throw Object.assign(new Error('invalid mapping schema'), { errors });
  return types;
}

const lower = (n) => n[0].toLowerCase() + n.slice(1);

/** The API schema as the server prints it. */
export function apiSdl(sdl, mutations) {
  const types = mapping(sdl);
  const used = new Set(types.flatMap((t) => t.fields.map((f) => f.target)));
  const input = (f) => (f.target in SCALARS ? f.target : 'ID');
  const args = 'after: String, last: Int, before: String, offset: Int';
  let out = `"An RDF node, identified by its IRI or by a stored blank node label (_:b…)."
interface Node {
  id: ID!
}

type PageInfo {
  hasNextPage: Boolean!
  hasPreviousPage: Boolean!
  startCursor: String
  endCursor: String
}

${used.has('Date') ? `scalar Date @specifiedBy(url: "${XSD}date")\n\n` : ''}input IDFilter {
  eq: ID
  in: [ID!]
  notIn: [ID!]
}

input StringFilter {
  eq: String
  contains: String
  "A SPARQL REGEX pattern"
  regex: String
  exists: Boolean
}

`;
  for (const t of types) {
    out += `"${t.description ?? `Members of the class <${t.iri}>.`}"
type ${t.name} implements Node {
  "The node's IRI, or its blank node label"
  id: ID!
${t.fields
  .map((f) => {
    const page = f.list && !(f.target in SCALARS) ? '(first: Int, offset: Int)' : '';
    const type = f.list ? `[${f.target}!]!` : f.target;
    return `  "${f.description ?? `<${f.iri}>`}"\n  ${f.name}${page}: ${type}\n`;
  })
  .join('')}}

input ${t.name}Filter {
  and: [${t.name}Filter!]
  id: IDFilter
${t.fields
  .filter((f) => f.target === 'String')
  .map((f) => `  ${f.name}: StringFilter\n`)
  .join('')}}

enum ${t.name}OrderBy {
  ID_ASC
  ID_DESC
}

type ${t.name}Connection {
  edges: [${t.name}Edge!]!
  nodes: [${t.name}!]!
  pageInfo: PageInfo!
  "The number of members that match the filter"
  totalCount: Int!
}

type ${t.name}Edge {
  cursor: String!
  node: ${t.name}!
}

`;
  }
  out += `type Query {\n${types
    .map(
      (t) =>
        `  ${lower(t.name)}(id: ID!): ${t.name}\n  all${t.name}(filter: ${t.name}Filter, orderBy: [${t.name}OrderBy!], first: Int, ${args}): ${t.name}Connection!\n`,
    )
    .join('')}  node(id: ID!): Node\n}\n`;
  if (!mutations) return out;
  const lists = new Set(types.flatMap((t) => t.fields.filter((f) => f.list).map(input)));
  for (const l of lists)
    out += `\ninput ${l}ListInput {\n  set: [${l}!]\n  add: [${l}!]\n  remove: [${l}!]\n}\n`;
  for (const t of types)
    out += `
input ${t.name}CreateInput {
  "The new node's IRI. Without it, the server mints a urn:uuid IRI."
  id: ID
${t.fields.map((f) => `  ${f.name}: ${f.list ? `[${input(f)}!]` : input(f)}\n`).join('')}}

input ${t.name}UpdateInput {
${t.fields.map((f) => `  ${f.name}: ${f.list ? `${input(f)}ListInput` : input(f)}\n`).join('')}}
`;
  return `${out}
"The changes of one request run in order and are committed together, or not at all."
type Mutation {
${types
  .map(
    (t) => `  "Create a member of ${t.name}."
  create${t.name}(input: ${t.name}CreateInput!): ${t.name}
  "Change the fields of a member of ${t.name}."
  update${t.name}(id: ID!, input: ${t.name}UpdateInput!): ${t.name}
  "Remove a member of ${t.name} with every triple that names it, and return its id."
  delete${t.name}(id: ID!): ID
`,
  )
  .join('')}}
`;
}

/** A mapping schema for the classes of the data, in the server's draft layout. */
function observed(store) {
  const classes = new Map();
  for (const q of store.match(null, RDF_TYPE, null, ox.defaultGraph()))
    if (q.object.termType === 'NamedNode' && /^[A-Z]\w*$/.test(q.object.value.split(/[/#]/).at(-1)))
      classes.set(q.object.value, [...(classes.get(q.object.value) ?? []), q.subject]);
  const skipped = [];
  let sdl = '';
  for (const [iri, nodes] of [...classes].slice(0, 6)) {
    const fields = new Map();
    for (const q of store.match(nodes[0], null, null, ox.defaultGraph())) {
      const name = q.predicate.value.split(/[/#]/).at(-1);
      if (q.predicate.equals(RDF_TYPE) || fields.has(name)) continue;
      if (q.object.termType === 'Literal' && /^[a-z]\w*$/.test(name))
        fields.set(name, q.predicate.value);
      else skipped.push(`${q.predicate.value} links to nodes of no drafted type: skipped`);
    }
    const name = iri.split(/[/#]/).at(-1);
    sdl += `type ${name} @rdf(iri: "${iri}") {\n${[...fields]
      .map(
        ([n, p]) =>
          `  # observed at most one value per instance; nothing enforces this\n  ${n}: String @rdf(iri: "${p}")\n`,
      )
      .join('')}}\n\n`;
  }
  return { sdl: sdl.trimEnd() + '\n', skipped: [...new Set(skipped)].slice(0, 5) };
}

// --- documents ---------------------------------------------------------------------------

/** The operations of a document, each with its fields, arguments and variables. */
function parse(text) {
  const ts = lex(text);
  let i = 0;
  const fail = () => {
    const last = ts.at(-1);
    const t = ts[i];
    throw new Refused(
      400,
      'GRAPHQL_PARSE_FAILED',
      t ? `Unexpected "${t.text}"` : 'Unexpected end of the document',
      t?.at ?? last?.at ?? { line: 1, column: 1 },
    );
  };
  const at = (s) => ts[i]?.kind === 'punct' && ts[i].text === s;
  const eat = (s) => at(s) && !!++i;
  const need = (s) => eat(s) || fail();
  const name = () => (ts[i]?.kind === 'name' ? ts[i++].text : fail());
  const value = (vars) => {
    if (eat('$')) {
      const n = name();
      return vars[n];
    }
    if (eat('[')) {
      const l = [];
      while (!eat(']')) l.push(value(vars));
      return l;
    }
    if (eat('{')) {
      const o = {};
      while (!eat('}')) {
        const k = name();
        need(':');
        o[k] = value(vars);
      }
      return o;
    }
    const t = ts[i++] ?? fail();
    if (t.kind === 'string') return JSON.parse(t.text);
    if (t.kind === 'number') return Number(t.text);
    if (t.kind === 'name') return { true: true, false: false, null: null }[t.text] ?? t.text;
    i--;
    return fail();
  };
  const selection = (vars) => {
    const fields = [];
    need('{');
    while (!eat('}')) {
      const where = ts[i]?.at;
      let key = name();
      let field = key;
      if (eat(':')) field = name();
      const args = {};
      if (eat('('))
        while (!eat(')')) {
          const k = name();
          need(':');
          args[k] = value(vars);
        }
      fields.push({ key, name: field, args, at: where, fields: at('{') ? selection(vars) : null });
    }
    return fields;
  };
  const ops = [];
  return (vars) => {
    i = 0;
    ops.length = 0;
    while (i < ts.length) {
      const op = { kind: 'query', name: null };
      const values = { ...vars };
      if (!at('{')) {
        op.kind = name();
        if (!['query', 'mutation'].includes(op.kind)) {
          i--;
          fail();
        }
        if (ts[i]?.kind === 'name') op.name = name();
        if (eat('('))
          while (!eat(')')) {
            need('$');
            const n = name();
            const where = ts[i - 1].at;
            need(':');
            while (at('[') || at(']') || ts[i]?.kind === 'name') i++;
            const must = eat('!');
            if (eat('=')) values[n] ??= value({});
            if (must && values[n] == null)
              throw new Refused(422, 'BAD_USER_INPUT', `The variable $${n} needs a value`, where);
          }
      }
      op.fields = selection(values);
      ops.push(op);
    }
    return ops;
  };
}

function runner(types, store) {
  const node = (id) =>
    String(id).startsWith('_:') ? ox.blankNode(String(id).slice(2)) : ox.namedNode(String(id));
  const isA = (n, t) => store.match(n, RDF_TYPE, ox.namedNode(t.iri), ox.defaultGraph()).length > 0;
  const idOf = (n) => (n.termType === 'BlankNode' ? `_:${n.value}` : n.value);
  const unknown = (f, type) =>
    new Refused(
      422,
      'GRAPHQL_VALIDATION_FAILED',
      `Cannot query field "${f.name}" on type "${type}"`,
      f.at,
    );
  const object = (n, t, fields) => {
    if (!fields?.length)
      throw new Refused(
        422,
        'GRAPHQL_VALIDATION_FAILED',
        `A field of type ${t.name} needs a selection`,
      );
    const out = {};
    for (const f of fields) {
      if (f.name === 'id') out[f.key] = idOf(n);
      else if (f.name === '__typename') out[f.key] = t.name;
      else {
        const def = t.fields.find((x) => x.name === f.name);
        if (!def) throw unknown(f, t.name);
        const target = types.find((x) => x.name === def.target);
        const values = store
          .match(n, ox.namedNode(def.iri), null, ox.defaultGraph())
          .map((q) => q.object)
          .slice(0, def.list ? (f.args.first ?? 100) : 1)
          .map((o) =>
            target
              ? object(o, target, f.fields)
              : ['Int', 'Float'].includes(def.target)
                ? Number(o.value)
                : o.value,
          );
        out[f.key] = def.list ? values : (values[0] ?? null);
      }
    }
    return out;
  };
  const members = (t) =>
    store
      .match(null, RDF_TYPE, ox.namedNode(t.iri), ox.defaultGraph())
      .map((q) => q.subject)
      .sort((a, b) => (a.value < b.value ? -1 : 1));
  const root = (f, plan) => {
    const list = types.find((t) => f.name === `all${t.name}`);
    const group = (t, kind, rows) =>
      plan.push({
        group: plan.length,
        path: f.key,
        parent: null,
        kind,
        sparql: `SELECT ?node WHERE { ?node a <${t.iri}> }`,
        rows,
        ms: 0.4,
        skipped: false,
      });
    if (list) {
      const all = members(list);
      const nodes = all.slice(0, f.args.first ?? 100);
      group(list, 'members', nodes.length);
      const out = {};
      for (const c of f.fields ?? []) {
        if (c.name === 'totalCount') out[c.key] = all.length;
        else if (c.name === 'nodes') out[c.key] = nodes.map((n) => object(n, list, c.fields));
        else if (c.name === 'pageInfo') out[c.key] = { hasNextPage: nodes.length < all.length };
        else throw unknown(c, `${list.name}Connection`);
      }
      return out;
    }
    const one = types.find((t) => f.name === lower(t.name));
    if (!one) throw unknown(f, 'Query');
    const n = node(f.args.id);
    group(one, 'lookup', isA(n, one) ? 1 : 0);
    return isA(n, one) ? object(n, one, f.fields) : null;
  };
  /** Change the store for one mutation field; returns how to read its answer afterwards. */
  const change = (f) => {
    const [, verb, name] = /^(create|update|delete)(\w+)$/.exec(f.name) ?? [];
    const t = types.find((x) => x.name === name);
    if (!t) throw unknown(f, 'Mutation');
    const input = f.args.input ?? {};
    const n = node(verb === 'create' ? (input.id ?? `urn:uuid:${randomUUID()}`) : f.args.id);
    const refuse = (code, message) =>
      Object.assign(new Refused(422, code, message, f.at), { path: [f.key] });
    if (verb === 'create' && store.match(n, null, null).length)
      throw refuse('ALREADY_EXISTS', `<${n.value}> already has triples`);
    if (verb !== 'create' && !isA(n, t))
      throw refuse('NOT_FOUND', `<${n.value}> is not a member of ${t.name}`);
    if (verb === 'delete') {
      for (const q of [...store.match(n, null, null), ...store.match(null, null, n)])
        store.delete(q);
      return () => idOf(n);
    }
    if (verb === 'create') store.add(ox.quad(n, RDF_TYPE, ox.namedNode(t.iri)));
    for (const [k, given] of Object.entries(input)) {
      if (k === 'id') continue;
      const def = t.fields.find((x) => x.name === k);
      if (!def) throw refuse('BAD_USER_INPUT', `${t.name} has no field ${k}`);
      const p = ox.namedNode(def.iri);
      const term = (v) =>
        def.target in SCALARS
          ? SCALARS[def.target]
            ? ox.literal(String(v), ox.namedNode(SCALARS[def.target]))
            : ox.literal(String(v))
          : node(v);
      const list =
        def.list && verb === 'update' ? given : { set: given === null ? [] : [given].flat() };
      if (list?.set || list === null) for (const q of store.match(n, p, null)) store.delete(q);
      for (const v of list?.remove ?? []) store.delete(ox.quad(n, p, term(v)));
      for (const v of [...(list?.set ?? []), ...(list?.add ?? [])])
        store.add(ox.quad(n, p, term(v)));
    }
    return () => object(n, t, f.fields);
  };
  return { root, change };
}

// --- the routes ----------------------------------------------------------------------------

/** The configurations by branch, so a copy of a branch starts without one. */
const states = new WeakMap();
function stateOf(ds) {
  if (!states.has(ds)) states.set(ds, { versions: [], next: 1 });
  return states.get(ds);
}

export function install(ds, config, message = null, author = null) {
  const s = stateOf(ds);
  const parent = s.versions[0]?.version ?? null;
  const v = {
    version: s.next++,
    parent,
    created: new Date().toISOString(),
    author,
    message,
    config,
  };
  s.versions.unshift(v);
  s.versions.length = Math.min(s.versions.length, 20);
  return v;
}

const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

/** The configuration as the server stores it, without the fields that hold a default. */
function normal(c) {
  const out = { sdl: c.sdl, reasoning: c.reasoning ?? null };
  if (c.dataGraph && c.dataGraph !== 'default') out.dataGraph = c.dataGraph;
  if (c.introspection === false) out.introspection = false;
  if (Object.keys(c.limits ?? {}).length) out.limits = c.limits;
  if (c.mutations) out.mutations = c.mutations;
  return out;
}

export async function handleGraphql(req, res, url, seg, ctx) {
  const { datasets, send, fail, readBody } = ctx;
  if (
    seg[0] !== 'api' ||
    seg[1] !== 'v1' ||
    seg[2] !== 'datasets' ||
    !seg[3] ||
    seg[4] !== 'graphql'
  )
    return false;
  const name = seg[3];
  const ds = datasets.get(name);
  if (!ds) return (fail(res, 404, `no such dataset: /${name}`), true);
  const state = stateOf(ds);
  const current = state.versions[0];
  if (seg[5] === 'config')
    return (await configuration(req, res, url, seg[6], ds, state, ctx), true);
  const none = `no GraphQL schema is installed for /${name}`;
  if (seg[5] === 'schema') {
    if (!current) return (fail(res, 404, none), true);
    send(
      res,
      200,
      apiSdl(current.config.sdl, !!current.config.mutations),
      'text/plain; charset=utf-8',
    );
    return true;
  }
  const modern = String(req.headers.accept ?? '').includes('graphql-response+json');
  const type = modern ? 'application/graphql-response+json' : 'application/json';
  const refuse = (e) =>
    send(
      res,
      modern || e.status === 400 || e.status === 404 || e.status === 412 ? e.status : 200,
      {
        errors: [
          {
            message: e.message,
            ...(e.at ? { locations: [e.at] } : {}),
            ...(e.path ? { path: e.path } : {}),
            extensions: { code: e.code },
          },
        ],
      },
      type,
    );
  try {
    if (!current) throw new Refused(404, 'BAD_REQUEST', none);
    await execute(req, res, url, ds, current.config, type, ctx);
  } catch (e) {
    if (!(e instanceof Refused)) throw e;
    refuse(e);
  }
  return true;

  async function execute(req, res, url, ds, config, type, ctx) {
    const body = JSON.parse(String(await readBody(req)));
    const ops = parse(body.query)(body.variables ?? {});
    const op = body.operationName ? ops.find((o) => o.name === body.operationName) : ops[0];
    if (!op) throw new Refused(400, 'BAD_REQUEST', 'The document has no such operation');
    const run = runner(mapping(config.sdl), ds.store);
    const head = ctx.headCommit(ds).seq;
    const plan = [];
    const sparkles = { commit: head };
    let data;
    if (op.kind === 'query') {
      data = Object.fromEntries(op.fields.map((f) => [f.key, run.root(f, plan)]));
    } else {
      if (!config.mutations)
        throw new Refused(422, 'GRAPHQL_VALIDATION_FAILED', 'The schema has no mutations');
      const tag = req.headers['if-match'];
      const met = !tag || tag === `W/"${ds.branchId}:${head}:ttl"`;
      const dry = url.searchParams.get('dryRun') === 'true';
      if (!met && !dry)
        throw new Refused(
          412,
          'PRECONDITION_FAILED',
          `the head is commit ${head}, not the reviewed one`,
        );
      const before = new Map(ds.store.match().map((q) => [String(q), q]));
      const restore = () => {
        const now = new Map(ds.store.match().map((q) => [String(q), q]));
        for (const [k, q] of now) if (!before.has(k)) ds.store.delete(q);
        for (const [k, q] of before) if (!now.has(k)) ds.store.add(q);
        return [
          ...[...now].filter(([k]) => !before.has(k)).map(([, quad]) => ({ op: '+', quad })),
          ...[...before].filter(([k]) => !now.has(k)).map(([, quad]) => ({ op: '-', quad })),
        ];
      };
      let reads;
      try {
        reads = op.fields.map((f) => [f.key, run.change(f)]);
        data = Object.fromEntries(reads.map(([k, read]) => [k, read()]));
      } catch (e) {
        restore();
        throw e;
      }
      if (dry) return preview(restore(), met);
      const receipt = ctx.commitWrite(ds, 'update', new Set(before.keys()));
      sparkles.commit = receipt.commit.seq;
      if (receipt.committed) sparkles.receipt = { ...receipt, branch: ds.branchName };
    }
    if (url.searchParams.get('explain') === 'true') {
      sparkles.plan = plan;
      sparkles.groups = plan.length;
      sparkles.timing = { parseMs: 0.1, planMs: 0.2, groupsMs: 0.4, assembleMs: 0.1 };
    }
    // a schema that fixes the reasoning answers with it, and otherwise the request does
    sparkles.reasoning = config.reasoning ?? url.searchParams.get('reasoning');
    send(res, 200, { data, extensions: { sparkles } }, type, ctx.commitHeaders(ds));

    function preview(changes, met) {
      const limit = Number(url.searchParams.get('changes') ?? 0);
      const outcome = !met ? 'precondition-failed' : changes.length ? 'commit' : 'no-change';
      const would = outcome === 'commit';
      const inserted = changes.filter((c) => c.op === '+').length;
      const c = would
        ? { seq: head + 1, parent: head, inserted, deleted: changes.length - inserted }
        : { seq: head, parent: head ? head - 1 : null, inserted: 0, deleted: 0 };
      send(
        res,
        met ? 200 : 412,
        {
          dryRun: true,
          dataset: ds.name,
          datasetId: ds.id,
          committed: false,
          wouldCommit: would,
          outcome,
          head,
          commit: c,
          ...(limit
            ? {
                changes: {
                  total: would ? changes.length : 0,
                  limit,
                  truncated: would && changes.length > limit,
                  quads: would ? changes.slice(0, limit).map(changeJson) : [],
                },
              }
            : {}),
          ...(met ? {} : { error: 'the head moved' }),
        },
        'application/json',
        {
          ...ctx.commitHeaders(ds),
          'Sparkles-Dry-Run': 'true',
          'Sparkles-Dry-Run-Outcome': outcome,
          'Access-Control-Expose-Headers':
            'Sparkles-Commit, Sparkles-Dataset-Id, Sparkles-Branch, Sparkles-Branch-Id, Sparkles-Dry-Run, Sparkles-Dry-Run-Outcome',
        },
      );
    }
  }
}

async function configuration(req, res, url, sub, ds, state, { send, fail, readBody }) {
  const current = state.versions[0];
  const missing = `no GraphQL configuration for /${ds.name}`;
  const answer = (status, v, more = {}) =>
    send(res, status, { dataset: ds.name, ...v, ...more }, 'application/json', {
      ETag: `"v${v.version}"`,
    });
  if (sub === 'versions')
    return send(res, 200, {
      dataset: ds.name,
      versions: state.versions.map(({ config: _, ...v }) => v),
    });
  if (sub === 'draft') {
    const source = url.searchParams.get('source') ?? 'observed';
    if (source === 'shapes') return fail(res, 400, `/${ds.name} has no SHACL shapes to draft from`);
    const d = observed(ds.store);
    return url.searchParams.get('format') === 'json'
      ? send(res, 200, { source, ...d, dataset: ds.name })
      : send(res, 200, d.sdl, 'text/plain; charset=utf-8');
  }
  if (req.method === 'GET') {
    const asked = url.searchParams.get('version');
    const v = asked ? state.versions.find((x) => x.version === Number(asked)) : current;
    return v ? answer(200, v) : fail(res, 404, missing);
  }
  const match = req.headers['if-match'];
  const stale =
    (req.headers['if-none-match'] === '*' && current) ||
    (match && match !== `"v${current?.version}"`);
  if (stale)
    return fail(res, 412, `the installed configuration is version ${current?.version ?? 0}`);
  if (req.method === 'DELETE') {
    if (!current) return fail(res, 404, missing);
    state.versions = [];
    res.writeHead(204);
    return res.end();
  }
  const { message = null, config } = JSON.parse(String(await readBody(req)));
  try {
    mapping(config.sdl);
  } catch (e) {
    return fail(res, 400, e.message, { errors: e.errors });
  }
  const next = normal(config);
  if (current && same(next, current.config))
    return answer(200, current, { changed: false, warnings: [] });
  const warnings = config.mutations ? [] : ['the schema is read-only, since mutations is not set'];
  return answer(current ? 200 : 201, install(ds, next, message, 'admin'), {
    changed: true,
    warnings,
  });
}
