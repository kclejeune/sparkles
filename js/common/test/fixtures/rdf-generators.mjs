// Shared RDF term, quad, binding, byte-chunk and isomorphism utilities for Tear property suites.

import { gen } from '@anomaly/tear/pbt';
import { Bindings, factory } from '../../dist/index.js';

export const XSD = 'http://www.w3.org/2001/XMLSchema#';
export const RDF_NS = 'http://www.w3.org/1999/02/22-rdf-syntax-ns#';

const IRI_POOL = [
  'urn:a',
  'urn:b',
  'urn:ex:item-1',
  'urn:ex:é',
  'urn:ex:未',
  'urn:ex:مرحبا',
  'urn:ex:😀',
  'http://example.org/ns#s',
  'https://example.test/path/to/res?k=v&n=1#frag',
  'https://example.test/pct/%20/%C3%A9',
  'https://example.test/αβγ/☃',
  'tag:example.org,2026:item',
];

const ASCII_IRI_POOL = [
  'urn:a',
  'urn:b',
  'urn:ex:item1',
  'http://example.org/ns#s',
  'http://example.org/ns#p',
  'http://example.org/ns#o',
  'https://example.test/path/item',
  'https://example.test/ns/res_2',
];

const BLANK_LABEL_POOL = [
  'b0',
  'b1',
  'node_2',
  'a-b',
  'a.b',
  '0',
  'é',
  'مرحبا',
  '未',
  'a·b',
  'a\u0301',
  '𐐀',
];

const ASCII_BLANK_LABEL_POOL = ['b0', 'b1', 'b2', 'node_a', 'n1'];

const VAR_NAME_POOL = ['s', 'p', 'o', 'g', 'x1', 'v_2', 'é', '未', 'never·bound', '0\u0301', '𐐀'];

const LANG_POOL = ['en', 'fr', 'EN-US', 'zh-Hant-TW', 'ar', 'de-DE-1996', 'ja'];

const DATATYPE_POOL = [
  XSD + 'string',
  XSD + 'integer',
  XSD + 'boolean',
  XSD + 'double',
  XSD + 'decimal',
  XSD + 'dateTime',
  RDF_NS + 'HTML',
  RDF_NS + 'JSON',
  'urn:dt:custom',
  'https://example.test/dt/é',
];

const LITERAL_FRAGMENTS = [
  '',
  'plain',
  'hello world',
  'quote " and \'',
  'slash \\ and \\\\',
  'lines\n\r\t\b\f',
  'json {"k":[1,true,null]}',
  'rdf <<( <urn:a> <urn:b> "c" )>> # . @ ^^',
  'latin é ü ñ ß',
  'arabic مرحبا',
  'cjk 未 日本語',
  'snow ☃ €',
  'astral 😀 𐐀 𝄞',
  '0',
  '42',
  'true',
  'false',
  '1.5',
  '2026-12-30T12:00:00Z',
];

export const iriGen = gen.frequency([
  [4, gen.constantFrom(...IRI_POOL)],
  [
    1,
    gen
      .tuple(
        gen.constantFrom('urn:g:', 'https://example.test/r/'),
        gen.stringOf(gen.constantFrom('a', 'z', '0', '9', '-', '_', '.', '~', 'é', '未', '😀'), {
          minLength: 1,
          maxLength: 12,
        }),
      )
      .map(([prefix, tail]) => prefix + tail),
  ],
]);

export const asciiIriGen = gen.constantFrom(...ASCII_IRI_POOL);

export const blankLabelGen = gen.constantFrom(...BLANK_LABEL_POOL);
export const asciiBlankLabelGen = gen.constantFrom(...ASCII_BLANK_LABEL_POOL);
export const varNameGen = gen.constantFrom(...VAR_NAME_POOL);

export const literalTextGen = gen.frequency([
  [5, gen.constantFrom(...LITERAL_FRAGMENTS)],
  [
    2,
    gen
      .array(gen.constantFrom(...LITERAL_FRAGMENTS), { minLength: 1, maxLength: 4 })
      .map((parts) => parts.join(' ')),
  ],
  [
    1,
    // Crosses PINNED_UNITS (256 UTF-16 units) to exercise detached text copying.
    gen
      .tuple(gen.constantFrom('x', 'é', '未', '😀'), gen.int({ min: 140, max: 320 }))
      .map(([ch, n]) => ch.repeat(n)),
  ],
]);

export const namedNodeGen = iriGen.map((v) => factory.namedNode(v));
export const blankNodeGen = blankLabelGen.map((v) => factory.blankNode(v));
export const variableGen = varNameGen.map((v) => factory.variable(v));
export const defaultGraphGen = gen.constant(factory.defaultGraph());

export function literalGen({ allowDirection = true, allowCustomDatatype = true } = {}) {
  const plain = literalTextGen.map((value) => factory.literal(value));
  const lang = gen
    .tuple(literalTextGen, gen.constantFrom(...LANG_POOL))
    .map(([value, language]) => factory.literal(value, language));
  const typed = gen
    .tuple(
      literalTextGen,
      allowCustomDatatype
        ? gen.constantFrom(...DATATYPE_POOL)
        : gen.constantFrom(XSD + 'string', XSD + 'integer', XSD + 'boolean', XSD + 'double'),
    )
    .map(([value, dt]) => factory.literal(value, factory.namedNode(dt)));
  const branches = [
    [3, plain],
    [3, lang],
    [3, typed],
  ];
  if (allowDirection) {
    const dirLang = gen
      .tuple(literalTextGen, gen.constantFrom(...LANG_POOL), gen.constantFrom('ltr', 'rtl'))
      .map(([value, language, direction]) => factory.literal(value, { language, direction }));
    branches.push([2, dirLang]);
  }
  return gen.frequency(branches);
}

export function subjectGen({ asciiBlanks = false } = {}) {
  const bnode = (asciiBlanks ? asciiBlankLabelGen : blankLabelGen).map((v) => factory.blankNode(v));
  return gen.frequency([
    [3, namedNodeGen],
    [2, bnode],
  ]);
}

export function graphGen({ allowNamed = true, allowBlank = true, asciiBlanks = false } = {}) {
  const branches = [[3, defaultGraphGen]];
  if (allowNamed) branches.push([3, namedNodeGen]);
  if (allowBlank) {
    const bnode = (asciiBlanks ? asciiBlankLabelGen : blankLabelGen).map((v) =>
      factory.blankNode(v),
    );
    branches.push([1, bnode]);
  }
  return gen.frequency(branches);
}

export function objectGen({
  allowTripleTerms = true,
  allowDirection = true,
  asciiBlanks = false,
  maxDepth = 2,
} = {}) {
  const bnode = (asciiBlanks ? asciiBlankLabelGen : blankLabelGen).map((v) => factory.blankNode(v));
  const leaf = gen.frequency([
    [3, namedNodeGen],
    [2, bnode],
    [5, literalGen({ allowDirection })],
  ]);
  if (!allowTripleTerms || maxDepth <= 0) return leaf;
  const subj = subjectGen({ asciiBlanks });
  return gen.recursive(
    leaf,
    (self) =>
      gen.frequency([
        [3, leaf],
        [
          2,
          gen
            .tuple(subj, namedNodeGen, self)
            .map(([s, p, o]) => factory.quad(s, p, o, factory.defaultGraph())),
        ],
      ]),
    { maxDepth },
  );
}

export function quadGen(options = {}) {
  const {
    allowNamedGraph = true,
    allowBlankGraph = true,
    allowTripleTerms = true,
    allowDirection = true,
    asciiBlanks = false,
    maxDepth = 2,
  } = options;
  return gen
    .tuple(
      subjectGen({ asciiBlanks }),
      namedNodeGen,
      objectGen({ allowTripleTerms, allowDirection, asciiBlanks, maxDepth }),
      graphGen({ allowNamed: allowNamedGraph, allowBlank: allowBlankGraph, asciiBlanks }),
    )
    .map(([s, p, o, g]) => factory.quad(s, p, o, g));
}

/** Any RDF/JS term that `encodeTerm`/`decodeTerm` accepts. */
export const anyTermGen = gen.frequency([
  [3, namedNodeGen],
  [2, blankNodeGen],
  [4, literalGen({ allowDirection: true })],
  [1, variableGen],
  [1, defaultGraphGen],
  [2, quadGen({ maxDepth: 2 })],
]);

/** A SPARQL SELECT result shape with declared variables (some possibly always unbound). */
export function selectResultGen({
  maxVars = 5,
  maxRows = 10,
  allowTripleTerms = true,
  allowDirection = true,
} = {}) {
  const term = objectGen({ allowTripleTerms, allowDirection, maxDepth: 2 });
  return gen.uniqueArray(varNameGen, { minLength: 0, maxLength: maxVars }).flatMap((variables) => {
    const rowGen =
      variables.length === 0
        ? gen.constant([])
        : gen
            .tuple(...variables.map((name) => gen.option(term).map((v) => [name, v])))
            .map((entries) => entries.filter(([, v]) => v !== null));
    return gen
      .array(rowGen, { minLength: 0, maxLength: maxRows })
      .map((rows) => ({ variables, rows }));
  });
}

/** Convert an RDF/JS term to SPARQL JSON result object form. */
export function toSparqlJsonTerm(term, { legacyTyped = false, preserveLangCase = false } = {}) {
  switch (term.termType) {
    case 'NamedNode':
      return { type: 'uri', value: term.value };
    case 'BlankNode':
      return { type: 'bnode', value: term.value };
    case 'Literal': {
      if (term.language) {
        const lang = preserveLangCase ? term.language.toUpperCase() : term.language;
        return term.direction
          ? { type: 'literal', value: term.value, 'xml:lang': lang, 'its:dir': term.direction }
          : { type: 'literal', value: term.value, 'xml:lang': lang };
      }
      if (term.datatype.value === XSD + 'string' && !legacyTyped)
        return { type: 'literal', value: term.value };
      return {
        type: legacyTyped ? 'typed-literal' : 'literal',
        value: term.value,
        datatype: term.datatype.value,
      };
    }
    case 'Quad':
      return {
        type: 'triple',
        value: {
          subject: toSparqlJsonTerm(term.subject, { legacyTyped, preserveLangCase }),
          predicate: toSparqlJsonTerm(term.predicate, { legacyTyped, preserveLangCase }),
          object: toSparqlJsonTerm(term.object, { legacyTyped, preserveLangCase }),
        },
      };
    default:
      throw new Error(`Unsupported SPARQL JSON termType: ${term.termType}`);
  }
}

/** Render a generated SELECT result as a SPARQL 1.1/1.2 JSON document. */
export function toSparqlJsonDoc(
  { variables, rows },
  {
    resultsFirst = false,
    pretty = false,
    extraFields = false,
    legacyTyped = false,
    preserveLangCase = false,
  } = {},
) {
  const head = {
    vars: variables,
    ...(extraFields ? { link: ['http://example.org/meta'] } : {}),
  };
  const results = {
    ...(extraFields ? { ordered: false, distinct: false } : {}),
    bindings: rows.map((entries) =>
      Object.fromEntries(
        entries.map(([k, v]) => [k, toSparqlJsonTerm(v, { legacyTyped, preserveLangCase })]),
      ),
    ),
  };
  const doc = resultsFirst
    ? { ...(extraFields ? { ext: [1, '☃', null] } : {}), results, head }
    : { head, results, ...(extraFields ? { ext: { ok: true } } : {}) };
  return JSON.stringify(doc, null, pretty ? 2 : 0);
}

/** Expected `Bindings` instances for a generated SELECT result. */
export function toBindingsRows(rows) {
  return rows.map((entries) => new Bindings(entries));
}

function escapeNQuadString(value, mode = 'standard') {
  let out = '';
  for (const ch of value) {
    const cp = ch.codePointAt(0);
    if (ch === '\\') out += '\\\\';
    else if (ch === '"') out += '\\"';
    else if (ch === '\n') out += '\\n';
    else if (ch === '\r') out += '\\r';
    else if (ch === '\t') out += '\\t';
    else if (ch === '\b') out += '\\b';
    else if (ch === '\f') out += '\\f';
    else if (mode === 'unicode' && cp > 0x7f) {
      out +=
        cp <= 0xffff
          ? '\\u' + cp.toString(16).toUpperCase().padStart(4, '0')
          : '\\U' + cp.toString(16).toUpperCase().padStart(8, '0');
    } else if (cp < 0x20 || cp === 0x7f) {
      out += '\\u' + cp.toString(16).toUpperCase().padStart(4, '0');
    } else {
      out += ch;
    }
  }
  return out;
}

function escapeNQuadIri(value, mode = 'standard') {
  if (mode !== 'unicode') return value;
  let out = '';
  for (const ch of value) {
    const cp = ch.codePointAt(0);
    if (cp > 0x7f) {
      out +=
        cp <= 0xffff
          ? '\\u' + cp.toString(16).toUpperCase().padStart(4, '0')
          : '\\U' + cp.toString(16).toUpperCase().padStart(8, '0');
    } else {
      out += ch;
    }
  }
  return out;
}

export function formatNQuadTerm(term, mode = 'standard') {
  switch (term.termType) {
    case 'NamedNode':
      return `<${escapeNQuadIri(term.value, mode)}>`;
    case 'BlankNode':
      return `_:${term.value}`;
    case 'Literal': {
      const lex = `"${escapeNQuadString(term.value, mode)}"`;
      if (term.language)
        return `${lex}@${term.language}${term.direction ? '--' + term.direction : ''}`;
      if (term.datatype.value === XSD + 'string') return lex;
      return `${lex}^^<${escapeNQuadIri(term.datatype.value, mode)}>`;
    }
    case 'Quad':
      return `<<( ${formatNQuadTerm(term.subject, mode)} ${formatNQuadTerm(term.predicate, mode)} ${formatNQuadTerm(term.object, mode)} )>>`;
    default:
      throw new Error(`Unsupported N-Quads termType: ${term.termType}`);
  }
}

export function formatNQuadLine(quad, { mode = 'standard', comment = false } = {}) {
  const g = quad.graph.termType === 'DefaultGraph' ? '' : ` ${formatNQuadTerm(quad.graph, mode)}`;
  const tail = comment ? ' # comment ☃' : '';
  return `${formatNQuadTerm(quad.subject, mode)} ${formatNQuadTerm(quad.predicate, mode)} ${formatNQuadTerm(quad.object, mode)}${g} .${tail}`;
}

export function formatNQuadsDoc(
  quads,
  { mode = 'standard', crlf = false, trailingNewline = true, comments = false } = {},
) {
  const sep = crlf ? '\r\n' : '\n';
  const lines = [];
  if (comments) lines.push('# leading comment 😀', '');
  for (let i = 0; i < quads.length; i++) {
    lines.push(formatNQuadLine(quads[i], { mode, comment: comments && i % 2 === 0 }));
    if (comments && i % 3 === 1) lines.push('   ');
  }
  return lines.join(sep) + (trailingNewline && lines.length ? sep : '');
}

/** Partition strategy for splitting UTF-8 bytes into arbitrary chunk boundaries. */
export const chunkPlanGen = gen.record({
  strategy: gen.frequency([
    [3, gen.constant('random')],
    [2, gen.constant('oneByte')],
    [3, gen.constant('midUtf8')],
    [1, gen.constant('single')],
  ]),
  cuts: gen.array(gen.int({ min: 0, max: 512 }), { minLength: 0, maxLength: 32 }),
  insertEmpty: gen.bool(),
});

/** Split `bytes` according to `plan`, including deliberate mid-UTF-8 multibyte splits. */
export function partitionBytes(bytes, plan) {
  if (bytes.length === 0) return plan.insertEmpty ? [new Uint8Array(0)] : [];
  if (plan.strategy === 'single') return [bytes];
  if (plan.strategy === 'oneByte') {
    const out = [];
    for (let i = 0; i < bytes.length; i++) {
      if (plan.insertEmpty && i % 5 === 0) out.push(new Uint8Array(0));
      out.push(bytes.subarray(i, i + 1));
    }
    return out;
  }
  const points = new Set();
  if (plan.strategy === 'midUtf8') {
    // Cut right before every UTF-8 continuation byte (0b10xxxxxx), splitting every multibyte char.
    for (let i = 1; i < bytes.length; i++) {
      if ((bytes[i] & 0xc0) === 0x80) points.add(i);
    }
  }
  for (const c of plan.cuts) {
    const pos = c % bytes.length;
    if (pos > 0) points.add(pos);
  }
  const sorted = [...points].sort((a, b) => a - b);
  const out = [];
  let start = 0;
  for (const end of sorted) {
    if (plan.insertEmpty && out.length % 3 === 0) out.push(new Uint8Array(0));
    out.push(bytes.subarray(start, end));
    start = end;
  }
  out.push(bytes.subarray(start));
  if (plan.insertEmpty) out.push(new Uint8Array(0));
  return out;
}

/** Build a `ReadableStream<Uint8Array>` from chunks with optional async yield and tracking. */
export function chunkedStream(
  chunks,
  { asyncYield = false, hangAfter = false, failAt = -1, error = new Error('stream failed') } = {},
) {
  let index = 0;
  let cancels = 0;
  let pulls = 0;
  let isStalled = false;
  let resolveStalled;
  let releaseStall;
  const stalled = new Promise((resolve) => {
    resolveStalled = resolve;
  });
  const body = new ReadableStream(
    {
      async pull(controller) {
        pulls++;
        if (asyncYield) await new Promise((resolve) => setImmediate(resolve));
        if (failAt >= 0 && index === failAt) {
          controller.error(error);
          return;
        }
        if (index < chunks.length) {
          controller.enqueue(chunks[index++]);
        } else if (hangAfter) {
          isStalled = true;
          resolveStalled();
          await new Promise((resolve) => {
            releaseStall = resolve;
          });
        } else {
          controller.close();
        }
      },
      cancel() {
        cancels++;
        releaseStall?.();
      },
    },
    { highWaterMark: 0 },
  );
  return {
    body,
    stalled,
    get isStalled() {
      return isStalled;
    },
    get cancels() {
      return cancels;
    },
    get pulls() {
      return pulls;
    },
  };
}

// ------------------------------------------------------------ RDF dataset isomorphism ----

function termKey(term, bnodeMap) {
  switch (term.termType) {
    case 'NamedNode':
      return `I:${term.value}`;
    case 'DefaultGraph':
      return 'D:';
    case 'BlankNode':
      return bnodeMap ? `B:${bnodeMap.get(term.value) ?? '?'}` : `B:${term.value}`;
    case 'Literal':
      return `L:${JSON.stringify(term.value)}@${term.language}--${term.direction ?? ''}^^${term.datatype.value}`;
    case 'Quad':
      return `Q:(${termKey(term.subject, bnodeMap)}|${termKey(term.predicate, bnodeMap)}|${termKey(term.object, bnodeMap)}|${termKey(term.graph, bnodeMap)})`;
    default:
      return `${term.termType}:${term.value}`;
  }
}

function collectBlanks(term, out) {
  if (term.termType === 'BlankNode') out.add(term.value);
  else if (term.termType === 'Quad') {
    collectBlanks(term.subject, out);
    collectBlanks(term.predicate, out);
    collectBlanks(term.object, out);
    collectBlanks(term.graph, out);
  }
}

function hasBlank(term) {
  if (term.termType === 'BlankNode') return true;
  if (term.termType === 'Quad')
    return (
      hasBlank(term.subject) ||
      hasBlank(term.predicate) ||
      hasBlank(term.object) ||
      hasBlank(term.graph)
    );
  return false;
}

function dedupeQuads(quads) {
  const seen = new Map();
  for (const q of quads) seen.set(termKey(q), q);
  return [...seen.values()];
}

function signatureOf(quad, targetBlank) {
  const mask = (t) => {
    if (t.termType === 'BlankNode') return t.value === targetBlank ? 'SELF' : 'OTHER';
    if (t.termType === 'Quad')
      return `Q:(${mask(t.subject)}|${mask(t.predicate)}|${mask(t.object)}|${mask(t.graph)})`;
    return termKey(t);
  };
  return mask(quad);
}

/**
 * Whether two RDF quad collections represent the same RDF dataset up to blank-node
 * isomorphism (supporting named graphs, blank-node graphs, directional literals, and
 * nested RDF-star triple terms).
 */
export function areDatasetsIsomorphic(leftQuads, rightQuads, { maxSteps = 50_000 } = {}) {
  const left = dedupeQuads(leftQuads);
  const right = dedupeQuads(rightQuads);
  if (left.length !== right.length) return false;

  const leftGround = new Set();
  const leftBlankQuads = [];
  for (const q of left) {
    if (hasBlank(q)) leftBlankQuads.push(q);
    else leftGround.add(termKey(q));
  }

  const rightGround = new Set();
  const rightBlankQuads = [];
  for (const q of right) {
    if (hasBlank(q)) rightBlankQuads.push(q);
    else rightGround.add(termKey(q));
  }

  if (leftGround.size !== rightGround.size || leftBlankQuads.length !== rightBlankQuads.length)
    return false;
  for (const k of leftGround) if (!rightGround.has(k)) return false;
  if (leftBlankQuads.length === 0) return true;

  const leftBlanks = new Set();
  const rightBlanks = new Set();
  const leftQuadBlanks = leftBlankQuads.map((q) => {
    const s = new Set();
    collectBlanks(q, s);
    for (const b of s) leftBlanks.add(b);
    return [...s];
  });
  for (const q of rightBlankQuads) collectBlanks(q, rightBlanks);
  if (leftBlanks.size !== rightBlanks.size) return false;

  const sig = (blank, quads) =>
    quads
      .filter((q) => {
        const s = new Set();
        collectBlanks(q, s);
        return s.has(blank);
      })
      .map((q) => signatureOf(q, blank))
      .sort()
      .join('\0');

  const rightBySig = new Map();
  for (const b of rightBlanks) {
    const s = sig(b, rightBlankQuads);
    if (!rightBySig.has(s)) rightBySig.set(s, []);
    rightBySig.get(s).push(b);
  }

  const candidates = [];
  for (const b of leftBlanks) {
    const list = rightBySig.get(sig(b, leftBlankQuads));
    if (!list) return false;
    candidates.push([b, list]);
  }
  candidates.sort((a, b) => a[1].length - b[1].length);

  const rightKeySet = new Set(rightBlankQuads.map((q) => termKey(q)));
  const mapping = new Map();
  const used = new Set();
  let steps = 0;

  function search(idx) {
    if (++steps > maxSteps) {
      throw new Error(
        `areDatasetsIsomorphic exceeded search budget of ${maxSteps} steps ` +
          `(${leftBlanks.size} blank nodes, ${leftBlankQuads.length} blank quads)`,
      );
    }
    if (idx === candidates.length) {
      for (const q of leftBlankQuads) {
        if (!rightKeySet.has(termKey(q, mapping))) return false;
      }
      return true;
    }
    const [leftName, opts] = candidates[idx];
    for (const rightName of opts) {
      if (used.has(rightName)) continue;
      mapping.set(leftName, rightName);
      used.add(rightName);
      // Prune early when any quad's blanks are all assigned.
      let ok = true;
      for (let i = 0; i < leftBlankQuads.length; i++) {
        const blanks = leftQuadBlanks[i];
        let complete = true;
        for (const b of blanks) {
          if (!mapping.has(b)) {
            complete = false;
            break;
          }
        }
        if (complete && !rightKeySet.has(termKey(leftBlankQuads[i], mapping))) {
          ok = false;
          break;
        }
      }
      if (ok && search(idx + 1)) return true;
      mapping.delete(leftName);
      used.delete(rightName);
    }
    return false;
  }

  return search(0);
}
