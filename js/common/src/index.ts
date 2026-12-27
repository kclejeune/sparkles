import type * as RDF from '@rdfjs/types';

export type { RDF };
const XSD = 'http://www.w3.org/2001/XMLSchema#';
const RDF_NS = 'http://www.w3.org/1999/02/22-rdf-syntax-ns#';
const quote = (s: string) => JSON.stringify(s);
/** set while the engine builds a term from text the engine has already checked */
let trusted = false;
const iri = (s: string) => {
  if (!/^[A-Za-z][A-Za-z0-9+.-]*:[^\s\u0000-\u0020\u007F-\u009F\uD800-\uDFFF<>"{}|\\^`]*$/u.test(s))
    throw new InvalidInputError(`Invalid absolute IRI: ${s}`);
  return s;
};

export class SparklesError extends Error {
  constructor(
    message: string,
    public code = 'ERR_SPARKLES',
    public details: Record<string, unknown> = {},
  ) {
    super(message);
    this.name = new.target.name;
  }
}
export class SparqlSyntaxError extends SparklesError {
  constructor(m: string, d = {}) {
    super(m, 'ERR_SPARKLES_SPARQL_SYNTAX', d);
  }
}
export class RdfSyntaxError extends SparklesError {
  constructor(m: string, d = {}) {
    super(m, 'ERR_SPARKLES_RDF_SYNTAX', d);
  }
}
export class InvalidInputError extends SparklesError {
  constructor(m: string, d = {}) {
    super(m, 'ERR_SPARKLES_INVALID_INPUT', d);
  }
}
export class UnsupportedError extends SparklesError {
  constructor(m: string, d = {}) {
    super(m, 'ERR_SPARKLES_UNSUPPORTED', d);
  }
}
export class QueryTimeoutError extends SparklesError {
  constructor(m = 'Operation timed out', d = {}) {
    super(m, 'ERR_SPARKLES_TIMEOUT', d);
  }
}
export class CancelledError extends SparklesError {
  constructor(m = 'Operation cancelled', d = {}) {
    super(m, 'ERR_SPARKLES_CANCELLED', d);
  }
}
export class BudgetExceededError extends SparklesError {
  constructor(m: string, d = {}) {
    super(m, 'ERR_SPARKLES_BUDGET', d);
  }
}
export class StorageError extends SparklesError {
  constructor(m: string, d = {}) {
    super(m, 'ERR_SPARKLES_STORAGE', d);
  }
}
export class DatasetLockedError extends StorageError {
  constructor(m: string, d = {}) {
    super(m, d);
    this.code = 'ERR_SPARKLES_DATASET_LOCKED';
  }
}
export class ConflictError extends SparklesError {
  constructor(m: string, d = {}) {
    super(m, 'ERR_SPARKLES_CONFLICT', d);
  }
}
/** A writer or admission slot was unavailable. */
export class BusyError extends ConflictError {
  constructor(m: string, d = {}) {
    super(m, d);
    this.code = 'ERR_SPARKLES_BUSY';
  }
}
export class NotFoundError extends SparklesError {
  constructor(m: string, d = {}) {
    super(m, 'ERR_SPARKLES_NOT_FOUND', d);
  }
}
export class PermissionDeniedError extends SparklesError {
  constructor(m: string, d = {}) {
    super(m, 'ERR_SPARKLES_PERMISSION', d);
  }
}
export class ServiceError extends SparklesError {
  constructor(m: string, d = {}) {
    super(m, 'ERR_SPARKLES_SERVICE', d);
  }
}
export class WriteRejectedError extends SparklesError {
  constructor(m: string, d = {}) {
    super(m, 'ERR_SPARKLES_WRITE_REJECTED', d);
  }
}
/** A failure inside the native addon, such as a panic, rather than in the caller's input. */
export class InternalError extends SparklesError {
  constructor(m: string, d = {}) {
    super(m, 'ERR_SPARKLES_INTERNAL', d);
  }
}
const errorClasses: Record<string, new (m: string, d?: Record<string, unknown>) => SparklesError> =
  {
    SparqlSyntaxError,
    RdfSyntaxError,
    InvalidInputError,
    UnsupportedError,
    QueryTimeoutError,
    CancelledError,
    BudgetExceededError,
    StorageError,
    DatasetLockedError,
    ConflictError,
    BusyError,
    NotFoundError,
    PermissionDeniedError,
    ServiceError,
    WriteRejectedError,
    InternalError,
  };
export function nativeError(error: unknown): Error {
  if (!(error instanceof Error)) return new SparklesError(String(error));
  try {
    const data = JSON.parse(error.message);
    const Constructor = errorClasses[data.kind];
    if (Constructor) return new Constructor(data.message, data.details);
  } catch {
    /* Foreign runtime error. */
  }
  return error;
}

abstract class BaseTerm {
  abstract readonly termType: RDF.Term['termType'];
  constructor(public readonly value: string) {}
  equals(other: RDF.Term | null | undefined): boolean {
    return !!other && this.termType === other.termType && this.value === other.value;
  }
  abstract toString(): string;
}
export class NamedNode<Iri extends string = string> extends BaseTerm implements RDF.NamedNode<Iri> {
  readonly termType = 'NamedNode';
  declare readonly value: Iri;
  constructor(value: Iri) {
    super(trusted ? value : iri(value));
  }
  toString() {
    return `<${this.value}>`;
  }
}
const xsdString = new NamedNode(XSD + 'string');
const rdfLangString = new NamedNode(RDF_NS + 'langString');
const rdfDirLangString = new NamedNode(RDF_NS + 'dirLangString');
/**
 * The datatypes that most typed literals carry, made once and shared by every literal of
 * a result batch decoded without a factory. Terms are immutable, so sharing them is safe.
 */
const commonDatatypes = new Map<string, NamedNode>(
  [
    xsdString,
    ...[
      'integer',
      'decimal',
      'double',
      'float',
      'boolean',
      'dateTime',
      'date',
      'time',
      'long',
      'int',
      'short',
      'byte',
      'nonNegativeInteger',
      'positiveInteger',
      'anyURI',
      'gYear',
      'duration',
      'dateTimeStamp',
    ].map((name) => new NamedNode(XSD + name)),
    rdfLangString,
    rdfDirLangString,
    new NamedNode(RDF_NS + 'HTML'),
    new NamedNode(RDF_NS + 'XMLLiteral'),
    new NamedNode(RDF_NS + 'JSON'),
  ].map((node) => [node.value, node]),
);
/** A `NamedNode` for an IRI the engine produced, which it has already validated. */
function trustedNamedNode(value: string) {
  trusted = true;
  const node = new NamedNode(value);
  trusted = false;
  return node;
}
export class BlankNode extends BaseTerm implements RDF.BlankNode {
  readonly termType = 'BlankNode';
  toString() {
    return `_:${this.value}`;
  }
}
export class Variable extends BaseTerm implements RDF.Variable {
  readonly termType = 'Variable';
  toString() {
    return `?${this.value}`;
  }
}
export class DefaultGraph extends BaseTerm implements RDF.DefaultGraph {
  readonly termType = 'DefaultGraph';
  declare readonly value: '';
  constructor() {
    super('');
  }
  toString() {
    return '';
  }
}
export class Literal extends BaseTerm implements RDF.Literal {
  readonly termType = 'Literal';
  constructor(
    value: string,
    public readonly language = '',
    public readonly datatype: NamedNode = xsdString,
    public readonly direction: '' | 'ltr' | 'rtl' = '',
  ) {
    super(value);
  }
  override equals(other: RDF.Term | null | undefined) {
    return (
      !!other &&
      other.termType === 'Literal' &&
      this.value === other.value &&
      this.language === other.language &&
      this.direction === (other.direction ?? '') &&
      this.datatype.equals(other.datatype)
    );
  }
  toString() {
    return (
      quote(this.value) +
      (this.language
        ? `@${this.language}${this.direction ? '--' + this.direction : ''}`
        : this.datatype.value === XSD + 'string'
          ? ''
          : `^^${this.datatype}`)
    );
  }
  toJs(): unknown {
    const t = this.datatype.value.slice(XSD.length);
    if (!this.datatype.value.startsWith(XSD)) return this.value;
    if (t === 'boolean' && ['true', 'false', '0', '1'].includes(this.value))
      return ['true', '1'].includes(this.value);
    if (t === 'integer' && /^[+-]?\d+$/.test(this.value)) {
      const v = BigInt(this.value);
      return v >= BigInt(Number.MIN_SAFE_INTEGER) && v <= BigInt(Number.MAX_SAFE_INTEGER)
        ? Number(v)
        : v;
    }
    if (['double', 'float'].includes(t)) {
      if (this.value === 'INF') return Infinity;
      if (this.value === '-INF') return -Infinity;
      if (this.value === 'NaN') return NaN;
      if (/^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?$/.test(this.value))
        return Number(this.value);
    }
    if (t === 'dateTime') {
      const d = new Date(this.value);
      if (!Number.isNaN(d.valueOf())) return d;
    }
    if (t === 'base64Binary') {
      try {
        return Uint8Array.from(atob(this.value), (c) => c.charCodeAt(0));
      } catch {
        return this.value;
      }
    }
    if (t === 'hexBinary' && /^(?:[\da-f]{2})*$/i.test(this.value))
      return Uint8Array.from(this.value.match(/../g) ?? [], (c) => parseInt(c, 16));
    return this.value;
  }
}
export class Quad extends BaseTerm implements RDF.Quad {
  readonly termType = 'Quad';
  declare readonly value: '';
  constructor(
    public readonly subject: RDF.Quad_Subject,
    public readonly predicate: RDF.Quad_Predicate,
    public readonly object: RDF.Quad_Object,
    public readonly graph: RDF.Quad_Graph = defaultGraph,
  ) {
    super('');
  }
  /** Also true for an equal quad without a `termType`, as factories before RDF-star made. */
  override equals(other: RDF.Term | null | undefined) {
    return (
      !!other &&
      (other.termType === 'Quad' || (!other.termType && 'subject' in other)) &&
      this.subject.equals(other.subject) &&
      this.predicate.equals(other.predicate) &&
      this.object.equals(other.object) &&
      this.graph.equals(other.graph)
    );
  }
  toString() {
    return `${this.subject} ${this.predicate} ${this.object}${this.graph.termType === 'DefaultGraph' ? '' : ` ${this.graph}`}`;
  }
}
const defaultGraph = new DefaultGraph();
// Turtle PN_CHARS_BASE, PN_CHARS_U and PN_CHARS (RDF blank-node labels).
const pnBase =
  'A-Za-z\\u00C0-\\u00D6\\u00D8-\\u00F6\\u00F8-\\u02FF\\u0370-\\u037D\\u037F-\\u1FFF\\u200C-\\u200D\\u2070-\\u218F\\u2C00-\\u2FEF\\u3001-\\uD7FF\\uF900-\\uFDCF\\uFDF0-\\uFFFD\\u{10000}-\\u{EFFFF}';
const variableName = new RegExp(
  `^[${pnBase}_0-9][${pnBase}_0-9\\u00b7\\u0300-\\u036f\\u203f\\u2040]*(?![\\s\\S])`,
  'u',
);
/** Whether a bare name matches the SPARQL VARNAME grammar. */
export function isVariableName(value: unknown): value is string {
  return typeof value === 'string' && variableName.test(value);
}
const blankLabel = new RegExp(
  `^[${pnBase}_0-9](?:[${pnBase}_0-9\\-\\u00B7\\u0300-\\u036F\\u203F-\\u2040.]*[${pnBase}_0-9\\-\\u00B7\\u0300-\\u036F\\u203F-\\u2040])?$`,
  'u',
);
let blankCounter = 0;
const blankSeed =
  globalThis.crypto?.randomUUID?.().replaceAll('-', '') ?? Math.random().toString(36).slice(2);
/** The RDF/JS factory, with the calls that RDF/JS implementations take beyond its types. */
export type DataFactory = RDF.DataFactory & {
  /** The empty string. */
  literal(): RDF.Literal;
  /** A missing term is copied as null. */
  fromTerm(original: null | undefined): null;
  fromTerm(original: RDF.Term): RDF.Term;
  fromTerm(original: RDF.Term | null | undefined): RDF.Term | null;
  /** A missing quad is copied as null. */
  fromQuad(original: null | undefined): null;
  fromQuad(original: RDF.Quad | null | undefined): RDF.Quad | null;
  /** The literal of a JavaScript string, boolean, number, bigint, Date or bytes. */
  fromJs(value: unknown): Literal;
};
export const factory: DataFactory = {
  namedNode: <Iri extends string>(v: Iri) => new NamedNode(v),
  blankNode: (v?: string) => {
    const label = v ?? `js${blankSeed}_${blankCounter++}`;
    if (!blankLabel.test(label)) throw new InvalidInputError('Invalid blank node label');
    return new BlankNode(label);
  },
  variable: (v: string) => {
    if (!isVariableName(v)) throw new InvalidInputError('Invalid variable name');
    return new Variable(v);
  },
  defaultGraph: () => defaultGraph,
  literal: (
    ...args: [value?: string, languageOrDatatype?: string | RDF.NamedNode | RDF.DirectionalLanguage]
  ) => {
    // `literal()` is the empty string, but an undefined value is an error of the caller
    const [value, languageOrDatatype] = args.length ? args : [''];
    if (typeof value !== 'string') throw new TypeError('Literal value must be a string');
    if (languageOrDatatype === '') return new Literal(value);
    if (
      typeof languageOrDatatype === 'string' ||
      (languageOrDatatype && 'language' in languageOrDatatype)
    ) {
      const language = (
        typeof languageOrDatatype === 'string' ? languageOrDatatype : languageOrDatatype.language
      ).toLowerCase();
      const direction =
        typeof languageOrDatatype === 'string' ? '' : (languageOrDatatype.direction ?? '');
      if (!/^[a-z]+(?:-[a-z\d]+)*$/i.test(language))
        throw new InvalidInputError('Invalid language tag');
      if (!['', 'ltr', 'rtl'].includes(direction)) throw new InvalidInputError('Invalid direction');
      return new Literal(value, language, direction ? rdfDirLangString : rdfLangString, direction);
    }
    if (languageOrDatatype == null) return new Literal(value);
    return new Literal(
      value,
      '',
      languageOrDatatype instanceof NamedNode
        ? languageOrDatatype
        : new NamedNode(languageOrDatatype.value),
    );
  },
  quad: (s, p, o, g = defaultGraph) => new Quad(s, p, o, g),
  // RDF/JS factories copy a missing term or quad as null
  fromTerm: (term: RDF.Term | null | undefined): any => (term ? decodeTerm(term) : null),
  fromQuad: (q: RDF.Quad | null | undefined): any =>
    q
      ? new Quad(
          decodeTerm(q.subject) as RDF.Quad_Subject,
          decodeTerm(q.predicate) as RDF.Quad_Predicate,
          decodeTerm(q.object) as RDF.Quad_Object,
          decodeTerm(q.graph) as RDF.Quad_Graph,
        )
      : null,
  fromJs(value: unknown) {
    if (typeof value === 'string') return new Literal(value);
    if (typeof value === 'boolean')
      return new Literal(String(value), '', new NamedNode(XSD + 'boolean'));
    if (typeof value === 'bigint')
      return new Literal(String(value), '', new NamedNode(XSD + 'integer'));
    if (typeof value === 'number') {
      if (Number.isInteger(value) && !Number.isSafeInteger(value))
        throw new InvalidInputError('Unsafe integer: use bigint');
      return new Literal(
        value === Infinity ? 'INF' : value === -Infinity ? '-INF' : String(value),
        '',
        new NamedNode(XSD + (Number.isInteger(value) ? 'integer' : 'double')),
      );
    }
    if (value instanceof Date)
      return new Literal(value.toISOString(), '', new NamedNode(XSD + 'dateTime'));
    if (value instanceof Uint8Array) {
      let text = '';
      for (const b of value) text += String.fromCharCode(b);
      return new Literal(btoa(text), '', new NamedNode(XSD + 'base64Binary'));
    }
    throw new TypeError('Unsupported JavaScript literal value');
  },
};

export type WireTerm = {
  termType: string;
  value: string;
  language?: string;
  direction?: '' | 'ltr' | 'rtl';
  datatype?: { value: string };
  subject?: WireTerm;
  predicate?: WireTerm;
  object?: WireTerm;
  graph?: WireTerm;
};
export function encodeTerm(term: RDF.Term): WireTerm {
  if (!term || typeof term.value !== 'string') throw new TypeError('Expected an RDF/JS term');
  switch (term.termType) {
    case 'NamedNode':
      // this package's NamedNode checked its IRI when it was made
      return {
        termType: term.termType,
        value: term instanceof NamedNode ? term.value : iri(term.value),
      };
    case 'BlankNode':
    case 'Variable':
    case 'DefaultGraph':
      return { termType: term.termType, value: term.value };
    case 'Literal':
      return {
        termType: term.termType,
        value: term.value,
        language: term.language,
        direction: term.direction ?? '',
        datatype: { value: term.datatype.value },
      };
    case 'Quad':
      return {
        termType: 'Quad',
        value: '',
        subject: encodeTerm(term.subject),
        predicate: encodeTerm(term.predicate),
        object: encodeTerm(term.object),
        graph: encodeTerm(term.graph),
      };
    default:
      throw new TypeError('Unknown RDF/JS term type');
  }
}
export function decodeTerm(term: WireTerm | RDF.Term, f: RDF.DataFactory = factory): RDF.Term {
  switch (term.termType) {
    case 'NamedNode':
      return f.namedNode(term.value);
    case 'BlankNode':
      return f.blankNode(term.value);
    case 'Variable':
      return f.variable!(term.value);
    case 'DefaultGraph':
      return f.defaultGraph();
    case 'Literal':
      return f.literal(
        term.value,
        term.language
          ? term.direction
            ? { language: term.language, direction: term.direction }
            : term.language
          : f.namedNode((term as WireTerm).datatype?.value ?? XSD + 'string'),
      );
    case 'Quad': {
      const q = term as WireTerm;
      return f.quad(
        decodeTerm(q.subject!, f) as RDF.Quad_Subject,
        decodeTerm(q.predicate!, f) as RDF.Quad_Predicate,
        decodeTerm(q.object!, f) as RDF.Quad_Object,
        decodeTerm(q.graph!, f) as RDF.Quad_Graph,
      );
    }
    default:
      throw new InvalidInputError(`Unknown term type ${term.termType}`);
  }
}

/** A variable's name without its leading `?` or `$`, when it has one. */
function bareName(key: string) {
  const first = key.charCodeAt(0);
  return first === 63 || first === 36 ? key.slice(1) : key;
}
/** the map of every empty `Bindings`, which nothing changes */
const noTerms = new Map<string, RDF.Term>();
export class Bindings implements Iterable<[Variable, RDF.Term]> {
  readonly type = 'bindings';
  private terms: Map<string, RDF.Term>;
  constructor(entries?: Iterable<[string | RDF.Variable, RDF.Term]>) {
    this.terms =
      entries === undefined
        ? noTerms
        : new Map(Array.from(entries, ([k, v]) => [typeof k === 'string' ? k : k.value, v]));
  }
  /** An independent row with all bound terms materialized. */
  detach(): Bindings {
    return new Bindings(this);
  }
  get size() {
    return this.terms.size;
  }
  get(key: string | RDF.Variable) {
    return this.terms.get(typeof key === 'string' ? bareName(key) : key.value);
  }
  has(key: string | RDF.Variable) {
    return this.get(key) !== undefined;
  }
  *keys() {
    for (const k of this.terms.keys()) yield new Variable(k);
  }
  values(): IterableIterator<RDF.Term> {
    return this.terms.values();
  }
  *[Symbol.iterator](): Iterator<[Variable, RDF.Term]> {
    for (const [k, v] of this.terms) yield [new Variable(k), v];
  }
  forEach(f: (term: RDF.Term, variable: Variable) => void) {
    for (const [k, v] of this) f(v, k);
  }
  equals(other: Bindings) {
    return this.size === other.size && Array.from(this).every(([k, v]) => v.equals(other.get(k)));
  }
  filter(f: (term: RDF.Term, variable: Variable) => boolean) {
    return new Bindings(Array.from(this).filter(([k, v]) => f(v, k)));
  }
  map(f: (term: RDF.Term, variable: Variable) => RDF.Term) {
    return new Bindings(Array.from(this, ([k, v]) => [k, f(v, k)]));
  }
  merge(other: Bindings) {
    return new Bindings([...this, ...other]);
  }
  toObject() {
    return Object.fromEntries(this.terms);
  }
}
export class LazyBindings<T = number> extends Bindings {
  /**
   * Each cell holds a term reference for `decode`, or zero or undefined for unbound.
   * `index`, when given, maps each name to its position in `names`. A result shares one
   * among its rows, so that `get` need not search `names`.
   */
  constructor(
    private names: string[],
    private cells: ArrayLike<T | undefined>,
    private decode: (index: T) => RDF.Term,
    private offset = 0,
    private index?: ReadonlyMap<string, number>,
  ) {
    super();
  }
  private cell(i: number) {
    return this.cells[this.offset + i];
  }
  override get size() {
    let n = 0;
    for (let i = 0; i < this.names.length; i++) if (this.cell(i)) n++;
    return n;
  }
  override get(key: string | RDF.Variable) {
    const name = typeof key === 'string' ? bareName(key) : key.value;
    const i = this.index ? (this.index.get(name) ?? -1) : this.names.indexOf(name);
    const cell = i >= 0 ? this.cell(i) : 0;
    return cell ? this.decode(cell) : undefined;
  }
  override *[Symbol.iterator](): Iterator<[Variable, RDF.Term]> {
    for (let i = 0; i < this.names.length; i++) {
      const cell = this.cell(i);
      if (cell) yield [new Variable(this.names[i]), this.decode(cell)];
    }
  }
  override *keys() {
    for (let i = 0; i < this.names.length; i++) if (this.cell(i)) yield new Variable(this.names[i]);
  }
  override *values() {
    for (const [, v] of this) yield v;
  }
  override toObject() {
    return Object.fromEntries(Array.from(this, ([k, v]) => [k.value, v]));
  }
}

/**
 * A named graph's name as the engine lists it, `I` and an IRI or `B` and a blank node
 * label. The term is made without checking the name, since the engine gives it as it was
 * stored, and a lenient load stores names that are not IRIs.
 * @internal
 */
export function storedGraphName(tagged: string): NamedNode | BlankNode {
  const name = tagged.slice(1);
  return tagged.startsWith('B') ? new BlankNode(name) : trustedNamedNode(name);
}

/**
 * The terms of a result batch in the engine's binary form: `text` holds the terms' text,
 * and `data` starts with a header of four words (entries, rows, cells per row, flags),
 * then four words per term entry, then the cells. The engine package decodes its
 * batches with this, and other code has no use for it. Terms are made on first use and
 * cached, with `f` when it is given and with this package's classes otherwise.
 * @internal
 */
export function wireTerms(text: string, data: Uint32Array, f?: RDF.DataFactory) {
  const cell = wireCells((a, b) => text.slice(a, b), data, f);
  return (i: number) => cell(i)();
}

/** A cell retains just its own text and dependencies. Keep this function outside
 * the dictionary builder so its closures cannot retain the batch or its cache. */
/** The datatype that a literal's entry refers to, which must be an IRI. */
function datatypeOf(term: RDF.Term): NamedNode {
  if (term.termType !== 'NamedNode')
    throw new InvalidInputError(
      `A ${term.termType} as the datatype of a literal in a result batch`,
    );
  return term as NamedNode;
}
function lazyTerm(
  kind: number,
  value: string,
  language: string,
  f?: RDF.DataFactory,
  first?: () => RDF.Term,
  second?: () => RDF.Term,
  third?: () => RDF.Term,
): () => RDF.Term {
  let term: RDF.Term | undefined;
  return () => {
    if (term) return term;
    switch (kind) {
      case 1:
        term = f ? f.namedNode(value) : (commonDatatypes.get(value) ?? trustedNamedNode(value));
        break;
      case 2:
        term = f ? f.blankNode(value) : new BlankNode(value);
        break;
      case 3: {
        const datatype = datatypeOf(first!());
        term = f ? f.literal(value, datatype) : new Literal(value, '', datatype);
        break;
      }
      case 4:
      case 5:
      case 6: {
        const direction = kind === 5 ? 'ltr' : kind === 6 ? 'rtl' : '';
        term = f
          ? f.literal(value, direction ? { language, direction } : language)
          : new Literal(value, language, direction ? rdfDirLangString : rdfLangString, direction);
        break;
      }
      case 7:
        term = f ? f.defaultGraph() : defaultGraph;
        break;
      case 8:
        term = (f ?? factory).quad(
          first!() as RDF.Quad_Subject,
          second!() as RDF.Quad_Predicate,
          third!() as RDF.Quad_Object,
          f ? f.defaultGraph() : defaultGraph,
        );
        break;
      default:
        throw new InvalidInputError(`Unknown term kind ${kind} in a result batch`);
    }
    return term;
  };
}

/** @internal The caller supplies a substring copy that cannot pin the batch text. */
export function wireCells(
  copy: (a: number, b: number) => string,
  data: Uint32Array,
  f?: RDF.DataFactory,
  cache: (() => RDF.Term)[] = [],
) {
  const base = data[3] >>> 1;
  const end = base + data[0];
  /** The entry `i` that the entry `from` refers to. An entry refers to earlier ones only. */
  function part(i: number, from: number) {
    if (i >= from) throw new InvalidInputError('A term of a result batch refers to a later one');
    return cell(i);
  }
  function cell(i: number): () => RDF.Term {
    if (cache[i]) return cache[i];
    if (i <= base || i >= end) throw new InvalidInputError('Unknown term in a result batch');
    const m = 4 + 4 * (i - base);
    const kind = data[m],
      a = data[m + 1],
      b = data[m + 2],
      c = data[m + 3];
    return (cache[i] =
      kind === 8
        ? lazyTerm(kind, '', '', f, part(a, i), part(b, i), part(c, i))
        : lazyTerm(
            kind,
            copy(a, b),
            kind >= 4 && kind <= 6 ? copy(b, c) : '',
            f,
            kind === 3 ? part(c, i) : undefined,
          ));
  }
  return cell;
}

/**
 * Adds the terms of a result batch to `terms`, by their number in the result, as this
 * package's classes. Such a term is smaller than a function that would make it on first
 * use, so it is made at once. A caller's factory goes through `wireCells`, which calls it
 * only for the terms that are read. The entries' texts follow one another, so `copy` is
 * asked for them in order. It must return a string that cannot pin the batch text.
 * @internal
 */
export function addWireTerms(
  copy: (a: number, b: number) => string,
  data: Uint32Array,
  terms: RDF.Term[],
) {
  const entries = data[0];
  const base = data[3] >>> 1;
  // an entry refers to earlier ones only, of this batch or of one it continues
  const known = (i: number) => {
    const term = terms[i];
    if (!term) throw new InvalidInputError('Unknown continued term');
    return term;
  };
  // no entry has this number, so the first literal looks its datatype up
  let datatypeId = -1;
  let datatype = xsdString;
  for (let i = 1, m = 8; i < entries; i++, m += 4) {
    const kind = data[m];
    const a = data[m + 1];
    const b = data[m + 2];
    const c = data[m + 3];
    let term: RDF.Term;
    switch (kind) {
      case 1:
        term = trustedNamedNode(copy(a, b));
        break;
      case 2:
        term = new BlankNode(copy(a, b));
        break;
      case 3:
        if (c !== datatypeId) {
          const own = datatypeOf(known(c));
          datatype = commonDatatypes.get(own.value) ?? own;
          datatypeId = c;
        }
        term = new Literal(copy(a, b), '', datatype);
        break;
      case 4:
        term = new Literal(copy(a, b), copy(b, c), rdfLangString);
        break;
      case 5:
      case 6:
        term = new Literal(copy(a, b), copy(b, c), rdfDirLangString, kind === 5 ? 'ltr' : 'rtl');
        break;
      case 7:
        term = defaultGraph;
        break;
      case 8:
        term = new Quad(
          known(a) as RDF.Quad_Subject,
          known(b) as RDF.Quad_Predicate,
          known(c) as RDF.Quad_Object,
        );
        break;
      default:
        throw new InvalidInputError(`Unknown term kind ${kind} in a result batch`);
    }
    terms[base + i] = term;
  }
}

export interface ProgressEvent {
  /** Monotonic completion fraction in `[0, 1]`. */
  fraction: number;
  /** Short description of the current phase. */
  message: string;
}
export interface OperationOptions {
  signal?: AbortSignal;
  timeout?: number;
  /** Optional latest-only progress callback for long-running operations. */
  onProgress?: (event: ProgressEvent) => void;
}
/** A historical read inherits today's policy. Profile selection is independent of query Auto. */
export interface InferenceOverrides {
  mode?: 'off' | 'materialized' | 'demand' | 'auto';
  profile?: 'auto' | 'rdfs' | 'rdfs-simple' | 'owl-rl' | 'owl-ql';
  maxDerived?: number;
}
export type DescribeMode = 'cbd' | 'scbd' | 'outgoing';
export interface DescribeOptions {
  mode?: DescribeMode;
  labels?: boolean;
  reifiers?: boolean;
  maxTriples?: number;
  maxDepth?: number;
}

/**
 * Describes a resource with the text of a CONSTRUCT that reads it as `?resource`. It answers
 * synchronously.
 */
export type DescribeCallback = (resource: RDF.Term) => string;
/** The DESCRIBE options of one query, which can hold a callback in place of a mode. */
export interface QueryDescribeOptions extends DescribeOptions {
  handler?: DescribeCallback;
}

/**
 * A plain copy of a caller's options, which reads each one once. A spread leaves out the ones
 * that an object inherits or hides, so `keys` names the ones that the operation takes.
 *
 * @internal
 */
export function ownOptions<T extends object>(options: T, keys: readonly string[]): T {
  if (Object.prototype.toString.call(options) !== '[object Object]') return options;
  const own = { ...options } as T & Record<string, unknown>;
  const prototype = Object.getPrototypeOf(options);
  // most calls pass an object literal, which has nothing more to give
  if (
    (prototype === Object.prototype || prototype === null) &&
    Object.getOwnPropertyNames(options).length === Object.keys(own).length
  )
    return own;
  // a set, since a key that gave undefined is not in the copy and would be read again
  for (const key of new Set(keys)) {
    if (Object.hasOwn(own, key)) continue;
    const value = (options as Record<string, unknown>)[key];
    if (value !== undefined) (own as Record<string, unknown>)[key] = value;
  }
  return own;
}

/** Reject unsupported controls before calling a transport or opening a cursor. */
export function supportedOptions(operation: string, options: object, keys: readonly string[]) {
  if (!options || Object.prototype.toString.call(options) !== '[object Object]')
    throw new InvalidInputError(`${operation} options must be an object`);
  for (const [key, value] of Object.entries(options))
    if (value !== undefined && !keys.includes(key))
      throw new UnsupportedError(`${operation} does not support ${key}`, {
        operation,
        option: key,
      });
}

export function describeOptions(value: DescribeMode | DescribeOptions): DescribeOptions {
  const options = typeof value === 'string' ? { mode: value } : value;
  supportedOptions('DESCRIBE', options, ['mode', 'labels', 'reifiers', 'maxTriples', 'maxDepth']);
  const out = { ...options };
  if (out.mode !== undefined) {
    if (
      typeof out.mode !== 'string' ||
      !['cbd', 'scbd', 'outgoing'].includes(out.mode.trim().toLowerCase())
    )
      throw new InvalidInputError('DESCRIBE mode must be cbd, scbd or outgoing');
    out.mode = out.mode.trim().toLowerCase() as DescribeMode;
  }
  for (const key of ['labels', 'reifiers'] as const)
    if (out[key] !== undefined && typeof out[key] !== 'boolean')
      throw new InvalidInputError(`DESCRIBE ${key} must be boolean`);
  for (const key of ['maxDepth', 'maxTriples'] as const) {
    const limit = out[key];
    if (
      limit !== undefined &&
      (!Number.isSafeInteger(limit) || limit <= 0 || (key === 'maxDepth' && limit > 0xffff_ffff))
    )
      throw new InvalidInputError(`DESCRIBE ${key} must be a positive integer in range`);
  }
  return out;
}

/** Defaults belong to one client. Cancellation and initial bindings belong to a call. */
export type QueryDefaults = Omit<QueryOptions, 'signal' | 'onProgress' | 'bindings'>;

export function snapshotDefaults(defaults: QueryDefaults = {}): QueryDefaults {
  const keys = queryKeys.filter((k) => k !== 'signal' && k !== 'bindings');
  defaults = ownOptions(defaults, keys);
  supportedOptions('Query defaults', defaults, keys);
  // A function cannot be cloned, and the resolved DESCRIBE options are flat.
  const { factory, describe, ...data } = resolveQueryOptions({}, defaults);
  return {
    ...structuredClone(data),
    factory,
    ...(describe === undefined ? {} : { describe: { ...(describe as QueryDescribeOptions) } }),
  };
}

export const updateKeys = [
  'signal',
  'timeout',
  'baseIri',
  'prefixes',
  'aggregateErrors',
  'message',
  'noWait',
  'ifHead',
  'dryRun',
] as const;

/** The DESCRIBE options of a query, which keep a callback as their handler. */
export function queryDescribeOptions(
  value: DescribeMode | DescribeCallback | QueryDescribeOptions,
): QueryDescribeOptions {
  const options = typeof value === 'function' ? { handler: value } : value;
  if (typeof options !== 'object' || options === null || options.handler === undefined)
    return describeOptions(value as DescribeMode | DescribeOptions);
  const { handler, ...rest } = options;
  if (typeof handler !== 'function')
    throw new InvalidInputError('DESCRIBE handler must be a function');
  if (rest.mode !== undefined)
    throw new InvalidInputError('DESCRIBE options take a mode or a handler, not both');
  return { ...describeOptions(rest), handler };
}

/** @internal */
export const queryKeys: readonly string[] = [
  'signal',
  'timeout',
  'baseIri',
  'prefixes',
  'at',
  'aggregateErrors',
  'includeInferred',
  'inference',
  'noCache',
  'execution',
  'allowMaterialization',
  'unionDefaultGraph',
  'bindings',
  'defaultGraph',
  'namedGraphs',
  'maxRows',
  'maxMemoryBytes',
  'maxRowsProduced',
  'factory',
  'batchSize',
  'batchBytes',
  'describe',
  'noWait',
];

export function resolveQueryOptions<T extends QueryOptions>(
  defaults: QueryDefaults,
  options: T,
  extra: readonly string[] = [],
): QueryOptions & T {
  const keys = extra.length ? [...queryKeys, ...extra] : queryKeys;
  options = ownOptions(options, keys);
  supportedOptions('Query', options, keys);
  const q = { ...defaults, ...options };
  // Null historically means inherit for these two read controls.
  if (q.at === null) delete q.at;
  if (q.includeInferred === null) delete q.includeInferred;
  if (q.baseIri !== undefined && typeof q.baseIri !== 'string')
    throw new InvalidInputError('baseIri must be a string');
  if (
    q.prefixes !== undefined &&
    (Object.prototype.toString.call(q.prefixes) !== '[object Object]' ||
      Object.values(q.prefixes).some((value) => typeof value !== 'string'))
  )
    throw new InvalidInputError('prefixes must map names to strings');
  if (
    q.bindings !== undefined &&
    !(q.bindings instanceof Bindings) &&
    Object.prototype.toString.call(q.bindings) !== '[object Object]'
  )
    throw new InvalidInputError('bindings must be a Bindings or a record of terms');
  if (q.inference !== undefined) {
    if (
      Object.prototype.toString.call(q.inference) !== '[object Object]' ||
      Object.keys(q.inference).some((k) => !['mode', 'profile', 'maxDerived'].includes(k))
    )
      throw new InvalidInputError('Invalid inference options');
    const { mode, profile, maxDerived } = q.inference;
    if (mode !== undefined && q.includeInferred !== undefined)
      throw new InvalidInputError('Choose either includeInferred or inference.mode');
    if (mode !== undefined && !['off', 'materialized', 'demand', 'auto'].includes(mode))
      throw new InvalidInputError('Invalid inference mode');
    if (
      profile !== undefined &&
      !['auto', 'rdfs', 'rdfs-simple', 'owl-rl', 'owl-ql'].includes(profile)
    )
      throw new InvalidInputError('Invalid inference profile');
    if (maxDerived !== undefined && (!Number.isSafeInteger(maxDerived) || maxDerived <= 0))
      throw new InvalidInputError('maxDerived must be a positive safe integer');
    if (
      (mode === 'off' || mode === 'materialized' || q.includeInferred !== undefined) &&
      (profile !== undefined || maxDerived !== undefined)
    )
      throw new InvalidInputError('profile and maxDerived require demand or auto reasoning');
  }
  if (q.describe !== undefined) q.describe = queryDescribeOptions(q.describe);
  for (const key of [
    'noCache',
    'unionDefaultGraph',
    'includeInferred',
    'allowMaterialization',
    'noWait',
  ] as const)
    if (q[key] !== undefined && typeof q[key] !== 'boolean')
      throw new InvalidInputError(`${key} must be boolean`);
  if (q.execution !== undefined && !['auto', 'streaming', 'eager'].includes(q.execution))
    throw new InvalidInputError('execution must be eager, streaming or auto');
  if (q.aggregateErrors !== undefined && !['jena', 'sparkles', 'spec'].includes(q.aggregateErrors))
    throw new InvalidInputError('aggregateErrors must be jena, sparkles or spec');
  for (const key of [
    'maxRows',
    'maxRowsProduced',
    'maxMemoryBytes',
    'batchSize',
    'batchBytes',
  ] as const) {
    const n = q[key];
    if (
      n !== undefined &&
      (!Number.isSafeInteger(n) || n <= 0 || (key.startsWith('batch') && n > 0xffff_ffff))
    )
      throw new InvalidInputError(`${key} must be a positive integer in range`);
  }
  if (
    q.timeout !== undefined &&
    (!Number.isSafeInteger(q.timeout) || q.timeout < 0 || q.timeout > 0x7fff_ffff)
  )
    throw new InvalidInputError('timeout must be a nonnegative 32-bit integer');
  if (
    q.at !== undefined &&
    !(
      typeof q.at === 'string' ||
      typeof q.at === 'bigint' ||
      typeof q.at === 'number' ||
      (q.at instanceof Date && Number.isFinite(q.at.getTime()))
    )
  )
    throw new InvalidInputError('at must be a commit, date or snapshot reference');
  for (const key of ['defaultGraph', 'namedGraphs'] as const)
    if (
      q[key] !== undefined &&
      (!Array.isArray(q[key]) || q[key].some((v) => typeof v !== 'string'))
    )
      throw new InvalidInputError(`${key} must be an array of graph IRIs`);
  return q;
}

export interface QueryOptions extends OperationOptions {
  /**
   * How the query runs. `auto`, the default, streams the plans that measured faster and
   * runs the rest eagerly. A streamed result can fail while it is read. `eager` opts out.
   */
  execution?: 'eager' | 'streaming' | 'auto';
  allowMaterialization?: boolean;
  unionDefaultGraph?: boolean;
  noCache?: boolean;
  baseIri?: string;
  prefixes?: Record<string, string>;
  bindings?: Record<string, RDF.Term> | Bindings;
  defaultGraph?: string[];
  namedGraphs?: string[];
  /** Omit to inherit the dataset policy. False disables materialized and on-read inference. */
  includeInferred?: boolean;
  /** Only demand and auto accept a profile or a positive fact limit. */
  inference?: InferenceOverrides;
  at?: number | bigint | Date | string;
  maxRows?: number;
  maxMemoryBytes?: number;
  maxRowsProduced?: number;
  factory?: RDF.DataFactory;
  batchSize?: number;
  batchBytes?: number;
  /**
   * How DESCRIBE describes a resource. A callback works in process only: the remote client
   * refuses it.
   */
  describe?: DescribeMode | DescribeCallback | QueryDescribeOptions;
  noWait?: boolean;
  /** How the query's MIN, MAX, AVG and GROUP_CONCAT treat errors, over the dataset's setting. */
  aggregateErrors?: 'jena' | 'sparkles' | 'spec';
}
export interface UpdateOptions extends OperationOptions {
  dryRun?: boolean | { changes?: number; maxChanges?: number };
  baseIri?: string;
  prefixes?: Record<string, string>;
  message?: string;
  ifHead?: bigint | number;
  noWait?: boolean;
  /** How the aggregates of the update's WHERE clauses treat errors, over the dataset's setting. */
  aggregateErrors?: 'jena' | 'sparkles' | 'spec';
}
export interface CommitReceipt {
  datasetId: string;
  committed: boolean;
  commit: {
    seq: bigint;
    parent?: bigint | null;
    kind: string;
    inserted?: bigint;
    deleted?: bigint;
    quads?: bigint;
    timestamp?: string;
    message?: string;
    [key: string]: unknown;
  };
  validation?: unknown;
}
export interface UpdateResult {
  requestId?: string;
  /** False when a successful reply supplied no counts. */
  countsReported?: boolean;
  inserted: bigint;
  deleted: bigint;
  receipt?: CommitReceipt;
  [key: string]: unknown;
}
export interface IterableResult<T> extends AsyncIterable<T>, AsyncIterator<T> {
  readonly type: string;
  readonly size?: number;
  readonly plan?: unknown;
  readonly timing?: unknown;
  /** Live execution metadata when supported by the engine. */
  stats?(): Promise<unknown>;
  toArray(): Promise<T[]>;
  close(): Promise<void>;
}
export interface BindingsResult extends IterableResult<Bindings> {
  readonly type: 'bindings';
  readonly variables: readonly RDF.Variable[];
}
export interface QuadsResult extends IterableResult<RDF.Quad> {
  readonly type: 'quads';
}
export type QueryResult =
  | BindingsResult
  | QuadsResult
  | { type: 'boolean'; value: boolean; plan?: unknown; timing?: unknown };
export type AggregateErrors = 'jena' | 'sparkles' | 'spec';
export interface AggregateErrorsSetting {
  mode: AggregateErrors;
  source?: 'dataset' | 'default';
  modes?: AggregateErrors[];
}
export function aggregateSetting(value: AggregateErrorsSetting): AggregateErrorsSetting {
  supportedOptions('Aggregate errors', value, ['mode', 'source', 'modes']);
  if (!['jena', 'sparkles', 'spec'].includes(value.mode))
    throw new InvalidInputError('aggregateErrors must be jena, sparkles or spec');
  return value;
}

export interface QuerySetting<T> {
  get(options?: OperationOptions): Promise<T>;
  set(value: T, options?: OperationOptions): Promise<T>;
  reset(options?: OperationOptions): Promise<T>;
}
export interface QueryAdministration {
  readonly settings: {
    describe: QuerySetting<DescribeOptions>;
    aggregateErrors: QuerySetting<AggregateErrorsSetting>;
  };
  explain(text: string, options?: QueryOptions): Promise<{ algebra: string; plan: object }>;
}

export interface SparqlDataset {
  query(q: string, o?: QueryOptions): Promise<QueryResult>;
  select(q: string, o?: QueryOptions): Promise<BindingsResult>;
  ask(q: string, o?: QueryOptions): Promise<boolean>;
  construct(q: string, o?: QueryOptions): Promise<QuadsResult>;
  describe(q: string, o?: QueryOptions): Promise<QuadsResult>;
  update(u: string, o?: UpdateOptions): Promise<UpdateResult>;
}
function checkedU64(value: unknown, name: string): bigint {
  if (
    typeof value !== 'number' &&
    typeof value !== 'bigint' &&
    !(typeof value === 'string' && /^\d+$/.test(value))
  )
    throw new InvalidInputError(`${name} must be an unsigned integer`);
  if (typeof value === 'number' && !Number.isSafeInteger(value))
    throw new InvalidInputError(`${name} must be a safe integer or bigint`);
  const v = BigInt(value);
  if (v < 0n || v > 18446744073709551615n) throw new InvalidInputError(`${name} is outside u64`);
  return v;
}
export function unsigned(value: number | bigint, name = 'integer'): string {
  return String(checkedU64(value, name));
}
export function receiptOf(value: any): CommitReceipt | undefined {
  const r = value?.receipt ?? value;
  if (!r?.commit || !r?.datasetId) return undefined;
  const c = { ...r.commit };
  for (const key of ['seq', 'parent', 'inserted', 'deleted', 'quads']) {
    const n = c[key];
    if (key !== 'seq' && n == null) continue;
    c[key] = checkedU64(n, `Remote ${key}`);
  }
  return { ...r, commit: c };
}
