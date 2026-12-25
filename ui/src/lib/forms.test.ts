import { describe, expect, it, vi } from 'vitest';
import type { Term } from './api';
import {
  changeCount,
  changeSet,
  checkField,
  choiceGroup,
  complexPath,
  compilePattern,
  detachLost,
  diffValues,
  entryOf,
  entryTerm,
  localZone,
  grouped,
  langMatches,
  parseTermText,
  sameTerm,
  savePlan,
  serverPatterns,
  widgetOf,
  optionOf,
  reachable,
  nestedField,
  rebaseOrigins,
  storedEntry,
  templateFits,
  valueReason,
  type FormField,
  type FormModel,
  type FormNode,
} from './forms';
import { saveForm } from './forms-api';
import { XSD } from './xsd';

const EX = 'http://example.org/';
const LANG = 'http://www.w3.org/1999/02/22-rdf-syntax-ns#langString';
const lit = (value: string, datatype?: string): Term =>
  datatype ? { type: 'literal', value, datatype } : { type: 'literal', value };
const tagged = (value: string, lang: string): Term => ({
  type: 'literal',
  value,
  'xml:lang': lang,
});
const iri = (v: string): Term => ({ type: 'uri', value: EX + v });

function field(over: Partial<FormField> = {}): FormField {
  return {
    id: `<${EX}p>`,
    path: `${EX}p`,
    inverse: false,
    editable: true,
    label: 'P',
    group: null,
    order: null,
    widget: 'text',
    constraints: {},
    sources: [`${EX}S`],
    values: [],
    ...over,
  };
}

const messages = (f: FormField, vs: (Term | null)[]) => checkField(f, vs).map((p) => p.message);

describe('checkField (the browser checks of §2.4)', () => {
  it('counts values for sh:minCount and sh:maxCount', () => {
    const f = field({ constraints: { minCount: 1, maxCount: 2 } });
    expect(messages(f, [])).toEqual(['is required']);
    expect(messages(f, [null])).toEqual(['is required']);
    expect(messages(f, [lit('a')])).toEqual([]);
    expect(messages(f, [lit('a'), lit('b'), lit('c')])).toEqual(['takes at most 2 values']);
    expect(messages(field({ constraints: { maxCount: 1 } }), [lit('a'), lit('b')])).toEqual([
      'takes one value',
    ]);
    expect(messages(field({ constraints: { minCount: 2 } }), [lit('a')])).toEqual([
      'needs at least 2 values',
    ]);
  });

  it('checks sh:datatype by datatype and lexical form', () => {
    const f = field({ constraints: { datatype: `${XSD}integer` } });
    expect(messages(f, [lit('42', `${XSD}integer`)])).toEqual([]);
    expect(messages(f, [lit('4.2', `${XSD}integer`)])).toEqual(['must be a whole number']);
    expect(messages(f, [lit('42')])).toEqual(['must be a whole number']);
    expect(messages(f, [iri('x')])).toEqual(['must be a whole number']);
    const s = field({ constraints: { datatype: `${XSD}string` } });
    expect(messages(s, [lit('x')])).toEqual([]);
    expect(messages(s, [tagged('x', 'en')])).toEqual([`must be xsd:string`]);
    const l = field({ constraints: { datatype: LANG } });
    expect(messages(l, [tagged('x', 'en')])).toEqual([]);
    expect(messages(l, [lit('x')])).toEqual(['must be text with a language']);
  });

  it('checks sh:nodeKind', () => {
    const f = field({ constraints: { nodeKind: 'http://www.w3.org/ns/shacl#IRI' } });
    expect(messages(f, [iri('x')])).toEqual([]);
    expect(messages(f, [lit('x')])).toEqual(['must be an IRI']);
    const g = field({ constraints: { nodeKind: 'http://www.w3.org/ns/shacl#Literal' } });
    expect(messages(g, [iri('x')])).toEqual(['must be a literal']);
  });

  it('checks lengths in code points and patterns with flags', () => {
    const f = field({ constraints: { minLength: 2, maxLength: 3 } });
    expect(messages(f, [lit('a')])).toEqual(['must be at least 2 characters']);
    expect(messages(f, [lit('😀😀')])).toEqual([]);
    expect(messages(f, [lit('abcd')])).toEqual(['must be at most 3 characters']);
    const p = field({ constraints: { pattern: [{ pattern: '^[a-z]+$', flags: 'i' }] } });
    expect(messages(p, [lit('ABC')])).toEqual([]);
    expect(messages(p, [lit('AB1')])).toEqual(['must match ^[a-z]+$']);
    // an IRI is checked by its string value
    const q = field({ constraints: { pattern: [{ pattern: '^http://example' }] } });
    expect(messages(q, [iri('x')])).toEqual([]);
  });

  it('leaves patterns JavaScript cannot compile to the server', () => {
    const bad = { pattern: '(?<!x' };
    expect(compilePattern(bad)).toBeNull();
    const f = field({ constraints: { pattern: [bad] } });
    expect(messages(f, [lit('anything')])).toEqual([]);
    expect(serverPatterns(f)).toEqual(['(?<!x']);
  });

  it('checks numeric and date ranges', () => {
    const f = field({
      constraints: {
        datatype: `${XSD}integer`,
        minInclusive: lit('18', `${XSD}integer`),
        maxExclusive: lit('100', `${XSD}integer`),
      },
    });
    expect(messages(f, [lit('18', `${XSD}integer`)])).toEqual([]);
    expect(messages(f, [lit('17', `${XSD}integer`)])).toEqual(['must be at least 18']);
    expect(messages(f, [lit('100', `${XSD}integer`)])).toEqual(['must be less than 100']);
    const d = field({
      constraints: { datatype: `${XSD}date`, minExclusive: lit('2000-01-01', `${XSD}date`) },
    });
    expect(messages(d, [lit('2000-01-01', `${XSD}date`)])).toEqual([
      'must be more than 2000-01-01',
    ]);
    expect(messages(d, [lit('2000-01-02', `${XSD}date`)])).toEqual([]);
  });

  it('checks sh:in, sh:hasValue, sh:languageIn and sh:uniqueLang', () => {
    const f = field({ constraints: { in: [lit('A'), lit('B')] } });
    expect(messages(f, [lit('A')])).toEqual([]);
    expect(messages(f, [lit('A', `${XSD}string`)])).toEqual([]);
    expect(messages(f, [lit('C')])).toEqual(['must be one of the listed values']);
    const h = field({ constraints: { hasValue: [iri('x')] } });
    expect(messages(h, [iri('y')])).toEqual([`must include ${EX}x`]);
    const l = field({ constraints: { languageIn: ['en', 'fr'] } });
    expect(messages(l, [tagged('a', 'en-GB')])).toEqual([]);
    expect(messages(l, [tagged('a', 'de')])).toEqual(['must have a language of en, fr']);
    expect(messages(l, [lit('a')])).toEqual(['must have a language of en, fr']);
    const u = field({ constraints: { uniqueLang: true } });
    expect(messages(u, [tagged('a', 'en'), tagged('b', 'EN')])).toEqual([
      'has two values in language en',
    ]);
    expect(messages(u, [tagged('a', 'en'), tagged('b', 'fr'), lit('c'), lit('d')])).toEqual([]);
  });

  it('puts value problems on their entry and count problems on the field', () => {
    const f = field({ constraints: { maxCount: 1, minLength: 2 } });
    expect(checkField(f, [lit('a'), null, lit('bb')])).toEqual([
      { index: 0, message: 'must be at least 2 characters' },
      { index: null, message: 'takes one value' },
    ]);
  });
});

describe('widgetOf', () => {
  it('takes the server widget unless a DASH editor overrides it (A8)', () => {
    expect(widgetOf(field({ widget: 'text' }))).toBe('text');
    expect(
      widgetOf(field({ widget: 'text', editor: 'http://datashapes.org/dash#TextAreaEditor' })),
    ).toBe('textarea');
    expect(widgetOf(field({ widget: 'text', editor: 'http://datashapes.org/dash#Unknown' }))).toBe(
      'text',
    );
    // an enum editor without sh:in keeps the constraints' choice
    expect(
      widgetOf(field({ widget: 'text', editor: 'http://datashapes.org/dash#EnumSelectEditor' })),
    ).toBe('text');
    expect(widgetOf(field({ widget: 'wonky' as never }))).toBe('term');
  });
});

describe('sameTerm and langMatches', () => {
  it('compares terms as RDF does', () => {
    expect(sameTerm(lit('a'), lit('a', `${XSD}string`))).toBe(true);
    expect(sameTerm(tagged('a', 'en'), tagged('a', 'EN'))).toBe(true);
    expect(sameTerm(tagged('a', 'en'), lit('a'))).toBe(false);
    expect(sameTerm(iri('a'), lit(`${EX}a`))).toBe(false);
    expect(langMatches('en-GB', 'en')).toBe(true);
    expect(langMatches('eng', 'en')).toBe(false);
  });
});

describe('parseTermText', () => {
  const prefixes = { ex: EX, '': `${EX}base/` };
  it('reads IRIs, prefixed names and literals', () => {
    expect(parseTermText('<http://a/b>', prefixes)).toEqual({ type: 'uri', value: 'http://a/b' });
    expect(parseTermText('https://a/b', prefixes)).toEqual({ type: 'uri', value: 'https://a/b' });
    expect(parseTermText('ex:alice', prefixes)).toEqual(iri('alice'));
    expect(parseTermText(':x', prefixes)).toEqual({ type: 'uri', value: `${EX}base/x` });
    expect(parseTermText('"hi"@en', prefixes)).toEqual(tagged('hi', 'en'));
    expect(parseTermText('"a \\"b\\""', prefixes)).toEqual(lit('a "b"'));
    expect(parseTermText(`"5"^^<${XSD}int>`, prefixes)).toEqual(lit('5', `${XSD}int`));
    expect(parseTermText('"5"^^ex:t', prefixes)).toEqual(lit('5', `${EX}t`));
    expect(parseTermText('42', prefixes)).toEqual(lit('42', `${XSD}integer`));
    expect(parseTermText('4.2', prefixes)).toEqual(lit('4.2', `${XSD}decimal`));
    expect(parseTermText('4e2', prefixes)).toEqual(lit('4e2', `${XSD}double`));
    expect(parseTermText('true', prefixes)).toEqual(lit('true', `${XSD}boolean`));
  });
  it('explains what it cannot read', () => {
    expect(parseTermText('nope:x', prefixes)).toEqual({ error: 'unknown prefix nope:' });
    expect(parseTermText('two words', prefixes)).toHaveProperty('error');
    expect(parseTermText('', prefixes)).toEqual({ error: 'empty' });
  });
});

describe('entryTerm', () => {
  it('types the text by the field', () => {
    const n = field({ constraints: { datatype: `${XSD}integer` } });
    expect(entryTerm(n, 'number', '7', '', {}).term).toEqual(lit('7', `${XSD}integer`));
    expect(entryTerm(n, 'number', '', '', {}).term).toBeNull();
    const l = field({ constraints: { datatype: LANG } });
    expect(entryTerm(l, 'text-lang', 'Hi', 'en', {}).term).toEqual(tagged('Hi', 'en'));
    const dt = field({ constraints: { datatype: `${XSD}dateTime` } });
    expect(entryTerm(dt, 'datetime', '2024-01-02T03:04', '', {}).term).toEqual(
      lit('2024-01-02T03:04:00', `${XSD}dateTime`),
    );
    const s = field({ constraints: { datatype: `${XSD}string` } });
    expect(entryTerm(s, 'text', 'x', '', {}).term).toEqual(lit('x'));
    expect(entryTerm(field(), 'iri', '"x"', '', {})).toEqual({ term: null, error: 'write an IRI' });
  });
});

describe('change sets', () => {
  it('diffs value sets, ignoring order and repeats', () => {
    expect(diffValues([lit('a'), lit('b')], [lit('b'), lit('a'), lit('a')])).toEqual({
      remove: [],
      add: [],
    });
    expect(diffValues([lit('a')], [lit('b')])).toEqual({ remove: [lit('a')], add: [lit('b')] });
  });

  it('lists the changed editable fields with their loaded values', () => {
    const name = field({ id: '<n>', values: [{ term: tagged('Alice', 'en'), graph: null }] });
    const knows = field({
      id: '<k>',
      values: [
        { term: iri('bob'), graph: null },
        { term: iri('carol'), graph: null },
      ],
    });
    const ro = field({ id: '<r>', editable: false, values: [{ term: lit('x'), graph: null }] });
    const model = { fields: [name, knows, ro] } as unknown as FormModel;
    const s = changeSet(model, {
      '<n>': [tagged('Alice', 'en'), tagged('Alice', 'fr')],
      '<k>': [iri('carol'), null],
      '<r>': [],
    });
    expect(s.changes).toEqual([
      { field: '<n>', remove: [], add: [tagged('Alice', 'fr')] },
      { field: '<k>', remove: [iri('bob')], add: [] },
    ]);
    expect(changeCount(s)).toBe(2);
    expect(s.expect).toEqual({ '<n>': [tagged('Alice', 'en')], '<k>': [iri('bob'), iri('carol')] });
    expect(changeSet(model, { '<n>': [tagged('Alice', 'EN')] }).changes).toEqual([
      { field: '<k>', remove: [iri('bob'), iri('carol')], add: [] },
    ]);
  });
});

describe('savePlan', () => {
  const reject = { language: 'shacl' as const, mode: 'reject' as const };
  const warn = { language: 'shacl' as const, mode: 'warn' as const };
  it('waits for a passing check under a rejecting guard', () => {
    expect(savePlan(reject, 0, null)).toBe('check');
    expect(savePlan({ language: 'combined', mode: 'reject' }, 0, null)).toBe('check');
    expect(savePlan(reject, 0, { conforms: false, rejected: true, current: false })).toBe('check');
    expect(savePlan(reject, 0, { conforms: false, rejected: true, current: true })).toBe('blocked');
    expect(savePlan(reject, 0, { conforms: true, rejected: false, current: true })).toBe('save');
  });
  it('asks for confirmation with problems otherwise', () => {
    expect(savePlan(null, 0, null)).toBe('save');
    expect(savePlan(warn, 2, null)).toBe('confirm');
    expect(savePlan(warn, 0, { conforms: false, rejected: false, current: true })).toBe('confirm');
    expect(savePlan(warn, 0, { conforms: false, rejected: false, current: false })).toBe('save');
  });
});

describe('grouped', () => {
  it('puts ungrouped fields first and skips empty groups', () => {
    const model = {
      groups: [
        { iri: 'g1', label: 'One', order: 1 },
        { iri: 'g2', label: 'Two', order: 2 },
      ],
      fields: [field({ id: 'a', group: 'g1' }), field({ id: 'b' })],
    } as unknown as FormModel;
    expect(grouped(model).map((g) => [g.group?.label ?? null, g.fields.map((f) => f.id)])).toEqual([
      [null, ['b']],
      ['One', ['a']],
    ]);
  });
});

describe('review fixes', () => {
  it('leaves patterns with the x and q flags to the server', () => {
    expect(compilePattern({ pattern: '^ A B $', flags: 'x' })).toBeNull();
    expect(compilePattern({ pattern: 'a.b', flags: 'q' })).toBeNull();
    expect(compilePattern({ pattern: '^ab$', flags: 'i' })?.test('AB')).toBe(true);
    expect(
      serverPatterns(field({ constraints: { pattern: [{ pattern: 'a b', flags: 'x' }] } })),
    ).toEqual(['a b']);
  });

  it('keeps the timezone of an edited date-time', () => {
    const f = field({ constraints: { datatype: `${XSD}dateTimeStamp` } });
    const e = entryOf(lit('2026-10-24T10:00:00Z', `${XSD}dateTimeStamp`), 'datetime');
    expect(e.text).toBe('2026-10-24T10:00:00');
    expect(e.zone).toBe('Z');
    const r = entryTerm(f, 'datetime', '2026-10-24T11:00', '', {}, e.zone);
    expect(r.term).toEqual(lit('2026-10-24T11:00:00Z', `${XSD}dateTimeStamp`));
    const z = entryOf(lit('2026-10-24T10:00:00+02:00', `${XSD}dateTime`), 'datetime');
    expect(z.zone).toBe('+02:00');
  });

  it('gives a new time stamp the browser timezone and a new date-time none', () => {
    const stamp = field({ constraints: { datatype: `${XSD}dateTimeStamp` } });
    const r = entryTerm(stamp, 'datetime', '2026-10-24T11:00', '', {});
    const zone = localZone('2026-10-24T11:00');
    expect(zone).toMatch(/^(Z|[+-]\d\d:\d\d)$/);
    expect(r.term).toEqual(lit(`2026-10-24T11:00:00${zone}`, `${XSD}dateTimeStamp`));
    const plain = field({ constraints: { datatype: `${XSD}dateTime` } });
    expect(entryTerm(plain, 'datetime', '2026-10-24T11:00', '', {}).term).toEqual(
      lit('2026-10-24T11:00:00', `${XSD}dateTime`),
    );
  });

  it('marks values in graphs the person cannot write', () => {
    expect(entryOf(lit('x'), 'text', undefined, true).readOnly).toBe(true);
    expect(entryOf(lit('x'), 'text').readOnly).toBeUndefined();
  });

  it('renders a scalar select per value and long lists of several values as checkboxes', () => {
    const seven = ['a', 'b', 'c', 'd', 'e', 'f', 'g'].map((v) => lit(v));
    const scalar = field({ widget: 'select', constraints: { in: seven, maxCount: 1 } });
    expect(widgetOf(scalar)).toBe('select');
    expect(choiceGroup(scalar, 'select')).toBeNull();
    const several = field({ constraints: { in: seven, maxCount: 3 } });
    expect(choiceGroup(several, 'select')).toBe('checks');
    const few = field({ widget: 'radio', constraints: { in: seven.slice(0, 3) } });
    expect(choiceGroup(few, widgetOf(few))).toBe('radio');
    expect(choiceGroup(field(), 'text')).toBeNull();
  });
});

describe('value alternatives (sh:or and sh:xone)', () => {
  const concept = { class: [`${EX}Concept`], nodeKind: 'http://www.w3.org/ns/shacl#IRI' };
  const members = (kind: 'or' | 'xone', second = { datatype: `${XSD}string` }) =>
    field({
      widget: 'term',
      constraints: {
        or: {
          kind,
          options: [
            { shape: '_:a', label: 'Concept', widget: 'entity', constraints: concept },
            { shape: '_:b', label: 'Text', widget: 'text', constraints: second },
          ],
        },
      },
    });
  it('accepts a value that one option allows and names the options otherwise', () => {
    const f = members('or');
    expect(checkField(f, [iri('x'), lit('words')])).toEqual([]);
    expect(checkField(f, [lit('1', `${XSD}integer`)])).toEqual([
      { index: 0, message: 'must be one of: Concept, Text' },
    ]);
  });
  it('leaves sh:xone to the server when an option has checks only the server runs', () => {
    // either class may hold, and the browser cannot tell which
    const f = members('xone', { class: [`${EX}Collection`] } as never);
    expect(checkField(f, [iri('x')])).toEqual([]);
  });
  it('refuses a value that two options of sh:xone allow', () => {
    const iriOnly = { nodeKind: 'http://www.w3.org/ns/shacl#IRI' };
    const f = field({
      widget: 'term',
      constraints: {
        or: {
          kind: 'xone',
          options: [
            { shape: '_:a', label: 'Concept', widget: 'iri', constraints: iriOnly },
            { shape: '_:b', label: 'Text', widget: 'iri', constraints: iriOnly },
          ],
        },
      },
    });
    expect(checkField(f, [iri('x')])).toEqual([
      { index: 0, message: 'must be exactly one of: Concept, Text' },
    ]);
  });
  it('starts a stored value in the first option it passes', () => {
    const f = members('or');
    expect(optionOf(f, lit('words'))).toBe(1);
    expect(optionOf(f, iri('x'))).toBe(0);
    expect(optionOf(f, null)).toBe(0);
  });
});

describe('list fields', () => {
  const list = (over: Partial<FormField> = {}) =>
    field({
      widget: 'list',
      constraints: {
        list: {
          memberShapes: ['_:m'],
          member: { nodeKind: 'http://www.w3.org/ns/shacl#IRI' },
          memberWidget: 'entity',
          maxLength: 2,
          unique: true,
        },
      },
      values: [
        {
          term: { type: 'bnode', value: 'b1' },
          graph: null,
          items: [
            { term: iri('a'), graph: null },
            { term: iri('b'), graph: null },
          ],
        },
      ],
      ...over,
    });
  it('checks members, the list lengths and repeated members', () => {
    expect(checkField(list(), [iri('a'), iri('b')])).toEqual([]);
    expect(checkField(list(), [iri('a'), lit('x'), iri('a')])).toEqual([
      { index: 1, message: 'must be an IRI' },
      { index: null, message: 'takes at most 2 members' },
      { index: null, message: 'has a member twice' },
    ]);
  });
  it('sends the whole list when the members or their order change', () => {
    const f = list();
    const model = { fields: [f] } as unknown as FormModel;
    expect(changeSet(model, { [f.id]: [iri('a'), iri('b')] }).changes).toEqual([]);
    const s = changeSet(model, { [f.id]: [iri('b'), iri('a')] });
    expect(s.changes).toEqual([{ field: f.id, remove: [], add: [], list: [iri('b'), iri('a')] }]);
    expect(s.expect).toEqual({ [f.id]: [iri('a'), iri('b')] });
    expect(changeCount(s)).toBe(1);
  });
});

describe('nested children', () => {
  const address = field({
    id: '<addr>',
    widget: 'nested',
    constraints: { node: [`<${EX}Address>`], nodeKind: 'http://www.w3.org/ns/shacl#BlankNode' },
    values: [{ term: { type: 'bnode', value: 'b7' }, graph: null }],
  });
  const street = (values: FormField['values'] = []) => field({ id: '<street>', values });
  const geo = field({
    id: '<geo>',
    widget: 'nested',
    constraints: { node: [`<${EX}Geo>`], nodeKind: 'http://www.w3.org/ns/shacl#BlankNode' },
  });
  const lat = field({ id: '<lat>' });
  const model = { fields: [address] } as unknown as FormModel;
  const nodes: Record<string, FormNode> = {
    b7: {
      key: 'b7',
      term: { type: 'bnode', value: 'b7' },
      fields: [street([{ term: lit('Old'), graph: null }]), geo],
      isNew: false,
    },
    new1: { key: 'new1', term: { type: 'bnode', value: 'new1' }, fields: [lat], isNew: true },
  };
  it('knows nested fields and the templates that fit them', () => {
    expect(nestedField(address)).toBe(true);
    expect(nestedField(street())).toBe(false);
    expect(templateFits({ node: [`<${EX}Address>`], fields: [] } as never, address)).toBe(true);
  });
  it('sends the edits of a stored child with its expectations', () => {
    const current = { '<addr>': [address.values[0].term], 'b7 <street>': [lit('New')] };
    const s = changeSet(model, current, nodes);
    expect(s.changes).toEqual([]);
    expect(s.nested).toEqual([
      {
        node: { type: 'bnode', value: 'b7' },
        field: '<addr>',
        changes: [{ field: '<street>', remove: [lit('Old')], add: [lit('New')] }],
        expect: { '<street>': [lit('Old')] },
      },
    ]);
  });
  it('sends a new grandchild with the stored child it hangs from', () => {
    const current = {
      '<addr>': [address.values[0].term],
      'b7 <street>': [lit('Old')],
      'b7 <geo>': [{ type: 'bnode', value: 'new1' } as Term],
      'new1 <lat>': [lit('52')],
    };
    expect(reachable(model, current, nodes).map((r) => r.node.key)).toEqual(['b7', 'new1']);
    const s = changeSet(model, current, nodes);
    expect(s.nested).toEqual([
      {
        node: { type: 'bnode', value: 'b7' },
        field: '<addr>',
        changes: [{ field: '<geo>', remove: [], add: [{ type: 'bnode', value: 'new1' }] }],
        expect: { '<geo>': [] },
      },
      {
        node: { type: 'bnode', value: 'new1' },
        parent: { type: 'bnode', value: 'b7' },
        field: '<geo>',
        changes: [{ field: '<lat>', remove: [], add: [lit('52')] }],
      },
    ]);
  });
  it('saves a kept child that another commit removed as a whole new child', () => {
    const current = {
      '<addr>': [address.values[0].term],
      'b7 <street>': [lit('Old')],
      'b7 <geo>': [{ type: 'bnode', value: 'g1' } as Term],
      'g1 <lat>': [lit('52')],
    };
    const stored: Record<string, FormNode> = {
      ...nodes,
      g1: {
        key: 'g1',
        term: { type: 'bnode', value: 'g1' },
        fields: [field({ id: '<lat>', values: [{ term: lit('52'), graph: null }] })],
        isNew: false,
      },
    };
    const detached = detachLost(stored, current, ['b7'], '<addr>')!;
    expect(detached.b7.isNew && detached.g1.isNew).toBe(true);
    // the parent field now loads no child, as the conflict said
    const m = { fields: [{ ...address, values: [] }] } as unknown as FormModel;
    const s = changeSet(m, current, detached);
    expect(s.changes).toEqual([{ field: '<addr>', remove: [], add: [address.values[0].term] }]);
    expect(s.nested).toEqual([
      {
        node: { type: 'bnode', value: 'b7' },
        field: '<addr>',
        changes: [
          { field: '<street>', remove: [], add: [lit('Old')] },
          { field: '<geo>', remove: [], add: [{ type: 'bnode', value: 'g1' }] },
        ],
      },
      {
        node: { type: 'bnode', value: 'g1' },
        parent: { type: 'bnode', value: 'b7' },
        field: '<geo>',
        changes: [{ field: '<lat>', remove: [], add: [lit('52')] }],
      },
    ]);
  });
  it('refuses to keep a child it cannot write again whole', () => {
    const current = { '<addr>': [address.values[0].term], 'b7 <street>': [lit('Old')] };
    // a read-only value would be lost
    const locked: Record<string, FormNode> = {
      b7: {
        ...nodes.b7,
        fields: [{ ...street([{ term: lit('Old'), graph: null }]), editable: false }],
      },
    };
    expect(detachLost(locked, current, ['b7'], '<addr>')).toBeNull();
    // a child that refers to itself cannot be described as a new node
    const cyclic: Record<string, FormNode> = { b7: { ...nodes.b7, fields: [geo] } };
    expect(
      detachLost(
        cyclic,
        { '<addr>': [address.values[0].term], 'b7 <geo>': [address.values[0].term] },
        ['b7'],
        '<addr>',
      ),
    ).toBeNull();
  });
  it('keeps a grandchild that another commit removed from its stored parent', () => {
    // the conflict is on b7's geo field, which still holds g1 in the form
    const current = {
      '<addr>': [address.values[0].term],
      'b7 <street>': [lit('Old')],
      'b7 <geo>': [{ type: 'bnode', value: 'g1' } as Term],
      'g1 <lat>': [lit('52')],
    };
    const stored: Record<string, FormNode> = {
      ...nodes,
      g1: {
        key: 'g1',
        term: { type: 'bnode', value: 'g1' },
        fields: [field({ id: '<lat>', values: [{ term: lit('52'), graph: null }] })],
        isNew: false,
      },
    };
    const detached = detachLost(stored, current, ['g1'], 'b7 <geo>');
    expect(detached?.g1.isNew).toBe(true);
    expect(detached?.b7.isNew).toBe(false);
    // another field that holds it still refuses
    const shared = { ...current, 'b7 <street>': [{ type: 'bnode', value: 'g1' } as Term] };
    expect(detachLost(stored, shared, ['g1'], 'b7 <geo>')).toBeNull();
  });
  it('drops the entries of a removed child', () => {
    const s = changeSet(model, { '<addr>': [], 'b7 <street>': [lit('New')] }, nodes);
    expect(s.changes).toEqual([
      { field: '<addr>', remove: [{ type: 'bnode', value: 'b7' }], add: [] },
    ]);
    expect(s.nested).toBeUndefined();
  });
});

import {
  initialOptions,
  conflictField,
  optionChecks,
  optionFields as nodeFields,
  type ChoiceModel,
} from './node-options';
it('projects a chosen subform, keeps common constraints and saves the switch in one change set', () => {
  const old = lit('postal'),
    email = lit('a@b');
  const m: ChoiceModel = {
    fields: [
      field({ id: 'street', values: [{ graph: null, term: old }] }),
      field({ id: 'email' }),
      field({ id: 'name', constraints: { maxCount: 1 } }),
    ],
    alternatives: [
      {
        kind: 'xone',
        options: ['street', 'email'].map((id) => ({
          shape: id,
          fields: [
            { id, common: false, widget: 'text', constraints: { minCount: 1, metadata: {} } },
            { id: 'name', common: true, widget: 'text', constraints: { minLength: 2 } },
          ],
        })),
      },
    ],
  };
  expect(initialOptions(m)).toEqual([0]);
  expect(nodeFields(m, [1]).map((f) => f.id)).toEqual(['email', 'name']);
  const now = { street: [], email: [email], name: [lit('a'), lit('b')] };
  const { checks } = optionChecks(m, [1], null, now);
  expect(checks.filter((f) => f.id === 'name').map((f) => checkField(f, now.name).length)).toEqual([
    1, 2,
  ]);
  expect(optionChecks(m, [1], null, { ...now, street: [old], name: [] }).ambiguous).toEqual([
    'email',
  ]);
  expect(changeSet(m as FormModel, { ...now, name: [] })).toEqual({
    changes: [
      { field: 'street', remove: [old], add: [] },
      { field: 'email', remove: [], add: [email] },
    ],
    expect: { street: [old], email: [] },
  });
});

it('keeps edits across conflicts on hidden and specialized fields in one conditional save', async () => {
  const m: ChoiceModel = {
    fields: [
      field({ id: 'street', values: [{ graph: null, term: lit('before') }] }),
      field({ id: 'email' }),
    ],
    alternatives: [
      {
        kind: 'xone',
        options: ['street', 'email'].map((id) => ({
          shape: id,
          fields: [{ id, common: false, widget: 'text', constraints: { minCount: 1 } }],
        })),
      },
    ],
  };
  const values = { street: [], email: [lit('mine@example.org')] };
  expect(nodeFields(m, [1]).map((f) => f.id)).toEqual(['email']);
  const now = { street: [lit('after')], email: [lit('stored@example.org')] };
  for (const [id, terms] of Object.entries(now)) {
    const f = conflictField(m, {}, { id, now: terms })!;
    f.values = terms.map((term) => ({ term, graph: null }));
  }
  const changes = changeSet(m as FormModel, values);
  const fetch = vi.spyOn(globalThis, 'fetch').mockImplementation(async (_url, init) => {
    const body = JSON.parse(String(init?.body));
    expect(body.expect).toEqual(now);
    expect(body.changes).toEqual([
      { field: 'street', remove: now.street, add: [] },
      { field: 'email', remove: now.email, add: values.email },
    ]);
    expect(new Headers(init?.headers).get('If-Match')).toBe('W/"branch:2:ttl"');
    return Response.json({ committed: true });
  });
  try {
    await expect(
      saveForm('ds', { focus: 'urn:person', ifMatch: 'W/"branch:2:ttl"', ...changes }),
    ).resolves.toEqual({ saved: { committed: true } });
  } finally {
    fetch.mockRestore();
  }
});

describe('fields with complex paths', () => {
  const at = (value: string) => ({ term: lit(value), graph: null });
  /** A path that ends at two places, so a new value needs the place of an old one. */
  const names = (over: Partial<FormField> = {}) =>
    field({
      id: '<employer>/<name>',
      path: '<employer>/<name>',
      addable: false,
      values: [at('A'), at('B'), at('C')],
      ...over,
    });
  const model = (f: FormField) => ({ fields: [f] }) as unknown as FormModel;
  const changes = (f: FormField, now: (Term | null)[], from: (Term | undefined)[]) =>
    changeSet(model(f), { [f.id]: now }, {}, { [f.id]: from }).changes;

  it('tells complex paths from predicates and inverse predicates', () => {
    expect(['<urn:a/b?c+d|e*f>', '^<urn:a/b>'].map((id) => complexPath({ id }))).toEqual([
      false,
      false,
    ]);
    expect(
      ['<urn:a>/<urn:b>', '<urn:a>|^<urn:b>', '<urn:a>*', '<urn:a>+', '(<urn:a>)?'].every((id) =>
        complexPath({ id }),
      ),
    ).toBe(true);
  });

  it('puts each replacement at the position of the value it replaces', () => {
    const from = [lit('A'), lit('B'), lit('C')];
    // B is dropped, and A and C are edited, so C's new value follows A's
    expect(changes(names(), [lit('A2'), lit('C2')], [from[0], from[2]])).toEqual([
      {
        field: '<employer>/<name>',
        remove: [lit('A'), lit('C'), lit('B')],
        add: [lit('A2'), lit('C2')],
      },
    ]);
    // an emptied input removes its value and pairs with nothing
    expect(changes(names(), [null, lit('B2'), lit('C')], from)).toEqual([
      { field: '<employer>/<name>', remove: [lit('B'), lit('A')], add: [lit('B2')] },
    ]);
    // a value typed after a removal takes the place that is left
    expect(changes(names(), [lit('A'), lit('C'), lit('N')], [from[0], from[2], undefined])).toEqual(
      [{ field: '<employer>/<name>', remove: [lit('B')], add: [lit('N')] }],
    );
  });

  it('replaces each value in its own place when a new one equals another stored value', () => {
    const two = names({ values: [at('A'), at('B')] });
    const from = [lit('A'), lit('B')];
    const change = (now: (Term | null)[], origins: (Term | undefined)[] = from) =>
      changes(two, now, origins).map(({ remove, add }) => ({ remove, add }));
    expect(change([lit('B'), lit('C')])).toEqual([
      { remove: [lit('A'), lit('B')], add: [lit('B'), lit('C')] },
    ]);
    // two values that swap places are a change, though the values stay the same
    expect(change([lit('B'), lit('A')])).toEqual([
      { remove: [lit('A'), lit('B')], add: [lit('B'), lit('A')] },
    ]);
    // `B` moves to the place of `A` when its own entry goes
    expect(change([lit('B')], [lit('A')])).toEqual([
      { remove: [lit('A'), lit('B')], add: [lit('B')] },
    ]);
    // `B` is kept where it stands, so the entry that repeats it only removes `A`
    expect(change([lit('B'), lit('B')])).toEqual([{ remove: [lit('A')], add: [] }]);
    // a value that was deleted and typed again stays in its place
    expect(change([lit('A'), lit('B')], [lit('A'), undefined])).toEqual([]);
    // the change names the loaded values, and a field that can grow has no places
    expect(
      changeSet(model(two), { [two.id]: [lit('B'), lit('C')] }, {}, { [two.id]: from }).expect,
    ).toEqual({ [two.id]: from });
    expect(changes({ ...two, addable: undefined }, [lit('B'), lit('C')], from)).toEqual([
      { field: two.id, remove: [lit('A')], add: [lit('C')] },
    ]);
  });

  it('keeps the person’s values over a concurrent change only when none needs a place', () => {
    const terms = (text: string) => [...text].map((v) => (v === '-' ? undefined : lit(v)));
    /** The change after `Keep mine`, for one-letter values (`-`: no origin). */
    const kept = (loaded: string, now: string, mine: string, from: string) => {
      const current = terms(mine).map((t) => t ?? null);
      const origins = rebaseOrigins(
        terms(loaded) as Term[],
        terms(now) as Term[],
        current,
        terms(from),
      );
      if (!origins) return null;
      const f = names({ values: [...now].map(at) });
      const text = (ts: Term[]) => ts.map((t) => t.value).join('');
      const [c] = changes(f, current, origins);
      return c ? `${text(c.remove)}>${text(c.add)}` : '';
    };
    // A at X and B at Y: B went from Y and D came to X, which reads like B becoming D
    expect(kept('AB', 'AD', 'CB', 'AB')).toBeNull();
    expect(kept('AB', 'DA', 'CB', 'AB')).toBeNull();
    // A is still stored, but it may have moved to another place
    expect(kept('AB', 'ABD', 'CB', 'AB')).toBeNull();
    expect(kept('ABE', 'AB', 'CB', 'AB')).toBeNull();
    // one value for another may still be a new place
    expect(kept('A', 'D', 'C', 'A')).toBeNull();
    // the same values can stand in other places than the person gave them
    expect(kept('AB', 'CB', 'CB', 'AB')).toBeNull();
    expect(kept('ABE', 'AB', 'BA', 'AB')).toBeNull();
    // a typed value takes a place too
    expect(kept('AB', 'DA', 'NB', '-B')).toBeNull();
    // a value the person left alone is gone
    expect(kept('AB', 'AD', 'B', 'B')).toBeNull();
    expect(kept('ABE', 'A', 'AB', 'AB')).toBeNull();
    // removals name their values and need no place
    expect(kept('AB', 'ABD', 'B', 'B')).toBe('AD>');
    expect(kept('AB', 'BD', 'B', 'B')).toBe('D>');
    expect(kept('AB', 'BD', '-B', 'AB')).toBe('D>');
    expect(kept('ABE', 'AB', 'AB', 'AB')).toBe('');
  });

  it('never drops a value whose origin is no longer stored', () => {
    const f = names({ values: [at('A'), at('D')] });
    expect(changes(f, [lit('C'), lit('B')], [lit('A'), lit('B')])).toEqual([
      { field: f.id, remove: [lit('A'), lit('D')], add: [lit('C'), lit('B')] },
    ]);
  });

  it('refuses more new values than removed ones only where the field cannot grow', () => {
    const now = [lit('A'), lit('B'), lit('C'), lit('D')];
    const why = 'takes a new value only in place of an existing one';
    expect(messages(names(), now)).toEqual([why]);
    expect(messages(names(), [lit('A'), lit('B'), lit('D')])).toEqual([]);
    expect(messages(names({ addable: undefined }), now)).toEqual([]);
    // each option checks one value alone
    const options = [{ shape: '_:a', label: 'Text', widget: 'text' as const, constraints: {} }];
    expect(messages(names({ constraints: { or: { kind: 'or', options } } }), [lit('Z')])).toEqual(
      [],
    );
  });

  it('keeps the stored value and the reason of a read-only one on its entry', () => {
    const shared = { ...at('A'), readOnly: true, reason: 'complex-path' as const };
    const e = storedEntry(shared, 'text');
    expect(e).toMatchObject({ from: lit('A'), readOnly: true, reason: 'complex-path' });
    expect(valueReason(e)).toContain('more than one statement');
    expect(valueReason(storedEntry({ ...at('A'), readOnly: true }, 'text'))).toBe(
      'in a graph you cannot write to',
    );
  });

  it('does not write a lost child again without the steps of its complex path', () => {
    const child = (f: FormField): Record<string, FormNode> => ({
      b1: { key: 'b1', term: { type: 'bnode', value: 'b1' }, fields: [f], isNew: false },
    });
    expect(detachLost(child(names({ addable: undefined })), {}, ['b1'], '<addr>')).toBeNull();
    expect(detachLost(child(names({ values: [] })), {}, ['b1'], '<addr>')).not.toBeNull();
  });
});
