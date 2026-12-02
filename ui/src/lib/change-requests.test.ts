import { describe, expect, it } from 'vitest';
import {
  actions,
  approvalText,
  eventText,
  hasMore,
  identityOf,
  stateLabel,
  type ChangeRequest,
} from './change-requests';

const request = (over: Partial<ChangeRequest> = {}): ChangeRequest => ({
  id: 'r1',
  vocabulary: 'onto',
  dataset: 'ds',
  source: 'dev',
  sourceId: 's',
  sourceHead: 4,
  sourceGone: false,
  target: 'main',
  targetId: 't',
  title: 'Add C',
  description: '',
  author: 'user:ed',
  created: '2026-01-01T00:00:00.000Z',
  updated: '2026-01-01T00:00:00.000Z',
  status: 'review',
  state: 'review',
  approvals: { approvedBy: [], changesBy: [], required: 1, approved: false },
  merging: false,
  yourRoles: [],
  eventCount: 1,
  ...over,
});

describe('change requests', () => {
  it('labels states and approvals', () => {
    expect(stateLabel('review')).toBe('In review');
    expect(
      approvalText({ approvedBy: ['user:a'], changesBy: [], required: 2, approved: false }),
    ).toBe('1 of 2 approvals');
    expect(
      approvalText({ approvedBy: [], changesBy: ['user:r'], required: 1, approved: false }),
    ).toBe('0 of 1 approval, changes asked by user:r');
  });

  it('offers approvers merge only once approved, and never self-approval', () => {
    const approver = request({ yourRoles: ['reviewer', 'approver'] });
    expect(actions(approver, 'user:app').approve).toBe(true);
    expect(actions(approver, 'user:app').merge).toBe(false);
    expect(actions({ ...approver, state: 'approved' }, 'user:app').merge).toBe(true);
    expect(actions({ ...approver, state: 'approved', merging: true }, 'user:app').merge).toBe(
      false,
    );
    const own = request({ yourRoles: ['editor', 'reviewer', 'approver'] });
    expect(actions(own, 'user:ed').approve).toBe(false);
    expect(actions(own, 'user:ed').author).toBe(true);
  });

  it('offers nothing on a closed request, and only comments on a draft', () => {
    const merged = request({ status: 'merged', state: 'merged', yourRoles: ['approver'] });
    expect(Object.values(actions(merged, 'user:app')).some(Boolean)).toBe(false);
    const draft = request({ status: 'draft', state: 'draft', yourRoles: ['reviewer'] });
    expect(actions(draft, 'user:rev').review).toBe(false);
    expect(actions(draft, 'user:rev').comment).toBe(true);
  });

  it('describes history entries', () => {
    expect(eventText({ kind: 'review', by: 'user:a', at: '', verdict: 'approve', head: 3 })).toBe(
      'user:a approved at commit 3',
    );
    expect(eventText({ kind: 'merged', by: 'user:a', at: '', head: 3, commit: 9 })).toBe(
      'user:a merged source commit 3 as commit 9',
    );
    expect(eventText({ kind: 'status', by: 'user:e', at: '', status: 'rejected' })).toBe(
      'user:e moved it to rejected',
    );
  });

  it('names the caller as the server does', () => {
    const who = (principal: { kind: string; name?: string; owner?: string }) => ({
      authEnabled: true,
      principal,
    });
    expect(identityOf(who({ kind: 'user', name: 'bob' }))).toBe('user:bob');
    expect(identityOf(who({ kind: 'token', name: 't', owner: 'oidc:a@x' }))).toBe('oidc:a@x');
    expect(identityOf(who({ kind: 'anonymous', name: 'anonymous' }))).toBe(null);
    expect(identityOf(who({ kind: 'local' }))).toBe('local');
  });

  it('lets a former-editor author comment and disables approve when unreadable or headless', () => {
    const own = request({ yourRoles: [] });
    expect(actions(own, 'user:ed').comment).toBe(true);
    expect(actions(own, 'user:ed').author).toBe(false);
    const unreadable = request({
      yourRoles: ['approver'],
      unreadable: true,
      sourceHead: null,
    });
    expect(actions(unreadable, 'user:app').approve).toBe(false);
    const headless = request({ yourRoles: ['approver'], sourceHead: null });
    expect(actions(headless, 'user:app').approve).toBe(false);
  });

  it('recognises pagination cursors even on empty partial pages', () => {
    expect(hasMore('r1')).toBe(true);
    expect(hasMore(null)).toBe(false);
  });
});
