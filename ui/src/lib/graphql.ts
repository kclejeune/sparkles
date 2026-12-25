// GraphQL text on the page (docs/specs/C03-graphql/SPEC.md, section 14.2): a small reader of
// the API schema the server prints and of the document in the editor. It gives the schema
// browser its types, the editor its completions, and the run bar its operations. The server
// validates every document, so anything this reader does not follow is only left without help.

// --- tokens ------------------------------------------------------------------------

export type Token = {
  kind: 'name' | 'punct' | 'string' | 'number' | 'comment';
  text: string;
  from: number;
  to: number;
};

const TOKEN =
  /(#[^\n\r]*)|("""(?:\\"""|[^])*?(?:"""|$)|"(?:\\.|[^"\\\n\r])*(?:"|$|(?=[\n\r])))|(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)|([A-Za-z_]\w*)|(\.\.\.|[!$&()[\]{}:=@|])/g;

export function tokens(text: string, comments = false): Token[] {
  const out: Token[] = [];
  for (const m of text.matchAll(TOKEN)) {
    if (m[1] !== undefined && !comments) continue;
    const kind = m[1] !== undefined ? 'comment' : m[2] ? 'string' : m[3] ? 'number' : m[4];
    out.push({
      kind:
        kind === 'comment' || kind === 'string' || kind === 'number'
          ? kind
          : m[4]
            ? 'name'
            : 'punct',
      text: m[0],
      from: m.index,
      to: m.index + m[0].length,
    });
  }
  return out;
}

/** The value of a string token, `"…"` or `"""…"""`. */
export function stringValue(text: string): string {
  if (text.startsWith('"""')) {
    const body = text.slice(3).replace(/"""$/, '').replaceAll('\\"""', '"""');
    const lines = body.split(/\r?\n/);
    const indent = Math.min(
      ...lines.slice(1).map((l) => (l.trim() ? l.length - l.trimStart().length : Infinity)),
    );
    return lines
      .map((l, i) => (i && Number.isFinite(indent) ? l.slice(indent) : l))
      .join('\n')
      .trim();
  }
  try {
    return JSON.parse(text) as string;
  } catch {
    return text.replace(/^"|"$/g, '');
  }
}

// --- the API schema ------------------------------------------------------------------

export type ArgDef = { name: string; type: string; description?: string; default?: string };
export type FieldDef = { name: string; type: string; args: ArgDef[]; description?: string };
export type TypeKind = 'object' | 'interface' | 'union' | 'enum' | 'input' | 'scalar';
export type TypeDef = {
  kind: TypeKind;
  name: string;
  description?: string;
  /** The interfaces of an object, or the members of a union. */
  links: string[];
  fields: FieldDef[];
  values: { name: string; description?: string }[];
};
export type ApiSchema = {
  types: Map<string, TypeDef>;
  query: string;
  mutation: string | null;
};

const KINDS: Record<string, TypeKind> = {
  type: 'object',
  interface: 'interface',
  union: 'union',
  enum: 'enum',
  input: 'input',
  scalar: 'scalar',
};

/** The type a reference names, without its list and non-null marks. */
export const namedType = (type: string) => type.replace(/[[\]!]/g, '');

/** Read a schema's definitions. A part that does not parse is skipped. */
export function parseSchema(sdl: string): ApiSchema {
  const ts = tokens(sdl);
  let i = 0;
  const at = (text: string) => ts[i]?.text === text && ts[i].kind !== 'string';
  const eat = (text: string) => at(text) && !!++i;
  const name = () => (ts[i]?.kind === 'name' ? ts[i++].text : '');
  const description = () => (ts[i]?.kind === 'string' ? stringValue(ts[i++].text) : undefined);
  /** Skip a value or a bracketed group, and return its text. */
  const value = (): string => {
    const start = i;
    let depth = 0;
    do {
      const t = ts[i++];
      if (!t) break;
      if (t.kind === 'punct') {
        if ('([{'.includes(t.text)) depth++;
        else if (')]}'.includes(t.text)) depth--;
        else if (t.text === '$') i++;
      }
    } while (depth > 0);
    return start < ts.length ? sdl.slice(ts[start].from, ts[Math.min(i, ts.length) - 1].to) : '';
  };
  const directives = () => {
    while (eat('@')) {
      name();
      if (at('(')) value();
    }
  };
  const type = (): string => {
    let s = '';
    if (eat('[')) {
      s = `[${type()}]`;
      eat(']');
    } else s = name();
    return eat('!') ? `${s}!` : s;
  };
  const arg = (): ArgDef | null => {
    const d = description();
    const n = name();
    if (!n || !eat(':')) return null;
    const a: ArgDef = { name: n, type: type() };
    if (d) a.description = d;
    if (eat('=')) a.default = value();
    directives();
    return a;
  };
  const list = <T>(close: string, one: () => T | null): T[] => {
    const out: T[] = [];
    while (ts[i] && !eat(close)) {
      const before = i;
      const x = one();
      if (x) out.push(x);
      if (i === before) i++;
    }
    return out;
  };

  const types = new Map<string, TypeDef>();
  let query = 'Query';
  let mutation = 'Mutation';
  while (i < ts.length) {
    const d = description();
    eat('extend');
    const word = name();
    if (word === 'schema') {
      directives();
      if (eat('{'))
        for (const root of list('}', arg)) {
          if (root.name === 'query') query = root.type;
          if (root.name === 'mutation') mutation = root.type;
        }
      continue;
    }
    const kind = Object.hasOwn(KINDS, word) ? KINDS[word] : undefined;
    if (!kind) {
      // a directive definition, or text this reader does not know
      if (!word) i++;
      continue;
    }
    const n = name();
    if (!n) continue;
    const def: TypeDef = types.get(n) ?? { kind, name: n, links: [], fields: [], values: [] };
    if (d) def.description = d;
    if (eat('implements')) {
      eat('&');
      do def.links.push(name());
      while (eat('&'));
    }
    directives();
    if (kind === 'union') {
      if (eat('=')) {
        eat('|');
        do def.links.push(name());
        while (eat('|'));
      }
    } else if (eat('{')) {
      if (kind === 'enum')
        def.values.push(
          ...list('}', () => {
            const vd = description();
            const v = name();
            directives();
            return v ? { name: v, ...(vd ? { description: vd } : {}) } : null;
          }),
        );
      else
        def.fields.push(
          ...list('}', (): FieldDef | null => {
            const fd = description();
            const f = name();
            if (!f) return null;
            const args = eat('(') ? list(')', arg) : [];
            if (!eat(':')) return null;
            const field: FieldDef = { name: f, type: type(), args };
            if (fd) field.description = fd;
            if (eat('=')) value();
            directives();
            return field;
          }),
        );
    }
    types.set(n, def);
  }
  return { types, query, mutation: types.has(mutation) ? mutation : null };
}

/** The types of a schema for the browser: the roots, then the rest by group and name. */
export function typeGroups(schema: ApiSchema, filter = ''): { label: string; types: TypeDef[] }[] {
  const q = filter.trim().toLowerCase();
  const roots = [schema.query, schema.mutation];
  const keep = (t: TypeDef) =>
    !q ||
    t.name.toLowerCase().includes(q) ||
    t.fields.some((f) => f.name.toLowerCase().includes(q)) ||
    t.values.some((v) => v.name.toLowerCase().includes(q));
  const all = [...schema.types.values()].filter(keep);
  const of = (...kinds: TypeKind[]) =>
    all
      .filter((t) => kinds.includes(t.kind) && !roots.includes(t.name))
      .sort((a, b) => a.name.localeCompare(b.name));
  return [
    { label: 'Operations', types: all.filter((t) => roots.includes(t.name)) },
    { label: 'Types', types: of('object', 'interface', 'union') },
    { label: 'Inputs', types: of('input') },
    { label: 'Enums', types: of('enum') },
    { label: 'Scalars', types: of('scalar') },
  ].filter((g) => g.types.length);
}

// --- the document ----------------------------------------------------------------------

export type Operation = {
  kind: 'query' | 'mutation' | 'subscription';
  name: string | null;
  from: number;
};

/** The operations a document defines, in order. */
export function operations(text: string): Operation[] {
  const out: Operation[] = [];
  let depth = 0;
  let head: string | null = null;
  const ts = tokens(text);
  ts.forEach((t, i) => {
    if (t.kind === 'punct') {
      if (t.text === '{' && depth === 0 && head === null)
        out.push({ kind: 'query', name: null, from: t.from });
      if ('([{'.includes(t.text)) depth++;
      else if (')]}'.includes(t.text)) {
        depth = Math.max(0, depth - 1);
        if (t.text === '}' && depth === 0) head = null;
      }
    } else if (depth === 0 && head === null && t.kind === 'name') {
      head = t.text;
      if (head === 'query' || head === 'mutation' || head === 'subscription')
        out.push({
          kind: head,
          name: ts[i + 1]?.kind === 'name' ? ts[i + 1].text : null,
          from: t.from,
        });
    }
  });
  return out;
}

/**
 * The operation that would run: the only one, or the one named. Null when the document has
 * none, or several and no choice among them, which the server refuses.
 */
export function chosenOperation(ops: Operation[], name: string | null): Operation | null {
  if (ops.length === 1) return ops[0];
  return ops.find((o) => o.name && o.name === name) ?? null;
}

/** The variables editor's text as the request's `variables`. */
export function parseVariables(
  text: string,
): { value: Record<string, unknown> | undefined; error: null } | { value: null; error: string } {
  if (!text.trim()) return { value: undefined, error: null };
  try {
    const v: unknown = JSON.parse(text);
    if (v && typeof v === 'object' && !Array.isArray(v))
      return { value: v as Record<string, unknown>, error: null };
    return { value: null, error: 'Variables must be a JSON object.' };
  } catch (e) {
    return { value: null, error: `Variables are not valid JSON. ${(e as Error).message}` };
  }
}

const outputType = (schema: ApiSchema, type: string) => {
  const t = schema.types.get(namedType(type));
  return t && ['object', 'interface', 'union'].includes(t.kind) ? t : undefined;
};

/** The value fields of a type that need no argument, at most `max`. */
function leaves(schema: ApiSchema, t: TypeDef, max = 6): string[] {
  return t.fields
    .filter((f) => !outputType(schema, f.type) && !f.args.some(required))
    .slice(0, max)
    .map((f) => f.name);
}

const required = (a: Pick<ArgDef, 'type' | 'default'>) =>
  a.type.endsWith('!') && a.default === undefined;

const SCALAR_EXAMPLES: Record<string, unknown> = {
  Int: 0,
  Float: 0,
  Boolean: false,
  Integer: '0',
  Decimal: '0',
  Date: '2026-01-01',
  DateTime: '2026-01-01T00:00:00Z',
  Time: '00:00:00Z',
};

/** A value to fill in for a type: the required fields of an input, or a scalar's example. */
function example(schema: ApiSchema, type: string, depth = 0): unknown {
  if (/^\[/.test(type)) return [];
  const t = schema.types.get(namedType(type));
  if (t?.kind === 'enum') return t.values[0]?.name ?? '';
  if (t?.kind === 'input') {
    if (depth > 2) return {};
    const need = t.fields.filter((f) => required(f));
    // an input whose fields are all optional still shows one to fill in
    const show = need.length ? need : t.fields.filter((f) => f.name !== 'id').slice(0, 1);
    return Object.fromEntries(show.map((f) => [f.name, example(schema, f.type, depth + 1)]));
  }
  return SCALAR_EXAMPLES[namedType(type)] ?? '';
}

/** A document that calls one root field, with its required arguments as variables. */
export function starter(
  schema: ApiSchema,
  kind: 'query' | 'mutation',
  field: FieldDef,
): { query: string; variables: string } {
  const args = field.args.filter(required);
  const result = outputType(schema, field.type);
  const nodes = result?.fields.find((f) => f.name === 'nodes');
  const node = nodes && outputType(schema, nodes.type);
  const paged = !args.length && field.args.some((a) => a.name === 'first');
  const call = [...args.map((a) => `${a.name}: $${a.name}`), ...(paged ? ['first: 10'] : [])].join(
    ', ',
  );
  const pick = (t: TypeDef, pad: string) =>
    (leaves(schema, t).length ? leaves(schema, t) : ['__typename'])
      .map((f) => `${pad}${f}\n`)
      .join('');
  const body = !result
    ? ''
    : node
      ? ` {\n    nodes {\n${pick(node, '      ')}    }\n  }`
      : ` {\n${pick(result, '    ')}  }`;
  const vars = args.map((a) => `$${a.name}: ${a.type}`).join(', ');
  const title = field.name[0].toUpperCase() + field.name.slice(1);
  return {
    query: `${kind} ${title}${vars ? `(${vars})` : ''} {\n  ${field.name}${call ? `(${call})` : ''}${body}\n}\n`,
    variables: args.length
      ? JSON.stringify(
          Object.fromEntries(args.map((a) => [a.name, example(schema, a.type)])),
          null,
          2,
        )
      : '',
  };
}

/** The first document of a schema: a page of its first list, or its first field. */
export function firstDocument(schema: ApiSchema) {
  const fields = schema.types.get(schema.query)?.fields ?? [];
  const field =
    fields.find((f) => f.args.some((a) => a.name === 'first') && !f.args.some(required)) ??
    fields[0];
  return field ? starter(schema, 'query', field) : null;
}

// --- completion ------------------------------------------------------------------------

export type Suggestion = {
  label: string;
  detail?: string;
  info?: string;
  kind: 'field' | 'argument' | 'enum' | 'type' | 'keyword' | 'variable';
};

type Frame = {
  open: '{' | '(' | '[';
  /** The type whose fields a selection or an input object lists. */
  type?: TypeDef;
  /** The field named last in a selection, which arguments and a nested selection follow. */
  field?: FieldDef;
  /** The arguments that a parenthesis lists. */
  args?: ArgDef[];
  /** The type of the value after the last colon. */
  value?: string;
  variables?: boolean;
};

/**
 * What can follow at `pos`: the fields of the enclosing selection, the arguments of a call,
 * the fields of an input object, the values of an enum, or the types of a condition. It
 * follows the brackets before the cursor and gives nothing where it lost track.
 */
export function suggest(
  schema: ApiSchema,
  text: string,
  pos: number,
): { from: number; options: Suggestion[] } | null {
  const all = tokens(text, true);
  const inside = all.find((t) => t.from < pos && pos <= t.to && t.kind !== 'punct');
  if (inside?.kind === 'comment' || inside?.kind === 'string') return null;
  const word = inside?.kind === 'name' ? inside : null;
  const from = word?.from ?? pos;
  const before = all.filter((t) => t.kind !== 'comment' && t.to <= from);
  const stack: Frame[] = [];
  let root: string | null | undefined;
  let condition: TypeDef | undefined;
  for (let i = 0; i < before.length; i++) {
    const t = before[i];
    const prev = before[i - 1];
    const top = stack.at(-1);
    if (t.kind === 'name') {
      if (!top) {
        if (t.text === 'query') root = schema.query;
        else if (t.text === 'mutation') root = schema.mutation;
        else if (prev?.text === 'on') condition = schema.types.get(t.text);
      } else if (prev?.text === 'on' && before[i - 2]?.text === '...') {
        condition = schema.types.get(t.text);
      } else if (top.open === '(' && top.args) {
        if (before[i + 1]?.text === ':' || (i === before.length - 1 && text[t.to] === ':'))
          top.value = top.args.find((a) => a.name === t.text)?.type;
      } else if (top.open === '{' && top.type) {
        const field = top.type.fields.find((f) => f.name === t.text);
        if (top.type.kind !== 'input') {
          if (prev?.text !== '...' && prev?.text !== '@') top.field = field;
        } else if (prev?.text !== ':') top.value = field?.type;
      }
    } else if (t.kind === 'punct') {
      if (t.text === '{') {
        if (!top)
          stack.push({
            open: '{',
            type: condition ?? schema.types.get(root === undefined ? schema.query : (root ?? '')),
          });
        else if (top.open === '{' && top.type && top.type.kind !== 'input') {
          stack.push({
            open: '{',
            type: condition ?? (top.field ? outputType(schema, top.field.type) : undefined),
          });
        } else {
          const input = schema.types.get(namedType(top.value ?? ''));
          stack.push({ open: '{', type: input?.kind === 'input' ? input : undefined });
        }
        condition = undefined;
      } else if (t.text === '(') {
        if (!top) stack.push({ open: '(', variables: true });
        else if (prev?.kind === 'name' && before[i - 2]?.text === '@')
          stack.push({
            open: '(',
            args: ['include', 'skip'].includes(prev.text) ? [{ name: 'if', type: 'Boolean!' }] : [],
          });
        else stack.push({ open: '(', args: top.field?.args ?? [] });
      } else if (t.text === '[') stack.push({ open: '[', value: top?.value });
      else if (')]}'.includes(t.text)) {
        const closed = stack.pop();
        // a field ends with its selection, and goes on after its arguments
        const outer = stack.at(-1);
        if (closed?.open === '{' && outer) outer.field = undefined;
        if (!stack.length) {
          if (t.text === '}') root = undefined;
          condition = undefined;
        }
      }
    }
  }
  const top = stack.at(-1);
  const prev = before.at(-1);
  const answer = (options: Suggestion[]) => (options.length ? { from, options } : null);
  const composite = () =>
    [...schema.types.values()].filter((t) => ['object', 'interface', 'union'].includes(t.kind));
  const typeOption = (t: TypeDef): Suggestion => ({
    label: t.name,
    detail: t.kind,
    info: t.description,
    kind: 'type',
  });
  const values = (type: string | undefined): Suggestion[] => {
    const t = schema.types.get(namedType(type ?? ''));
    const vars = [...new Set([...text.matchAll(/\$([A-Za-z_]\w*)\s*:/g)].map((m) => m[1]))];
    return [
      ...(t?.kind === 'enum'
        ? t.values.map((v): Suggestion => ({
            label: v.name,
            info: v.description,
            detail: t.name,
            kind: 'enum',
          }))
        : namedType(type ?? '') === 'Boolean'
          ? ['true', 'false'].map((label): Suggestion => ({ label, kind: 'keyword' }))
          : []),
      ...vars.map((v): Suggestion => ({ label: `$${v}`, detail: 'variable', kind: 'variable' })),
    ];
  };
  if (prev?.text === '$' || prev?.text === '@') return null;
  if (prev?.text === 'on') return answer(composite().map(typeOption));
  if (!top)
    return answer(
      ['query', ...(schema.mutation ? ['mutation'] : []), 'fragment'].map((label) => ({
        label,
        kind: 'keyword',
      })),
    );
  if (top.variables)
    return prev?.text === ':' || prev?.text === '['
      ? answer(
          [...schema.types.values()]
            .filter((t) => ['input', 'enum', 'scalar'].includes(t.kind))
            .map(typeOption),
        )
      : null;
  if (prev?.text === ':' || top.open === '[') return answer(values(top.value));
  if (top.open === '(')
    return answer(
      (top.args ?? []).map((a) => ({
        label: a.name,
        detail: a.type,
        info: a.description,
        kind: 'argument',
      })),
    );
  if (!top.type) return null;
  if (prev?.text === '...') return answer([{ label: 'on', kind: 'keyword' }]);
  return answer([
    ...top.type.fields.map((f): Suggestion => ({
      label: f.name,
      detail: f.type,
      info: f.description,
      kind: 'field',
    })),
    ...(top.type.kind === 'input'
      ? []
      : [{ label: '__typename', detail: 'String!', kind: 'field' as const }]),
  ]);
}

// --- responses ---------------------------------------------------------------------------

export type GraphqlError = {
  message: string;
  code?: string;
  line?: number;
  column?: number;
  /** The field the error is at, such as `allPerson.nodes[2].name`. */
  path?: string;
};

type RawError = {
  message?: unknown;
  locations?: { line?: unknown; column?: unknown }[];
  path?: unknown;
  extensions?: { code?: unknown; more?: unknown };
};

export const pathText = (path: unknown): string | undefined =>
  Array.isArray(path) && path.length
    ? path.map((p, i) => (typeof p === 'number' ? `[${p}]` : `${i ? '.' : ''}${p}`)).join('')
    : undefined;

/** The errors of a response, with those the server folded into `extensions.more`. */
export function responseErrors(body: unknown): GraphqlError[] {
  const read = (list: unknown): GraphqlError[] =>
    Array.isArray(list)
      ? (list as (RawError | null)[]).flatMap((e) => {
          if (!e || typeof e !== 'object') return [];
          const at = Array.isArray(e.locations) ? e.locations[0] : undefined;
          return [
            {
              message: typeof e.message === 'string' ? e.message : 'Unknown error',
              code: typeof e.extensions?.code === 'string' ? e.extensions.code : undefined,
              line: typeof at?.line === 'number' ? at.line : undefined,
              column: typeof at?.column === 'number' ? at.column : undefined,
              path: pathText(e.path),
            },
            ...read(e.extensions?.more),
          ];
        })
      : [];
  return read((body as { errors?: unknown } | null)?.errors);
}

export type DataTable = { name: string; columns: string[]; rows: Record<string, unknown>[] };

const isObject = (v: unknown): v is Record<string, unknown> =>
  !!v && typeof v === 'object' && !Array.isArray(v);

/**
 * Each root field of `data` that lists objects, as rows: a connection's nodes or edges, a
 * list, or one object as one row. The other values have no table and stay in the JSON.
 */
export function dataTables(data: unknown): DataTable[] {
  if (!isObject(data)) return [];
  return Object.entries(data).flatMap(([name, v]) => {
    const list = Array.isArray(v)
      ? v
      : isObject(v) && Array.isArray(v.nodes)
        ? v.nodes
        : isObject(v) && Array.isArray(v.edges)
          ? v.edges.map((e: unknown) =>
              isObject(e) && isObject(e.node) ? { ...e.node, ...without(e, 'node') } : e,
            )
          : isObject(v)
            ? [v]
            : null;
    if (!list || !list.every((r) => r === null || isObject(r))) return [];
    const rows = list.filter(isObject);
    if (list.length && !rows.length) return [];
    const columns = [...new Set(rows.flatMap((r) => Object.keys(r)))];
    return columns.length || !list.length ? [{ name, columns, rows }] : [];
  });
}

function without(o: Record<string, unknown>, key: string) {
  const { [key]: _, ...rest } = o;
  return rest;
}

/** A table cell's text: a value as it is, and a nested object or list as short JSON. */
export function cellText(v: unknown): string {
  if (v === null || v === undefined) return '';
  if (typeof v !== 'object') return String(v);
  if (Array.isArray(v) && v.every((x) => x === null || typeof x !== 'object')) return v.join(', ');
  return JSON.stringify(v);
}

// --- the configuration ---------------------------------------------------------------------

export type GraphqlLimits = {
  maxDepth?: number;
  maxNodes?: number;
  defaultFirst?: number;
  maxFirst?: number;
};
export type GraphqlConfig = {
  sdl: string;
  dataGraph?: string | string[];
  reasoning?: boolean | null;
  introspection?: boolean;
  persistedOnly?: boolean;
  limits?: GraphqlLimits;
  mutations?: { graph?: string } | null;
};

export const LIMITS: { key: keyof GraphqlLimits; label: string; title: string }[] = [
  { key: 'maxDepth', label: 'Depth', title: 'The deepest selection a document may have' },
  {
    key: 'maxNodes',
    label: 'Nodes',
    title: 'The most nodes a document may be estimated to return',
  },
  {
    key: 'defaultFirst',
    label: 'Page size',
    title: 'The page size of a list without first or last',
  },
  { key: 'maxFirst', label: 'Largest page', title: 'The largest first or last' },
];

/** The configuration as the form edits it, every field as the text or choice it shows. */
export type ConfigForm = {
  sdl: string;
  data: 'default' | 'union' | 'graphs';
  /** The graph IRIs of `graphs`, one per line. */
  graphs: string;
  reasoning: '' | 'true' | 'false';
  introspection: boolean;
  persistedOnly: boolean;
  mutations: boolean;
  mutationGraph: string;
  limits: Record<keyof GraphqlLimits, string>;
};

export function configForm(c: GraphqlConfig | null): ConfigForm {
  const graphs = Array.isArray(c?.dataGraph) ? c.dataGraph : null;
  return {
    sdl: c?.sdl ?? '',
    data: graphs ? 'graphs' : c?.dataGraph === 'union' ? 'union' : 'default',
    graphs: graphs?.join('\n') ?? '',
    reasoning: c?.reasoning == null ? '' : c.reasoning ? 'true' : 'false',
    introspection: c?.introspection ?? true,
    persistedOnly: c?.persistedOnly ?? false,
    mutations: !!c?.mutations,
    mutationGraph: c?.mutations?.graph ?? '',
    limits: Object.fromEntries(
      LIMITS.map(({ key }) => [key, c?.limits?.[key]?.toString() ?? '']),
    ) as ConfigForm['limits'],
  };
}

/** The configuration a form saves, or why it cannot be saved. The server checks the rest. */
export function formConfig(
  f: ConfigForm,
): { config: GraphqlConfig; error: null } | { config: null; error: string } {
  const no = (error: string) => ({ config: null, error });
  if (!f.sdl.trim()) return no('The mapping schema is empty.');
  const graphs = f.graphs.split(/\s+/).filter(Boolean);
  if (f.data === 'graphs' && !graphs.length) return no('Name at least one graph to read.');
  const limits: GraphqlLimits = {};
  for (const { key, label } of LIMITS) {
    const text = f.limits[key].trim();
    if (!text) continue;
    if (!/^\d+$/.test(text) || !Number.isSafeInteger(Number(text)))
      return no(`${label} must be a whole number.`);
    limits[key] = Number(text);
  }
  const graph = f.mutationGraph.trim();
  return {
    config: {
      sdl: f.sdl,
      dataGraph: f.data === 'graphs' ? graphs : f.data,
      reasoning: f.reasoning === '' ? null : f.reasoning === 'true',
      introspection: f.introspection,
      persistedOnly: f.persistedOnly,
      limits,
      mutations: f.mutations ? (graph ? { graph } : {}) : null,
    },
    error: null,
  };
}

export const sameForm = (a: ConfigForm, b: ConfigForm) => JSON.stringify(a) === JSON.stringify(b);
