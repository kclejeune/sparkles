import { describe, expect, it } from 'vitest';
import { ApiError } from './api';
import {
  classifyRemoteEntityUpdate,
  coeditStreamErrorAction,
  editorInitials,
  nextCoeditAction,
  otherEditors,
  parseCoeditConflict,
  retainDraftRows,
  stableRowKeys,
  writeCoeditOpts,
  type CoeditEditor,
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

  it('filters out the current session', () => {
    expect(otherEditors(editors, 's1').map((e) => e.sessionId)).toEqual(['s2']);
  });

  it('computes clean initials', () => {
    expect(editorInitials('Alice Smith')).toBe('AS');
    expect(editorInitials('bob')).toBe('BO');
    expect(editorInitials('  ')).toBe('?');
  });
});
