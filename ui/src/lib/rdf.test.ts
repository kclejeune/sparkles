import { describe, expect, it } from 'vitest';
import type { Term } from './api';
import {
  addMissingPrefixes,
  applyMissingPrefixes,
  displayTerm,
  isUpdate,
  localName,
  declaredNamespaces,
  declaredPrefixes,
  missingPrefixDecls,
  prefixInsertion,
  queryKind,
  shorten,
  sparqlIri,
  stripQueryNoise,
  termKey,
  toSparql,
  usedPrefixes,
  WELL_KNOWN,
} from './rdf';

const ex = (l: string): Term => ({ type: 'uri', value: `http://ex.org/${l}` });
const triple = (s: Term, p: Term, o: Term): Term => ({
  type: 'triple',
  value: { subject: s, predicate: p, object: o },
});

describe('toSparql', () => {
  it('writes IRIs, blank nodes and literals', () => {
    expect(toSparql(ex('a'))).toBe('<http://ex.org/a>');
    expect(toSparql({ type: 'bnode', value: 'b0' })).toBe('_:b0');
    expect(toSparql({ type: 'literal', value: 'x' })).toBe('"x"');
    expect(toSparql({ type: 'literal', value: 'x', 'xml:lang': 'en' })).toBe('"x"@en');
    expect(toSparql({ type: 'literal', value: '1', datatype: WELL_KNOWN.xsd + 'integer' })).toBe(
      '"1"^^<http://www.w3.org/2001/XMLSchema#integer>',
    );
  });

  it('omits xsd:string and escapes quotes and newlines', () => {
    expect(
      toSparql({ type: 'literal', value: 'a"b\nc', datatype: WELL_KNOWN.xsd + 'string' }),
    ).toBe('"a\\"b\\nc"');
  });

  // RDF 1.2: `<<( s p o )>>` is a triple term; bare `<< s p o >>` is reification syntax.
  it('writes triple terms in RDF 1.2 syntax, nested too', () => {
    const inner = triple(ex('a'), ex('p'), { type: 'literal', value: '1' });
    expect(toSparql(inner)).toBe('<<( <http://ex.org/a> <http://ex.org/p> "1" )>>');
    expect(toSparql(triple(inner, ex('q'), ex('b')))).toBe(
      '<<( <<( <http://ex.org/a> <http://ex.org/p> "1" )>> <http://ex.org/q> <http://ex.org/b> )>>',
    );
  });

  it('gives distinct keys to terms that differ only in kind', () => {
    const keys = new Set(
      [
        ex('a'),
        { type: 'literal', value: 'http://ex.org/a' } as Term,
        { type: 'bnode', value: 'a' } as Term,
        { type: 'literal', value: 'a', 'xml:lang': 'en' } as Term,
        { type: 'literal', value: 'a' } as Term,
      ].map(termKey),
    );
    expect(keys.size).toBe(5);
  });
});

describe('displayTerm', () => {
  it('shortens IRIs, including inside triple terms', () => {
    const t = triple(
      { type: 'uri', value: WELL_KNOWN.rdf + 'type' },
      { type: 'uri', value: WELL_KNOWN.rdfs + 'label' },
      { type: 'literal', value: 'x' },
    );
    expect(displayTerm(t, WELL_KNOWN)).toBe('<< rdf:type rdfs:label x >>');
    expect(displayTerm(null, WELL_KNOWN)).toBe('');
  });
});

describe('shorten / localName / sparqlIri', () => {
  it('prefers the longest matching namespace', () => {
    const pm = { a: 'http://ex.org/', b: 'http://ex.org/sub/' };
    expect(shorten('http://ex.org/sub/x', pm)).toBe('b:x');
    expect(shorten('http://ex.org/x', pm)).toBe('a:x');
    expect(shorten('http://other.org/x', pm)).toBeNull();
  });

  it('refuses local parts that are not valid prefixed names', () => {
    expect(shorten('http://ex.org/a b', { a: 'http://ex.org/' })).toBeNull();
    expect(shorten('http://ex.org/x.', { a: 'http://ex.org/' })).toBeNull();
    expect(shorten('http://ex.org/', { a: 'http://ex.org/' })).toBe('a:');
  });

  it('takes the last path or fragment segment', () => {
    expect(localName('http://ex.org/ns#Person')).toBe('Person');
    expect(localName('http://ex.org/a/b/')).toBe('b');
    expect(localName('http://ex.org/caf%C3%A9')).toBe('café');
    expect(localName('http://ex.org/%E0%A4%A')).toBe('%E0%A4%A');
  });

  it('percent-encodes characters that cannot appear in an IRIREF', () => {
    expect(sparqlIri('http://ex.org/a b>')).toBe('<http://ex.org/a%20b%3E>');
    expect(sparqlIri('http://ex.org/a\nb\u0001c')).toBe('<http://ex.org/a%0Ab%01c>');
  });

  it('keeps white space that an IRIREF allows, since encoding it names another IRI', () => {
    for (const c of ['\u00a0', '\u2003', '\u3000', '\ufeff', '\u2028']) {
      expect(sparqlIri(`http://ex.org/a${c}b`)).toBe(`<http://ex.org/a${c}b>`);
    }
  });
});

describe('query text analysis', () => {
  it('ignores keywords in strings, IRIs and comments', () => {
    expect(stripQueryNoise('SELECT * { ?s ?p "DELETE" } # INSERT')).toBe('SELECT * { ?s ?p "" } ');
    expect(isUpdate('SELECT * WHERE { ?s <http://ex.org/INSERT> ?o }')).toBe(false);
    expect(isUpdate('# DELETE everything\nASK {}')).toBe(false);
  });

  it('classifies updates and queries', () => {
    expect(isUpdate('INSERT DATA { <a> <b> <c> }')).toBe(true);
    expect(isUpdate('INSERT { ?s a ?c } WHERE { SELECT ?s ?c { ?s a ?c } }')).toBe(true);
    expect(isUpdate('SELECT * { ?s ?p ?o FILTER NOT EXISTS { ?s a ?c } }')).toBe(false);
    expect(queryKind('PREFIX ex: <http://ex.org/>\nconstruct { } where { }')).toBe('CONSTRUCT');
    expect(queryKind('CLEAR ALL')).toBe('UPDATE');
    expect(queryKind('')).toBeNull();
  });

  it('handles non-ASCII/dotted prefix names, tight BASE/VERSION prologues, and CR-only comment terminators', () => {
    expect(isUpdate('PREFIX select.é: <urn:example:> CLEAR ALL')).toBe(true);
    expect(queryKind('PREFIX select.é: <urn:example:> CLEAR ALL')).toBe('UPDATE');
    expect(queryKind('PREFIX select.é: <urn:example:> ASK {}')).toBe('ASK');
    expect(isUpdate('PREFIX résumé.v1: <urn:example:> INSERT DATA { <a> <b> <c> }')).toBe(true);
    expect(isUpdate('BASE<urn:x> PREFIX select: <urn:y> CLEAR ALL')).toBe(true);
    expect(queryKind('BASE<urn:x> PREFIX select: <urn:y> CLEAR ALL')).toBe('UPDATE');
    expect(queryKind('BASE<urn:x> SELECT * WHERE { ?s ?p ?o }')).toBe('SELECT');
    expect(isUpdate('VERSION"1.2"BASE<urn:x>PREFIX select:<urn:y>CLEAR ALL')).toBe(true);
    expect(queryKind('VERSION"1.2"BASE<urn:x>PREFIX select:<urn:y>CLEAR ALL')).toBe('UPDATE');
    expect(isUpdate('# comment\rCLEAR ALL')).toBe(true);
    expect(queryKind('# SELECT * WHERE {}\rCLEAR ALL')).toBe('UPDATE');
    expect(queryKind('# DELETE DATA { <a> <b> <c> }\rASK {}')).toBe('ASK');
    expect(isUpdate('PREFIX select.é: # inline comment\r <urn:example:>\rDROP ALL')).toBe(true);
  });

  it('finds used prefixes but not variables, IRIs or strings', () => {
    const used = usedPrefixes('SELECT ?x { ?x foaf:name "a:b" ; <http://x/y:z> :local }');
    expect([...used].sort()).toEqual(['', 'foaf']);
  });

  it('adds only missing, known prefixes', () => {
    const q =
      'PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>\nSELECT * { ?s rdf:type owl:Class ; foo:bar ?o }';
    expect(missingPrefixDecls(q, WELL_KNOWN)).toEqual([
      'PREFIX owl: <http://www.w3.org/2002/07/owl#>',
    ]);
    expect(addMissingPrefixes('ASK {}', WELL_KNOWN)).toBe('ASK {}');
  });
});

describe('prefix declarations', () => {
  it('are not read from comments, strings or names', () => {
    for (const q of [
      '# PREFIX algo: <urn:other>\nASK {}',
      'ASK { ?s ?p "PREFIX algo: <urn:other>" }',
      "ASK { ?s ?p 'PREFIX algo: <urn:other>' }",
      'ASK { ?s ?p """a\n"PREFIX algo: <urn:other>""" }',
      'ASK { ?s ?p "PREFIX algo: <urn:other>',
      String.raw`ASK { ?s ?p """a \""" PREFIX algo: <urn:other> """ }`,
      String.raw`ASK { ?s ?p '''a \''' PREFIX algo: <urn:other> ''' }`,
      'ASK { ex:prefix algo:p <urn:other> }',
    ]) {
      expect([...declaredPrefixes(q)], q).toEqual([]);
      expect(declaredNamespaces(q).size, q).toBe(0);
    }
    const commented = '# PREFIX owl: <urn:other>\nSELECT * { ?s a owl:Class }';
    expect(missingPrefixDecls(commented, WELL_KNOWN)).toHaveLength(1);
  });

  it('are read behind a long string that ends in an escape', () => {
    const q = String.raw`INSERT DATA { <urn:s> <urn:p> """a\\""" } ; PREFIX a: <urn:a> ASK {}`;
    expect([...declaredPrefixes(q)]).toEqual(['a']);
    expect(stripQueryNoise(String.raw`ASK { ?s ?p """\""" DELETE """ }`)).toBe('ASK { ?s ?p "" }');
  });

  it('are read around comments and after an IRI with a fragment', () => {
    const q = 'BASE <urn:b#> PREFIX a: # one\n <urn:a#> prefix : <urn:e> PREFIX part:';
    expect([...declaredNamespaces(q)]).toEqual([
      ['a', 'urn:a#'],
      ['', 'urn:e'],
    ]);
    expect([...declaredPrefixes(q)]).toEqual(['a', '', 'part']);
  });

  it('are inserted after the last one of the prologue', () => {
    const insert = (q: string) => {
      const c = prefixInsertion(q, 'x', 'urn:x');
      return c && q.slice(0, c.from) + c.insert + q.slice(c.from);
    };
    const X = 'PREFIX x: <urn:x>';
    expect(insert('ASK {}')).toBe(`${X}\nASK {}`);
    expect(insert('PREFIX a: <urn:a>\nBASE <urn:b>\n\nASK {}')).toBe(
      `PREFIX a: <urn:a>\nBASE <urn:b>\n${X}\n\nASK {}`,
    );
    expect(insert('PREFIX a: <urn:a> ASK {}')).toBe(`PREFIX a: <urn:a> ${X} ASK {}`);
    expect(insert('PREFIX a: <urn:a>')).toBe(`PREFIX a: <urn:a>\n${X}\n`);
    expect(insert('# c\nPREFIX a: <urn:a#> # d\nASK {}')).toBe(
      `# c\nPREFIX a: <urn:a#> # d\n${X}\nASK {}`,
    );
    expect(insert('VERSION "1.2" ASK {}')).toBe(`VERSION "1.2" ${X} ASK {}`);
    expect(insert(`${X} ASK {}`)).toBeNull();
  });
});

describe('applyMissingPrefixes', () => {
  const q = 'SELECT * { ?s a owl:Class }';
  const fixed = 'PREFIX owl: <http://www.w3.org/2002/07/owl#>\n' + q;

  it('fixes the captured text and writes it back to an unchanged tab', () => {
    const tab = { query: q };
    expect(applyMissingPrefixes(tab, q, WELL_KNOWN)).toBe(fixed);
    expect(tab.query).toBe(fixed);
  });

  // Run captures the tab's text before awaiting the prefix map; the user may type meanwhile.
  it('runs the captured text but keeps edits made while waiting', () => {
    const tab = { query: q };
    const captured = tab.query;
    tab.query = q + ' LIMIT 5';
    expect(applyMissingPrefixes(tab, captured, WELL_KNOWN)).toBe(fixed);
    expect(tab.query).toBe(q + ' LIMIT 5');
  });

  it('leaves complete queries alone', () => {
    const tab = { query: 'ASK {}' };
    expect(applyMissingPrefixes(tab, 'ASK {}', WELL_KNOWN)).toBe('ASK {}');
    expect(tab.query).toBe('ASK {}');
  });
});
