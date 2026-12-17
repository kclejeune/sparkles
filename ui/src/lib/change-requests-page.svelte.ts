// Reactive state controller for the workbench change-requests route
// (ui/src/routes/workbench/change-requests/+page.svelte). Extracted so async
// interleavings (pagination vs. full refresh, delayed creation across filter or
// dataset navigation and newer selections) can be tested directly.
import { ApiError, errorMessage } from './api';
import { toasts } from './app.svelte';
import {
  createRequest,
  getRequest,
  hasMore,
  listRequests,
  listVocabularies,
  mergeRequest,
  reviewRequest,
  updateRequest,
  type ChangeRequest,
  type RequestStatus,
  type StateFilter,
  type Verdict,
  type Vocabulary,
} from './change-requests';

export type Draft = {
  vocabulary: string;
  source: string;
  title: string;
  description: string;
  review: boolean;
};

export const emptyDraft = (): Draft => ({
  vocabulary: '',
  source: '',
  title: '',
  description: '',
  review: true,
});

export type ChangeRequestsDeps = {
  listVocabularies: typeof listVocabularies;
  listRequests: typeof listRequests;
  getRequest: typeof getRequest;
  createRequest: typeof createRequest;
  updateRequest: typeof updateRequest;
  reviewRequest: typeof reviewRequest;
  mergeRequest: typeof mergeRequest;
  toastSuccess: (message: string) => void;
  toastError: (title: string, err: unknown) => void;
};

const defaultDeps: ChangeRequestsDeps = {
  listVocabularies,
  listRequests,
  getRequest,
  createRequest,
  updateRequest,
  reviewRequest,
  mergeRequest,
  toastSuccess: (message) => toasts.push('success', message),
  toastError: (title, err) => toasts.error(title, err),
};

export class ChangeRequestsPageState {
  ds = $state<string | null>(null);
  filter = $state<StateFilter>('open');
  vocabularies = $state<Vocabulary[]>([]);
  requests = $state<ChangeRequest[]>([]);
  next = $state<string | null>(null);
  partial = $state(false);
  vocabularyError = $state<string | null>(null);
  loadError = $state<string | null>(null);
  open = $state<ChangeRequest | null>(null);
  busy = $state(false);
  refreshing = $state(false);
  loadingMore = $state(false);
  reviewBody = $state('');
  draft = $state<Draft>(emptyDraft());
  creating = $state(false);

  #deps: ChangeRequestsDeps;
  #listGen = 0;
  #detailGen = 0;
  #viewGen = 0;
  #createGen = 0;
  #busyGen = 0;
  #prevDs: string | null = null;

  constructor(deps: Partial<ChangeRequestsDeps> = {}) {
    this.#deps = { ...defaultDeps, ...deps };
  }

  get editable(): Vocabulary[] {
    return this.vocabularies.filter((v) => v.yourRoles.includes('editor'));
  }

  /** Apply a dataset or filter change, invalidating every in-flight view request. */
  setContext(currentDs: string | null, currentFilter: StateFilter): Promise<void> {
    this.ds = currentDs;
    this.filter = currentFilter;
    this.#viewGen++;
    this.#listGen++;
    this.#detailGen++;
    this.#busyGen++;
    this.open = null;
    this.reviewBody = '';
    this.requests = [];
    this.next = null;
    this.partial = false;
    this.loadError = null;
    this.vocabularyError = null;
    this.refreshing = false;
    this.loadingMore = false;
    this.busy = false;
    if (currentDs !== this.#prevDs) {
      this.vocabularies = [];
      this.draft = emptyDraft();
      this.#createGen++;
      this.creating = false;
      this.#prevDs = currentDs;
    }
    if (currentDs) {
      return this.refresh(false);
    }
    return Promise.resolve();
  }

  async refresh(more = false): Promise<void> {
    if (!this.ds) return;
    if (more) {
      if (this.refreshing || this.loadingMore || !hasMore(this.next)) return;
      this.loadingMore = true;
    } else {
      // A full refresh takes ownership of pagination state and suspends More until the
      // new first page supplies its cursor, so a superseded More never leaves the button
      // disabled and a click during refresh never reuses the previous page's cursor.
      this.refreshing = true;
      this.loadingMore = false;
    }
    const currentDs = this.ds;
    const currentFilter = this.filter;
    const after = more ? (this.next ?? undefined) : undefined;
    const gen = more ? this.#listGen : ++this.#listGen;
    try {
      const [v, l] = await Promise.allSettled([
        more
          ? Promise.resolve({ vocabularies: this.vocabularies })
          : this.#deps.listVocabularies(currentDs),
        this.#deps.listRequests(currentDs, { state: currentFilter, after }),
      ]);
      if (gen !== this.#listGen || this.ds !== currentDs || this.filter !== currentFilter) return;
      if (!more) {
        this.vocabularies = v.status === 'fulfilled' ? v.value.vocabularies : [];
        this.vocabularyError = v.status === 'rejected' ? errorMessage(v.reason) : null;
      }
      if (l.status === 'rejected') throw l.reason;
      this.requests = more ? [...this.requests, ...l.value.changeRequests] : l.value.changeRequests;
      this.next = l.value.next;
      this.partial = l.value.partial ?? false;
      this.loadError = null;
    } catch (e) {
      if (gen !== this.#listGen || this.ds !== currentDs || this.filter !== currentFilter) return;
      if (!more) {
        this.requests = [];
        this.next = null;
        this.partial = false;
      }
      this.loadError = errorMessage(e);
    } finally {
      if (gen === this.#listGen) {
        if (more) {
          this.loadingMore = false;
        } else {
          this.refreshing = false;
        }
      }
    }
  }

  async show(r: ChangeRequest): Promise<void> {
    if (!this.ds) return;
    const currentDs = this.ds;
    const gen = ++this.#detailGen;
    try {
      const loaded = await this.#deps.getRequest(currentDs, r.id);
      if (gen !== this.#detailGen || this.ds !== currentDs) return;
      this.open = loaded;
      this.reviewBody = '';
    } catch (e) {
      if (gen !== this.#detailGen || this.ds !== currentDs) return;
      this.#deps.toastError('Could not open the change request', e);
    }
  }

  /** Run `f` on the open request, then show it and the list as they are now. */
  async act(
    f: (ds: string, r: ChangeRequest) => Promise<unknown>,
    done: string,
    onMoved?: () => void,
  ): Promise<void> {
    if (!this.ds || !this.open) return;
    const currentDs = this.ds;
    const target = this.open;
    const viewAtStart = this.#viewGen;
    const gen = ++this.#detailGen;
    const busyGen = ++this.#busyGen;
    this.busy = true;
    try {
      await f(currentDs, target);
      this.#deps.toastSuccess(done);
      const reloaded = await this.#deps.getRequest(currentDs, target.id);
      if (gen !== this.#detailGen || this.#viewGen !== viewAtStart || this.ds !== currentDs) return;
      this.open = reloaded;
      this.reviewBody = '';
      await this.refresh(false);
    } catch (e) {
      if (onMoved && e instanceof ApiError && e.code === 'head-moved') {
        if (gen === this.#detailGen && this.#viewGen === viewAtStart && this.open === target) {
          onMoved();
          await this.show(target);
        }
        return;
      }
      this.#deps.toastError('The server refused', e);
    } finally {
      if (busyGen === this.#busyGen) {
        this.busy = false;
      }
    }
  }

  review(verdict: Verdict): Promise<void> {
    return this.act(
      (d, r) =>
        this.#deps.reviewRequest(d, r.id, {
          verdict,
          body: this.reviewBody.trim() || undefined,
          head: verdict === 'approve' ? (r.sourceHead ?? undefined) : undefined,
        }),
      verdict === 'approve' ? 'Approved' : verdict === 'changes' ? 'Changes asked' : 'Commented',
    );
  }

  move(status: RequestStatus, done: string): Promise<void> {
    return this.act((d, r) => this.#deps.updateRequest(d, r.id, { status }), done);
  }

  merge(target: number, onMoved: () => void): Promise<void> {
    return this.act(
      (d, r) => this.#deps.mergeRequest(d, r.id, { expect: { target } }),
      'Merged',
      onMoved,
    );
  }

  async submit(): Promise<void> {
    if (!this.ds) return;
    const currentDs = this.ds;
    const submitViewGen = this.#viewGen;
    const submitDetailGen = this.#detailGen;
    const submitCreateGen = ++this.#createGen;
    this.creating = true;
    try {
      const r = await this.#deps.createRequest(currentDs, {
        vocabulary: this.draft.vocabulary || this.editable[0]?.id || '',
        source: this.draft.source.trim(),
        title: this.draft.title.trim(),
        description: this.draft.description,
        review: this.draft.review,
      });
      if (this.#viewGen !== submitViewGen || this.ds !== currentDs) return;
      this.#deps.toastSuccess('Change request opened');
      this.draft = emptyDraft();
      await this.refresh(false);
      if (
        this.#viewGen !== submitViewGen ||
        this.#detailGen !== submitDetailGen ||
        this.ds !== currentDs
      ) {
        return;
      }
      await this.show(r);
    } catch (err) {
      this.#deps.toastError('Could not open the change request', err);
    } finally {
      if (submitCreateGen === this.#createGen) {
        this.creating = false;
      }
    }
  }
}
