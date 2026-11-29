import { describe, expect, it } from 'vitest';
import { ApiError } from './api';
import {
  classifyRemoteEntityUpdate,
  editorInitials,
  otherEditors,
  parseCoeditConflict,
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
      },
    });
    const parsed = parseCoeditConflict(err);
    expect(parsed).not.toBeNull();
    expect(parsed?.baseCommit).toBe(2);
    expect(parsed?.headCommit).toBe(3);
    expect(parsed?.conflicts).toHaveLength(1);
    expect(parsed?.conflicts[0].kind).toBe('axiom-removed-remotely');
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
