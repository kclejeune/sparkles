import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import { ApiError } from './api';
import AnnotationRows from './components/AnnotationRows.svelte';
import OntoFrame from './components/OntoFrame.svelte';
import {
  canEditFrame,
  canEditFrameSlot,
  classifyRemoteEntityUpdate,
  coeditStreamErrorAction,
  collectDraftSlots,
  commitAnnotationSave,
  editorInitials,
  frameMountKey,
  hasAssertionDraft,
  coeditBaseCommit,
  nextCoeditAction,
  nextRetainedMissingSlots,
  otherEditors,
  parseCoeditConflict,
  retainDraftRows,
  stableRowKeys,
  startCoeditRoom,
  writeCoeditOpts,
  type CoeditEditor,
  type CoeditEvent,
} from './coedit';
import type { AxiomItem } from './ontology';

const item = (ofn: string, type = 'AnnotationAssertion'): AxiomItem => ({
  type,
  ofn,
  axiom: { type },
});

describe('classifyRemoteEntityUpdate', () => {
  it('returns unchanged when base and incoming axioms match', () => {
    const base = [item('Declaration(Class(:Professor))'), item('SubClassOf(:Professor :Person)')];
    const res = classifyRemoteEntityUpdate(base, [...base], new Set());
    expect(res.status).toBe('unchanged');
    expect(res.remoteAdded).toEqual([]);
    expect(res.remoteRemoved).toEqual([]);
    expect(res.conflictingOfns).toEqual([]);
  });

  it('merges non-conflicting remote additions and removals while editing another axiom', () => {
    const labelAx = item('AnnotationAssertion(rdfs:label :Professor "Professor"@en)');
    const subAx = item('SubClassOf(:Professor :Person)');
    const remoteComment = item('AnnotationAssertion(rdfs:comment :Professor "Faculty"@en)');
    const res = classifyRemoteEntityUpdate(
      [labelAx, subAx],
      [labelAx, subAx, remoteComment],
      new Set([labelAx.ofn]),
    );
    expect(res.status).toBe('merged');
    expect(res.remoteAdded).toEqual([remoteComment]);
    expect(res.remoteRemoved).toEqual([]);
    expect(res.conflictingOfns).toEqual([]);
  });

  it('reports a conflict when a remote commit modifies or removes an actively edited axiom', () => {
    const origLabel = item('AnnotationAssertion(rdfs:label :Professor "Professor"@en)');
    const remoteLabel = item('AnnotationAssertion(rdfs:label :Professor "Senior Prof"@en)');
    const res = classifyRemoteEntityUpdate([origLabel], [remoteLabel], new Set([origLabel.ofn]));
    expect(res.status).toBe('conflict');
    expect(res.remoteAdded).toEqual([remoteLabel]);
    expect(res.remoteRemoved).toEqual([origLabel]);
    expect(res.conflictingOfns).toEqual([origLabel.ofn]);
  });

  it('reports a conflict when a remote commit deletes the entity while a new draft is open', () => {
    const decl = item('Declaration(Class(:Professor))', 'Declaration');
    const origLabel = item('AnnotationAssertion(rdfs:label :Professor "Professor"@en)');
    const res = classifyRemoteEntityUpdate([decl, origLabel], [], new Set());
    expect(res.status).toBe('conflict');
    expect(res.entityRemoved).toBe(true);
    expect(res.remoteRemoved).toEqual([decl, origLabel]);

    const resMissing = classifyRemoteEntityUpdate([origLabel], [], new Set(), {
      entityMissing: true,
    });
    expect(resMissing.status).toBe('conflict');
    expect(resMissing.entityRemoved).toBe(true);
  });

  it('reports a conflict when the entity kind changes while a draft is open', () => {
    const origLabel = item('AnnotationAssertion(rdfs:label :teaches "teaches"@en)');
    const res = classifyRemoteEntityUpdate([origLabel], [origLabel], new Set(), {
      kindChanged: true,
    });
    expect(res.status).toBe('conflict');
    expect(res.kindChanged).toBe(true);
  });
});

describe('canEditFrame and frameMountKey (deleted-entity and kind-change draft recovery)', () => {
  const baseGuard = {
    readonly: false,
    origin: 'src-2',
    frameSource: 'src-2',
    frameCommit: 2,
    summaryCommit: 2,
    frameFor: 'http://ex.org/Professor',
    selected: 'http://ex.org/Professor',
    frameError: null as string | null,
    frameMissing: false,
  };

  it('blocks brand-new edits on a fresh or discarded missing frame', () => {
    expect(
      canEditFrame({
        ...baseGuard,
        frameError: 'The ontology neither declares nor uses this IRI.',
        frameMissing: true,
      }),
    ).toBe(false);
    // Even if keptDraft were true without a strictly older mergeBase (e.g. current commit), refuse.
    expect(
      canEditFrame({
        ...baseGuard,
        frameError: 'The ontology neither declares nor uses this IRI.',
        frameMissing: true,
        keptDraft: true,
        mergeBase: 2,
      }),
    ).toBe(false);
    // Discarded draft (keptDraft: false) stays blocked even with an older base.
    expect(
      canEditFrame({
        ...baseGuard,
        frameError: 'The ontology neither declares nor uses this IRI.',
        frameMissing: true,
        keptDraft: false,
        mergeBase: 1,
      }),
    ).toBe(false);
  });

  it('renders a fresh missing OntoFrame as read-only without edit controls', () => {
    const html = render(OntoFrame, {
      props: {
        kind: 'Class',
        entityMissing: true,
        iri: 'http://ex.org/DoesNotExist',
        items: [],
        name: (iri: string) => iri,
        prefixes: {},
        options: () => [],
        annotationProperties: [],
        readonly: false,
        source: 'src-2',
        commit: 2,
        names: () => [],
        parse: async () => ({
          ok: false as const,
          problem: {
            error: 'unused',
            reason: 'syntax' as const,
            start: 0,
            end: 0,
            candidates: [],
          },
        }),
        onedit: () => false,
        onopen: () => {},
      },
    }).body;
    expect(html).not.toContain('Add annotation');
    expect(html).not.toContain('Add an axiom');
  });

  it('allows Preview for a kept draft after remote entity deletion (frameMissing: true)', () => {
    expect(
      canEditFrame({
        ...baseGuard,
        frameError: 'The ontology neither declares nor uses this IRI.',
        frameMissing: true,
        keptDraft: true,
        mergeBase: 1,
      }),
    ).toBe(true);
  });

  it('scopes missing-frame recovery strictly to slots that held drafts at deletion', () => {
    const slots = collectDraftSlots({
      annotationIds: ['entity'],
      adding: { sub: '   ', axiom: '' },
      assertProp: '',
      assertValue: '',
    });
    expect([...slots]).toEqual(['ann:entity']);

    const baseSlot = {
      parentReadonly: false,
      hasConflict: false,
      sourceSynced: true,
      entityMissing: true,
      retainedDraft: true,
      retainedSlots: slots,
    };
    // The retained annotation slot stays actionable so the user can preview/resolve it.
    expect(canEditFrameSlot({ ...baseSlot, slot: 'ann:entity' })).toBe(true);
    // Fresh edit controls (Add an axiom, section Add, property assertion, other annotation slots,
    // and slot-less actions like removing an axiom or toggling a characteristic) remain locked.
    expect(canEditFrameSlot({ ...baseSlot, slot: 'add:axiom' })).toBe(false);
    expect(canEditFrameSlot({ ...baseSlot, slot: 'add:sub' })).toBe(false);
    expect(canEditFrameSlot({ ...baseSlot, slot: 'assert' })).toBe(false);
    expect(canEditFrameSlot({ ...baseSlot, slot: 'ann:row-0' })).toBe(false);
    expect(canEditFrameSlot({ ...baseSlot, slot: null })).toBe(false);
    // Once the entity exists again, all slots unlock normally.
    expect(canEditFrameSlot({ ...baseSlot, entityMissing: false, slot: 'add:axiom' })).toBe(true);
    expect(canEditFrameSlot({ ...baseSlot, entityMissing: false, slot: null })).toBe(true);
    // Uncaptured missing-frame slots (`null`) keep every slot locked on a missing entity.
    expect(canEditFrameSlot({ ...baseSlot, retainedSlots: null, slot: 'ann:entity' })).toBe(false);
  });

  it('captures missing-frame slots on first deletion even when a draft was already kept across an earlier conflict', () => {
    const active = collectDraftSlots({
      annotationIds: ['entity'],
      adding: {},
      assertProp: '',
      assertValue: '',
    });

    // Step 1: Remote commit edits the label while the entity still exists; user keeps draft.
    // Missing-frame recovery has not captured slots yet, so the slot state remains null.
    const afterPresentKeep = nextRetainedMissingSlots(null, active, {
      entityMissing: false,
      nextRetained: true,
    });
    expect(afterPresentKeep).toBeNull();

    // Step 2: Second remote commit deletes the entity while the same draft is still open;
    // keeping it captures the active annotation slot instead of intersecting with an empty set.
    const afterDeleteKeep = nextRetainedMissingSlots(afterPresentKeep, active, {
      entityMissing: true,
      nextRetained: true,
    });
    expect(afterDeleteKeep).not.toBeNull();
    expect([...afterDeleteKeep!]).toEqual(['ann:entity']);
    expect(
      canEditFrameSlot({
        parentReadonly: false,
        hasConflict: false,
        sourceSynced: true,
        entityMissing: true,
        retainedDraft: true,
        retainedSlots: afterDeleteKeep,
        slot: 'ann:entity',
      }),
    ).toBe(true);
    expect(
      canEditFrameSlot({
        parentReadonly: false,
        hasConflict: false,
        sourceSynced: true,
        entityMissing: true,
        retainedDraft: true,
        retainedSlots: afterDeleteKeep,
        slot: 'add:axiom',
      }),
    ).toBe(false);

    // Step 3: A further keep while the entity stays missing only narrows the captured set and
    // never unlocks additional slots.
    const expandedActive = new Set(['ann:entity', 'add:axiom']);
    const afterSecondMissingKeep = nextRetainedMissingSlots(afterDeleteKeep, expandedActive, {
      entityMissing: true,
      nextRetained: true,
    });
    expect([...afterSecondMissingKeep!]).toEqual(['ann:entity']);

    // Step 4: If the entity exists again on a later keep, missing-frame capture resets to null.
    expect(
      nextRetainedMissingSlots(afterSecondMissingKeep, active, {
        entityMissing: false,
        nextRetained: true,
      }),
    ).toBeNull();
  });

  it('ignores a property selection carried over from a completed assertion unless a value or new property is entered', () => {
    // Carried-over property with empty value is NOT an assertion draft and must not capture `assert`.
    expect(
      hasAssertionDraft({ assertProp: 'works for', assertValue: '', assertPropCarried: true }),
    ).toBe(false);
    const carriedOnlySlots = collectDraftSlots({
      annotationIds: ['entity'],
      adding: {},
      assertProp: 'works for',
      assertValue: '',
      assertPropCarried: true,
    });
    expect([...carriedOnlySlots]).toEqual(['ann:entity']);

    // Typing a value while reusing the carried-over property creates a real assertion draft.
    expect(
      hasAssertionDraft({
        assertProp: 'works for',
        assertValue: 'Computer science',
        assertPropCarried: true,
      }),
    ).toBe(true);
    expect([
      ...collectDraftSlots({
        annotationIds: ['entity'],
        adding: {},
        assertProp: 'works for',
        assertValue: 'Computer science',
        assertPropCarried: true,
      }),
    ]).toEqual(['ann:entity', 'assert']);

    // Typing a fresh (non-carried) property also counts as an assertion draft.
    expect(
      hasAssertionDraft({ assertProp: 'member of', assertValue: '', assertPropCarried: false }),
    ).toBe(true);
    expect(
      hasAssertionDraft({ assertProp: '   ', assertValue: '   ', assertPropCarried: false }),
    ).toBe(false);
  });

  it('treats an edited or cleared language tag on a carried data-property assertion as an active draft while keeping untouched carried tags ineligible', () => {
    // Untouched carried data property + language tag is NOT a draft and must not capture `assert`.
    expect(
      hasAssertionDraft({
        assertProp: 'name',
        assertValue: '',
        assertLang: 'en',
        assertPropCarried: true,
        assertCarriedLang: 'en',
      }),
    ).toBe(false);
    expect([
      ...collectDraftSlots({
        annotationIds: ['entity'],
        adding: {},
        assertProp: 'name',
        assertValue: '',
        assertLang: 'en',
        assertPropCarried: true,
        assertCarriedLang: 'en',
      }),
    ]).toEqual(['ann:entity']);

    // Editing the carried language tag (e.g. 'en' -> 'fr') counts as an active draft and captures `assert`.
    expect(
      hasAssertionDraft({
        assertProp: 'name',
        assertValue: '',
        assertLang: 'fr',
        assertPropCarried: true,
        assertCarriedLang: 'en',
      }),
    ).toBe(true);
    expect([
      ...collectDraftSlots({
        annotationIds: ['entity'],
        adding: {},
        assertProp: 'name',
        assertValue: '',
        assertLang: 'fr',
        assertPropCarried: true,
        assertCarriedLang: 'en',
      }),
    ]).toEqual(['ann:entity', 'assert']);

    // Intentionally clearing a carried language tag ('en' -> '') also counts as an active draft.
    expect(
      hasAssertionDraft({
        assertProp: 'name',
        assertValue: '',
        assertLang: '',
        assertPropCarried: true,
        assertCarriedLang: 'en',
      }),
    ).toBe(true);
    expect([
      ...collectDraftSlots({
        annotationIds: [],
        adding: {},
        assertProp: 'name',
        assertValue: '',
        assertLang: '',
        assertPropCarried: true,
        assertCarriedLang: 'en',
      }),
    ]).toEqual(['assert']);

    // Adding a language tag to a previously untagged carried data property also counts as an active draft.
    expect(
      hasAssertionDraft({
        assertProp: 'name',
        assertValue: '',
        assertLang: 'fr',
        assertPropCarried: true,
        assertCarriedLang: '',
      }),
    ).toBe(true);

    // An empty property with a stale hidden language value must not count as a draft.
    expect(
      hasAssertionDraft({
        assertProp: '',
        assertValue: '',
        assertLang: 'en',
        assertPropCarried: false,
        assertCarriedLang: '',
      }),
    ).toBe(false);
  });

  it('hides fresh add/edit/remove controls in AnnotationRows when draftOnly is active', () => {
    const html = render(AnnotationRows, {
      props: {
        annotations: [
          {
            property: 'http://www.w3.org/2000/01/rdf-schema#label',
            value: { '@value': 'Professor', '@language': 'en' },
          },
        ],
        name: (iri: string) => iri,
        prefixes: {},
        readonly: false,
        draftOnly: true,
        label: 'Professor',
        onchange: () => true,
      },
    }).body;
    expect(html).not.toContain('Add annotation');
    expect(html).not.toContain('aria-label="Edit ');
    expect(html).not.toContain('aria-label="Remove ');
  });

  it('still rejects transport or server frame load errors and stale sources', () => {
    expect(
      canEditFrame({
        ...baseGuard,
        frameError: '503 Service Unavailable',
        frameMissing: false,
      }),
    ).toBe(false);
    expect(canEditFrame({ ...baseGuard, readonly: true })).toBe(false);
    expect(canEditFrame({ ...baseGuard, origin: 'src-1' })).toBe(false);
    expect(canEditFrame({ ...baseGuard, summaryCommit: 3 })).toBe(false);
    expect(canEditFrame({ ...baseGuard, frameFor: 'http://ex.org/Other' })).toBe(false);
  });

  it('keeps the outer frame mount key independent of entity kind across deletion or kind change', () => {
    const keyBefore = frameMountKey('uni', null, 'http://ex.org/teaches');
    const keyAfter = frameMountKey('uni', null, 'http://ex.org/teaches');
    expect(keyBefore).toBe(keyAfter);
    expect(keyBefore).not.toContain('Class');
    expect(keyBefore).not.toContain('ObjectProperty');
  });

  it('preserves open annotation form and draft registration on parent rejection, and clears only on acceptance', () => {
    let editing: string | null = 'rdfs:label|Professor';
    let drafting = true;
    let retainedRows = [item('AnnotationAssertion(rdfs:label :Professor "Professor"@en)')];
    const clear = () => {
      editing = null;
      drafting = false;
      retainedRows = [];
    };

    // Parent rejects (e.g., transport frameError with frameMissing: false): form & retained draft stay intact.
    const rejected = commitAnnotationSave(
      () =>
        canEditFrame({
          ...baseGuard,
          frameError: '503 Service Unavailable',
          frameMissing: false,
        }),
      clear,
    );
    expect(rejected).toBe(false);
    expect(editing).toBe('rdfs:label|Professor');
    expect(drafting).toBe(true);
    expect(retainedRows).toHaveLength(1);

    // Parent accepts on remote entity deletion (frameMissing: true) when recovering a kept draft
    // from a strictly older commit: opens OntoPreview with pre-deletion base, then clears inline form.
    let previewBase: number | null = null;
    const accepted = commitAnnotationSave(() => {
      const ok = canEditFrame({
        ...baseGuard,
        frameError: 'The ontology neither declares nor uses this IRI.',
        frameMissing: true,
        keptDraft: true,
        mergeBase: 1,
      });
      if (!ok) return false;
      previewBase =
        writeCoeditOpts({ entity: 'http://ex.org/Professor', base: 1 }, 'axioms').head ?? null;
      return true;
    }, clear);
    expect(accepted).toBe(true);
    expect(previewBase).toBe(1);
    expect(editing).toBeNull();
    expect(drafting).toBe(false);
  });
});

describe('stableRowKeys and retainDraftRows', () => {
  it('keeps a row key unchanged when an earlier row is removed or inserted', () => {
    const rowA = { item: item('SubClassOf(:Professor :Academic)', 'SubClassOf') };
    const rowB = { item: item('SubClassOf(:Professor :Person)', 'SubClassOf') };
    const rowNew = { item: item('SubClassOf(:Professor :Admin)', 'SubClassOf') };

    const initial = stableRowKeys('subClassOf', [rowA, rowB]);
    const afterRemoveA = stableRowKeys('subClassOf', [rowB]);
    const afterInsertBeforeB = stableRowKeys('subClassOf', [rowNew, rowA, rowB]);

    expect(afterRemoveA[0]).toBe(initial[1]);
    expect(afterInsertBeforeB[2]).toBe(initial[1]);
  });

  it('disambiguates exact duplicate OFN rows deterministically', () => {
    const dup = { item: item('SubClassOf(:Professor :Person)', 'SubClassOf') };
    expect(stableRowKeys('subClassOf', [dup, dup])).toEqual([
      'subClassOf:SubClassOf(:Professor :Person)#0',
      'subClassOf:SubClassOf(:Professor :Person)#1',
    ]);
  });

  it('retains base rows that hold an active draft when replaced or removed remotely', () => {
    const orig = item('AnnotationAssertion(rdfs:label :Professor "Professor"@en)');
    const remote = item('AnnotationAssertion(rdfs:label :Professor "Senior"@en)');
    const other = item('SubClassOf(:Professor :Person)', 'SubClassOf');

    const retained = retainDraftRows([orig, other], [remote, other], new Set([orig.ofn]));
    expect(retained.map((it) => it.ofn)).toEqual([remote.ofn, other.ofn, orig.ofn]);

    // Does not duplicate a row that is already present in incoming.
    const unchanged = retainDraftRows([orig, other], [orig, other], new Set([orig.ofn]));
    expect(unchanged.map((it) => it.ofn)).toEqual([orig.ofn, other.ofn]);
  });
});

describe('writeCoeditOpts', () => {
  it('keeps strict If-Match (no merge, no entity) when coedit is null (Browse/bulk/tree)', () => {
    expect(writeCoeditOpts(null, 'axioms')).toEqual({});
    expect(writeCoeditOpts(undefined, 'axioms')).toEqual({});
  });

  it('enables merge with base and entity only for frame axioms ops', () => {
    expect(writeCoeditOpts({ entity: 'http://ex.org/Professor', base: 4 }, 'axioms')).toEqual({
      merge: true,
      head: 4,
      entity: 'http://ex.org/Professor',
    });
    expect(writeCoeditOpts({ entity: 'http://ex.org/Professor', base: 4 }, 'removeEntity')).toEqual(
      {},
    );
    expect(writeCoeditOpts({ entity: 'http://ex.org/Professor', base: 4 }, 'revert')).toEqual({});
    expect(writeCoeditOpts({ entity: 'http://ex.org/Professor', base: 4 }, 'update')).toEqual({});
  });
});

describe('nextCoeditAction and coeditStreamErrorAction', () => {
  const editors: CoeditEditor[] = [
    {
      sessionId: 's2',
      user: 'bob',
      displayName: 'Bob',
      mode: 'viewing',
      joinedAt: 2,
      lastSeen: 11,
    },
  ];

  it('reloads on snapshot when headCommit advanced across a disconnect', () => {
    expect(
      nextCoeditAction(
        { type: 'presence', action: 'snapshot', headCommit: 7, editors },
        { frameCommit: 5, ownCommits: new Set() },
      ),
    ).toEqual({ kind: 'presence', editors, reload: true });

    expect(
      nextCoeditAction(
        { type: 'presence', action: 'snapshot', headCommit: 5, editors },
        { frameCommit: 5, ownCommits: new Set() },
      ),
    ).toEqual({ kind: 'presence', editors, reload: false });
  });

  it('defers the opening snapshot while the first head is being read', () => {
    expect(
      nextCoeditAction(
        { type: 'presence', action: 'snapshot', headCommit: 7, editors },
        { frameCommit: null, ownCommits: new Set() },
      ),
    ).toEqual({ kind: 'presence', editors, reload: false });
    // a delta after it names a commit that the read in flight may have missed
    expect(
      nextCoeditAction(
        {
          type: 'delta',
          commit: 8,
          parentCommit: 7,
          graph: null,
          entity: 'http://ex.org/Professor',
          added: [{ axiom: {}, ofn: 'SubClassOf(:A :B)' }],
          removed: [],
          truncated: false,
        },
        { frameCommit: null, ownCommits: new Set() },
      ),
    ).toEqual({ kind: 'reload' });
  });

  it('compares a snapshot with the head a frame is read at, and reads again after a failure', () => {
    const reloads = (base: Parameters<typeof coeditBaseCommit>[0], headCommit: number) => {
      const act = nextCoeditAction(
        { type: 'presence', action: 'snapshot', headCommit, editors },
        { frameCommit: coeditBaseCommit(base), ownCommits: new Set() },
      );
      return act.kind === 'presence' && act.reload;
    };
    const reading = { frameCommit: null, headCommit: 7, failed: false };
    expect(reloads(reading, 7)).toBe(false);
    expect(reloads(reading, 8)).toBe(true);
    expect(reloads({ ...reading, headCommit: null }, 7)).toBe(false);
    expect(reloads({ ...reading, failed: true }, 7)).toBe(true);
    expect(reloads({ frameCommit: null, headCommit: null, failed: true }, 0)).toBe(true);
    // the frame on screen stays the base while a newer head is read
    expect(reloads({ frameCommit: 6, headCommit: 7, failed: false }, 7)).toBe(true);
  });

  it('reloads on resync and on truncated or content-free deltas', () => {
    expect(
      nextCoeditAction(
        { type: 'resync', headCommit: 8, ttlSeconds: 45, editors },
        { frameCommit: 8, ownCommits: new Set() },
      ),
    ).toEqual({ kind: 'reload', editors });

    expect(
      nextCoeditAction(
        {
          type: 'delta',
          commit: 5,
          parentCommit: 4,
          graph: null,
          entity: 'http://ex.org/Professor',
          added: [],
          removed: [],
          truncated: true,
        },
        { frameCommit: 5, ownCommits: new Set() },
      ),
    ).toEqual({ kind: 'reload' });

    expect(
      nextCoeditAction(
        {
          type: 'delta',
          commit: 6,
          parentCommit: 5,
          graph: null,
          entity: 'http://ex.org/Professor',
          added: [{ axiom: {}, ofn: 'SubClassOf(:A :B)' }],
          removed: [],
          truncated: false,
        },
        { frameCommit: 5, ownCommits: new Set([6]) },
      ),
    ).toEqual({ kind: 'ignore' });
  });

  it('stops with a status message on access-changed, 403 and 404, and retries transient errors', () => {
    const stop = nextCoeditAction(
      { type: 'error', code: 'access-changed', error: 'Policy changed' },
      { frameCommit: 5, ownCommits: new Set() },
    );
    expect(stop).toEqual({ kind: 'stop', status: 'Policy changed' });

    expect(coeditStreamErrorAction(new ApiError(403, 'forbidden')).stop).toBe(true);
    expect(coeditStreamErrorAction(new ApiError(404, 'not found')).stop).toBe(true);
    expect(coeditStreamErrorAction(new ApiError(429, 'busy'))).toEqual({
      stop: false,
      status: null,
    });
    expect(coeditStreamErrorAction(new Error('network reset'))).toEqual({
      stop: false,
      status: null,
    });
  });
});

describe('parseCoeditConflict', () => {
  it('extracts structured coedit-conflict details from 409 ApiError', () => {
    const err = new ApiError(409, 'concurrent edit conflict', {
      code: 'coedit-conflict',
      body: {
        error: 'concurrent edit conflict',
        code: 'coedit-conflict',
        baseCommit: 2,
        headCommit: 3,
        conflicts: [
          {
            kind: 'axiom-removed-remotely',
            axiom: { type: 'SubClassOf' },
            ofn: 'SubClassOf(:Professor :Person)',
            message: 'removed remotely',
          },
        ],
        remoteAdded: [],
        remoteRemoved: [{ axiom: { type: 'SubClassOf' }, ofn: 'SubClassOf(:Professor :Person)' }],
        remoteTruncated: true,
      },
    });
    const parsed = parseCoeditConflict(err);
    expect(parsed).not.toBeNull();
    expect(parsed?.baseCommit).toBe(2);
    expect(parsed?.headCommit).toBe(3);
    expect(parsed?.conflicts).toHaveLength(1);
    expect(parsed?.conflicts[0].kind).toBe('axiom-removed-remotely');
    expect(parsed?.remoteTruncated).toBe(true);
  });

  it('returns null for non-conflict errors', () => {
    expect(parseCoeditConflict(new ApiError(412, 'stale', { code: 'precondition-failed' }))).toBe(
      null,
    );
    expect(parseCoeditConflict(new Error('boom'))).toBe(null);
  });
});

describe('presence helpers', () => {
  const editors: CoeditEditor[] = [
    {
      sessionId: 's1',
      user: 'alice',
      displayName: 'Alice Smith',
      mode: 'editing',
      joinedAt: 1,
      lastSeen: 10,
    },
    {
      sessionId: 's2',
      user: 'bob',
      displayName: 'Bob',
      mode: 'viewing',
      joinedAt: 2,
      lastSeen: 11,
    },
  ];

  it('filters out the current session and any retiring sessions', () => {
    expect(otherEditors(editors, 's1').map((e) => e.sessionId)).toEqual(['s2']);
    expect(otherEditors(editors, new Set(['s1', 's2']))).toEqual([]);
  });

  it('computes clean initials', () => {
    expect(editorInitials('Alice Smith')).toBe('AS');
    expect(editorInitials('bob')).toBe('BO');
    expect(editorInitials('  ')).toBe('?');
  });
});

describe('startCoeditRoom (presence ownership and delayed leave fencing)', () => {
  it('mints distinct session IDs across same-room replacement so a delayed leave cannot remove the replacement', async () => {
    const activeOnServer = new Map<string, { mode: string }>();
    const leaveResolvers: Array<() => void> = [];
    let seq = 0;

    const transport = {
      createSessionId: () => `wb-inst-${++seq}`,
      join: async (
        _target: string,
        req: { entity: string; graph?: string | null; sessionId: string; mode?: string },
      ) => {
        activeOnServer.set(req.sessionId, { mode: req.mode ?? 'viewing' });
        return {
          dataset: 'uni',
          branch: 'main',
          graph: req.graph ?? null,
          entity: req.entity,
          sessionId: req.sessionId,
          ttlSeconds: 45,
          editors: [...activeOnServer.entries()].map(([sessionId, v]) => ({
            sessionId,
            user: 'alice',
            displayName: 'Alice',
            mode: (v.mode === 'editing' ? 'editing' : 'viewing') as 'editing' | 'viewing',
            joinedAt: 1,
            lastSeen: 1,
          })),
        };
      },
      leave: (_target: string, _entity: string, sessionId: string) =>
        new Promise<void>((resolve) => {
          leaveResolvers.push(() => {
            activeOnServer.delete(sessionId);
            resolve();
          });
        }),
      stream: (
        _target: string,
        _opts: { entity: string; graph?: string | null; sessionId?: string },
        onEvent: (event: CoeditEvent) => void,
        signal: AbortSignal,
      ) =>
        new Promise<void>((resolve) => {
          onEvent({ type: 'presence', action: 'snapshot', editors: [] });
          if (signal.aborted) return resolve();
          signal.addEventListener('abort', () => resolve(), { once: true });
        }),
    };

    const baseOpts = {
      target: 'uni',
      entity: 'http://ex.org/Professor',
      graph: null,
      canEdit: true,
      drafting: false,
      getDisplayName: () => 'Alice',
      getFrameCommit: () => 1,
      ownCommits: new Set<number>(),
      onEditors: () => {},
      onStatus: () => {},
      onReload: () => {},
    };

    const room1 = startCoeditRoom(baseOpts, transport);
    expect(room1.sessionId).toBe('wb-inst-1');
    expect(activeOnServer.has('wb-inst-1')).toBe(true);

    // Stop room1 (leave is delayed in flight) and immediately mount replacement room2 on the same room.
    const stop1 = room1.stop();
    const room2 = startCoeditRoom(baseOpts, transport);
    expect(room2.sessionId).toBe('wb-inst-2');
    expect(room2.sessionId).not.toBe(room1.sessionId);
    expect(activeOnServer.has('wb-inst-2')).toBe(true);

    // Now room1's delayed DELETE arrives at the server AFTER room2's heartbeat.
    expect(leaveResolvers).toHaveLength(1);
    leaveResolvers[0]();
    await stop1;

    // Room1 is removed; replacement room2 remains active on the server.
    expect(activeOnServer.has('wb-inst-1')).toBe(false);
    expect(activeOnServer.has('wb-inst-2')).toBe(true);

    const stop2 = room2.stop();
    leaveResolvers[1]();
    await stop2;
    expect(activeOnServer.size).toBe(0);
  });

  it('ignores late heartbeats and events from a replaced stream and a denied room', async () => {
    const peer: CoeditEditor = {
      sessionId: 'peer',
      user: 'alice',
      displayName: 'Alice',
      mode: 'viewing',
      joinedAt: 1,
      lastSeen: 1,
    };
    const reply = {
      dataset: 'uni',
      branch: 'main',
      graph: null,
      entity: 'urn:item',
      ttlSeconds: 45,
      editors: [peer],
    };
    const pending = Promise.withResolvers<typeof reply>();
    const next = Promise.withResolvers<typeof reply>();
    const streams: ((event: CoeditEvent) => void)[] = [];
    const connected = Promise.withResolvers<void>();
    let editors: CoeditEditor[] = [];
    let joins = 0;
    const room = startCoeditRoom(
      {
        target: 'uni',
        entity: reply.entity,
        graph: null,
        drafting: false,
        canEdit: true,
        getDisplayName: () => 'Sam',
        getFrameCommit: () => 1,
        ownCommits: new Set(),
        onEditors: (list) => {
          editors = list;
        },
        onStatus: () => {},
        onReload: () => {},
      },
      {
        join: () => (++joins === 1 ? pending : next).promise,
        leave: async () => {},
        sleep: async () => {},
        stream: async (_, _opts, send, signal) => {
          streams.push(send);
          send({ type: 'presence', action: 'snapshot', editors: [] });
          if (streams.length === 1) return;
          connected.resolve();
          await new Promise<void>((resolve) =>
            signal.addEventListener('abort', () => resolve(), { once: true }),
          );
        },
      },
    );
    try {
      await connected.promise;
      expect(joins).toBe(2);
      pending.resolve(reply);
      await pending.promise;
      expect(editors).toEqual([]);
      streams[0]({ type: 'presence', action: 'join', editors: [peer] });
      expect(editors).toEqual([]);
      streams[1]({ type: 'presence', action: 'join', editors: [peer] });
      expect(editors).toEqual([peer]);
      streams[1]({ type: 'error', code: 'access-changed', error: 'Revoked' });
      next.resolve(reply);
      await next.promise;
      room.setDrafting(true);
      expect(joins).toBe(2);
      expect(editors).toEqual([]);
    } finally {
      await room.stop();
    }
  });

  it('updates presence mode on writability or draft change without restarting the SSE stream', async () => {
    const joins: Array<{ sessionId: string; mode: string }> = [];
    let streamStarts = 0;

    const transport = {
      createSessionId: () => 'wb-fixed-1',
      join: async (
        _target: string,
        req: { entity: string; graph?: string | null; sessionId: string; mode?: string },
      ) => {
        joins.push({ sessionId: req.sessionId, mode: req.mode ?? 'viewing' });
        return {
          dataset: 'uni',
          branch: 'main',
          graph: null,
          entity: req.entity,
          sessionId: req.sessionId,
          ttlSeconds: 45,
          editors: [],
        };
      },
      leave: async () => {},
      stream: (
        _target: string,
        _opts: { entity: string; graph?: string | null; sessionId?: string },
        onEvent: (event: CoeditEvent) => void,
        signal: AbortSignal,
      ) => {
        streamStarts++;
        onEvent({ type: 'presence', action: 'snapshot', editors: [] });
        return new Promise<void>((resolve) => {
          if (signal.aborted) return resolve();
          signal.addEventListener('abort', () => resolve(), { once: true });
        });
      },
    };

    const room = startCoeditRoom(
      {
        target: 'uni',
        entity: 'http://ex.org/Professor',
        graph: null,
        canEdit: false,
        drafting: true,
        getDisplayName: () => 'Alice',
        getFrameCommit: () => 1,
        ownCommits: new Set<number>(),
        onEditors: () => {},
        onStatus: () => {},
        onReload: () => {},
      },
      transport,
    );

    expect(streamStarts).toBe(1);
    expect(joins).toEqual([{ sessionId: 'wb-fixed-1', mode: 'viewing' }]);

    room.setCanEdit(true);
    expect(streamStarts).toBe(1);
    expect(joins).toEqual([
      { sessionId: 'wb-fixed-1', mode: 'viewing' },
      { sessionId: 'wb-fixed-1', mode: 'editing' },
    ]);

    room.setDrafting(false);
    expect(streamStarts).toBe(1);
    expect(joins).toEqual([
      { sessionId: 'wb-fixed-1', mode: 'viewing' },
      { sessionId: 'wb-fixed-1', mode: 'editing' },
      { sessionId: 'wb-fixed-1', mode: 'viewing' },
    ]);

    await room.stop();
  });
});

describe('an opening snapshot that arrives before the first read settles', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  const snapshot = (headCommit: number): CoeditEvent => ({
    type: 'presence',
    action: 'snapshot',
    headCommit,
    editors: [],
  });

  function open() {
    const page = { frameCommit: null as number | null, headCommit: null as number | null };
    let failed = false;
    let send!: (ev: CoeditEvent) => void;
    const onReload = vi.fn();
    const room = startCoeditRoom(
      {
        target: 'uni',
        entity: 'urn:item',
        graph: null,
        canEdit: false,
        drafting: false,
        getDisplayName: () => undefined,
        getFrameCommit: () => coeditBaseCommit({ ...page, failed }),
        ownCommits: new Set(),
        onEditors: () => {},
        onStatus: () => {},
        onReload,
      },
      {
        join: async () => ({
          dataset: 'uni',
          branch: 'main',
          graph: null,
          entity: 'urn:item',
          ttlSeconds: 45,
          editors: [],
        }),
        leave: async () => {},
        stream: (_, _opts, emit, signal) => {
          send = emit;
          return new Promise<void>((resolve) =>
            signal.addEventListener('abort', () => resolve(), { once: true }),
          );
        },
      },
    );
    return {
      room,
      onReload,
      send: (ev: CoeditEvent) => send(ev),
      /** Settles a read of the head at `commit`, or as a failure. */
      settle: (commit: number | null) => {
        if (commit !== null) page.headCommit = commit;
        failed = commit === null;
        room.reconcileHead();
      },
    };
  }

  it.each([
    ['an older commit', 7, 1],
    ['the same commit', 8, 0],
    ['a newer commit', 9, 0],
    ['a failure', null, 1],
  ] as const)('after a read that settles on %s', async (_, commit, reloads) => {
    const r = open();
    try {
      r.send(snapshot(8));
      // the page says so whenever its state changes, also while the read is in flight
      r.room.reconcileHead();
      await vi.advanceTimersByTimeAsync(1_000);
      expect(r.onReload).not.toHaveBeenCalled();
      r.settle(commit);
      await vi.advanceTimersByTimeAsync(1_000);
      expect(r.onReload).toHaveBeenCalledTimes(reloads);
      // the snapshot is compared once, so a read that fails again is not repeated for it
      r.settle(null);
      await vi.advanceTimersByTimeAsync(1_000);
      expect(r.onReload).toHaveBeenCalledTimes(reloads);
    } finally {
      await r.room.stop();
    }
  });

  it('uses the newest snapshot and forgets it when the room stops', async () => {
    const r = open();
    try {
      r.send(snapshot(8));
      r.send(snapshot(9));
      r.settle(8);
      await vi.advanceTimersByTimeAsync(1_000);
      expect(r.onReload).toHaveBeenCalledTimes(1);
    } finally {
      await r.room.stop();
    }
    const stopped = open();
    stopped.send(snapshot(8));
    await stopped.room.stop();
    stopped.settle(7);
    expect(vi.getTimerCount()).toBe(0);
    expect(stopped.onReload).not.toHaveBeenCalled();
  });
});

describe('co-editing read access after admission', () => {
  const peer: CoeditEditor = {
    sessionId: 'other',
    user: 'Sam',
    displayName: 'Sam',
    mode: 'viewing',
    joinedAt: 1,
    lastSeen: 1,
  };
  const reply = {
    dataset: 'uni',
    branch: 'feat',
    graph: null,
    entity: 'urn:item',
    ttlSeconds: 45,
    editors: [peer],
  };
  afterEach(() => {
    vi.useRealTimers();
  });

  function open(post: (mode: string) => Promise<void>) {
    vi.useFakeTimers();
    const modes: string[] = [];
    const leave = vi.fn(async () => {});
    const onEditors = vi.fn();
    const onReload = vi.fn();
    const onStatus = vi.fn();
    const close = Promise.withResolvers<void>();
    let send: ((ev: CoeditEvent) => void) | undefined;
    let busy = false;
    const room = startCoeditRoom(
      {
        target: 'uni@feat',
        entity: reply.entity,
        graph: null,
        canEdit: true,
        drafting: true,
        getDisplayName: () => 'Alice',
        getFrameCommit: () => 1,
        ownCommits: new Set(),
        onEditors,
        onReload,
        onStatus,
      },
      {
        join: async (_, req) => {
          modes.push(req.mode!);
          await post(req.mode!);
          return reply;
        },
        leave,
        stream: async (_, _opts, emit, signal) => {
          if (busy) throw new ApiError(429, 'Stream capacity reached');
          const first = !send;
          send = emit;
          emit({ type: 'presence', action: 'snapshot', editors: [peer] });
          if (first) await close.promise;
          else
            await new Promise<void>((resolve) =>
              signal.addEventListener('abort', () => resolve(), { once: true }),
            );
        },
      },
    );
    return {
      room,
      modes,
      leave,
      onEditors,
      onReload,
      onStatus,
      send: (ev: CoeditEvent) => send!(ev),
      disconnect: () => {
        busy = true;
        close.resolve();
      },
      resume: () => {
        busy = false;
      },
    };
  }

  it('clears peers through stream backoff and waits for readmission before posting', async () => {
    const r = open(async () => {});
    try {
      await vi.advanceTimersByTimeAsync(0);
      expect(r.onEditors).toHaveBeenLastCalledWith([peer]);
      r.disconnect();
      await vi.advanceTimersByTimeAsync(0);
      expect.soft(r.onEditors).toHaveBeenLastCalledWith([]);
      await vi.advanceTimersByTimeAsync(46_000);
      expect(r.onEditors).toHaveBeenLastCalledWith([]);
      expect(r.modes).toEqual(['editing']);
      r.resume();
      await vi.advanceTimersByTimeAsync(15_000);
      expect(r.modes).toEqual(['editing', 'editing']);
      expect(r.onEditors).toHaveBeenLastCalledWith([peer]);
    } finally {
      await r.room.stop();
    }
  });

  it.each([
    [403, 403, ['editing', 'viewing']],
    [403, 404, ['editing', 'viewing']],
    [404, 403, ['editing']],
  ] as const)(
    'stops on editing %i and any subsequent viewing refusal %i',
    async (edit, view, expected) => {
      const r = open(async (mode) => {
        throw new ApiError(mode === 'editing' ? edit : view, 'Denied');
      });
      try {
        await vi.advanceTimersByTimeAsync(45_000);
        expect(r.modes).toEqual(expected);
        expect(r.onEditors).toHaveBeenLastCalledWith([]);
        expect(r.onStatus).toHaveBeenLastCalledWith(expect.any(String));
        expect(r.leave).toHaveBeenCalledTimes(1);
      } finally {
        await r.room.stop();
      }
    },
  );

  it('keeps a later viewing heartbeat and live updates when an editing refusal arrives late', async () => {
    const delayed = Promise.withResolvers<void>();
    const r = open(async (mode) => {
      if (mode === 'editing') await delayed.promise;
    });
    try {
      r.room.setDrafting(false);
      await vi.advanceTimersByTimeAsync(0);
      delayed.reject(new ApiError(403, 'Cannot edit'));
      await vi.advanceTimersByTimeAsync(0);
      expect(r.modes).toEqual(['editing', 'viewing']);
      r.send({
        type: 'delta',
        commit: 2,
        parentCommit: 1,
        graph: null,
        entity: reply.entity,
        added: [],
        removed: [],
        truncated: false,
      });
      await vi.advanceTimersByTimeAsync(200);
      expect(r.onReload).toHaveBeenCalledTimes(1);
      r.room.setDrafting(true);
      await vi.advanceTimersByTimeAsync(20_000);
      expect(r.modes.slice(1)).not.toContain('editing');
      expect(r.leave).not.toHaveBeenCalled();
      r.disconnect();
      await vi.advanceTimersByTimeAsync(0);
      r.resume();
      await vi.advanceTimersByTimeAsync(1500);
      expect(r.modes.at(-1)).toBe('viewing');
      expect(r.onEditors).toHaveBeenLastCalledWith([peer]);
    } finally {
      await r.room.stop();
    }
  });

  it('allows editing again after writability is restored and ignores the old refusal', async () => {
    const delayed = Promise.withResolvers<void>();
    let first = true;
    const r = open(async () => {
      if (first) {
        first = false;
        await delayed.promise;
      }
    });
    try {
      r.room.setCanEdit(false);
      r.room.setCanEdit(true);
      delayed.reject(new ApiError(403, 'Old edit grant'));
      await vi.advanceTimersByTimeAsync(20_000);
      expect(r.modes).toEqual(['editing', 'viewing', 'editing', 'editing']);
      expect(r.leave).not.toHaveBeenCalled();
    } finally {
      await r.room.stop();
    }
  });
});
