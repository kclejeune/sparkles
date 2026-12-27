// Interleaving async tests for the change-requests workbench page controller
// (Astra r2 P2 #9, P2 #10; Neon r2 P3 #2).
import { describe, expect, it, vi } from 'vitest';
import { ApiError } from './api';
import type { ChangeRequest, ChangeRequestList, Vocabulary } from './change-requests';
import { ChangeRequestsPageState } from './change-requests-page.svelte';

function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const vocab = (id = 'onto', dataset = 'ds'): Vocabulary => ({
  id,
  title: 'Onto',
  dataset,
  branch: 'main',
  branchId: 'b-main',
  graphs: [],
  editors: ['user:ed'],
  reviewers: ['user:rev'],
  approvers: ['user:app'],
  requiredApprovals: 1,
  revision: 1,
  created: { by: 'user:alice', at: '2026-01-01T00:00:00.000Z' },
  modified: { by: 'user:alice', at: '2026-01-01T00:00:00.000Z' },
  yourRoles: ['editor', 'reviewer', 'approver'],
});

const req = (id: string, over: Partial<ChangeRequest> = {}): ChangeRequest => ({
  id,
  vocabulary: 'onto',
  dataset: 'ds',
  source: 'dev',
  sourceId: 's',
  sourceHead: 4,
  sourceGone: false,
  target: 'main',
  targetId: 't',
  title: `CR ${id}`,
  description: '',
  author: 'user:ed',
  created: '2026-01-01T00:00:00.000Z',
  updated: '2026-01-01T00:00:00.000Z',
  status: 'review',
  state: 'review',
  approvals: { approvedBy: [], changesBy: [], required: 1, approved: false },
  merging: false,
  yourRoles: ['editor', 'reviewer', 'approver'],
  eventCount: 1,
  ...over,
});

describe('ChangeRequestsPageState', () => {
  it('a late head-moved refusal cannot invalidate a different review', async () => {
    const pending = deferred<unknown>();
    const mergeRequest = vi.fn(() => pending.promise);
    const invalidate = vi.fn();
    const ctrl = new ChangeRequestsPageState({
      mergeRequest,
      getRequest: async (_, id) => req(id),
      listVocabularies: async () => ({ vocabularies: [vocab()] }),
      listRequests: async () => ({ changeRequests: [], next: null, partial: false }),
    });
    await ctrl.setContext('ds', 'open');
    await ctrl.show(req('first'));
    const merging = ctrl.merge(0, invalidate);
    expect(mergeRequest).toHaveBeenCalledWith(
      'ds',
      'first',
      { expect: { target: 0 } },
      expect.any(Function),
    );
    await ctrl.show(req('second'));
    pending.reject(new ApiError(409, 'Moved', { code: 'head-moved' }));
    await merging;
    expect(invalidate).not.toHaveBeenCalled();
    expect(ctrl.open?.id).toBe('second');
  });

  it('resets loadingMore when a full refresh supersedes an in-flight More fetch', async () => {
    const delayedMore = deferred<ChangeRequestList>();
    let listCall = 0;
    const listRequests = vi.fn(async (_ds: string, f?: { after?: string }) => {
      listCall++;
      if (f?.after === 'r1' && listCall === 2) {
        return delayedMore.promise;
      }
      if (f?.after === 'r1-new') {
        return { changeRequests: [req('r2-new')], next: null, partial: false };
      }
      if (listCall === 1) {
        return { changeRequests: [req('r1')], next: 'r1', partial: false };
      }
      return { changeRequests: [req('r1-new')], next: 'r1-new', partial: false };
    });

    const ctrl = new ChangeRequestsPageState({
      listVocabularies: vi.fn(async () => ({ vocabularies: [vocab()] })),
      listRequests,
      getRequest: vi.fn(async (_ds, id) => req(id)),
      reviewRequest: vi.fn(async (_ds, id) => req(id)),
      toastSuccess: vi.fn(),
      toastError: vi.fn(),
    });

    await ctrl.setContext('ds', 'open');
    await ctrl.show(req('r1'));
    expect(ctrl.loadingMore).toBe(false);
    expect(ctrl.next).toBe('r1');

    // Start More (generation G), leaving it pending.
    const morePromise = ctrl.refresh(true);
    expect(ctrl.loadingMore).toBe(true);

    // An action triggers a full refresh (generation G+1) in the same dataset and filter.
    await ctrl.review('comment');
    expect(ctrl.loadingMore).toBe(false);
    expect(ctrl.requests.map((r) => r.id)).toEqual(['r1-new']);
    expect(ctrl.next).toBe('r1-new');

    // Now the stale More response arrives: it must not overwrite the new list or stick loadingMore.
    delayedMore.resolve({ changeRequests: [req('r-stale')], next: null, partial: false });
    await morePromise;
    expect(ctrl.loadingMore).toBe(false);
    expect(ctrl.requests.map((r) => r.id)).toEqual(['r1-new']);

    // Clicking More on the new generation still works.
    await ctrl.refresh(true);
    expect(ctrl.loadingMore).toBe(false);
    expect(ctrl.requests.map((r) => r.id)).toEqual(['r1-new', 'r2-new']);
  });

  it('ignores a delayed create completion after switching filters', async () => {
    const delayedCreate = deferred<ChangeRequest>();
    const getRequest = vi.fn(async (_ds: string, id: string) => req(id));

    const ctrl = new ChangeRequestsPageState({
      listVocabularies: vi.fn(async () => ({ vocabularies: [vocab()] })),
      listRequests: vi.fn(async () => ({ changeRequests: [], next: null, partial: false })),
      getRequest,
      createRequest: vi.fn(() => delayedCreate.promise),
      toastSuccess: vi.fn(),
      toastError: vi.fn(),
    });

    await ctrl.setContext('ds', 'open');
    ctrl.draft = {
      vocabulary: 'onto',
      source: 'dev',
      title: 'Delayed CR',
      description: 'desc',
      review: true,
    };

    const submitPromise = ctrl.submit();
    // User switches filter to merged while creation is pending.
    await ctrl.setContext('ds', 'merged');
    expect(ctrl.open).toBeNull();

    // Late create completion must not reopen detail in the merged filter view.
    delayedCreate.resolve(req('created-1'));
    await submitPromise;
    expect(ctrl.open).toBeNull();
    expect(getRequest).not.toHaveBeenCalled();
  });

  it('ignores a delayed create completion after leaving and returning to the same dataset', async () => {
    const delayedCreate = deferred<ChangeRequest>();
    const getRequest = vi.fn(async (_ds: string, id: string) => req(id));

    const ctrl = new ChangeRequestsPageState({
      listVocabularies: vi.fn(async (ds: string) => ({ vocabularies: [vocab('onto', ds)] })),
      listRequests: vi.fn(async () => ({ changeRequests: [req('existing')], next: null })),
      getRequest,
      createRequest: vi.fn(() => delayedCreate.promise),
      toastSuccess: vi.fn(),
      toastError: vi.fn(),
    });

    await ctrl.setContext('ds', 'open');
    ctrl.draft = {
      vocabulary: 'onto',
      source: 'dev',
      title: 'First draft',
      description: '',
      review: true,
    };

    const submitPromise = ctrl.submit();
    // Navigate away to another dataset and return to `ds`, starting a brand new draft.
    await ctrl.setContext('other', 'open');
    await ctrl.setContext('ds', 'open');
    ctrl.draft = {
      vocabulary: 'onto',
      source: 'dev2',
      title: 'Second draft',
      description: 'keep me',
      review: false,
    };
    await ctrl.show(req('existing'));

    delayedCreate.resolve(req('created-late'));
    await submitPromise;

    // Neither the new draft nor the newer selection may be clobbered.
    expect(ctrl.draft.title).toBe('Second draft');
    expect(ctrl.draft.description).toBe('keep me');
    expect(ctrl.open?.id).toBe('existing');
  });

  it('does not replace a newer selection made while create or its refresh is pending', async () => {
    const delayedCreate = deferred<ChangeRequest>();
    const getRequest = vi.fn(async (_ds: string, id: string) => req(id));

    const ctrl = new ChangeRequestsPageState({
      listVocabularies: vi.fn(async () => ({ vocabularies: [vocab()] })),
      listRequests: vi.fn(async () => ({
        changeRequests: [req('other-cr'), req('created-2')],
        next: null,
      })),
      getRequest,
      createRequest: vi.fn(() => delayedCreate.promise),
      toastSuccess: vi.fn(),
      toastError: vi.fn(),
    });

    await ctrl.setContext('ds', 'open');
    ctrl.draft = {
      vocabulary: 'onto',
      source: 'dev',
      title: 'New CR',
      description: '',
      review: true,
    };

    const submitPromise = ctrl.submit();
    // User selects another request in the same view before creation finishes.
    await ctrl.show(req('other-cr'));
    expect(ctrl.open?.id).toBe('other-cr');

    delayedCreate.resolve(req('created-2'));
    await submitPromise;

    // Draft cleared and list refreshed in the same view, but the user's selection stays.
    expect(ctrl.draft.title).toBe('');
    expect(ctrl.open?.id).toBe('other-cr');
  });

  it('suspends More during an in-flight full refresh so the previous cursor is never reused', async () => {
    const delayedFullRefresh = deferred<ChangeRequestList>();
    const afterArgs: (string | undefined)[] = [];
    let call = 0;
    const listRequests = vi.fn(async (_ds: string, f?: { after?: string }) => {
      call++;
      afterArgs.push(f?.after);
      if (call === 1) {
        return { changeRequests: [req('r1')], next: 'cursor-old', partial: false };
      }
      if (call === 2) {
        return delayedFullRefresh.promise;
      }
      if (f?.after === 'cursor-fresh') {
        return { changeRequests: [req('r2-fresh')], next: null, partial: false };
      }
      return { changeRequests: [req('r1'), req('r-obsolete')], next: null, partial: false };
    });

    const ctrl = new ChangeRequestsPageState({
      listVocabularies: vi.fn(async () => ({ vocabularies: [vocab()] })),
      listRequests,
      toastSuccess: vi.fn(),
      toastError: vi.fn(),
    });

    await ctrl.setContext('ds', 'open');
    expect(ctrl.refreshing).toBe(false);
    expect(ctrl.next).toBe('cursor-old');

    // Start a full refresh; while it is in flight, clicking More must be ignored rather
    // than dispatching with the stale `cursor-old` under the new list generation.
    const refreshPromise = ctrl.refresh(false);
    expect(ctrl.refreshing).toBe(true);
    await ctrl.refresh(true);
    expect(ctrl.loadingMore).toBe(false);
    expect(afterArgs).toEqual([undefined, undefined]);

    // When the full refresh lands with the fresh first page and cursor, pagination resumes
    // cleanly against the new cursor without duplicate or obsolete rows.
    delayedFullRefresh.resolve({
      changeRequests: [req('r1-fresh')],
      next: 'cursor-fresh',
      partial: false,
    });
    await refreshPromise;
    expect(ctrl.refreshing).toBe(false);
    expect(ctrl.requests.map((r) => r.id)).toEqual(['r1-fresh']);
    expect(ctrl.next).toBe('cursor-fresh');

    await ctrl.refresh(true);
    expect(afterArgs).toEqual([undefined, undefined, 'cursor-fresh']);
    expect(ctrl.requests.map((r) => r.id)).toEqual(['r1-fresh', 'r2-fresh']);
  });
});

it('keeps requests available when vocabulary discovery fails and distinguishes a successful empty retry', async () => {
  const ctrl = new ChangeRequestsPageState({
    listVocabularies: vi
      .fn()
      .mockRejectedValueOnce(new Error('discovery offline'))
      .mockResolvedValue({ vocabularies: [] }),
    listRequests: async () => ({ changeRequests: [req('available')], next: null, partial: false }),
  });
  await ctrl.setContext('ds', 'open');
  expect(ctrl.vocabularyError).toContain('discovery offline');
  expect(ctrl.requests).toHaveLength(1);
  await ctrl.refresh();
  expect(ctrl.vocabularyError).toBeNull();
  expect(ctrl.vocabularies).toEqual([]);
});
