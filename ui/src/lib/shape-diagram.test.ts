import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';
import ShapeDiagramView from './components/ShapeDiagram.svelte';
import { iri } from './rdf';
import { id, literal, RDF, SH, ShapeGraph, XSD, type Triple } from './shape-editor';
import {
  around,
  multiplicity,
  pathText,
  shaclDiagram,
  shapeBadges,
  type ShapeDiagram,
} from './shape-diagram';
import { exampleDraft } from './shex';
import { shexDiagram } from './shexc';
import type { ShaclResult, Term } from './api';

const EX = 'http://example.org/';
const prefixes = { ex: EX, sh: SH, xsd: XSD, foaf: 'http://xmlns.com/foaf/0.1/' };
const ex = (n: string) => iri(EX + n);
const b = (value: string): Term => ({ type: 'bnode', value });
const t = (s: Term, p: string, o: Term): Triple => [s, iri(p), o];
const int = (n: number) => literal(String(n), XSD + 'integer');

const labels = (d: ShapeDiagram) => new Map(d.nodes.map((n) => [n.id, n.label]));
/** The edges as `source -label-> target`, by the first line of the node labels. */
const lines = (d: ShapeDiagram) => {
  const of = labels(d);
  const first = (id: string) => of.get(id)?.split('\n')[0];
  return d.edges.map((e) => `${first(e.source)} -${e.label}-> ${first(e.target)}`);
};

describe('the SHACL diagram', () => {
  const person = ex('PersonShape');
  const model = new ShapeGraph([
    t(person, RDF + 'type', iri(SH + 'NodeShape')),
    t(person, SH + 'targetClass', ex('Person')),
    t(person, SH + 'closed', literal('true', XSD + 'boolean')),
    t(person, SH + 'property', b('name')),
    t(b('name'), SH + 'path', ex('name')),
    t(b('name'), SH + 'minCount', int(1)),
    t(b('name'), SH + 'maxCount', int(1)),
    t(b('name'), SH + 'datatype', iri(XSD + 'string')),
    t(person, SH + 'property', b('knows')),
    t(b('knows'), SH + 'path', b('inv')),
    t(b('inv'), SH + 'inversePath', ex('knows')),
    t(b('knows'), SH + 'node', person),
    t(b('knows'), SH + 'class', ex('Person')),
    t(person, SH + 'or', b('l1')),
    t(b('l1'), RDF + 'first', ex('A')),
    t(b('l1'), RDF + 'rest', b('l2')),
    t(b('l2'), RDF + 'first', ex('B')),
    t(b('l2'), RDF + 'rest', iri(RDF + 'nil')),
  ]);
  const d = shaclDiagram(model, prefixes);

  it('draws shapes, targets, property shapes, recursion and alternatives', () => {
    expect(new Set(lines(d))).toEqual(
      new Set([
        'ex:PersonShape -targets-> ex:Person',
        'ex:PersonShape -property-> ex:name 1..1',
        'ex:PersonShape -property-> ^ex:knows',
        '^ex:knows -node-> ex:PersonShape',
        '^ex:knows -class-> ex:Person',
        'ex:PersonShape -or-> ex:A',
        'ex:PersonShape -or-> ex:B',
      ]),
    );
    expect(labels(d).get(id(b('name')))).toBe('ex:name 1..1\nxsd:string');
    expect(d.nodes.find((n) => n.id === id(b('name')))?.constraints).toEqual([
      'count 1..1',
      'datatype xsd:string',
    ]);
    expect(d.nodes.find((n) => n.label === 'ex:PersonShape')?.constraints).toContain('closed true');
    // the class is drawn once, for the target and for the value class
    expect(d.nodes.filter((n) => n.label === 'ex:Person')).toHaveLength(1);
  });

  it('keeps a shape with a path it cannot read', () => {
    const broken = new ShapeGraph([t(ex('P'), SH + 'path', b('nothing'))]);
    expect(shaclDiagram(broken, prefixes).nodes[0].label).toBe('unreadable path');
  });

  it('places sample results on the shapes with an IRI and counts the others', () => {
    const result = (sourceShape: Term, severity = 'Violation') =>
      ({
        focusNode: ex('x'),
        resultPath: null,
        value: null,
        sourceShape,
        sourceConstraintComponent: iri(SH + 'NodeConstraintComponent'),
        severity: iri(SH + severity),
        messages: [],
      }) as ShaclResult;
    const r = shapeBadges([result(person, 'Warning'), result(person), result(b('name'))], d);
    expect([...r.badges.values()]).toEqual([
      { count: 2, worst: 'violation', text: '✕2', words: '1 violation, 1 warning' },
    ]);
    expect(r.unplaced).toBe(1);
  });
});

it('writes multiplicities and paths', () => {
  expect(multiplicity(undefined, undefined)).toBe('');
  expect(multiplicity(1, undefined)).toBe('1..*');
  expect(multiplicity(undefined, 3)).toBe('0..3');
  const p = (n: string) => ({ kind: 'predicate' as const, iri: n });
  expect(
    pathText(
      {
        kind: 'sequence',
        children: [
          {
            kind: 'zeroOrMorePath',
            children: [{ kind: 'alternativePath', children: [p('a'), p('b')] }],
          },
          { kind: 'inversePath', children: [p('c')] },
        ],
      },
      (s) => s,
    ),
  ).toBe('(a|b)*/^c');
});

it('shows the part of a large diagram around the selection', () => {
  const n = 300;
  const chain: ShapeDiagram = {
    nodes: Array.from({ length: n }, (_, i) => ({
      id: String(i),
      kind: 'shape',
      label: `s${i}`,
      constraints: [],
    })),
    edges: Array.from({ length: n - 1 }, (_, i) => ({
      id: `e${i}`,
      source: String(i),
      target: String(i + 1),
      label: 'node',
    })),
  };
  const part = around(chain, '150', 21);
  expect(part.nodes.map((x) => Number(x.id))).toEqual(
    Array.from({ length: 21 }, (_, i) => 140 + i),
  );
  expect(part.edges).toHaveLength(20);
  expect(part.omitted).toBe(279);
  expect(around(chain, 'gone', 5).nodes[0].id).toBe('0');
  expect(around(chain, null, n).omitted).toBe(0);
});

describe('the ShEx diagram', () => {
  it('draws shapes, triple constraints, references and node constraints', () => {
    const d = shexDiagram(
      `PREFIX ex: <${EX}>
PREFIX xsd: <${XSD}>
# a comment
start = @ex:Person
ex:Person EXTRA a CLOSED {
  a [ex:Person ex:Agent~] ;
  $ex:n ex:name xsd:string MAXLENGTH 20 // ex:note "shown {in} forms" ;
  ex:age xsd:integer MININCLUSIVE 0 {0,1} ;
  ^ex:employs @ex:Org + ;
  ex:knows @ex:Person * %ex:act{ print("}") %}
}
ex:Org { ex:code /^[A-Z]+$/i {2,} }`,
      {},
    );
    expect(lines(d).toSorted()).toEqual(
      [
        'start -value-> ex:Person',
        'ex:Person -property-> a 1..1',
        'ex:Person -property-> ex:name 1..1',
        'ex:Person -property-> ex:age 0..1',
        'ex:Person -property-> ^ex:employs 1..*',
        '^ex:employs 1..* -value-> ex:Org',
        'ex:Person -property-> ex:knows 0..*',
        'ex:knows 0..* -value-> ex:Person',
        'ex:Org -property-> ex:code 2..*',
      ].toSorted(),
    );
    const node = (start: string) => d.nodes.find((n) => n.label.startsWith(start));
    expect(node('ex:Person')?.constraints).toEqual(['extra a', 'closed']);
    expect(node('ex:Person')?.kind).toBe('shape');
    expect(node('a 1..1')?.constraints).toEqual(['count 1..1', '[ex:Person ex:Agent~]']);
    expect(node('ex:name')?.constraints).toEqual(['count 1..1', 'xsd:string', 'MAXLENGTH 20']);
    expect(node('ex:code')?.constraints).toContain('/^[A-Z]+$/i');
  });

  it('marks alternatives, negation, groups and nested shapes', () => {
    const d = shexDiagram(
      `PREFIX : <${EX}>
:A NOT @:B AND (@:C OR IRI) {
  :p . | :q { :r LITERAL ? } ;
  ( :s . ; :t . )*
}`,
      { ex: EX },
    );
    expect(lines(d)).toEqual(
      expect.arrayContaining([
        'ex:A -not value-> ex:B',
        'ex:A -or value-> ex:C',
        'ex:A -property (one of)-> ex:p 1..1',
        'ex:q 1..1 -property-> ex:r 0..1',
        'ex:A -property, group 0..* (one of)-> ex:s 1..1',
      ]),
    );
  });

  it("reads the Validate panel's example", () => {
    const d = shexDiagram(exampleDraft([], {}).schema, {});
    expect(d.nodes.filter((n) => n.kind === 'property')).toHaveLength(4);
    const made = shexDiagram(exampleDraft([EX + 'Person'], { ex: EX }).schema, {});
    expect(lines(made)).toEqual(['ex:PersonShape -property-> a 1..1']);
  });

  it('refuses a text it cannot read, with its line', () => {
    expect(() => shexDiagram('PREFIX ex: <http://e/>\nex:S { ex:p', {})).toThrow(/^Line 2: /);
    expect(() => shexDiagram('ex:S { }', {})).toThrow(/declared prefix/);
    expect(() => shexDiagram('<S> { <p> ! }', {})).toThrow(/unexpected/);
    expect(() => shexDiagram('{"type":"Schema"}', {})).toThrow(/ShExJ/);
    expect(() => shexDiagram(`<S> ${'('.repeat(200)}`, {})).toThrow(/64 nested/);
    expect(shexDiagram('', {}).nodes).toEqual([]);
  });
});

describe('ShapeDiagram', () => {
  it('lists every shape with its constraints, results and references', () => {
    const d: ShapeDiagram = {
      nodes: [
        { id: 'a', kind: 'shape', label: 'ex:A', constraints: ['closed true'] },
        { id: 'p', kind: 'property', label: 'ex:p 0..1', constraints: [] },
      ],
      edges: [{ id: 'e', source: 'a', target: 'p', label: 'property' }],
    };
    const badge = { count: 2, worst: 'violation' as const, text: '✕2', words: '2 violations' };
    const { body } = render(ShapeDiagramView, {
      props: {
        diagram: d,
        selected: 'a',
        badges: new Map([['a', badge]]),
        unplaced: 1,
        onselect: () => {},
      },
    });
    const text = body.replace(/<!--.*?-->/g, '').replace(/\s+/g, ' ');
    expect(text).toMatch(/aria-pressed="true"[^>]*>ex:A</);
    expect(text).toContain('closed true');
    expect(text).toContain('2 violations');
    expect(text).toContain('property → ex:p 0..1');
    expect(text).toContain('1 result comes from shapes without an IRI');
    expect(
      render(ShapeDiagramView, { props: { diagram: { nodes: [], edges: [] } } }).body,
    ).toContain('There are no shapes to draw.');
  });
});
