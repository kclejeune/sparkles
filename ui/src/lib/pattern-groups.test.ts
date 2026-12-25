// The groups and inline VALUES of the Pattern pane (U08 Phase 3), against the built browser
// module: how GRAPH, UNION, MINUS, FILTER NOT EXISTS and VALUES are drawn, the exact text of
// each edit, that the result parses with the server's checks, and R3 on seeded sequences.

import { existsSync, readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import {
  applyChanges,
  describe as describeEl,
  drawing,
  keyStays,
  EditError,
  lockedOf,
  type PatternAnswer,
  type PatternOk,
} from './pattern';
import {
  agreesWith,
  editAny,
  filterKeys,
  lockedBlocks,
  MAX_VALUES,
  patternVars,
  type AnyEdit,
} from './pattern-edits';

const built = new URL('./wasm/sparkles_fmt_wasm_bg.wasm', import.meta.url);
const P = 'PREFIX ex: <http://example.org/>\n';

describe.skipIf(!existsSync(built))('the groups of Phase 3', async () => {
  const bindings = existsSync(built)
    ? await import(/* @vite-ignore */ new URL('./wasm/sparkles_fmt_wasm.js', import.meta.url).href)
    : null;
  bindings?.initSync({ module: readFileSync(built) });
  const parse = (text: string, strict = false) =>
    JSON.parse(
      bindings.pattern(JSON.stringify(strict ? { text, strict } : { text })),
    ) as PatternAnswer;
  const ok = (text: string) => {
    const a = parse(text);
    if (!a.ok) throw new Error(`${a.error}\n${text}`);
    return a;
  };
  const draw = (text: string) => drawing(ok(text));

  /** Make an edit, check the result parses strictly and agrees, and give its text. */
  const run = (text: string, e: AnyEdit) => {
    const p = ok(text);
    const out = applyChanges(text, editAny(text, p, e, parse));
    const strict = parse(out, true);
    expect(strict.ok, `${JSON.stringify(strict)}\n${out}`).toBe(true);
    expect(agreesWith(p, e, strict as PatternOk), out).toBe(true);
    return out;
  };
  const refuse = (text: string, e: AnyEdit) => () => editAny(text, ok(text), e, parse);
  const edge = (text: string, label: string) => draw(text).edges.find((x) => x.label === label)!.id;
  const q = (...lines: string[]) =>
    `${P}SELECT * WHERE {\n${lines.map((l) => `  ${l}\n`).join('')}}\n`;

  const ALL = q(
    'VALUES ?p { ex:a "b" }',
    '?p a ex:Person ; ex:name ?name .',
    '{ ?p ex:worksFor ?o } UNION { ?p ex:owns ?o . ?o ex:size ?z }',
    'GRAPH ?g { ?o ex:source ?doc }',
    'MINUS { ?p ex:status ?s }',
    'FILTER NOT EXISTS { ?p ex:blocks ?p }',
  );

  describe('the drawing', () => {
    it('draws each group with a hull and a handle, and VALUES as a node', () => {
      const d = draw(ALL);
      expect(d.hulls.map((h) => [h.kind, h.lane, h.label])).toEqual([
        ['union-branch', 0, ''],
        ['union-branch', 1, ''],
        ['graph', undefined, ''],
        ['minus', undefined, ''],
        ['not-exists', undefined, ''],
      ]);
      const handles = d.nodes.filter((n) => n.kind === 'group');
      expect(handles.map((n) => n.label)).toEqual([
        'UNION · 1 of 2',
        'UNION · 2 of 2',
        'GRAPH ?g',
        'MINUS',
        'NOT EXISTS',
      ]);
      // each handle sits in its own hull
      expect(handles.map((n) => n.parent)).toEqual(d.hulls.map((h) => h.id));
      const parent = (id: string) => d.nodes.find((n) => n.id === id)!.parent;
      // ?o is shared by the branches and the GRAPH, so it sits outside all of them
      expect(parent('v:o')).toBeUndefined();
      expect(parent('v:z')).toBe(d.hulls[1].id);
      expect(parent('v:doc')).toBe(d.hulls[2].id);
      expect(parent('v:g')).toBeUndefined();
      expect(parent('v:s')).toBe(d.hulls[3].id);
      const values = d.nodes.find((n) => n.kind === 'values')!;
      expect([values.id, values.label, values.subtitle]).toEqual([
        'vs:p:0',
        'VALUES ?p',
        ['ex:a, "b"'],
      ]);
      // dotted links: the values, the GRAPH to its variable, and the groups that hold no node
      const dotted = d.edges.filter((e) => e.style === 'dotted').map((e) => [e.source, e.target]);
      expect(dotted).toEqual([
        ['vs:p:0', 'v:p'],
        ['g:union-branch:0', 'v:p'],
        ['g:union-branch:0', 'v:o'],
        ['g:graph:0', 'v:g'],
        ['g:not-exists:0', 'v:p'],
      ]);
      expect(d.parts).toBe(1);
      const status = d.edges.find((e) => e.label === 'ex:status')!;
      expect(describeEl({ edge: status }, d)).toBe('edge ex:status from ?p to ?s, in MINUS');
      expect(describeEl({ node: handles[2] }, d)).toBe('group GRAPH ?g');
      expect(describeEl({ node: values }, d)).toBe('values ?p: ex:a, "b"');
    });

    it('nests hulls, and calls a union of one branch a group', () => {
      const d = draw(q('GRAPH ex:g { { ?a ex:p ?b } OPTIONAL { ?a ex:q ?c } }'));
      expect(d.hulls.map((h) => [h.kind, h.parent])).toEqual([
        ['graph', undefined],
        ['union-branch', d.hulls[0].id],
        ['optional', d.hulls[0].id],
      ]);
      expect(d.nodes.filter((n) => n.kind === 'group').map((n) => n.label)).toEqual([
        'GRAPH ex:g',
        'GROUP',
      ]);
    });

    it('counts parts across groups', () => {
      // the variable of a GRAPH joins what is in it, and branches are alternatives
      expect(draw(q('GRAPH ?g { ?a ex:p ?b }', 'GRAPH ?g { ?c ex:p ?d }')).parts).toBe(1);
      expect(draw(q('GRAPH ex:g { ?a ex:p ?b }', 'GRAPH ex:g { ?c ex:p ?d }')).parts).toBe(2);
      expect(draw(q('{ ?a ex:p ?b } UNION { ?c ex:p ?d }')).parts).toBe(1);
      expect(draw(q('?a ex:p ?b .', 'MINUS { ?c ex:p ?d }')).parts).toBe(1);
      expect(draw(q('VALUES ?a { 1 }', '?x ex:p ?b .')).parts).toBe(1);
    });

    it('leaves the variables of a MINUS and a NOT EXISTS out of the projection', () => {
      expect(patternVars(ok(ALL))).toEqual(['p', 'name', 'o', 'z', 'g', 'doc']);
    });
  });

  describe('moving an edge between groups', () => {
    const T = q('?p ex:name ?n .', '?p ex:knows ?f .');

    it('into a MINUS, a NOT EXISTS and a GRAPH, and out again', () => {
      const id = edge(T, 'ex:knows');
      const minus = run(T, { kind: 'move', edge: id, to: 'minus' });
      expect(minus).toBe(q('?p ex:name ?n .', 'MINUS { ?p ex:knows ?f . }'));
      expect(run(minus, { kind: 'move', edge: edge(minus, 'ex:knows'), to: 'out' })).toBe(T);
      const not = run(T, { kind: 'move', edge: id, to: 'not-exists' });
      expect(not).toBe(q('?p ex:name ?n .', 'FILTER NOT EXISTS { ?p ex:knows ?f . }'));
      expect(run(not, { kind: 'move', edge: edge(not, 'ex:knows'), to: 'out' })).toBe(T);
      const graph = run(T, { kind: 'move', edge: id, to: 'graph', graph: '?g' });
      expect(graph).toBe(q('?p ex:name ?n .', 'GRAPH ?g { ?p ex:knows ?f . }'));
      expect(run(graph, { kind: 'move', edge: edge(graph, 'ex:knows'), to: 'out' })).toBe(T);
    });

    it('into the GRAPH of that name that the group has already', () => {
      const graph = run(T, { kind: 'move', edge: edge(T, 'ex:knows'), to: 'graph', graph: 'ex:g' });
      expect(
        run(graph, { kind: 'move', edge: edge(graph, 'ex:name'), to: 'graph', graph: 'ex:g' }),
      ).toBe(q('GRAPH ex:g { ?p ex:knows ?f .', '  ?p ex:name ?n .', ' }'));
    });

    it('refuses a move that would mean nothing or that the canvas does not draw', () => {
      const lone = q('?p ex:name ?n .', '?x ex:knows ?y .');
      const id = edge(lone, 'ex:knows');
      expect(refuse(lone, { kind: 'move', edge: id, to: 'minus' })).toThrow(/needs a variable/);
      expect(refuse(lone, { kind: 'move', edge: id, to: 'not-exists' })).toThrow(
        /needs a variable/,
      );
      expect(refuse(lone, { kind: 'move', edge: id, to: 'out' })).toThrow(/already/);
      expect(refuse(lone, { kind: 'move', edge: id, to: 'graph', graph: '_:g' })).toThrow(
        EditError,
      );
      expect(refuse(lone, { kind: 'move', edge: id, to: 'graph', graph: '"g"' })).toThrow(
        /cannot name a graph/,
      );
      expect(refuse(lone, { kind: 'move', edge: id, to: 'graph', graph: 'no:g' })).toThrow(
        /"no:" is not declared/,
      );
      const s = edge(ALL, 'ex:status');
      expect(refuse(ALL, { kind: 'move', edge: s, to: 'graph', graph: '?h' })).toThrow(
        /out of the MINUS first/,
      );
      expect(refuse(ALL, { kind: 'optional', edge: s })).toThrow(/out of the MINUS first/);
      const inGraph = edge(ALL, 'ex:source');
      expect(refuse(ALL, { kind: 'move', edge: inGraph, to: 'graph', graph: '?h' })).toThrow(
        /in a GRAPH already/,
      );
    });

    it('puts a MINUS after everything it takes away from', () => {
      const text = q('?p ex:knows ?f .', '?p ex:name ?n', 'BIND(1 AS ?k)');
      expect(run(text, { kind: 'move', edge: edge(text, 'ex:knows'), to: 'minus' })).toBe(
        q('?p ex:name ?n', 'BIND(1 AS ?k)', 'MINUS { ?p ex:knows ?f . }'),
      );
    });

    describe('keeps what depends on the edge after it', () => {
      const M = q('?s ex:p ?x .', 'MINUS { ?s ex:q ?o }');
      const id = () => edge(M, 'ex:p');

      it('into a GRAPH', () => {
        const out = run(M, { kind: 'move', edge: id(), to: 'graph', graph: '?g' });
        expect(out).toBe(q('GRAPH ?g { ?s ex:p ?x . }', 'MINUS { ?s ex:q ?o }'));
        const bind = q('?s ex:p ?x .', 'BIND(STR(?x) AS ?t)', '?s ex:r ?y .');
        expect(
          run(bind, { kind: 'move', edge: edge(bind, 'ex:p'), to: 'graph', graph: '?g' }),
        ).toBe(bind.replace('?s ex:p ?x .', 'GRAPH ?g { ?s ex:p ?x . }'));
      });

      it('not into a GRAPH of that name on the other side of a MINUS', () => {
        const after = q('?s ex:p ?x .', 'MINUS { ?s ex:q ?o }', 'GRAPH ?g { ?s ex:r ?y }');
        expect(
          run(after, { kind: 'move', edge: edge(after, 'ex:p'), to: 'graph', graph: '?g' }),
        ).toBe(after.replace('?s ex:p ?x .', 'GRAPH ?g { ?s ex:p ?x . }'));
        const free = q('?s ex:p ?x .', 'MINUS { ?y ex:q ?o }', 'GRAPH ?g { ?s ex:r ?y }');
        const joined = run(free, {
          kind: 'move',
          edge: edge(free, 'ex:p'),
          to: 'graph',
          graph: '?g',
        });
        expect(joined.match(/GRAPH/g)).toHaveLength(1);
      });

      it('into an alternative', () => {
        expect(run(M, { kind: 'alternative', edge: id(), p: 'ex:r' })).toBe(
          q('{ ?s ex:p ?x . } UNION { ?s ex:r ?x . }', 'MINUS { ?s ex:q ?o }'),
        );
      });

      it('out of a group', () => {
        const graph = q('GRAPH ?g { ?s ex:p ?x }', 'MINUS { ?s ex:q ?o }');
        expect(run(graph, { kind: 'move', edge: edge(graph, 'ex:p'), to: 'out' })).toBe(M);
        const kept = q('GRAPH ?g { ?s ex:p ?x . ?s ex:r ?y }', 'MINUS { ?s ex:q ?o }');
        expect(run(kept, { kind: 'move', edge: edge(kept, 'ex:p'), to: 'out' })).toMatch(
          /\?s ex:r \?y \}\n {2}\?s ex:p \?x \.\n {2}MINUS/,
        );
        const union = q('{ ?s ex:p ?x } UNION { ?s ex:r ?x }', 'MINUS { ?s ex:q ?o }');
        expect(run(union, { kind: 'move', edge: edge(union, 'ex:p'), to: 'out' })).toMatch(
          /\?s ex:p \?x \.\n {2}MINUS/,
        );
      });

      it('or refuses to take the edge from it', () => {
        const inner = q('GRAPH ?g { ?s ex:p ?x MINUS { ?s ex:q ?o } }');
        expect(refuse(inner, { kind: 'move', edge: edge(inner, 'ex:p'), to: 'out' })).toThrow(
          /MINUS needs \?s from the edge/,
        );
        const two = q('?s ex:r ?y .', '?s ex:p ?x .', 'MINUS { ?x ex:q ?o }');
        expect(refuse(two, { kind: 'move', edge: edge(two, 'ex:p'), to: 'minus' })).toThrow(
          /needs \?x/,
        );
        const f = q('?s ex:r ?y .', '?s ex:p ?x .', 'FILTER(?x > 1)');
        expect(refuse(f, { kind: 'move', edge: edge(f, 'ex:p'), to: 'not-exists' })).toThrow(
          /A filter needs \?x from the edge/,
        );
      });

      it('or refuses to take it from the group around its own', () => {
        const label = q('GRAPH ?g { ?s ex:p ?x }', 'BIND(STR(?g) AS ?label)');
        expect(refuse(label, { kind: 'move', edge: edge(label, 'ex:p'), to: 'out' })).toThrow(
          /locked BIND needs \?g/,
        );
        const outer = q('GRAPH ex:g { ?s ex:p ?x . ?s ex:q ?y }', 'MINUS { ?x ex:r ?z }');
        for (const to of ['minus', 'not-exists'] as const)
          expect(refuse(outer, { kind: 'move', edge: edge(outer, 'ex:p'), to })).toThrow(
            /MINUS needs \?x/,
          );
        // the other edge of the GRAPH is free to go
        run(outer, { kind: 'move', edge: edge(outer, 'ex:q'), to: 'minus' });
      });

      it('into an OPTIONAL when only another OPTIONAL binds the variable too', () => {
        const text = q('OPTIONAL { ?s ex:q ?x }', '?s ex:p ?x .', 'BIND(STR(?x) AS ?label)');
        expect(run(text, { kind: 'optional', edge: edge(text, 'ex:p') })).toBe(
          text.replace('?s ex:p ?x .', 'OPTIONAL { ?s ex:p ?x . }'),
        );
      });

      it('out of an OPTIONAL whose filter reads it', () => {
        const text = q('OPTIONAL { ?s ex:p ?x . ?s ex:q ?y FILTER(?x > 1) }');
        expect(run(text, { kind: 'optional', edge: edge(text, 'ex:p') })).toBe(
          q('?s ex:p ?x .', 'OPTIONAL {  ?s ex:q ?y FILTER(?x > 1) }'),
        );
        expect(run(text, { kind: 'move', edge: edge(text, 'ex:p'), to: 'out' })).toBe(
          q('?s ex:p ?x .', 'OPTIONAL {  ?s ex:q ?y FILTER(?x > 1) }'),
        );
      });

      it('out of an OPTIONAL that no longer uses one of its variables', () => {
        const text = q('?s ex:r ?z .', 'OPTIONAL { ?s ex:p ?x . ?x ex:q ?y FILTER(?x > 1) }');
        const want = q('?s ex:r ?z .', '?s ex:p ?x .', 'OPTIONAL {  ?x ex:q ?y FILTER(?x > 1) }');
        const id = edge(text, 'ex:p');
        expect(run(text, { kind: 'move', edge: id, to: 'out' })).toBe(want);
        expect(run(text, { kind: 'optional', edge: id })).toBe(want);
      });

      it('into an OPTIONAL', () => {
        expect(run(M, { kind: 'optional', edge: id() })).toBe(
          q('OPTIONAL { ?s ex:p ?x . }', 'MINUS { ?s ex:q ?o }'),
        );
        const late = q('?s ex:p ?x .', 'MINUS { ?s ex:q ?o }', '?s ex:r ?y .');
        expect(refuse(late, { kind: 'optional', edge: edge(late, 'ex:p') })).toThrow(EditError);
      });
    });

    it('needs a variable that a subquery does not hide', () => {
      for (const inner of [
        'GRAPH ?g { SELECT ?a WHERE { ?s ex:q ?a } }',
        '{ SELECT ?a WHERE { ?s ex:q ?a } } UNION { ?b ex:q ?a }',
        '{ ?b ex:q ?a { SELECT ?a WHERE { ?s ex:q ?a } } }',
        'OPTIONAL { ?b ex:q ?a MINUS { ?s ex:q ?a } FILTER EXISTS { ?s ex:q ?a } }',
      ]) {
        const text = q('?s ex:p ?x .', inner);
        for (const to of ['minus', 'not-exists'] as const)
          expect(refuse(text, { kind: 'move', edge: edge(text, 'ex:p'), to }), inner).toThrow(
            /needs a variable/,
          );
      }
      const shared = q('?s ex:p ?x .', 'GRAPH ?g { SELECT ?s WHERE { ?s ex:q ?a } }');
      run(shared, { kind: 'move', edge: edge(shared, 'ex:p'), to: 'minus' });
    });

    it('toggles OPTIONAL inside a GRAPH', () => {
      const text = q('GRAPH ?g { ?p ex:name ?n . ?p ex:age ?a }');
      const out = run(text, { kind: 'optional', edge: edge(text, 'ex:age') });
      expect(out).toContain('OPTIONAL { ?p ex:age ?a . }');
      expect(draw(out).edges.find((e) => e.label === 'ex:age')).toMatchObject({
        optional: true,
        group: { label: 'GRAPH ?g' },
      });
      const back = run(out, { kind: 'optional', edge: edge(out, 'ex:age') });
      expect(back).not.toContain('OPTIONAL');
    });
  });

  describe('unions', () => {
    const T = q('?p ex:name ?n .', '?p ex:knows ?f .');

    it('makes an alternative of an edge, then adds branches', () => {
      const two = run(T, { kind: 'alternative', edge: edge(T, 'ex:knows'), p: 'ex:likes' });
      expect(two).toBe(q('?p ex:name ?n .', '{ ?p ex:knows ?f . } UNION { ?p ex:likes ?f . }'));
      const three = run(two, { kind: 'alternative', edge: edge(two, 'ex:likes'), p: '^ex:knows' });
      expect(three).toContain('{ ?p ex:likes ?f . } UNION { ?p ^ex:knows ?f . }');
      const four = run(two, {
        kind: 'branch',
        group: 'g:union-branch:0',
        triples: [
          { s: '?p', p: 'ex:met', o: '?f' },
          { s: '?f', p: 'a', o: 'ex:Person' },
        ],
      });
      expect(four).toContain('{ ?p ex:likes ?f . } UNION { ?p ex:met ?f . ?f a ex:Person . }');
    });

    it('refuses an alternative that would nest a union or drop the rest of a branch', () => {
      const e = edge(ALL, 'ex:size');
      expect(refuse(ALL, { kind: 'alternative', edge: e, p: 'ex:q' })).toThrow(/more than this/);
      const nested = q('{ GRAPH ?g { ?p ex:q ?o } } UNION { ?p ex:r ?o }');
      expect(
        refuse(nested, { kind: 'alternative', edge: edge(nested, 'ex:q'), p: 'ex:s' }),
      ).toThrow(/does not nest/);
    });

    it('removes a branch with its UNION, and the last branch with the union', () => {
      const text = q('?p ex:name ?n .', '{ ?p ex:a ?x } # one', 'UNION # two', '{ ?p ex:b ?x }');
      const one = run(text, { kind: 'delete', edge: edge(text, 'ex:a') });
      expect(one).toBe(q('?p ex:name ?n .', ' # one', ' # two', '{ ?p ex:b ?x }'));
      expect(draw(one).nodes.find((n) => n.kind === 'group')!.label).toBe('GROUP');
      expect(run(one, { kind: 'delete', edge: edge(one, 'ex:b') })).toBe(
        q('?p ex:name ?n .', ' # one', ' # two'),
      );
      const three = q('{ ?p ex:a ?x } UNION { ?p ex:b ?x } UNION { ?p ex:c ?x }');
      expect(run(three, { kind: 'delete', edge: edge(three, 'ex:b') })).toBe(
        q('{ ?p ex:a ?x } UNION { ?p ex:c ?x }'),
      );
      expect(run(three, { kind: 'delete-group', group: 'g:union-branch:2' })).toBe(
        q('{ ?p ex:a ?x } UNION { ?p ex:b ?x }'),
      );
    });

    it('takes an edge out of a branch into the group around the union', () => {
      const out = run(ALL, { kind: 'move', edge: edge(ALL, 'ex:worksFor'), to: 'out' });
      expect(out).toContain('{ ?p ex:owns ?o . ?o ex:size ?z }');
      expect(out).not.toContain('UNION');
      expect(out).toMatch(/\n {2}\?p ex:worksFor \?o \.\n/);
    });
  });

  describe('adding and deleting in groups', () => {
    it('adds an edge in the group of a handle', () => {
      const out = run(ALL, { kind: 'add', s: '?p', p: 'ex:q', o: '?new', group: 'g:minus:0' });
      expect(out).toMatch(/MINUS \{ \?p ex:status \?s \.\n\s+\?p ex:q \?new \.\n\s+\}/);
      const many = run(ALL, {
        kind: 'add-many',
        group: 'g:graph:0',
        triples: [
          { s: '?doc', p: 'ex:by', o: '?w' },
          { s: '?w', p: 'a', o: 'ex:Writer' },
        ],
      });
      expect(draw(many).edges.find((e) => e.label === 'ex:by')!.group!.label).toBe('GRAPH ?g');
      expect(refuse(ALL, { kind: 'add', s: '?p', p: 'ex:q', o: '?n', group: 'g:minus:4' })).toThrow(
        /Select the group again/,
      );
    });

    it('adds to the group that owns the subject', () => {
      const add = (s: string) => run(ALL, { kind: 'add', s, p: 'ex:new', o: '?new' });
      const where = (text: string) => draw(text).edges.find((e) => e.label === 'ex:new')!.group;
      expect(where(add('?p'))).toBeUndefined();
      expect(where(add('?o'))).toBeUndefined();
      expect(where(add('?z'))!.label).toBe('UNION · 2 of 2');
      expect(where(add('?doc'))!.label).toBe('GRAPH ?g');
      expect(where(add('?s'))!.label).toBe('MINUS');
    });

    it('adds a filter where its variable is bound, and none in a MINUS', () => {
      const out = run(ALL, { kind: 'filter-add', var: 'z', expr: '?z > 1' });
      expect(out).toMatch(/\?o ex:size \?z\n\s+FILTER\(\?z > 1\)\n\s+\}/);
      // both branches bind ?o, so the filter goes after the union
      const both = run(ALL, { kind: 'filter-add', var: 'o', expr: 'isIRI(?o)' });
      expect(both).toMatch(/GRAPH \?g \{ \?o ex:source \?doc \}\n\s+FILTER\(isIRI\(\?o\)\)/);
      expect(refuse(ALL, { kind: 'filter-add', var: 's', expr: '?s = 1' })).toThrow(
        /only in a MINUS/,
      );
    });

    it('removes a group with its last triple', () => {
      expect(run(ALL, { kind: 'delete', edge: edge(ALL, 'ex:status') })).toBe(
        ALL.replace('  MINUS { ?p ex:status ?s }\n', ''),
      );
      expect(run(ALL, { kind: 'delete', edge: edge(ALL, 'ex:blocks') })).toBe(
        ALL.replace('  FILTER NOT EXISTS { ?p ex:blocks ?p }\n', ''),
      );
      expect(run(ALL, { kind: 'delete-node', node: 'v:doc' })).toBe(
        ALL.replace('  GRAPH ?g { ?o ex:source ?doc }\n', ''),
      );
      // the only thing in the only branch in a GRAPH takes all three with it
      const deep = q('?a ex:p ?b .', 'GRAPH ?g { { ?a ex:q ?c } }');
      expect(run(deep, { kind: 'delete', edge: edge(deep, 'ex:q') })).toBe(q('?a ex:p ?b .'));
    });

    it('keeps two statements apart when the group between them goes', () => {
      const text = q('?a ex:p ?b', 'MINUS { ?a ex:q ?c }', '?a ex:r ?d');
      expect(run(text, { kind: 'delete-group', group: 'g:minus:0' })).toBe(
        q('?a ex:p ?b .', '?a ex:r ?d'),
      );
      // a filter and a locked block between them too
      const f = q('?a ex:p ?b', 'FILTER(?b > 1)', '?a ex:r ?d');
      expect(run(f, { kind: 'filter-delete', filter: filterKeys(ok(f))[0].key })).toBe(
        q('?a ex:p ?b .', '?a ex:r ?d'),
      );
      const l = q('?a ex:p ?b', 'BIND(1 AS ?k)', '?a ex:r ?d');
      expect(run(l, { kind: 'delete-locked', block: lockedBlocks(ok(l))[0].key })).toBe(
        q('?a ex:p ?b .', '?a ex:r ?d'),
      );
    });

    it('deletes a group with what it holds, but not a locked block', () => {
      expect(run(ALL, { kind: 'delete-group', group: 'g:graph:0' })).toBe(
        ALL.replace('  GRAPH ?g { ?o ex:source ?doc }\n', ''),
      );
      const text = q('?a ex:p ?b .', 'GRAPH ?g { ?a ex:q ?c BIND(1 AS ?k) }');
      expect(refuse(text, { kind: 'delete-group', group: 'g:graph:0' })).toThrow(/locked block/);
    });

    it('refuses to delete a group that holds a locked filter', () => {
      const text = q('?s ex:o ?z .', 'GRAPH ex:g { ?s ex:p ?x FILTER EXISTS { ?s ex:q ?y } }');
      const del: AnyEdit = { kind: 'delete-group', group: 'g:graph:0' };
      expect(refuse(text, del)).toThrow(/GRAPH ex:g holds a locked filter/);
      // at any depth
      const deep = q('GRAPH ex:g { ?s ex:p ?x { ?s ex:q ?y FILTER(?x > ?y) } }');
      expect(refuse(deep, del)).toThrow(/locked filter/);
      expect(refuse(deep, { kind: 'delete-group', group: 'g:union-branch:0' })).toThrow(
        /GROUP holds a locked filter/,
      );
      // an understood filter goes with its group
      const plain = q('?s ex:o ?z .', 'GRAPH ex:g { ?s ex:p ?x FILTER(?x > 1) }');
      expect(run(plain, del)).toBe(q('?s ex:o ?z .'));
    });

    it('uses the group around all uses of a shared variable', () => {
      const text = q('{ ?s ex:p ?x } UNION { ?t ex:p ?y }', 'GRAPH ?g { ?s ex:q ?z }');
      expect(run(text, { kind: 'filter-add', var: 's', expr: 'isIRI(?s)' })).toBe(
        text.replace(' }\n}', ' }\n  FILTER(isIRI(?s))\n}'),
      );
      expect(run(text, { kind: 'values-add', var: 's', terms: ['ex:a'], own: true })).toBe(
        text.replace('  { ?s', '  VALUES ?s { ex:a }\n  { ?s'),
      );
      const two = q('GRAPH ex:g { ?s ex:p ?x }', 'GRAPH ex:h { ?s ex:q ?z }');
      expect(draw(two).nodes.find((n) => n.id === 'v:s')!.parent).toBeUndefined();
      const mixed = q('OPTIONAL { ?s ex:p ?x }', 'GRAPH ex:h { ?s ex:q ?z }');
      expect(run(mixed, { kind: 'filter-add', var: 's', expr: 'isIRI(?s)' })).toBe(
        mixed.replace(' }\n}', ' }\n  FILTER(isIRI(?s))\n}'),
      );
      // one level down, the common group is not the root
      const inner = q('GRAPH ?g { { ?s ex:p ?x } { ?s ex:q ?z } }');
      const out = run(inner, { kind: 'filter-add', var: 's', expr: 'isIRI(?s)' });
      expect(ok(out).root!.items.length).toBe(1);
      const graph = ok(out).root!.items[0];
      expect(graph.type === 'group' && graph.items.map((i) => i.type)).toEqual([
        'group',
        'group',
        'filter',
      ]);
    });

    it('counts what a locked block binds as a use', () => {
      const text = q('BIND(1 AS ?x)', 'OPTIONAL { ?s ex:p ?x }');
      expect(run(text, { kind: 'filter-add', var: 'x', expr: '?x > 1' })).toBe(
        q('BIND(1 AS ?x)', 'OPTIONAL { ?s ex:p ?x }', 'FILTER(?x > 1)'),
      );
      expect(draw(text).nodes.find((n) => n.id === 'v:x')!.parent).toBeUndefined();
    });

    it('renames a GRAPH, and its variable everywhere', () => {
      expect(run(ALL, { kind: 'graph-name', group: 'g:graph:0', graph: 'ex:g1' })).toBe(
        ALL.replace('GRAPH ?g', 'GRAPH ex:g1'),
      );
      expect(run(ALL, { kind: 'rename', from: 'g', to: 'where', locked: false })).toBe(
        ALL.replace('GRAPH ?g', 'GRAPH ?where'),
      );
      expect(run(ALL, { kind: 'rename', from: 'p', to: 'who', locked: false })).toBe(
        ALL.replaceAll('?p ', '?who '),
      );
      const own = q('?g ex:date ?d .', 'GRAPH ?g { ?a ex:q ?c }');
      expect(refuse(own, { kind: 'delete-node', node: 'v:g' })).toThrow(/names a GRAPH/);
    });
  });

  describe('a key over typing', () => {
    const stays = (a: string, b: string, key: string) =>
      keyStays({ p: ok(a), text: a }, { p: ok(b), text: b }, key);
    const A = '{ ?s ex:p ?x }';
    const B = '{ ?t ex:p ?y }';

    it('does not follow two branches that change places', () => {
      const [ab, ba] = [q(`${A} UNION ${B}`), q(`${B} UNION ${A}`)];
      expect(stays(ab, ba, 'g:union-branch:0')).toBe(false);
      expect(stays(ab, ba, 'g:union-branch:1')).toBe(false);
      // nor what is alike inside them
      const g = 'GRAPH ?g { ?a ex:q ?b }';
      const [c, d] = [`{ ?s ex:p ?x ${g} }`, `{ ?t ex:p ?y ${g} }`];
      expect(stays(q(`${c} UNION ${d}`), q(`${d} UNION ${c}`), 'g:graph:0')).toBe(false);
      const v = (n: number) => `{ VALUES ?x { ${n} } }`;
      expect(stays(q(`${v(1)} UNION ${v(2)}`), q(`${v(2)} UNION ${v(1)}`), 'vs:x:0')).toBe(false);
    });

    it('holds while one group is typed in, or the text around them', () => {
      const ab = q(`${A} UNION ${B}`);
      const typed = q(`{ ?s ex:p ?x . ?s ex:q ?z } UNION ${B}`);
      expect(stays(ab, typed, 'g:union-branch:0')).toBe(true);
      expect(stays(ab, typed, 'g:union-branch:1')).toBe(true);
      expect(stays(ab, q('?s ex:r ?w .', `${A} UNION ${B}`), 'g:union-branch:1')).toBe(true);
      expect(stays(ab, q(`${A} UNION ${B} UNION ${A}`), 'g:union-branch:0')).toBe(false);
    });
  });

  describe('VALUES', () => {
    const at = (text: string, e: { add: string[] } | { remove: number }) =>
      run(text, { kind: 'values-edit', values: 'vs:p:0', ...e } as AnyEdit);

    it('adds and removes terms, in either form', () => {
      const one = q('VALUES ?p { ex:a "b"@en }', '?p ex:q ?o .');
      expect(at(one, { add: ['42', 'ex:c'] })).toContain('{ ex:a "b"@en 42 ex:c }');
      expect(at(one, { remove: 0 })).toContain('{ "b"@en }');
      expect(at(one, { remove: 1 })).toContain('{ ex:a }');
      const rows = q('VALUES (?p) { (ex:a) # first', '  (ex:b) }', '?p ex:q ?o .');
      expect(at(rows, { add: ['ex:c'] })).toContain('(ex:b) (ex:c) }');
      expect(at(rows, { remove: 1 })).toContain('{ (ex:a) # first\n     }');
      const none = q('VALUES ?p { }', '?p ex:q ?o .');
      expect(at(none, { add: ['ex:c'] })).toContain('VALUES ?p { ex:c }');
    });

    it('refuses what is not a value, the last removal and a block over the cap', () => {
      const one = q('VALUES ?p { ex:a }', '?p ex:q ?o .');
      const values = (e: { add: string[] } | { remove: number }) =>
        refuse(one, { kind: 'values-edit', values: 'vs:p:0', ...e } as AnyEdit);
      expect(values({ add: ['?x'] })).toThrow(/cannot be a value/);
      expect(values({ add: ['_:b'] })).toThrow(/cannot be a value/);
      expect(values({ add: ['ex:a } ?s ?p ?o {'] })).toThrow(/cannot be a value/);
      expect(values({ remove: 0 })).toThrow(/Delete the block instead/);
      expect(values({ add: Array(MAX_VALUES).fill('1') })).toThrow(/at most/);
    });

    it('starts a block in the group that owns the variable', () => {
      const out = run(ALL, { kind: 'values-add', var: 'doc', terms: ['ex:d'], own: true });
      expect(draw(out).nodes.find((n) => n.id === 'vs:doc:0')!.parent).toBe(
        draw(out).nodes.find((n) => n.id === 'g:graph:0')!.parent,
      );
      expect(refuse(ALL, { kind: 'values-add', var: 's', terms: ['1'], own: true })).toThrow(
        /MINUS/,
      );
      const plain = q('?p ex:q ?o .');
      expect(run(plain, { kind: 'values-add', var: 'o', terms: ['"x"'], own: true })).toBe(
        q('VALUES ?o { "x" }', '?p ex:q ?o .'),
      );
    });

    it('deletes the block, alone or with its variable', () => {
      expect(run(ALL, { kind: 'values-delete', values: 'vs:p:0' })).toBe(
        ALL.replace('  VALUES ?p { ex:a "b" }\n', ''),
      );
      const text = q('VALUES ?o { 1 }', '?p ex:q ?o .', '?p ex:r ?x .');
      expect(run(text, { kind: 'delete-node', node: 'v:o' })).toBe(q('?p ex:r ?x .'));
    });
  });

  describe('seeded sequences of every kind', () => {
    const start = `${P}SELECT * WHERE {
  VALUES ?p { ex:a ex:b }
  ?p a ex:Person ; ex:name ?name
  { ?p ex:worksFor ?o BIND(2 AS ?k) # in a branch
  } UNION # or
  { ?p ex:owns ?o . ?o ex:size ?z }
  ?p ex:age ?age
  BIND(1 AS ?y) # year
  GRAPH ?g { ?o ex:source ?doc OPTIONAL { ?doc ex:date ?d } }
  MINUS { ?p ex:status ?s } .
  FILTER NOT EXISTS { ?p ex:blocks ?q }
}
`;
    const comments = ['# in a branch', '# or', '# year'];
    const rng = (seed: number) => () => {
      seed = (seed + 0x6d2b79f5) | 0;
      let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
    const seen = new Set<string>();
    const seeds = Array.from({ length: 40 }, (_, i) => i + 1);
    it.each(seeds)('seed %i agrees with the parse (R3) and keeps locked text', (seed) => {
      const r = rng(seed);
      const pick = <T>(xs: T[]) => xs[Math.floor(r() * xs.length)];
      let text = start;
      let applied = 0;
      for (let step = 0; step < 25; step++) {
        const p = ok(text);
        const d = drawing(p);
        const edges = d.edges.filter((x) => x.triple).map((x) => x.id);
        const groups = d.nodes.filter((n) => n.kind === 'group').map((n) => n.id);
        const values = d.nodes.filter((n) => n.kind === 'values').map((n) => n.id);
        const vars = [...new Set([...patternVars(p), 's', 'q'])];
        const pr = pick(['ex:p', 'ex:q', 'ex:r']);
        const t = { s: `?${pick(vars)}`, p: pr, o: pick([`?v${step}`, `?${pick(vars)}`, '7']) };
        const kinds: (() => AnyEdit)[] = [
          () => ({ kind: 'add', ...t }),
          () => ({ kind: 'add', ...t, group: pick(groups) }),
          () => ({ kind: 'branch', group: pick(groups), triples: [t] }),
          () => ({ kind: 'delete', edge: pick(edges) }),
          () => ({ kind: 'optional', edge: pick(edges) }),
          () => ({ kind: 'move', edge: pick(edges), to: pick(['minus', 'not-exists', 'out']) }),
          () => ({ kind: 'move', edge: pick(edges), to: 'graph', graph: pick(['?g', 'ex:g']) }),
          () => ({ kind: 'alternative', edge: pick(edges), p: pr }),
          () => ({ kind: 'predicate', edge: pick(edges), p: pr }),
          () => ({ kind: 'graph-name', group: pick(groups), graph: `?g${step}` }),
          () => ({ kind: 'delete-group', group: pick(groups) }),
          () => ({ kind: 'values-add', var: pick(vars), terms: ['1', '"x"'], own: true }),
          () => ({ kind: 'values-edit', values: pick(values), add: [`${step}`] }),
          () => ({ kind: 'values-edit', values: pick(values), remove: 0 }),
          () => ({ kind: 'values-delete', values: pick(values) }),
          () => ({ kind: 'filter-add', var: pick(vars), expr: `BOUND(?${pick(vars)})` }),
          () => ({ kind: 'filter-delete', filter: pick(filterKeys(p))?.key ?? '' }),
          () => ({ kind: 'rename', from: pick(vars), to: `r${step}`, locked: false }),
          () => ({ kind: 'delete-node', node: `v:${pick(vars)}` }),
        ];
        const e = pick(kinds)();
        if (Object.values(e).includes(undefined)) continue;
        let changes;
        try {
          changes = editAny(text, p, e, parse);
        } catch (err) {
          if (err instanceof EditError) continue;
          throw err;
        }
        const next = applyChanges(text, changes);
        const said = `seed ${seed} ${JSON.stringify(e)}\n${text}\n---\n${next}`;
        // the lenient parse always holds; the pane refuses what only the server refuses,
        // such as a variable that a BIND after it binds
        expect(parse(next).ok, said).toBe(true);
        const strict = parse(next, true);
        if (!strict.ok) continue;
        expect(agreesWith(p, e, strict as PatternOk), said).toBe(true);
        expect(lockedOf(strict).map((b) => b.text)).toEqual(lockedOf(p).map((b) => b.text));
        for (const c of comments) expect(next, said).toContain(c);
        seen.add(e.kind);
        applied++;
        text = next;
      }
      expect(applied, `seed ${seed}`).toBeGreaterThan(5);
    });
    it('the seeds applied every kind of edit', () => {
      expect(seen.size).toBe(16);
    });
  });
});
