import { afterEach, describe, expect, it, vi } from 'vitest';
import { ClassificationFrame } from './classification-frame.svelte';
import type {
  ClassificationResult,
  ClassificationView,
  KeptClassification,
  KeptAxioms,
} from './classification-read';

const view: ClassificationView = {
  target: 'ds@dev',
  selection: { graph: 'urn:open', imports: true },
  iri: 'urn:A',
  commit: 7,
  mode: 'lenient',
  languages: ['en'],
};
const result: ClassificationResult = {
  resultId: 'result-a',
  classifiedCommit: 7,
  boundStoreId: 'branch-a',
  familyId: 'family',
  inputFingerprint: 'input',
  sourceFingerprint: 'source',
  contentFingerprint: 'content',
  imports: 'dataset',
  mode: 'lenient',
  assertions: false,
  elOnly: false,
  partialRequested: false,
  expansion: 'cautious',
  sourceCounts: { requestedGraphs: 1, resolvedGraphs: 1, imports: 0, warnings: 0 },
  capabilities: ['namedClassDirectParents'],
  justifications: 'unavailable',
};
const name = (iri: string) => ({ iri, label: iri + ' label', labelLang: 'en' });
function available(overrides: Partial<KeptClassification> = {}): KeptClassification {
  return {
    commit: 7,
    status: 'available',
    reason: null,
    result,
    outcome: {
      tier: 'el',
      partial: false,
      complete: true,
      consistency: 'consistent',
      excludedCount: 0,
      incompleteCount: 0,
      unmappedCount: 0,
    },
    entity: { iri: 'urn:A', present: true, unsatisfiable: false, incomplete: false },
    activity: null,
    staleCommit: null,
    page: null,
    ...overrides,
  };
}
function response(value: unknown, status = 200) {
  return new Response(JSON.stringify(value), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}
type Call = { url: URL; init: RequestInit };
function server(answer: (call: Call) => Response | Promise<Response>) {
  const calls: Call[] = [];
  vi.stubGlobal('fetch', (url: string, init: RequestInit = {}) => {
    const call = { url: new URL(url, 'http://localhost'), init };
    calls.push(call);
    return answer(call);
  });
  return calls;
}
function entity(call: Call, overrides: Partial<KeptClassification> = {}) {
  const iri = call.url.searchParams.get('iri');
  const classification = available(overrides);
  const initial = (part: 'parents' | 'equivalents', nameIri: string) => ({
    part,
    about: iri,
    offset: 0,
    limit: 100,
    total: 1,
    items: [name(nameIri)],
    nextOffset: null,
  });
  return response({
    commit: classification.commit,
    iri,
    classification: {
      ...classification,
      source: 'keptClassification',
      covers: ['namedClass'],
      parents: initial('parents', 'urn:Parent'),
      equivalents: initial('equivalents', 'urn:Alias'),
      children: null,
    },
  });
}
const notFound = () => response({ error: 'not an asserted named class' }, 404);
const isEntity = (call: Call) => call.url.pathname.endsWith('/entity');
const isStatus = (call: Call) => call.url.searchParams.get('part') === 'status';
const statusOrEntity = (call: Call, overrides: Partial<KeptClassification> = {}) =>
  isEntity(call) ? entity(call, overrides) : page(call, overrides);
const axiomItem = (i: number) => ({
  type: 'SubClassOf',
  ofn: `SubClassOf(<urn:C${i}> <urn:A>)`,
  axiom: { type: 'SubClassOf', subClass: `urn:C${i}`, superClass: 'urn:A' },
});
function axioms(call: Call, overrides: Partial<KeptAxioms> = {}) {
  const offset = Number(call.url.searchParams.get('offset'));
  const limit = 100;
  const total = 101;
  return response({
    ...available(),
    source: 'keptClassification',
    offset,
    total,
    limit,
    axioms: Array.from({ length: Math.min(limit, total - offset) }, (_, i) =>
      axiomItem(i + offset),
    ),
    next: offset === 0 ? limit : null,
    ...overrides,
  });
}
function page(call: Call, overrides: Partial<KeptClassification> = {}) {
  const q = call.url.searchParams;
  const part = q.get('part');
  return response(
    available({
      page:
        part === 'status'
          ? null
          : {
              part: part as 'parents',
              about: part === 'parents' || part === 'equivalents' ? q.get('about') : null,
              offset: Number(q.get('offset') ?? 0),
              limit: 100,
              total: 1,
              items: [name(part === 'parents' ? 'urn:Parent' : 'urn:Alias')],
              nextOffset: null,
            },
      ...overrides,
    }),
  );
}
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}
afterEach(() => vi.unstubAllGlobals());

describe('one pinned class frame', () => {
  it('does not retry an identical parent view when its containing term refreshes', async () => {
    const calls = server(statusOrEntity);
    const controller = new ClassificationFrame();
    await controller.reset(view);
    await controller.reset({
      ...view,
      selection: { ...view.selection },
      languages: [...view.languages],
    });
    expect(calls).toHaveLength(2);
    expect(controller.parts.parents.items).toHaveLength(1);
  });
  it('changes label languages under the same immutable pin, without computing', async () => {
    const calls = server(statusOrEntity);
    const controller = new ClassificationFrame();
    await controller.reset(view);
    await controller.reset({ ...view, languages: ['fr'] });
    expect(calls).toHaveLength(4);
    for (const call of calls.slice(2)) {
      expect(call.url.searchParams.get('resultId')).toBe('result-a');
      expect(call.url.searchParams.get('lang')).toBe('fr');
      expect(call.init.method ?? 'GET').toBe('GET');
    }
  });
  it('autoloads through GET only, with exact branch, graph, commit, language and one pin', async () => {
    const calls = server(statusOrEntity);
    const controller = new ClassificationFrame();
    await controller.reset(view);
    expect(controller.parts.parents.items).toEqual([name('urn:Parent')]);
    expect(controller.parts.equivalents.items).toEqual([name('urn:Alias')]);
    expect(calls).toHaveLength(2);
    for (const { url, init } of calls) {
      expect(init.method ?? 'GET').toBe('GET');
      expect(init.cache).toBe('no-store');
      if (url.pathname.endsWith('/entity')) {
        expect(url.searchParams.get('iri')).toBe('urn:A');
        expect(url.searchParams.get('kind')).toBe('Class');
        expect(url.searchParams.get('classification')).toBe('kept');
        expect(url.searchParams.get('resultId')).toBe('result-a');
      } else {
        expect(url.pathname).toContain('ds/ontology/classification');
        expect(url.searchParams.get('part')).toBe('status');
      }
      expect(url.searchParams.get('branch')).toBe('dev');
      expect(url.searchParams.get('graph')).toBe('urn:open');
      expect(url.searchParams.get('at')).toBe('commit:7');
      expect(url.searchParams.get('lang')).toBe('en');
      expect(url.searchParams.has('inferences')).toBe(false);
    }
  });
  it.each(['unavailable', 'running', 'mismatch'] as const)(
    'represents %s without computation or borrowed outcome',
    async (status) => {
      const calls = server((call) =>
        page(call, { status, result: null, outcome: null, entity: null }),
      );
      const controller = new ClassificationFrame();
      await controller.reset(view);
      expect(controller.reply?.status).toBe(status);
      expect(controller.reply?.outcome).toBeNull();
      expect(calls).toHaveLength(1);
      expect(isStatus(calls[0])).toBe(true);
      await controller.refresh();
      expect(calls.every((c) => c.init.method !== 'POST')).toBe(true);
    },
  );
  it('reads taxonomy axioms only on demand and pages at the entity result pin', async () => {
    const calls = server((call) =>
      isStatus(call) || isEntity(call) ? statusOrEntity(call) : axioms(call),
    );
    const model = new ClassificationFrame();
    await model.reset(view);
    expect(calls).toHaveLength(2);
    expect(model.parts.axioms.loaded).toBe(false);
    await model.more('axioms');
    await model.more('axioms');
    expect(model.parts.axioms.items).toHaveLength(101);
    expect(model.parts.axioms.items.at(-1)).toEqual(axiomItem(100));
    expect(model.parts.axioms.next).toBeNull();
    for (const [i, { url, init }] of calls.slice(2).entries()) {
      expect(url.pathname).toContain('ds/ontology/axioms');
      expect(Object.fromEntries(url.searchParams)).toMatchObject({
        classification: 'kept',
        about: 'urn:A',
        resultId: 'result-a',
        at: 'commit:7',
        graph: 'urn:open',
        imports: 'true',
        branch: 'dev',
        offset: String(i * 100),
      });
      expect(init.method ?? 'GET').toBe('GET');
      expect(init.cache).toBe('no-store');
    }
  });
  it('clears entity and axiom rows when the axiom continuation loses its producer', async () => {
    const calls = server((call) => {
      if (isStatus(call) || isEntity(call)) return statusOrEntity(call);
      return call.url.searchParams.get('offset') === '100'
        ? axioms(call, {
            status: 'mismatch',
            reason: 'resultChanged',
            result: null,
            outcome: null,
            entity: null,
            axioms: null,
            total: null,
            next: null,
          })
        : axioms(call);
    });
    const model = new ClassificationFrame();
    await model.reset(view);
    await model.more('axioms');
    await model.more('axioms');
    expect(model.reply?.reason).toBe('resultChanged');
    expect(model.reply?.result).toBeNull();
    expect(model.parts.parents.items).toEqual([]);
    expect(model.parts.axioms.items).toEqual([]);
    expect(calls).toHaveLength(4);
  });
  it('keeps a permission failure visible without falling back to another kept route', async () => {
    const calls = server((call) =>
      isStatus(call) ? page(call) : response({ error: 'entity read denied' }, 403),
    );
    const model = new ClassificationFrame();
    await model.reset(view);
    expect(model.error).toContain('entity read denied');
    expect(model.reply?.result).toEqual(result);
    expect(model.parts.parents.items).toEqual([]);
    expect(calls).toHaveLength(2);
  });
  it('keeps successful rows and exact provenance when another page fails, and retries GET', async () => {
    let fail = true;
    const calls = server((c) => {
      if (isEntity(c)) return notFound();
      return c.url.searchParams.get('part') === 'equivalents' && fail
        ? response({ error: 'read failed' }, 503)
        : page(c);
    });
    const controller = new ClassificationFrame();
    await controller.reset(view);
    expect(controller.parts.parents.items).toHaveLength(1);
    expect(controller.parts.equivalents.error).toContain('read failed');
    expect(controller.reply?.result).toEqual(result);
    fail = false;
    await controller.more('equivalents');
    expect(controller.parts.equivalents.error).toBeNull();
    expect(controller.parts.equivalents.items).toHaveLength(1);
    expect(calls.every((c) => c.init.method !== 'POST')).toBe(true);
  });
  it('invalidates all assembled clauses on a replaced result and ignores a late successful page', async () => {
    const late = deferred<Response>();
    const calls = server((c) => {
      if (isEntity(c)) return notFound();
      return c.url.searchParams.get('part') === 'parents'
        ? late.promise
        : c.url.searchParams.get('part') === 'equivalents'
          ? response(available({ status: 'mismatch', result: null, outcome: null }))
          : page(c);
    });
    const controller = new ClassificationFrame();
    const loading = controller.reset(view);
    await vi.waitFor(() => expect(calls).toHaveLength(4));
    await vi.waitFor(() => expect(controller.reply?.status).toBe('mismatch'));
    late.resolve(page(calls[2]));
    await loading;
    expect(controller.parts.parents.items).toEqual([]);
    expect(controller.parts.equivalents.items).toEqual([]);
    expect(controller.reply?.result).toBeNull();
  });
  it('discards late status after entity/scope/commit/language replacement', async () => {
    const old = deferred<Response>();
    let initial = true;
    server((c) => {
      if (initial) {
        initial = false;
        return old.promise;
      }
      return page(c, { commit: 8, status: 'unavailable', result: null, outcome: null });
    });
    const controller = new ClassificationFrame();
    const before = controller.reset(view);
    await controller.reset({
      ...view,
      iri: 'urn:Other',
      commit: 8,
      languages: ['fr'],
      selection: { graph: 'urn:other', imports: false },
    });
    old.resolve(response(available()));
    await before;
    expect(controller.reply?.commit).toBe(8);
    expect(controller.reply?.status).toBe('unavailable');
    expect(controller.parts.parents.items).toEqual([]);
  });
  it('makes one deliberate bounded POST and offers no reclassification continuation for isolated output', async () => {
    const items = Array.from({ length: 100 }, (_, i) => name(`urn:E${i}`));
    const calls = server((c) =>
      c.init.method === 'POST'
        ? response({
            commit: 7,
            frame: {
              iri: 'urn:A',
              result,
              outcome: available().outcome,
              unsatisfiable: false,
              incomplete: false,
              parents: { items: [], total: 0, truncated: false, limit: 100 },
              equivalents: { items, total: 101, truncated: true, limit: 100 },
              sources: {
                items: [
                  { kind: 'requestedGraph', ordinal: 0, graph: 'urn:open' },
                  { kind: 'resolvedGraph', ordinal: 1, graph: 'urn:open', requested: true },
                ],
                total: 2,
                truncated: false,
              },
              excluded: { items: [], total: 0, truncated: false, limit: 100 },
              retention: { kept: false, resultId: null },
            },
          })
        : page(c, { status: 'unavailable', result: null, outcome: null }),
    );
    const controller = new ClassificationFrame();
    await controller.reset(view);
    await controller.classify();
    expect(controller.isolated).toBe(true);
    expect(controller.parts.equivalents.items).toHaveLength(100);
    expect(controller.parts.equivalents.total).toBe(101);
    await controller.more('equivalents');
    expect(calls).toHaveLength(2);
    const post = calls[1];
    expect(post.url.searchParams.get('at')).toBe('commit:7');
    expect(JSON.parse(String(post.init.body))).toMatchObject({
      assertions: false,
      projection: 'frame',
      about: 'urn:A',
      graph: 'urn:open',
      limit: 100,
      lang: ['en'],
    });
  });
  it('preserves partial outcome, unknown consistency and per-class incomplete on projected frame', async () => {
    const partialResult: ClassificationResult = { ...result, partialRequested: true };
    const partialOutcome = {
      tier: 'disjunctive' as const,
      partial: true,
      complete: false,
      consistency: 'unknown' as const,
      excludedCount: 0,
      incompleteCount: 3,
      unmappedCount: 0,
    };
    const calls = server((c) =>
      c.init.method === 'POST'
        ? response({
            commit: 7,
            frame: {
              iri: 'urn:A',
              result: partialResult,
              outcome: partialOutcome,
              unsatisfiable: false,
              incomplete: true,
              parents: { items: [name('urn:Parent')], total: 1, truncated: false, limit: 100 },
              equivalents: { items: [], total: 0, truncated: false, limit: 100 },
              sources: {
                items: [{ kind: 'requestedGraph', ordinal: 0, graph: 'urn:open' }],
                total: 1,
                truncated: false,
              },
              excluded: { items: [], total: 0, truncated: false, limit: 100 },
              retention: { kept: false, resultId: null },
            },
          })
        : page(c, { status: 'unavailable', result: null, outcome: null, entity: null }),
    );
    const controller = new ClassificationFrame();
    await controller.reset(view);
    await controller.classify({ partial: true, timeoutMs: 2500, expansion: 'eager' });
    const post = calls[1];
    expect(post.url.searchParams.get('at')).toBe('commit:7');
    expect(post.url.searchParams.get('timeout')).toBe('2.5');
    expect(JSON.parse(String(post.init.body))).toMatchObject({
      projection: 'frame',
      about: 'urn:A',
      partial: true,
      expansion: 'eager',
    });
    expect(controller.isolated).toBe(true);
    expect(controller.reply?.status).toBe('available');
    expect(controller.reply?.outcome).toEqual(partialOutcome);
    expect(controller.reply?.entity).toEqual({
      iri: 'urn:A',
      present: true,
      unsatisfiable: false,
      incomplete: true,
    });
    expect(controller.parts.parents.items).toEqual([name('urn:Parent')]);
  });
  it('keeps per-class incomplete on a retained finished result across refresh and language change', async () => {
    const retainedIncomplete = {
      outcome: {
        tier: 'el' as const,
        partial: false,
        complete: false,
        consistency: 'unknown' as const,
        excludedCount: 1,
        incompleteCount: 2,
        unmappedCount: 0,
      },
      entity: { iri: 'urn:A', present: true, unsatisfiable: false, incomplete: true },
    };
    const calls = server((c) => statusOrEntity(c, retainedIncomplete));
    const controller = new ClassificationFrame();
    await controller.reset(view);
    expect(controller.reply?.outcome?.partial).toBe(false);
    expect(controller.reply?.outcome?.complete).toBe(false);
    expect(controller.reply?.entity?.incomplete).toBe(true);
    await controller.refresh();
    expect(controller.reply?.outcome?.partial).toBe(false);
    expect(controller.reply?.entity?.incomplete).toBe(true);
    await controller.reset({ ...view, languages: ['fr'] });
    expect(controller.reply?.outcome?.partial).toBe(false);
    expect(controller.reply?.entity?.incomplete).toBe(true);
    expect(calls.every((c) => c.init.method !== 'POST')).toBe(true);
  });
  it('rejects an unrequested partial frame POST before accepting a pin or publishing', async () => {
    const acceptResult = vi.fn(() => true);
    server((c) =>
      c.init.method === 'POST'
        ? response({
            commit: 7,
            frame: {
              iri: 'urn:A',
              result,
              outcome: {
                tier: 'disjunctive',
                partial: true,
                complete: false,
                consistency: 'unknown',
                excludedCount: 0,
                incompleteCount: 2,
                unmappedCount: 0,
              },
              unsatisfiable: false,
              incomplete: true,
              parents: { items: [], total: 0, truncated: false, limit: 100 },
              equivalents: { items: [], total: 0, truncated: false, limit: 100 },
              sources: { items: [], total: 0, truncated: false },
              excluded: { items: [], total: 0, truncated: false, limit: 100 },
              retention: { kept: false, resultId: null },
            },
          })
        : page(c, { status: 'unavailable', result: null, outcome: null, entity: null }),
    );
    const controller = new ClassificationFrame(undefined, acceptResult);
    await controller.reset(view);
    await controller.classify({ timeoutMs: 500 });
    expect(controller.reply).toBeNull();
    expect(controller.isolated).toBe(false);
    expect(controller.error).toMatch(
      /partial classification was returned without being requested/i,
    );
    expect(acceptResult).not.toHaveBeenCalled();
  });
  it('rejects a partial frame projection that advertises shared retention', async () => {
    const acceptResult = vi.fn(() => true);
    server((c) =>
      c.init.method === 'POST'
        ? response({
            commit: 7,
            frame: {
              iri: 'urn:A',
              result: { ...result, partialRequested: true },
              outcome: {
                tier: 'disjunctive',
                partial: true,
                complete: false,
                consistency: 'unknown',
                excludedCount: 0,
                incompleteCount: 1,
                unmappedCount: 0,
              },
              unsatisfiable: false,
              incomplete: true,
              parents: { items: [], total: 0, truncated: false, limit: 100 },
              equivalents: { items: [], total: 0, truncated: false, limit: 100 },
              sources: { items: [], total: 0, truncated: false },
              excluded: { items: [], total: 0, truncated: false, limit: 100 },
              retention: { kept: true, resultId: result.resultId },
            },
          })
        : page(c, { status: 'unavailable', result: null, outcome: null, entity: null }),
    );
    const controller = new ClassificationFrame(undefined, acceptResult);
    await controller.reset(view);
    await controller.classify({ partial: true, timeoutMs: 500 });
    expect(controller.reply).toBeNull();
    expect(controller.isolated).toBe(false);
    expect(controller.error).toMatch(/cannot be retained/i);
    expect(acceptResult).not.toHaveBeenCalled();
  });
  it('recovers directly from a failed POST timeout by retrying classify without refresh', async () => {
    let posts = 0;
    server((c) => {
      if (c.init.method !== 'POST')
        return page(c, { status: 'unavailable', result: null, outcome: null, entity: null });
      posts++;
      if (posts === 1) return response({ error: 'classification timed out' }, 408);
      return response({
        commit: 7,
        frame: {
          iri: 'urn:A',
          result: { ...result, partialRequested: true },
          outcome: {
            tier: 'disjunctive',
            partial: true,
            complete: false,
            consistency: 'consistent',
            excludedCount: 0,
            incompleteCount: 1,
            unmappedCount: 0,
          },
          unsatisfiable: false,
          incomplete: true,
          parents: { items: [name('urn:Parent')], total: 1, truncated: false, limit: 100 },
          equivalents: { items: [], total: 0, truncated: false, limit: 100 },
          sources: { items: [], total: 0, truncated: false },
          excluded: { items: [], total: 0, truncated: false, limit: 100 },
          retention: { kept: false, resultId: null },
        },
      });
    });
    const controller = new ClassificationFrame();
    await controller.reset(view);
    await controller.classify({ timeoutMs: 200 });
    expect(controller.reply).toBeNull();
    expect(controller.isolated).toBe(false);
    expect(controller.error).toMatch(/timed out/i);

    await controller.classify({ partial: true, timeoutMs: 2000 });
    expect(controller.error).toBeNull();
    expect(controller.isolated).toBe(true);
    expect(controller.reply?.outcome?.partial).toBe(true);
    expect(controller.parts.parents.items).toEqual([name('urn:Parent')]);
  });
});

describe('pinned frame justifications', () => {
  it('locates comparison rows only within the publication that produced them', async () => {
    const { comparisonProof, explainKeptClause } = await import('./classification-read');
    const classification = {
      commit: view.commit,
      classificationSource: { ...result, commit: view.commit },
      resultId: result.resultId,
      consistent: true,
      complete: true,
      classes: 3,
      nodeCount: 3,
      unsatisfiableCount: 0,
      unsatisfiable: [],
      excludedCount: 0,
      excluded: [],
      nodes: [],
      stats: { incremental: false, saturationMs: 1 },
    };
    const proof = comparisonProof(view.target, view.selection, view.commit, classification);
    const clause = proof!({} as HTMLElement, view.iri, 'parents', 'urn:C').clause;
    const signal = new AbortController().signal;
    const calls = server(({ url }) => {
      const explain = url.searchParams.has('justify');
      return response(
        available({
          page: {
            part: 'parents',
            about: view.iri,
            offset: explain ? 1 : 0,
            limit: explain ? 1 : 100,
            items: explain ? [name('urn:C')] : [name('urn:B'), name('urn:C')],
            total: 2,
            nextOffset: null,
          },
          justification: explain ? ['SubClassOf(<urn:A> <urn:C>)'] : undefined,
        }),
      );
    });
    expect(await explainKeptClause(clause, signal)).toEqual(['SubClassOf(<urn:A> <urn:C>)']);
    expect(calls.map((c) => c.url.searchParams.get('resultId'))).toEqual(['result-a', 'result-a']);
    expect(calls[1].url.searchParams.get('offset')).toBe('1');
    expect(comparisonProof(view.target, view.selection, 8, classification)).toBeNull();
    expect(
      comparisonProof(view.target, view.selection, 7, {
        ...classification,
        partial: true,
      }),
    ).toBeNull();
    server(() => response(available({ result: { ...result, boundStoreId: 'other' } })));
    await expect(explainKeptClause(clause, signal)).rejects.toThrow();
  });

  it('checks the revision, assertion slot, exact row and immutable source', async () => {
    const { explainKeptClause } = await import('./classification-read');
    const source = {
      ...result,
      assertions: true,
      justifications: 'partial' as const,
    };
    const clause = {
      view,
      source,
      part: 'types' as const,
      about: 'urn:x',
      iri: 'urn:A',
      offset: 2,
    };
    const answer = available({
      result: source,
      page: {
        part: 'types',
        about: 'urn:x',
        offset: 2,
        limit: 1,
        total: 3,
        items: [name('urn:A')],
        nextOffset: null,
      },
      justification: ['ClassAssertion(<urn:A> <urn:x>)'],
    });
    const calls = server(() => response(answer));
    const signal = new AbortController().signal;
    expect(await explainKeptClause(clause, signal)).toEqual(answer.justification);
    const { url } = calls[0];
    expect(url.pathname).toContain('/classification');
    expect(Object.fromEntries(url.searchParams)).toMatchObject({
      graph: 'urn:open',
      imports: 'true',
      at: 'commit:7',
      resultId: 'result-a',
      assertions: 'true',
      about: 'urn:x',
      part: 'types',
      offset: '2',
      justify: 'urn:A',
    });
    const large = Array.from({ length: 300 }, (_, i) => `SubClassOf(<urn:A${i}> <urn:B>)`);
    server(() => response({ ...answer, justification: large }));
    expect(await explainKeptClause(clause, signal)).toEqual(large);
    const { supportError } = await import('./classification-read');
    for (const [status, error, expected] of [
      [400, 'justification exceeds the 1 MiB byte budget', '1 MiB byte budget'],
      [408, 'deadline exceeded', 'ran out of time'],
    ] as const) {
      server(() => response({ error }, status));
      expect(await explainKeptClause(clause, signal).catch(supportError)).toContain(expected);
    }
    for (const changed of [
      { justification: [...large, null] },
      { commit: 8 },
      { result: { ...source, sourceFingerprint: 'different' } },
      { result: { ...source, resultId: 'replacement' } },
      { result: { ...source, assertions: false } },
      { page: { ...answer.page, items: [name('urn:B')] } },
      { justification: null },
    ]) {
      server(() => response({ ...answer, ...changed }));
      await expect(explainKeptClause(clause, signal)).rejects.toThrow();
    }
  });
});
