import { describe, expect, it } from 'vitest';
import { WELL_KNOWN, XSD_STRING } from './rdf';
import {
  humanDuration,
  humanLiteral,
  humanNumber,
  isNumber,
  termText,
  truncateMiddle,
  type Literal,
} from './term-format';
import { labelsOfBindings } from './ontology';
import { isInteger, isNumeric, numberStep, typeBounds, validLexical } from './xsd';

const XSD = WELL_KNOWN.xsd;
const lit = (value: string, type?: string, more: Partial<Literal> = {}): Literal => ({
  type: 'literal',
  value,
  datatype: type && XSD + type,
  ...more,
});
const human = (value: string, type?: string, more?: Partial<Literal>) =>
  humanLiteral(lit(value, type, more), WELL_KNOWN);

describe('strings', () => {
  it('are plain text with the quoted syntax in the title', () => {
    for (const t of [lit('Ada'), lit('Ada', 'string')])
      expect(humanLiteral(t, WELL_KNOWN)).toEqual({ kind: 'text', text: 'Ada', title: '"Ada"' });
    expect(human('')).toMatchObject({ kind: 'text', text: '', title: '""' });
    expect(XSD_STRING).toBe(XSD + 'string');
  });
  it('keep their language and base direction beside the text', () => {
    expect(human('Bonjour', undefined, { 'xml:lang': 'fr' })).toMatchObject({
      text: 'Bonjour',
      lang: 'fr',
      title: '"Bonjour"@fr',
    });
    expect(human('Hello', undefined, { 'xml:lang': 'en', 'its:dir': 'ltr' })).toMatchObject({
      lang: 'en',
      dir: 'ltr',
      title: '"Hello"@en--ltr',
    });
    expect(human('Hello', undefined, { 'xml:lang': 'en--ltr' })).toMatchObject({
      lang: 'en',
      dir: 'ltr',
      title: '"Hello"@en--ltr',
    });
  });
  it('cut a very long title', () => {
    expect(human('x'.repeat(5000)).title.length).toBeLessThan(700);
  });
});

describe('numbers', () => {
  it.each([
    ['42', 'integer', '42'],
    ['2026', 'integer', '2026'],
    ['1234567', 'integer', '1,234,567'],
    ['-12345', 'int', '-12,345'],
    ['123456789012345678901234567890', 'integer', '123,456,789,012,345,678,901,234,567,890'],
    ['0012345', 'integer', '0012345'],
    ['1234567.8900', 'decimal', '1,234,567.8900'],
    ['.5', 'decimal', '.5'],
    ['1.5E4', 'double', '15,000'],
    ['1.0E0', 'double', '1'],
    ['6.02214076E23', 'double', '6.02214076 × 10²³'],
    ['1e-9', 'float', '1 × 10⁻⁹'],
    ['0e0', 'double', '0'],
    ['1e999', 'double', '1e999'],
    ['1e-999', 'double', '1e-999'],
    ['INF', 'double', '∞'],
    ['-INF', 'float', '-∞'],
    ['NaN', 'double', 'NaN'],
  ])('%s as xsd:%s reads %s', (value, type, text) => {
    expect(human(value, type)).toEqual({
      kind: 'number',
      text,
      title: `"${value}"^^<${XSD}${type}>`,
    });
  });
  it.each([
    ['12.5', 'integer'],
    ['twelve', 'decimal'],
    ['', 'integer'],
    ['300', 'byte'],
    ['1e5', 'decimal'],
  ])('"%s" is no xsd:%s and stays as written', (value, type) => {
    expect(human(value, type)).toMatchObject({
      kind: 'malformed',
      text: value,
      datatype: `xsd:${type}`,
    });
    expect(isNumber(lit(value, type))).toBe(false);
  });
  it('never drops a digit', () => {
    expect(humanNumber('98765432109876543210.000000000000000001')).toBe(
      '98,765,432,109,876,543,210.000000000000000001',
    );
  });
});

describe('dates and times', () => {
  it.each([
    ['2026-01-02T15:04:05Z', 'dateTime', 'Jan 2, 2026, 15:04:05 UTC'],
    ['2026-01-02T15:04:00', 'dateTime', 'Jan 2, 2026, 15:04'],
    ['2026-01-02T15:04:05.120456+02:00', 'dateTimeStamp', 'Jan 2, 2026, 15:04:05.12 UTC+02:00'],
    ['2026-01-02T24:00:00Z', 'dateTime', 'Jan 2, 2026, 24:00 UTC'],
    ['2024-02-29', 'date', 'Feb 29, 2024'],
    ['2024-02-29-05:00', 'date', 'Feb 29, 2024 UTC-05:00'],
    ['-0044-03-15', 'date', 'Mar 15, -0044'],
    ['12026-03-15', 'date', 'Mar 15, 12026'],
    ['09:30:00Z', 'time', '09:30 UTC'],
    ['P1Y2M3DT4H5M6.7S', 'duration', '1 year 2 months 3 days 4 h 5 min 6.7 s'],
    ['-P1DT2H', 'dayTimeDuration', 'minus 1 day 2 h'],
    ['P14M', 'yearMonthDuration', '14 months'],
    ['PT0S', 'duration', '0 s'],
  ])('%s as xsd:%s reads %s', (value, type, text) => {
    expect(human(value, type)).toEqual({
      kind: 'time',
      text,
      title: `"${value}"^^<${XSD}${type}>`,
    });
  });
  it.each([
    ['2025-02-29', 'date'],
    ['2026-13-01', 'date'],
    ['2026-01-02', 'dateTime'],
    ['2026-01-02T15:04:05', 'date'],
    ['2026-01-02T15:04:05', 'dateTimeStamp'],
    ['last week', 'dateTime'],
    ['', 'date'],
    ['', 'time'],
    ['P', 'duration'],
    ['P1DT', 'duration'],
    ['P1Y', 'dayTimeDuration'],
    ['P1D', 'yearMonthDuration'],
  ])('"%s" is no xsd:%s and stays as written', (value, type) => {
    expect(human(value, type)).toMatchObject({ kind: 'malformed', text: value });
  });
  it('reads a bare duration', () => expect(humanDuration('PT90M')).toBe('90 min'));
});

it('reads booleans, and keeps other datatypes named', () => {
  expect(human('1', 'boolean')).toMatchObject({ kind: 'boolean', text: 'true' });
  expect(human('false', 'boolean')).toMatchObject({ kind: 'boolean', text: 'false' });
  expect(human('yes', 'boolean').kind).toBe('malformed');
  expect(human('2026', 'gYear')).toMatchObject({ kind: 'typed', datatype: 'xsd:gYear' });
  expect(
    humanLiteral({ type: 'literal', value: 'x', datatype: 'urn:custom' }, WELL_KNOWN),
  ).toMatchObject({ kind: 'typed', text: 'x', datatype: 'urn:custom' });
});

it('cuts a long IRI in the middle and keeps its end', () => {
  const iri = `http://example.org/${'deep/'.repeat(20)}thing-42`;
  const cut = truncateMiddle(iri);
  expect(cut).toHaveLength(60);
  expect(cut.startsWith('http://example.org/')).toBe(true);
  expect(cut.endsWith('thing-42')).toBe(true);
  expect(truncateMiddle('urn:short')).toBe('urn:short');
});

it('writes a triple term for reading and in RDF 1.2 syntax', () => {
  const t = {
    type: 'triple' as const,
    value: {
      subject: { type: 'uri' as const, value: 'urn:a' },
      predicate: { type: 'uri' as const, value: 'urn:b' },
      object: lit('12345', 'integer'),
    },
  };
  const name = (s: string) => s.slice(4);
  expect(termText(t, WELL_KNOWN, name, false)).toBe('«a b 12,345»');
  expect(termText(t, WELL_KNOWN, name, true)).toBe(
    `<<( <urn:a> <urn:b> "12345"^^<${XSD}integer> )>>`,
  );
});

it('prefers rdfs:label, then skos:prefLabel, then schema:name', () => {
  const row = (p: string, l: string) => ({
    s: { type: 'uri', value: 'urn:a' },
    p: { type: 'uri', value: p },
    l: { type: 'literal', value: l },
  });
  const names = labelsOfBindings([
    row('http://schema.org/name', 'A name'),
    row(WELL_KNOWN.skos + 'prefLabel', 'B preferred'),
    row(WELL_KNOWN.rdfs + 'label', 'C label'),
  ]).get('urn:a');
  expect(names?.map((l) => l['@value'])).toEqual(['C label', 'B preferred', 'A name']);
});

describe('datatypes that are not known', () => {
  it.each(['constructor', 'toString', '__proto__', 'hasOwnProperty', 'valueOf', 'myType'])(
    'reads a literal of xsd:%s as written',
    (local) => {
      const datatype = `http://www.w3.org/2001/XMLSchema#${local}`;
      const t = { type: 'literal' as const, value: '1', datatype };
      expect(humanLiteral(t, {})).toMatchObject({ kind: 'typed', text: '1', datatype });
      expect(isNumber(t)).toBe(false);
      expect([isNumeric(datatype), isInteger(datatype), numberStep(datatype)]).toEqual([
        false,
        false,
        'any',
      ]);
      expect(typeBounds(datatype)).toEqual({});
      expect(validLexical('anything', datatype)).toBe(true);
    },
  );
});
