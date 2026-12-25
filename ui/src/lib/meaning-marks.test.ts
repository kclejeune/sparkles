import { describe, expect, it } from 'vitest';
import type { HistoryChange, HistoryChanges, HistoryOptions } from './api';
import { markOf, marksComplete, marksSummary, markText, readMeaningMarks } from './meaning-marks';

const RDFS = 'http://www.w3.org/2000/01/rdf-schema#';
const RDF = 'http://www.w3.org/1999/02/22-rdf-syntax-ns#';
const OWL = 'http://www.w3.org/2002/07/owl#';
const SH = 'http://www.w3.org/ns/shacl#';

type Row = [commit: number, predicate: string, object?: string, graph?: string];

/** A change log over `rows` that filters, orders and cuts as the server does. */
function log(
  rows: Row[],
  opts: {
    from?: number;
    head?: number;
    limit?: number;
    unrecorded?: HistoryChanges['unrecorded'];
  } = {},
) {
  const asked: HistoryOptions[] = [];
  const read = async (_: string, o: HistoryOptions = {}): Promise<HistoryChanges> => {
    asked.push(o);
    const list = (v?: string | readonly string[]) => (v === undefined ? null : [v].flat());
    const [predicates, objects] = [list(o.predicate), list(o.object)];
    const head = opts.head ?? 9;
    const to = o.to ? Number(o.to.replace('commit:', '')) : head;
    const found = rows
      .filter(
        ([seq, p, obj]) =>
          seq <= to &&
          (!predicates || predicates.includes(p)) &&
          (!objects || (obj !== undefined && objects.includes(obj))),
      )
      .sort((a, b) => b[0] - a[0]);
    const limit = opts.limit ?? 1000;
    return {
      dataset: 'ds',
      datasetId: 'id',
      head,
      from: opts.from ?? 1,
      to,
      truncated: found.length > limit,
      changes: found.slice(0, limit).map(
        ([commit, predicate, object, graph]) =>
          ({
            op: 'add',
            commit,
            predicate,
            object: object ?? '',
            graph: graph ?? null,
          }) as HistoryChange,
      ),
      unrecorded: opts.unrecorded ?? [],
    };
  };
  return { read, asked };
}

const marksOf = (l: ReturnType<typeof log>) => readMeaningMarks('ds', undefined, l.read);

describe('readMeaningMarks', () => {
  it('tells ontology, rule and shape commits from data commits', async () => {
    const marks = await marksOf(
      log([
        [2, `${RDFS}subClassOf`],
        [3, `${RDF}type`, `${OWL}Class`],
        [4, `${SH}minCount`],
        [5, `${SH}rule`],
        [6, 'http://ex.org/name'],
        [7, `${RDF}type`, 'http://ex.org/Person'],
        [8, `${SH}path`],
        [8, `${RDFS}range`],
      ]),
    );
    expect(markOf(marks, 2)).toEqual({ aspects: ['ontology'], unknown: false });
    expect(markOf(marks, 3).aspects).toEqual(['ontology']);
    expect(markOf(marks, 4).aspects).toEqual(['shapes']);
    expect(markOf(marks, 5).aspects).toEqual(['rules']);
    for (const seq of [6, 7]) expect(markOf(marks, seq)).toEqual({ aspects: [], unknown: false });
    expect(markOf(marks, 8).aspects).toEqual(['ontology', 'shapes']);
    // a run of commits has everything its commits have
    expect(markOf(marks, 4, 6).aspects).toEqual(['rules', 'shapes']);
    expect(marksSummary(marks)).toBe('5 commits changed meaning, some not classified');
  });

  it('does not count materialized inferences as a change of the ontology', async () => {
    const marks = await marksOf(
      log([[3, `${RDFS}subClassOf`, undefined, '<urn:x-sparkles:inferred>']]),
    );
    expect(markOf(marks, 3)).toEqual({ aspects: [], unknown: false });
    expect(markText(markOf(marks, 3), 'reason')).toBe('Inferences only');
  });

  it('leaves commits the log does not hold unknown instead of calling them data', async () => {
    const marks = await marksOf(
      log([[8, `${RDFS}subClassOf`]], { unrecorded: [{ from: 1, to: 3, reason: 'before-log' }] }),
    );
    expect(markOf(marks, 2)).toEqual({ aspects: [], unknown: true });
    expect(markText(markOf(marks, 2), 'update')).toBe('Not classified');
    expect(markText(markOf(marks, 4), 'update')).toBe('Data only');
    // a commit made after the marks were read
    expect(markOf(marks, 10).unknown).toBe(true);
  });

  it('does not vouch for commits before the log', async () => {
    const marks = await marksOf(log([]));
    expect(marks).toMatchObject({ from: 1, to: 9 });
    expect(markText(markOf(marks, 0), 'create')).toBe('Not classified');
    expect(markOf(marks, 0, 3).unknown).toBe(true);
    expect(markText(markOf(marks, 1), 'update')).toBe('Data only');
    expect(marksComplete(marks)).toBe(false);
    expect(marksSummary(marks)).toBe('No classified commit changed meaning');
    // a log that covers every commit may say so
    expect(marksSummary(await marksOf(log([], { from: 0 })))).toBe(
      'No listed commit changed meaning',
    );
  });

  it('knows the list constraints and node expressions of SHACL 1.2', async () => {
    const predicates = [
      ...[
        ...['memberShape', 'minListLength', 'maxListLength', 'uniqueMembers', 'expression'],
        ...['nodeByExpression', 'values', 'defaultValue', 'targetWhere', 'validator', 'message'],
      ].map((n) => SH + n),
      'http://www.w3.org/ns/shacl-node-expr#instancesOf',
    ];
    const l = log(
      predicates.map((p, i): Row => [i + 1, p]),
      { head: predicates.length },
    );
    const marks = await marksOf(l);
    for (const [i, p] of predicates.entries())
      expect(markOf(marks, i + 1).aspects, p).toEqual(['shapes']);
    // a request with every term would be longer than proxies accept
    for (const o of l.asked)
      expect(
        new URLSearchParams([o.predicate!].flat().map((p) => ['predicate', p])).toString().length,
      ).toBeLessThan(7000);
  });

  it('does not guess what a list cell on its own belongs to', async () => {
    const marks = await marksOf(
      log([
        [4, `${RDF}first`],
        [5, `${RDF}first`],
        [5, `${SH}in`],
      ]),
    );
    expect(markOf(marks, 4).unknown).toBe(true);
    expect(markOf(marks, 5)).toEqual({ aspects: ['shapes'], unknown: false });
  });

  it('pages before the commit a page was cut in', async () => {
    const l = log(
      [
        [9, `${RDFS}subClassOf`],
        [9, `${RDFS}subClassOf`],
        [9, `${RDFS}subClassOf`],
        [6, `${RDFS}subClassOf`],
        [2, `${RDFS}subClassOf`],
      ],
      { limit: 2 },
    );
    const marks = await marksOf(l);
    expect([...marks.changed.keys()].sort()).toEqual([2, 6, 9]);
    expect(marks.unknown).toEqual([]);
    expect(l.asked.some((o) => o.to === 'commit:8')).toBe(true);
  });

  it('leaves what is past the last page unknown', async () => {
    const rows = Array.from({ length: 9 }, (_, i): Row => [i + 1, `${RDFS}subClassOf`]);
    const marks = await marksOf(log(rows, { limit: 1 }));
    expect([...marks.changed.keys()].sort()).toEqual([5, 6, 7, 8, 9]);
    expect(marks.unknown).toEqual([{ from: 1, to: 4 }]);
  });

  it('fails as a whole when one question fails', async () => {
    await expect(
      readMeaningMarks('ds', undefined, async (_, o) => {
        if (o?.object) throw new Error('refused');
        return log([]).read('ds', o);
      }),
    ).rejects.toThrow('refused');
  });
});
