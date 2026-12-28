import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiError, type EntailmentDiff, type ShaclResult } from './api';
import type { AxiomItem, OntologyDiff } from './ontology';
import {
  hierarchyDelta,
  hierarchyText,
  scrubFailure,
  scrubReads,
  shapesDelta,
  shapesText,
  type HierarchyDelta,
  type ScrubReads,
  type ShapesDelta,
} from './time-scrub';
import { TimeScrub } from './time-scrub.svelte';
import type { Range } from './timeline';

const axiom = (type: string, rest: Record<string, unknown> = {}): AxiomItem => ({
  type,
  ofn: `${type}(…)`,
  axiom: { type, ...rest },
});
const uri = (value: string) => ({ type: 'uri' as const, value });
const result = (focus: string, severity = 'Violation'): ShaclResult => ({
  focusNode: uri(focus),
  resultPath: null,
  value: null,
  sourceShape: uri('urn:shape'),
  sourceConstraintComponent: uri('urn:component'),
  severity: uri(`http://www.w3.org/ns/shacl#${severity}`),
  messages: [],
});

describe('deltas', () => {
  it('splits an axiom diff into classes, links and other axioms', () => {
    const d = hierarchyDelta({
      added: [
        axiom('Declaration', { kind: 'Class', iri: 'urn:A' }),
        axiom('Declaration', { kind: 'ObjectProperty', iri: 'urn:p' }),
        axiom('SubClassOf'),
      ],
      removed: [axiom('EquivalentClasses')],
      truncated: true,
    } as unknown as OntologyDiff);
    expect(d.classesAdded).toEqual(['urn:A']);
    expect([d.linksAdded.length, d.linksRemoved.length, d.otherAdded]).toEqual([1, 1, 1]);
    expect(hierarchyText(d)).toBe('classes at least +1 −0, links at least +1 −1 (incomplete)');
  });

  it('never calls an empty part of a truncated diff "no change"', () => {
    const diff = (truncated: boolean) =>
      hierarchyDelta({ added: [], removed: [], truncated } as unknown as OntologyDiff);
    expect(hierarchyText(diff(true))).toBe('classes unknown, links unknown (incomplete)');
    expect(hierarchyText(diff(false))).toBe('classes no change, links no change');
  });

  it('tells the SPARQL constraints of one shape apart', () => {
    const by = (constraint: string) => ({
      ...result('urn:a'),
      sourceConstraint: uri(constraint),
    });
    const d = shapesDelta(
      { conforms: false, results: [by('urn:first')] },
      { conforms: false, results: [by('urn:second')] },
    );
    expect(d.introduced.map((r) => r.sourceConstraint?.value)).toEqual(['urn:second']);
    expect(d.resolved.map((r) => r.sourceConstraint?.value)).toEqual(['urn:first']);
  });

  it('counts repeated results instead of collapsing them', () => {
    const d = shapesDelta(
      { conforms: false, results: [result('urn:a'), result('urn:b')] },
      { conforms: false, results: [result('urn:a'), result('urn:a'), result('urn:c', 'Warning')] },
    );
    expect(d.introduced.map((r) => r.focusNode.value)).toEqual(['urn:a', 'urn:c']);
    expect(d.resolved.map((r) => r.focusNode.value)).toEqual(['urn:b']);
    expect(d.after).toEqual({ violation: 2, warning: 1, info: 0 });
    expect(shapesText(d)).toBe('2 → 3 results');
  });
});

describe('scrubFailure', () => {
  const error = (status: number, message: string, code?: string) =>
    new ApiError(status, message, { code, body: { code, commit: 4 } });

  it('separates a question the server cannot answer from a read that failed', () => {
    expect(scrubFailure('entailments', error(501, 'built without')).status).toBe('unsupported');
    expect(
      scrubFailure(
        'entailments',
        error(400, 'entailment analysis needs an explicit program or a recorded materialization'),
      ).status,
    ).toBe('unsupported');
    expect(scrubFailure('shapes', error(404, '/ds has no write-time validation')).status).toBe(
      'unsupported',
    );
    expect(
      scrubFailure('shapes', error(400, 'the write-time guard of /ds validates ShEx')).status,
    ).toBe('unsupported');
    // a server without the route takes `$` for the dataset's name
    expect(scrubFailure('hierarchy', error(404, 'no such dataset: /$')).status).toBe('unsupported');
    expect(scrubFailure('hierarchy', error(404, 'no such dataset: /ds')).status).toBe(
      'unavailable',
    );
    // the same words about another surface are not a known refusal
    expect(scrubFailure('hierarchy', error(404, 'no write-time validation')).status).toBe(
      'unavailable',
    );
    expect(scrubFailure('hierarchy', error(500, 'boom'))).toMatchObject({
      status: 'unavailable',
      retry: true,
    });
  });

  it('offers no retry for a state that is gone', () => {
    expect(scrubFailure('shapes', error(410, 'gone', 'history-gone'))).toMatchObject({
      status: 'unavailable',
      message: 'Commit 4 is no longer available.',
      retry: false,
    });
  });
});

describe('scrubReads', () => {
  afterEach(() => vi.unstubAllGlobals());

  const answer = (body: unknown, headers: Record<string, string> = {}) =>
    new Response(JSON.stringify(body), { headers });

  it('binds every read to the branch and pins both commits', async () => {
    const urls: string[] = [];
    vi.stubGlobal('fetch', async (url: string) => {
      urls.push(decodeURIComponent(url));
      const at = /at=commit%3A(\d+)/.exec(url)?.[1];
      if (at) return answer({ conforms: true, results: [] }, { 'Sparkles-Commit': at });
      if (url.includes('/reasoning/')) return answer({ from: { commit: 3 }, to: { commit: 4 } });
      return answer({ from: 3, to: 4, added: [], removed: [], truncated: false });
    });
    const reads = scrubReads('ds@dev');
    const range = { from: 3, to: 4 };
    await reads.hierarchy(range);
    await reads.entailments(range);
    await reads.shapes(range);
    expect(urls).toEqual([
      '/api/v1/datasets/ds/ontology/diff?graph=default&from=3&to=4&branch=dev',
      '/api/v1/datasets/ds/reasoning/diff?from=3&to=4&branch=dev',
      '/ds@dev/shacl?shapes=guard&at=commit:3',
      '/ds@dev/shacl?shapes=guard&at=commit:4',
    ]);
  });

  it('reads the entailments under the program of the selected branch', async () => {
    // the server takes the program from the branch of the request, not from the selectors
    const program: Record<string, number> = { main: 1, dev: 7 };
    vi.stubGlobal('fetch', async (url: string) => {
      const branch = new URL(url, 'http://host').searchParams.get('branch') ?? 'main';
      return answer({ from: { commit: 3 }, to: { commit: 4 }, added: program[branch], removed: 0 });
    });
    const range = { from: 3, to: 4 };
    expect((await scrubReads('ds').entailments(range)).added).toBe(1);
    expect((await scrubReads('ds@main').entailments(range)).added).toBe(1);
    expect((await scrubReads('ds@dev').entailments(range)).added).toBe(7);
  });

  it('refuses an answer about other commits', async () => {
    vi.stubGlobal('fetch', async () =>
      answer(
        { from: 3, to: 9, added: [], removed: [], conforms: true, results: [] },
        { 'Sparkles-Commit': '9' },
      ),
    );
    const reads = scrubReads('ds');
    for (const read of [reads.hierarchy, reads.entailments, reads.shapes])
      await expect(read({ from: 3, to: 4 })).rejects.toThrow('did not confirm');
  });
});

describe('TimeScrub', () => {
  const noShapes: ShapesDelta = {
    before: { violation: 0, warning: 0, info: 0 },
    after: { violation: 0, warning: 0, info: 0 },
    introduced: [],
    resolved: [],
  };
  const hierarchy = (iri: string) => ({ classesAdded: [iri] }) as HierarchyDelta;
  const at = (seq: number) => ({ to: seq, from: null });

  function fake(over: Partial<ScrubReads> = {}): ScrubReads {
    return {
      commit: async (ref) => {
        const seq = Number(ref.replace('commit:', ''));
        return { seq, parent: seq ? seq - 1 : null };
      },
      hierarchy: async (r) => hierarchy(`urn:c${r.to}`),
      entailments: async (r) => ({ added: r.to, removed: 0 }) as EntailmentDiff,
      shapes: async () => noShapes,
      ...over,
    };
  }

  it('compares a commit with its parent, and two handles with each other', async () => {
    const asked: Range[] = [];
    const s = new TimeScrub(
      fake({
        commit: async () => ({ seq: 9, parent: 5 }),
        hierarchy: async (r) => (asked.push(r), hierarchy('urn:x')),
      }),
      0,
    );
    await s.move({ to: 9, from: null });
    await s.move({ to: 9, from: 2 });
    expect(asked).toEqual([
      { from: 5, to: 9 },
      { from: 2, to: 9 },
    ]);
    expect(s.busy).toBe(false);
  });

  it('refuses the metadata of another commit before it reads a delta', async () => {
    const hierarchyRead = vi.fn(fake().hierarchy);
    const s = new TimeScrub(
      fake({ commit: async () => ({ seq: 9, parent: 8 }), hierarchy: hierarchyRead }),
      0,
    );
    await s.move(at(4));
    for (const surface of [s.hierarchy, s.entailments, s.shapes])
      expect(surface).toMatchObject({
        status: 'unavailable',
        message: 'The server did not confirm that it read commit 4.',
        retry: true,
      });
    expect(s.range).toBeNull();
    expect(hierarchyRead).not.toHaveBeenCalled();
  });

  it('reads nothing while the slider names no commit', async () => {
    const commit = vi.fn(fake().commit);
    const s = new TimeScrub(fake({ commit }), 0);
    await s.setMeaning('current');
    expect(commit).not.toHaveBeenCalled();
    await s.move(at(3));
    s.lost(new ApiError(500, 'offline'));
    expect(s.hierarchy).toEqual({ status: 'unavailable', message: 'offline', retry: true });
    expect(s.placed).toBe(false);
    await s.refresh();
    expect(commit).toHaveBeenCalledTimes(1);
  });

  it('drops the replies of earlier positions, in whatever order they arrive', async () => {
    const held = new Map<number, PromiseWithResolvers<HierarchyDelta>>();
    const signals = new Map<number, AbortSignal | undefined>();
    const s = new TimeScrub(
      fake({
        hierarchy: (r, signal) => {
          const d = Promise.withResolvers<HierarchyDelta>();
          held.set(r.to, d);
          signals.set(r.to, signal);
          return d.promise;
        },
      }),
      0,
    );
    const moves = [];
    for (const seq of [3, 4, 5]) {
      moves.push(s.move(at(seq)));
      await vi.waitFor(() => expect(held.has(seq)).toBe(true));
    }
    expect([3, 4, 5].map((n) => signals.get(n)?.aborted)).toEqual([true, true, false]);
    held.get(5)!.resolve(hierarchy('urn:current'));
    await moves[2];
    held.get(4)!.reject(new Error('late failure'));
    held.get(3)!.resolve(hierarchy('urn:late'));
    await Promise.all(moves);
    expect(s.hierarchy).toMatchObject({
      status: 'ready',
      value: { classesAdded: ['urn:current'] },
      range: { from: 4, to: 5 },
    });
  });

  it('reads only the commit a quick scrub ends on', async () => {
    const asked: string[] = [];
    const base = fake();
    const s = new TimeScrub(
      { ...base, commit: (ref, signal) => (asked.push(ref), base.commit(ref, signal)) },
      5,
    );
    await Promise.all([3, 4, 5, 6].map((seq) => s.move(at(seq))));
    expect(asked).toEqual(['commit:6']);
    expect(s.range).toEqual({ from: 5, to: 6 });
  });

  it('marks the last delta stale while the handle moves and while the next one loads', async () => {
    const next = Promise.withResolvers<HierarchyDelta>();
    const s = new TimeScrub(
      fake({ hierarchy: (r) => (r.to === 4 ? next.promise : Promise.resolve(hierarchy('urn:a'))) }),
      0,
    );
    await s.move(at(3));
    s.hold();
    expect(s.hierarchy).toMatchObject({ status: 'stale', range: { from: 2, to: 3 } });
    expect(s.busy).toBe(true);
    const move = s.move(at(4));
    expect(s.hierarchy).toMatchObject({ status: 'stale', range: { from: 2, to: 3 } });
    next.resolve(hierarchy('urn:b'));
    await move;
    expect(s.hierarchy).toMatchObject({ status: 'ready', range: { from: 3, to: 4 } });
  });

  it('shows a failed read as unavailable, keeps the other deltas and recovers', async () => {
    let down = true;
    const s = new TimeScrub(
      fake({
        hierarchy: async () => {
          if (down) throw new ApiError(500, 'offline');
          return hierarchy('urn:a');
        },
      }),
      0,
    );
    await s.move(at(3));
    expect(s.hierarchy).toEqual({ status: 'unavailable', message: 'offline', retry: true });
    expect(s.entailments.status).toBe('ready');
    expect(s.failed).toBe(true);
    down = false;
    const again = s.refresh();
    // the failure was of the position as it was, and is not kept as a stale value
    expect(s.hierarchy.status).toBe('loading');
    await again;
    expect(s.hierarchy.status).toBe('ready');
    expect(s.failed).toBe(false);
  });

  it('has nothing to compare the first commit with', async () => {
    const s = new TimeScrub(fake(), 0);
    await s.move(at(0));
    for (const surface of [s.hierarchy, s.entailments, s.shapes])
      expect(surface).toMatchObject({ status: 'unavailable', retry: false });
    expect(s.failed).toBe(false);
  });

  it('says that the recorded meaning is unsupported, and asks nothing for it', async () => {
    const entailments = vi.fn(fake().entailments);
    const s = new TimeScrub(fake({ entailments }), 0);
    await s.move(at(3));
    await s.setMeaning('recorded');
    expect(s.entailments.status).toBe('unsupported');
    expect(s.shapes.status).toBe('unsupported');
    // the asserted axioms of a commit are the same under either meaning
    expect(s.hierarchy.status).toBe('ready');
    expect(entailments).toHaveBeenCalledTimes(1);
    await s.setMeaning('current');
    expect(s.entailments.status).toBe('ready');
  });

  it('reads the recorded meaning where the server has it', async () => {
    const recorded = {
      entailments: async () => ({ added: 42, removed: 0 }) as EntailmentDiff,
      shapes: async () => noShapes,
    };
    const s = new TimeScrub(fake({ recorded }), 0);
    await s.setMeaning('recorded');
    await s.move(at(3));
    expect(s.entailments).toMatchObject({ status: 'ready', value: { added: 42 } });
  });

  it('ignores every reply after it is disposed', async () => {
    const reply = Promise.withResolvers<HierarchyDelta>();
    const s = new TimeScrub(fake({ hierarchy: () => reply.promise }), 0);
    const move = s.move(at(3));
    await vi.waitFor(() => expect(s.range).not.toBeNull());
    s.dispose();
    reply.resolve(hierarchy('urn:late'));
    await move;
    expect(s.hierarchy.status).toBe('loading');
  });

  it('starts no read after it is disposed', async () => {
    const commit = vi.fn(fake().commit);
    const s = new TimeScrub(fake({ commit }), 0);
    await s.move(at(3));
    commit.mockClear();
    s.dispose();
    await s.move(at(4));
    await s.refresh();
    await s.setMeaning('recorded');
    s.lost(new Error('late'));
    expect(commit).not.toHaveBeenCalled();
    expect(s.hierarchy).toMatchObject({ status: 'ready', range: { from: 2, to: 3 } });
  });
});
