// A reader of ShExC, the compact syntax of ShEx (https://shex.io/shex-semantics/#shexc), for
// the shape diagram. It keeps what the diagram draws and leaves semantic actions and
// annotations out. A text it cannot read is an error with its line, so a diagram never
// shows a part of a schema as if it were the whole. The server parses the schema to validate.

import { displayIri, type PrefixMap } from './rdf';
import { multiplicity, type ShapeDiagram, type ShapeNode } from './shape-diagram';

type Token = {
  text: string;
  kind: 'iri' | 'name' | 'word' | 'string' | 'number' | 'punct';
  at: number;
};

const TOKEN = new RegExp(
  [
    String.raw`(?<skip>\s+|#[^\n]*|/\*[\s\S]*?\*/)`,
    String.raw`(?<iri><[^\s<>"{}|\\^\x60]*>)`,
    String.raw`(?<string>'''[\s\S]*?'''|"""[\s\S]*?"""|"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*')`,
    String.raw`(?<regex>/(?:[^/\\\n]|\\.)+/[smix]*)`,
    String.raw`(?<action>%[^{%\s]*\s*(?:\{(?:[^%\\]|\\.)*%\}|%))`,
    String.raw`(?<lang>@[A-Za-z]+(?:-[A-Za-z0-9]+)*~?(?![\w:.-]))`,
    String.raw`(?<name>_:[\w\u00C0-\uFFFF][\w\u00C0-\uFFFF.-]*|(?:[A-Za-z\u00C0-\uFFFF][\w\u00C0-\uFFFF.-]*)?:(?:[\w\u00C0-\uFFFF:.%\\-]*[\w\u00C0-\uFFFF:%\\-])?)`,
    String.raw`(?<number>[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?)`,
    String.raw`(?<word>[A-Za-z]\w*)`,
    String.raw`(?<punct>\^\^|//|[@{}()[\]|;,.*+?^&$=~-])`,
  ].join('|'),
  'uy',
);

export class ShexSyntaxError extends Error {
  constructor(
    message: string,
    readonly line: number,
  ) {
    super(`Line ${line}: ${message}`);
  }
}

function tokens(text: string): Token[] {
  const out: Token[] = [];
  TOKEN.lastIndex = 0;
  while (TOKEN.lastIndex < text.length) {
    const at = TOKEN.lastIndex;
    const m = TOKEN.exec(text);
    if (!m) throw new ShexSyntaxError(`unexpected ${JSON.stringify(text[at])}`, lineOf(text, at));
    const g = m.groups!;
    if (g.skip != null || g.action != null) continue;
    const kind =
      g.iri != null
        ? 'iri'
        : g.name != null
          ? 'name'
          : g.string != null || g.regex != null || g.lang != null
            ? 'string'
            : g.number != null
              ? 'number'
              : g.word != null
                ? 'word'
                : 'punct';
    out.push({ text: m[0], kind, at });
  }
  return out;
}

const lineOf = (text: string, at: number) => text.slice(0, at).split('\n').length;

/** What a shape expression says: the text of its own constraints, and what it refers to. */
type Expr = { text: string[]; links: { to: string; label: string }[] };

const FACETS = new Set([
  'LENGTH',
  'MINLENGTH',
  'MAXLENGTH',
  'MININCLUSIVE',
  'MINEXCLUSIVE',
  'MAXINCLUSIVE',
  'MAXEXCLUSIVE',
  'TOTALDIGITS',
  'FRACTIONDIGITS',
]);
const NODE_KINDS = new Set(['IRI', 'BNODE', 'NONLITERAL', 'LITERAL']);
const RDF_TYPE = 'http://www.w3.org/1999/02/22-rdf-syntax-ns#type';
const MAX_DEPTH = 64;

class Reader {
  private i = 0;
  private depth = 0;
  private base = '';
  private prefixes = new Map<string, string>();
  private toks: Token[];
  nodes = new Map<string, ShapeNode>();
  edges: ShapeDiagram['edges'] = [];
  private anonymous = 0;

  constructor(
    private src: string,
    private names: PrefixMap,
  ) {
    this.toks = tokens(src);
  }

  private get t(): Token | undefined {
    return this.toks[this.i];
  }
  private fail(want: string): never {
    const t = this.t;
    throw new ShexSyntaxError(
      t ? `expected ${want}, found ${t.text.slice(0, 40)}` : `expected ${want} before the end`,
      lineOf(this.src, t?.at ?? this.src.length),
    );
  }
  private is(text: string): boolean {
    const t = this.t;
    return (
      !!t &&
      (t.kind === 'word' ? t.text.toUpperCase() === text : t.kind === 'punct' && t.text === text)
    );
  }
  private take(text: string): boolean {
    if (!this.is(text)) return false;
    this.i++;
    return true;
  }
  private need(text: string) {
    if (!this.take(text)) this.fail(text);
  }
  private next(want: string): Token {
    const t = this.t;
    if (!t) this.fail(want);
    this.i++;
    return t;
  }

  /** An IRI or a prefixed name as an IRI, or a blank node label as `_:b`. */
  private iri(): string {
    const t = this.t;
    if (t?.kind === 'iri') {
      this.i++;
      const raw = t.text.slice(1, -1);
      if (!this.base || /^[A-Za-z][\w+.-]*:/.test(raw)) return raw;
      try {
        return new URL(raw, this.base).href;
      } catch {
        return raw;
      }
    }
    if (t?.kind === 'name') {
      if (t.text.startsWith('_:')) {
        this.i++;
        return t.text;
      }
      const c = t.text.indexOf(':');
      const ns = this.prefixes.get(t.text.slice(0, c));
      if (ns == null) this.fail(`a declared prefix for ${t.text}`);
      this.i++;
      return ns + t.text.slice(c + 1).replace(/\\(.)/g, '$1');
    }
    return this.fail('an IRI');
  }
  private atIri = () => this.t?.kind === 'iri' || this.t?.kind === 'name';

  private short = (iri: string) => (iri.startsWith('_:') ? iri : displayIri(iri, this.names));
  private link(source: string, target: string, label: string) {
    this.edges.push({ id: `e${this.edges.length}`, source, target, label });
  }
  private node(id: string, kind: ShapeNode['kind'], label: string, constraints: string[] = []) {
    const old = this.nodes.get(id);
    // a reference can come before the declaration, which then fills the node
    if (!old || (old.kind === 'value' && kind !== 'value'))
      this.nodes.set(id, { id, kind, label, constraints });
    return id;
  }

  schema(): ShapeDiagram {
    // names for the display: the schema's own prefixes win over the dataset's
    while (this.t) {
      if (this.take('PREFIX')) {
        const t = this.next('a prefix');
        if (t.kind !== 'name' || !t.text.endsWith(':')) this.fail('a prefix');
        const ns = this.next('a namespace');
        if (ns.kind !== 'iri') this.fail('a namespace');
        const name = t.text.slice(0, -1);
        this.prefixes.set(name, ns.text.slice(1, -1));
        if (name) this.names = { ...this.names, [name]: ns.text.slice(1, -1) };
      } else if (this.take('BASE')) this.base = this.next('an IRI').text.slice(1, -1);
      else if (this.take('IMPORT')) this.node(`import:${this.i}`, 'value', `import ${this.iri()}`);
      else if (this.is('START')) {
        this.i++;
        this.need('=');
        this.declare('START', 'start');
      } else {
        this.take('ABSTRACT');
        const label = this.iri();
        this.declare(label, this.short(label));
      }
    }
    return { nodes: [...this.nodes.values()], edges: this.edges };
  }

  private declare(id: string, label: string) {
    if (this.take('EXTERNAL')) {
      this.node(id, 'shape', label, ['external']);
      return;
    }
    this.node(id, 'shape', label);
    const at = this.nodes.get(id)!;
    at.constraints = this.attach(id, this.or(id));
  }

  /** Draw an expression's references from `id`, and return its own constraints. */
  private attach(id: string, e: Expr): string[] {
    for (const l of e.links) this.link(id, l.to, l.label);
    return e.text;
  }

  private or(owner: string): Expr {
    if (++this.depth > MAX_DEPTH) this.fail('fewer than 64 nested expressions');
    const parts = [this.and(owner)];
    while (this.take('OR')) parts.push(this.and(owner));
    this.depth--;
    return join(parts, 'or');
  }
  private and(owner: string): Expr {
    const parts = [this.not(owner)];
    while (this.take('AND')) parts.push(this.not(owner));
    return join(parts, 'and');
  }
  private not(owner: string): Expr {
    if (!this.take('NOT')) return this.atom(owner);
    const e = this.atom(owner);
    return {
      text: e.text.length ? [`not (${e.text.join(', ')})`] : [],
      links: e.links.map((l) => ({ ...l, label: `not ${l.label}`.trim() })),
    };
  }

  private atom(owner: string): Expr {
    const out: Expr = { text: [], links: [] };
    let any = false;
    for (;;) {
      if (this.take('(')) {
        const e = this.or(owner);
        this.need(')');
        out.text.push(...e.text);
        out.links.push(...e.links);
      } else if (this.t?.kind === 'string' && this.t.text.toUpperCase() === '@START') {
        this.i++;
        out.links.push({ to: this.node('START', 'value', 'start'), label: 'value' });
      } else if (this.t?.kind === 'string' && this.t.text.startsWith('@')) {
        // `@word` reads as a language tag, and here it can only be a shape without a prefix
        this.fail('a shape');
      } else if (this.take('@')) {
        const to = this.iri();
        out.links.push({ to: this.node(to, 'value', this.short(to)), label: 'value' });
      } else if (this.take('.')) out.text.push('any value');
      else if (
        (this.is('{') && !this.repeats()) ||
        this.is('CLOSED') ||
        this.is('EXTRA') ||
        this.is('EXTENDS') ||
        this.is('&')
      )
        this.shape(owner, out);
      else if (this.take('[')) out.text.push(this.valueSet());
      else if (this.t?.kind === 'word' && NODE_KINDS.has(this.t.text.toUpperCase()))
        out.text.push(this.next('a node kind').text.toUpperCase());
      else if (this.t?.kind === 'word' && FACETS.has(this.t.text.toUpperCase())) {
        const name = this.next('a facet').text.toUpperCase();
        out.text.push(`${name} ${this.literal()}`);
      } else if (this.t?.kind === 'string' && this.t.text.startsWith('/'))
        out.text.push(this.next('a pattern').text);
      else if (this.atIri() && !any) out.text.push(this.short(this.iri()));
      else break;
      any = true;
    }
    if (!any) this.fail('a shape expression');
    this.annotations();
    return out;
  }

  private literal(): string {
    const t = this.next('a value');
    if (!['number', 'string', 'word'].includes(t.kind)) {
      this.i--;
      return this.short(this.iri());
    }
    let text = t.text;
    if (this.take('^^')) text += `^^${this.short(this.iri())}`;
    else if (this.t?.kind === 'string' && this.t.text.startsWith('@')) text += this.next('').text;
    return text;
  }

  private valueSet(): string {
    const out: string[] = [];
    while (!this.take(']')) {
      if (this.take('-')) out.push(`- ${this.literal()}`);
      else if (this.take('.')) out.push('.');
      else if (this.take('@')) out.push('@');
      else out.push(this.literal());
      if (this.take('~')) out[out.length - 1] += '~';
    }
    const more = out.length > 6 ? ` … ${out.length - 6} more` : '';
    return `[${out.slice(0, 6).join(' ')}${more}]`;
  }

  /** `EXTRA p CLOSED { … }`: its triple constraints become nodes of `owner`. */
  private shape(owner: string, out: Expr) {
    for (;;) {
      if (this.take('CLOSED')) out.text.push('closed');
      else if (this.take('EXTRA')) {
        const extra: string[] = [];
        while (this.atIri() || this.isA()) extra.push(this.predicate().label);
        out.text.push(`extra ${extra.join(' ')}`);
      } else if (this.take('EXTENDS') || this.take('&')) {
        this.take('@');
        const to = this.iri();
        out.links.push({ to: this.node(to, 'value', this.short(to)), label: 'extends' });
      } else break;
    }
    this.need('{');
    if (!this.is('}')) this.choice(owner);
    this.need('}');
    this.annotations();
  }

  private isA = () => this.t?.kind === 'word' && this.t.text === 'a';
  private predicate(): { iri: string; label: string } {
    if (this.isA()) {
      this.i++;
      return { iri: RDF_TYPE, label: 'a' };
    }
    const iri = this.iri();
    return { iri, label: this.short(iri) };
  }

  /** Alternatives `a | b`. */
  private choice(owner: string) {
    if (++this.depth > MAX_DEPTH) this.fail('fewer than 64 nested expressions');
    const start = this.edges.length;
    this.group(owner);
    let choice = false;
    while (this.take('|')) {
      choice = true;
      this.group(owner);
    }
    if (choice)
      for (const e of this.edges.slice(start))
        if (e.source === owner && !e.label.includes('one of')) e.label += ' (one of)';
    this.depth--;
  }
  private group(owner: string) {
    this.unary(owner);
    while (this.take(';') || this.take(',')) {
      if (this.is('}') || this.is(')') || this.is('|')) break;
      this.unary(owner);
    }
  }
  private unary(owner: string) {
    if (this.take('$')) this.iri();
    if (this.take('&')) {
      const to = this.iri();
      this.link(owner, this.node(to, 'value', this.short(to)), 'includes');
      return;
    }
    if (this.take('(')) {
      const start = this.edges.length;
      this.choice(owner);
      this.need(')');
      const card = this.cardinality();
      if (card !== '1..1')
        for (const e of this.edges.slice(start))
          if (e.source === owner) e.label += `, group ${card}`;
      this.annotations();
      return;
    }
    const inverse = this.take('^');
    const p = this.predicate();
    const id = `${owner} constraint ${++this.anonymous}`;
    this.node(id, 'property', '');
    const e = this.or(id);
    const card = this.cardinality();
    this.annotations();
    const label = `${inverse ? '^' : ''}${p.label} ${card}`;
    const own = this.attach(id, e);
    this.nodes.set(id, {
      id,
      kind: 'property',
      label: own.length ? `${label}\n${own[0].slice(0, 60)}` : label,
      constraints: [`count ${card}`, ...own],
    });
    this.link(owner, id, 'property');
  }

  /** `{2,3}` repeats a triple constraint, where `{ ex:p . }` is a shape. */
  private repeats = () => this.toks[this.i + 1]?.kind === 'number';
  private cardinality(): string {
    if (this.take('*')) return '0..*';
    if (this.take('+')) return '1..*';
    if (this.take('?')) return '0..1';
    if (!this.is('{') || !this.repeats()) return '1..1';
    this.i++;
    const min = Number(this.next('a number').text);
    let max: number | null = min;
    if (this.take(','))
      max = this.take('*') || this.is('}') ? null : Number(this.next('a number').text);
    this.need('}');
    if (Number.isNaN(min) || Number.isNaN(max)) this.fail('a repeat count');
    return multiplicity(min, max);
  }

  private annotations() {
    while (this.take('//')) {
      this.predicate();
      this.literal();
    }
  }
}

function join(parts: Expr[], word: 'and' | 'or'): Expr {
  if (parts.length === 1) return parts[0];
  const text = parts.map((p) => p.text.join(', ')).filter(Boolean);
  return {
    text: word === 'and' ? text : text.length ? [text.join(' or ')] : [],
    links: parts.flatMap((p) =>
      p.links.map((l) => ({ ...l, label: word === 'or' ? `or ${l.label}` : l.label })),
    ),
  };
}

/**
 * The diagram of a ShExC schema. ShExJ, which starts with `{`, and texts with an error
 * throw.
 */
export function shexDiagram(schema: string, prefixes: PrefixMap): ShapeDiagram {
  if (schema.trimStart().startsWith('{'))
    throw new Error('The diagram reads schemas in the compact syntax, ShExC, and not in ShExJ.');
  return new Reader(schema, prefixes).schema();
}
