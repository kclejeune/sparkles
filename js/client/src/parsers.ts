import type * as RDF from '@rdfjs/types';
import {
  Bindings,
  BudgetExceededError,
  RdfSyntaxError,
  factory,
  isVariableName,
} from '@sparkles-rdf/common';
import type { BodyReader } from './transport.js';

const LIMIT = 64 << 20;
const pnBase =
  'A-Za-z\\u00C0-\\u00D6\\u00D8-\\u00F6\\u00F8-\\u02FF\\u0370-\\u037D\\u037F-\\u1FFF\\u200C-\\u200D\\u2070-\\u218F\\u2C00-\\u2FEF\\u3001-\\uD7FF\\uF900-\\uFDCF\\uFDF0-\\uFFFD\\u{10000}-\\u{EFFFF}';
const lateHeadUnits = 8 << 20;
const lateHeadRows = 10_000;
const blankStart = new RegExp(
  `^[${pnBase}_0-9][${pnBase}_0-9\\-\\u00b7\\u0300-\\u036f\\u203f\\u2040.]*`,
  'u',
);
const blankLabel = new RegExp(
  `^[${pnBase}_0-9](?:[${pnBase}_0-9\\-\\u00b7\\u0300-\\u036f\\u203f\\u2040.]*[${pnBase}_0-9\\-\\u00b7\\u0300-\\u036f\\u203f\\u2040])?$`,
  'u',
);
function malformed(message: string): never {
  throw new RdfSyntaxError(message);
}
function scalar(text: string) {
  for (const c of text) {
    const n = c.codePointAt(0)!;
    if (n >= 0xd800 && n <= 0xdfff) malformed('Invalid Unicode scalar');
  }
  return text;
}
function iri(value: unknown): string {
  if (
    typeof value !== 'string' ||
    !/^[A-Za-z][A-Za-z0-9+.-]*:/.test(value) ||
    /[\u0000-\u0020<>"{}|\\^`]/u.test(value) ||
    /%(?![\da-f]{2})/i.test(value)
  )
    malformed('Invalid absolute IRI');
  return scalar(value);
}
function object(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value))
    malformed('Expected a SPARQL JSON object');
  return value as Record<string, unknown>;
}
function triple(s: RDF.Term, p: RDF.Term, o: RDF.Term, f: RDF.DataFactory): RDF.Quad {
  if (
    !['NamedNode', 'BlankNode'].includes(s.termType) ||
    p.termType !== 'NamedNode' ||
    !['NamedNode', 'BlankNode', 'Literal', 'Quad'].includes(o.termType)
  )
    malformed('Invalid triple-term positions');
  return f.quad(s as RDF.Quad_Subject, p as RDF.Quad_Predicate, o as RDF.Quad_Object);
}
function language(tag: string, direction?: string) {
  if (
    !/^[a-z]+(?:-[a-z\d]+)*$/i.test(tag) ||
    (direction !== undefined && direction !== 'ltr' && direction !== 'rtl')
  )
    malformed('Invalid language or direction');
}
export function queryTerm(value: unknown, f: RDF.DataFactory, depth = 0): RDF.Term {
  if (depth > 64) malformed('Triple-term nesting exceeds 64');
  const v = object(value);
  try {
    if (v.type === 'uri') return f.namedNode(iri(v.value));
    if (v.type === 'bnode' && typeof v.value === 'string') {
      if (!blankLabel.test(v.value)) malformed('Invalid blank node label');
      return f.blankNode(v.value);
    }
    if (v.type === 'triple') {
      const q = object(v.value);
      return triple(
        queryTerm(q.subject, f, depth + 1),
        queryTerm(q.predicate, f, depth + 1),
        queryTerm(q.object, f, depth + 1),
        f,
      );
    }
    if (v.type === 'literal' || v.type === 'typed-literal') {
      if (typeof v.value !== 'string') malformed('Literal value must be a string');
      scalar(v.value);
      if (v['xml:lang'] !== undefined) {
        if (typeof v['xml:lang'] !== 'string' || v.datatype !== undefined)
          malformed('Invalid language literal');
        const dir = v['its:dir'];
        if (dir !== undefined && typeof dir !== 'string') malformed('Invalid direction');
        language(v['xml:lang'], dir as string | undefined);
        return f.literal(
          v.value,
          dir ? { language: v['xml:lang'], direction: dir as 'ltr' | 'rtl' } : v['xml:lang'],
        );
      }
      if (v['its:dir'] !== undefined) malformed('Direction requires a language');
      return f.literal(
        v.value,
        f.namedNode(iri(v.datatype ?? 'http://www.w3.org/2001/XMLSchema#string')),
      );
    }
    return malformed('Unknown SPARQL result term');
  } catch (e) {
    if (e instanceof RdfSyntaxError) throw e;
    return malformed(`Invalid SPARQL result term: ${e instanceof Error ? e.message : String(e)}`);
  }
}

interface LateHeadAdmission {
  phase: 'off' | 'row-start' | 'row';
  units: number;
  rows: number;
}

function lateHeadBudgetExceeded(): never {
  throw new BudgetExceededError(
    'SPARQL JSON before head.vars exceeds 10,000 rows or 8 Mi UTF-16 token units',
  );
}

// Keep one token/row at a time; tokens may span UTF-8 chunks.
// Tokenize synchronously within a decoded chunk. A promise marks a refill,
// so parsing a binding pays for I/O only when it actually crosses chunks.
function* tokens(
  reader: Pick<BodyReader, 'read'>,
  lateHead: LateHeadAdmission,
): Generator<string | Promise<void>> {
  const decoder = new TextDecoder('utf-8', { fatal: true });
  let buffer = '';
  let pos = 0;
  let eof = false;
  async function more() {
    const r = await reader.read();
    eof = r.done;
    try {
      buffer = decoder.decode(r.value, { stream: !eof });
      pos = 0;
    } catch {
      malformed('Invalid UTF-8 in SPARQL JSON');
    }
  }
  while (true) {
    while (pos < buffer.length && ' \t\r\n'.includes(buffer[pos])) pos++;
    if (pos === buffer.length) {
      if (eof) return;
      yield more();
      continue;
    }
    const first = buffer[pos];
    if (lateHead.phase === 'row-start') {
      if (first === ']') lateHead.phase = 'off';
      else {
        if (lateHead.rows === 0) lateHeadBudgetExceeded();
        if (first !== '{') malformed('Expected a SPARQL JSON object');
        lateHead.rows--;
        lateHead.phase = 'row';
      }
    }
    const staging = lateHead.phase === 'row';
    const limit = staging ? lateHead.units : LIMIT;
    if ('{}[]:,'.includes(first)) {
      if (staging) {
        if (limit === 0) lateHeadBudgetExceeded();
        lateHead.units--;
      }
      pos++;
      yield first;
      continue;
    }
    const quoted = first === '"';
    let start = pos;
    if (quoted) pos++;
    let escaped = false;
    let units = 0;
    let part = '';
    const parts: string[] = [];
    while (true) {
      let complete = false;
      while (pos < buffer.length && units + pos - start <= limit) {
        const ch = buffer[pos];
        if (!quoted && ' \t\r\n{}[]:,'.includes(ch)) {
          complete = true;
          break;
        }
        pos++;
        if (quoted && !escaped && ch === '"') {
          complete = true;
          break;
        }
        escaped = !escaped && ch === '\\';
      }
      units += pos - start;
      if (units > limit || (staging && quoted && !complete && units === limit)) {
        if (staging) lateHeadBudgetExceeded();
        throw new BudgetExceededError('SPARQL JSON token exceeds 64 MiB');
      }
      part += buffer.slice(start, pos);
      if (complete || (eof && !quoted)) {
        if (staging) lateHead.units -= units;
        yield parts.length ? parts.join('') + part : part;
        break;
      }
      if (eof) malformed('Incomplete SPARQL JSON');
      // Collapse small fragments in bounded groups, including single-byte streams.
      if (part.length >= 16384) {
        parts.push(part);
        part = '';
      }
      yield more();
      start = 0;
    }
  }
}

type Parse<T> = Generator<Promise<void>, T>;
async function runParser<T>(parser: Parse<T>): Promise<T> {
  for (;;) {
    const step = parser.next();
    if (step.done) return step.value;
    await step.value;
  }
}

class JsonTokens {
  position = 0;
  constructor(private stream: Generator<string | Promise<void>>) {}
  private *read(): Parse<string | undefined> {
    for (;;) {
      const r = this.stream.next();
      if (r.done) return undefined;
      if (typeof r.value === 'string') {
        this.position += r.value.length;
        return r.value;
      }
      yield r.value;
    }
  }
  private *required(): Parse<string> {
    return (yield* this.read()) ?? malformed('Unexpected end of SPARQL JSON');
  }
  take() {
    return runParser(this.read());
  }
  next() {
    return runParser(this.required());
  }
  async expect(value: string) {
    if ((await this.next()) !== value) malformed('Expected ' + value + ' in SPARQL JSON');
  }
  key(token: string): string {
    const key = this.primitive(token);
    if (typeof key !== 'string') malformed('JSON object keys must be strings');
    return key;
  }
  primitive(token: string): unknown {
    try {
      return JSON.parse(token);
    } catch {
      return malformed('Invalid SPARQL JSON token');
    }
  }
  value(first?: string) {
    return runParser(this.parseValue(first));
  }
  private *parseValue(first?: string, depth = 0, start = this.position): Parse<unknown> {
    if (depth > 64) malformed('SPARQL JSON nesting exceeds 64');
    if (this.position - start > LIMIT)
      throw new BudgetExceededError('SPARQL JSON object exceeds 64 MiB');
    const token = first ?? (yield* this.required());
    if (token !== '{' && token !== '[') return this.primitive(token);
    const result: Record<string, unknown> | unknown[] = token === '{' ? Object.create(null) : [];
    const end = token === '{' ? '}' : ']';
    let t = yield* this.required();
    if (t === end) return result;
    while (true) {
      if (Array.isArray(result)) result.push(yield* this.parseValue(t, depth + 1, start));
      else {
        const key = this.key(t);
        if (Object.hasOwn(result, key)) malformed('Duplicate JSON object member');
        if ((yield* this.required()) !== ':') malformed('Expected : in SPARQL JSON');
        result[key] = yield* this.parseValue(undefined, depth + 1, start);
      }
      if (this.position - start > LIMIT)
        throw new BudgetExceededError('SPARQL JSON object exceeds 64 MiB');
      t = yield* this.required();
      if (t === end) return result;
      if (t !== ',') malformed('Invalid SPARQL JSON delimiter');
      t = yield* this.required();
    }
  }
}
export async function* jsonRows(
  reader: Pick<BodyReader, 'read'>,
  metadata: { variables?: readonly RDF.Variable[] },
  f: RDF.DataFactory,
): AsyncGenerator<Bindings, boolean | undefined> {
  const lateHead: LateHeadAdmission = { phase: 'off', units: lateHeadUnits, rows: lateHeadRows };
  const input = new JsonTokens(tokens(reader, lateHead));
  await input.expect('{');
  let key = await input.next();
  let kind: 'boolean' | 'bindings' | undefined;
  let answer: boolean | undefined;
  let declared: Set<string> | undefined;
  const staged: Record<string, unknown>[] = [];
  const seen = new Set<string>();
  const nextRow = () => {
    if (!declared) lateHead.phase = 'row-start';
    return input.next();
  };
  const checkBinding = (value: Record<string, unknown>, names: Set<string>) => {
    if (Object.keys(value).some((name) => !names.has(name)))
      malformed('Binding is absent from the variable list');
  };
  const decodeBinding = (value: Record<string, unknown>) =>
    new Bindings(Object.entries(value).map(([k, v]) => [k, queryTerm(v, f)]));
  while (key !== '}') {
    const name = input.key(key);
    if (seen.has(name)) malformed('Duplicate SPARQL JSON member');
    seen.add(name);
    await input.expect(':');
    if (name === 'head') {
      const head = object(await input.value());
      if (head.vars !== undefined) {
        if (!Array.isArray(head.vars) || !head.vars.every(isVariableName))
          malformed('Invalid SPARQL variable list');
        declared = new Set(head.vars);
        if (declared.size !== head.vars.length) malformed('Invalid SPARQL variable list');
        for (const value of staged) checkBinding(value, declared);
        metadata.variables = Object.freeze(
          head.vars.map((v) => (f.variable ?? factory.variable!).call(f, v)),
        );
        for (const value of staged) yield decodeBinding(value);
        staged.length = 0;
      } else if (kind === 'bindings') {
        malformed('Missing SELECT variable list');
      }
    } else if (name === 'results') {
      if (kind) malformed('Mixed ASK and SELECT results');
      kind = 'bindings';
      if (seen.has('head') && !declared) malformed('Missing SELECT variable list');
      await input.expect('{');
      let resultKey = await input.next();
      let bindings = false;
      while (resultKey !== '}') {
        const member = input.key(resultKey);
        await input.expect(':');
        if (member === 'bindings') {
          if (bindings) malformed('Duplicate bindings array');
          bindings = true;
          await input.expect('[');
          let row = await nextRow();
          while (row !== ']') {
            const value = object(await input.value(row));
            if (declared) {
              checkBinding(value, declared);
              yield decodeBinding(value);
            } else {
              lateHead.phase = 'off';
              staged.push(value);
            }
            row = await input.next();
            if (row === ']') break;
            if (row !== ',') malformed('Invalid bindings array');
            row = await nextRow();
            if (row === ']') malformed('Trailing bindings comma');
          }
        } else await input.value();
        resultKey = await input.next();
        if (resultKey === '}') break;
        if (resultKey !== ',') malformed('Invalid results delimiter');
        resultKey = await input.next();
        if (resultKey === '}') malformed('Trailing results comma');
      }
      if (!bindings) malformed('Missing bindings array');
    } else if (name === 'boolean') {
      if (kind) malformed('Mixed ASK and SELECT results');
      kind = 'boolean';
      const value = await input.value();
      if (typeof value !== 'boolean') malformed('Invalid ASK boolean');
      answer = value;
    } else await input.value();
    key = await input.next();
    if (key === '}') break;
    if (key !== ',') malformed('Invalid SPARQL JSON delimiter');
    key = await input.next();
    if (key === '}') malformed('Trailing SPARQL JSON comma');
  }
  if (!kind) malformed('Missing SPARQL query results');
  if (kind === 'bindings' && !declared) malformed('Missing SELECT variable list');
  if ((await input.take()) !== undefined) malformed('Trailing SPARQL JSON data');
  return answer;
}

/** One complete N-Quads line, including RDF 1.2 triple terms. */
export function parseNQuad(text: string, f: RDF.DataFactory): RDF.Quad | null {
  let at = 0;
  const spaces = () => {
    const start = at;
    while (text[at] === ' ' || text[at] === '\t' || text[at] === '\r') at++;
    return at !== start;
  };
  const required = () => {
    if (!spaces()) malformed('Missing N-Quads whitespace');
  };
  const escape = () => {
    const c = text[at++];
    if (c === 'u' || c === 'U') {
      const count = c === 'u' ? 4 : 8;
      const hex = text.slice(at, at + count);
      if (!new RegExp(`^[\\da-f]{${count}}$`, 'i').test(hex)) malformed('Invalid Unicode escape');
      at += count;
      const n = parseInt(hex, 16);
      if (n > 0x10ffff || (n >= 0xd800 && n <= 0xdfff)) malformed('Invalid Unicode escape');
      return String.fromCodePoint(n);
    }
    const escapes: Record<string, string> = {
      t: '\t',
      b: '\b',
      n: '\n',
      r: '\r',
      f: '\f',
      '"': '"',
      "'": "'",
      '\\': '\\',
    };
    return escapes[c] ?? malformed('Invalid RDF escape');
  };
  const term = (depth = 0): RDF.Term => {
    if (depth > 64) malformed('Triple-term nesting exceeds 64');
    if (text.startsWith('<<(', at)) {
      at += 3;
      spaces();
      const s = term(depth + 1);
      required();
      const p = term(depth + 1);
      required();
      const o = term(depth + 1);
      spaces();
      if (!text.startsWith(')>>', at)) malformed('Invalid triple term');
      at += 3;
      return triple(s, p, o, f);
    }
    if (text[at] === '<') {
      at++;
      let value = '';
      while (at < text.length && text[at] !== '>') {
        const c = text[at++];
        if (c === '\\') {
          if (text[at] !== 'u' && text[at] !== 'U') malformed('Invalid IRI escape');
          value += escape();
        } else value += c;
      }
      if (text[at++] !== '>') malformed('Unterminated IRI');
      return f.namedNode(iri(value));
    }
    if (text.startsWith('_:', at)) {
      at += 2;
      const m = blankStart.exec(text.slice(at));
      if (!m) malformed('Invalid blank node');
      const label = m[0].replace(/\.+$/, '');
      at += label.length;
      return f.blankNode(label);
    }
    if (text[at] === '"') {
      at++;
      let value = '';
      let closed = false;
      while (at < text.length) {
        const c = text[at++];
        if (c === '"') {
          closed = true;
          break;
        }
        if (c === '\n' || c === '\r') malformed('Unescaped literal newline');
        value += c === '\\' ? escape() : c;
      }
      if (!closed) malformed('Unterminated literal');
      scalar(value);
      if (text[at] === '@') {
        at++;
        const m = /^[a-z]+(?:-[a-z\d]+)*/i.exec(text.slice(at));
        if (!m) malformed('Invalid language tag');
        at += m[0].length;
        const tag = m[0];
        let dir: 'ltr' | 'rtl' | undefined;
        if (text.startsWith('--ltr', at) || text.startsWith('--rtl', at)) {
          dir = text.slice(at + 2, at + 5) as 'ltr' | 'rtl';
          at += 5;
        }
        language(tag, dir);
        return f.literal(value, dir ? { language: tag, direction: dir } : tag);
      }
      if (text.startsWith('^^', at)) {
        at += 2;
        const datatype = term(depth + 1);
        if (datatype.termType !== 'NamedNode') malformed('Invalid datatype');
        return f.literal(value, datatype);
      }
      return f.literal(value);
    }
    return malformed('Invalid N-Quads term');
  };
  try {
    spaces();
    if (at === text.length || text[at] === '#') return null;
    const s = term();
    required();
    const p = term();
    required();
    const o = term();
    const separated = spaces();
    let g: RDF.Term = f.defaultGraph();
    if (text[at] !== '.') {
      if (!separated) malformed('Missing graph whitespace');
      g = term();
      spaces();
    }
    if (
      text[at++] !== '.' ||
      (text.slice(at).trim() && !text.slice(at).trimStart().startsWith('#'))
    )
      malformed('Invalid N-Quads terminator');
    if (
      !['NamedNode', 'BlankNode'].includes(s.termType) ||
      p.termType !== 'NamedNode' ||
      !['NamedNode', 'BlankNode', 'Literal', 'Quad'].includes(o.termType) ||
      !['NamedNode', 'BlankNode', 'DefaultGraph'].includes(g.termType)
    )
      malformed('Invalid N-Quads positions');
    return f.quad(
      s as RDF.Quad_Subject,
      p as RDF.Quad_Predicate,
      o as RDF.Quad_Object,
      g as RDF.Quad_Graph,
    );
  } catch (e) {
    if (e instanceof RdfSyntaxError) throw e;
    return malformed(`Invalid N-Quads: ${e instanceof Error ? e.message : String(e)}`);
  }
}
