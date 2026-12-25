// The link between a plan's operators and the query's text, on the parser's recorded
// answers, so these tests run without the browser module.

import { describe, expect, it } from 'vitest';
import type { PlanNode } from './api';
import fixtures from './pattern-fixtures.json';
import type { PatternOk, Range } from './pattern';
import type { PlanPattern } from './plan-pattern';
import {
  editorText,
  fromEditor,
  linkPlan,
  merged,
  operatorAt,
  rangesUnder,
  sameText,
  spansUnder,
  toEditor,
  unmatchedOf,
} from './plan-pattern-link';
import { clipped, planMarkField, setPlanMarks } from './plan-pattern-marks';
import { EditorState } from '@codemirror/state';

const EX = 'http://example.org/';

function node(
  operator: string,
  extra: Partial<PlanNode> = {},
  children: PlanNode[] = [],
): PlanNode {
  return {
    operator,
    description: '',
    columns: [],
    sortedOn: [],
    estimatedRows: 10,
    estimatedCost: 10,
    actualRows: 10,
    timeMs: 1,
    cached: false,
    children,
    ...extra,
  };
}
const pat = (s: string, p: string, o: string, occurrence = 0): PlanPattern => ({
  s,
  p: p.startsWith('<') ? p : `<${EX}${p}>`,
  o,
  occurrence,
});
const scan = (...patterns: PlanPattern[]) => node('IndexScan', { patterns });
const fixture = (name: keyof typeof fixtures) => {
  const f = fixtures[name] as unknown as { text: string; answer: PatternOk };
  return { text: f.text, answer: f.answer };
};
const cut = (text: string, ranges: Range[]) => ranges.map((r) => text.slice(r.from, r.to));

describe('linking a plan with the text', () => {
  it('marks a scan’s pattern, and every pattern below a join', () => {
    const { text, answer } = fixture('two');
    const plan = node('Project', {}, [
      node('HashJoin', { joinVars: ['s'] }, [
        scan(pat('?s', 'p', '?a')),
        scan(pat('?s', 'q', '?b')),
      ]),
    ]);
    const link = linkPlan(answer, plan, true);
    expect(cut(text, rangesUnder(link, '0.0.0'))).toEqual(['?s ex:p ?a']);
    expect(cut(text, rangesUnder(link, '0.0.1'))).toEqual(['?s ex:q ?b']);
    expect(cut(text, rangesUnder(link, '0.0'))).toEqual(['?s ex:p ?a', '?s ex:q ?b']);
    expect(rangesUnder(link, '0')).toEqual(rangesUnder(link, '0.0'));
    expect(rangesUnder(link, '7')).toEqual([]);
  });

  it('goes back from every place of a pattern to its operator', () => {
    const { text, answer } = fixture('two');
    const link = linkPlan(
      answer,
      node('HashJoin', {}, [scan(pat('?s', 'p', '?a')), scan(pat('?s', 'q', '?b'))]),
      true,
    );
    const at = text.indexOf('?s ex:q');
    expect(operatorAt(link, at)).toBe('0.1');
    expect(operatorAt(link, at + '?s ex:q ?b'.length)).toBe('0.1');
    expect(operatorAt(link, text.indexOf('?s ex:p') + 4)).toBe('0.0');
    expect(operatorAt(link, 0)).toBeNull();
    expect(operatorAt(link, text.length)).toBeNull();
  });

  it('marks a later triple of a list with the terms it shares, and finds it by its own', () => {
    const { text, answer } = fixture('lists');
    const link = linkPlan(
      answer,
      node('Join', {}, [
        scan(pat('?s', 'p', '?a')),
        scan(pat('?s', 'p', '?b')),
        scan(pat('?s', 'q', '?d')),
      ]),
      true,
    );
    expect(cut(text, rangesUnder(link, '0.0'))).toEqual(['?s ex:p ?a']);
    expect(cut(text, rangesUnder(link, '0.1'))).toEqual(['?s', 'ex:p', '?b']);
    expect(cut(text, rangesUnder(link, '0.2'))).toEqual(['?s', 'ex:q ?d']);
    // the shared subject belongs to the first triple
    expect(operatorAt(link, text.indexOf('?s ex:p'))).toBe('0.0');
    expect(operatorAt(link, text.indexOf('?b'))).toBe('0.1');
    expect(operatorAt(link, text.indexOf('?d'))).toBe('0.2');
    // ex:r ?e has no operator in this plan
    expect(operatorAt(link, text.indexOf('?e') + 1)).toBeNull();
  });

  it('tells equal patterns apart by their occurrence', () => {
    const { text, answer } = fixture('dups');
    const p = '<http://p>';
    const link = linkPlan(
      answer,
      node('Join', {}, [
        scan(pat('?s', p, '?o', 0)),
        scan(pat('?s', p, '?o', 1)),
        scan(pat('?s', p, '?o', 2)),
      ]),
      true,
    );
    const starts = ['0.0', '0.1', '0.2'].map((id) => rangesUnder(link, id)[0].from);
    expect(new Set(starts).size).toBe(3);
    expect(starts[2]).toBeGreaterThan(text.indexOf('OPTIONAL'));
  });

  it('marks filters and the blocks the plan maps to one operator', () => {
    const { text, answer } = fixture('bind');
    const link = linkPlan(
      answer,
      node('Filter', { filterVars: ['name'] }, [
        node('Join', {}, [
          node('Bind', {}, [scan(pat('?person', 'born', '?b'))]),
          scan(pat('?person', 'name', '?name')),
        ]),
      ]),
      true,
    );
    expect(cut(text, link.spans.find((s) => s.kind === 'filter')!.ranges)[0]).toMatch(/^FILTER/);
    // the comment after the block is not part of the mark
    expect(cut(text, link.spans.find((s) => s.kind === 'block')!.ranges)).toEqual([
      'BIND(YEAR(NOW()) AS ?y)',
    ]);
    expect(operatorAt(link, text.indexOf('YEAR'))).toBe('0.0.0');
    expect(operatorAt(link, text.indexOf('STRSTARTS'))).toBe('0');
    expect(spansUnder(link, '0')).toHaveLength(4);
  });

  it('counts the patterns it cannot place, and names none of the text for them', () => {
    const { answer } = fixture('two');
    const link = linkPlan(
      answer,
      node('Join', {}, [scan(pat('?s', 'p', '?a')), scan(pat('?x', 'hidden', '?y'))]),
      true,
    );
    expect(unmatchedOf(link, '0.1')).toBe(1);
    expect(rangesUnder(link, '0.1')).toEqual([]);
    expect(unmatchedOf(link, '0.0')).toBe(0);
  });

  it('links a plan without the reference members to nothing', () => {
    const { answer } = fixture('two');
    const link = linkPlan(answer, node('Join', {}, [node('IndexScan')]), true);
    expect(link.spans).toEqual([]);
    expect(link.ops).toHaveLength(2);
  });

  it('refuses a plan format it does not know', () => {
    const { answer } = fixture('two');
    expect(() => linkPlan(answer, node('Join', { planFormat: 9 }), true)).toThrow(/format 9/);
  });
});

describe('line ends', () => {
  it('moves offsets to the editor and back past CRLF, a lone CR and an emoji', () => {
    const text = '# 😀 one\r\n# two\r# three\r\n?s ?p ?o\r\n';
    const doc = EditorState.create({ doc: text }).doc.toString();
    expect(editorText(text)).toBe(doc);
    expect(sameText(text, doc)).toBe(true);
    expect(sameText(text, doc + ' ')).toBe(false);
    expect(toEditor(text, text.indexOf('?s'))).toBe(doc.indexOf('?s'));
    expect(toEditor(text, text.length)).toBe(doc.length);
    for (let i = 0; i <= doc.length; i++) expect(toEditor(text, fromEditor(text, i))).toBe(i);
    expect(fromEditor(text, doc.indexOf('?o'))).toBe(text.indexOf('?o'));
    expect(fromEditor(doc, 7)).toBe(7);
  });

  it('marks the right terms of a query recorded with CRLF', () => {
    const { text, answer } = fixture('crlf');
    const link = linkPlan(answer, scan(pat('?o', '<http://x/q>', '?r')), true);
    const [r] = rangesUnder(link, '0');
    const doc = EditorState.create({ doc: text }).doc;
    expect(doc.sliceString(toEditor(text, r.from), toEditor(text, r.to))).toBe(
      '?o <http://x/q> ?r',
    );
    expect(operatorAt(link, fromEditor(text, doc.toString().indexOf('?o <http')))).toBe('0');
  });
});

describe('ranges and marks', () => {
  it('joins ranges that touch or overlap and drops empty ones', () => {
    const given = [
      { from: 5, to: 9 },
      { from: 0, to: 3 },
      { from: 3, to: 6 },
      { from: 12, to: 12 },
      { from: 20, to: 22 },
    ];
    expect(merged(given)).toEqual([
      { from: 0, to: 9 },
      { from: 20, to: 22 },
    ]);
    expect(given[1]).toEqual({ from: 0, to: 3 });
  });

  it('clips marks to the document', () => {
    expect(
      clipped(
        [
          { from: 2, to: 99 },
          { from: 50, to: 60 },
        ],
        10,
      ),
    ).toEqual([{ from: 2, to: 10 }]);
  });

  it('drops the marks on an edit and keeps them on a caret move', () => {
    let state = EditorState.create({ doc: '?s ?p ?o', extensions: [planMarkField] });
    state = state.update({ effects: setPlanMarks.of([{ from: 0, to: 2 }]) }).state;
    expect(state.field(planMarkField).size).toBe(1);
    state = state.update({ selection: { anchor: 4 } }).state;
    expect(state.field(planMarkField).size).toBe(1);
    state = state.update({ changes: { from: 0, insert: ' ' } }).state;
    expect(state.field(planMarkField).size).toBe(0);
  });
});
