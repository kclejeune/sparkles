// Reactive state controller for the workbench change-requests route
// (ui/src/routes/workbench/change-requests/+page.svelte). Extracted so async
// interleavings (pagination vs. full refresh, delayed creation across filter or
// dataset navigation and newer selections) can be tested directly.
import { ApiError, errorMessage } from './api';
import { toasts } from './app.svelte';
import type { Lease } from './auth.svelte';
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

/** Whether `draft` still says what was sent. The first vocabulary is sent for none chosen. */
const sameDraft = (draft: Draft, sent: Draft) =>
  (draft.vocabulary || sent.vocabulary) === sent.vocabulary &&
  draft.source === sent.source &&
  draft.title === sent.title &&
  draft.description === sent.description &&
  draft.review === sent.review;

/** The review as it was typed when a decision was pressed. */
export type TypedReview = { text: string; head: number | undefined; gen: number };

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
  /** The access an action on `ds` runs under while `goesOn`, or null when there is none. */
  lease: (ds: string, goesOn: () => boolean) => Lease | null;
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
  lease: (_, goesOn) => ({
    stands: goesOn,
    mine: () => true,
    beforeSend: () => {
      if (!goesOn()) throw new Error('The page changed, so nothing was sent.');
    },
  }),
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
  /** Counts the reviews begun: each opened request and each caller starts with an empty one. */
  #reviewGen = 0;
  /** Whose requests of which dataset the page holds. */
  #owner: string | null = null;
  /** No caller is confirmed, or the reads wait after refusals, so the page reads nothing. */
  #suspended = false;

  constructor(deps: Partial<ChangeRequestsDeps> = {}) {
    this.#deps = { ...defaultDeps, ...deps };
  }

  get editable(): Vocabulary[] {
    return this.vocabularies.filter((v) => v.yourRoles.includes('editor'));
  }

  /**
   * Apply a change of the dataset, the filter or the caller, which retires every request in
   * flight. `caller` is null while nobody is confirmed: the page then keeps what it shows and
   * reads nothing until a caller is. The same caller goes on with the open request, and
   * another one starts over. Without `reads` a caller who lost access keeps nothing either, and
   * the page reads for them later.
   */
  async setContext(
    currentDs: string | null,
    currentFilter: StateFilter,
    caller: string | null = 'local',
    reads = true,
  ): Promise<void> {
    const sameView = this.ds === currentDs && this.filter === currentFilter;
    const owner = JSON.stringify([currentDs, caller]);
    const resumes = this.#suspended && sameView && owner === this.#owner;
    this.#suspended = caller === null || !reads;
    this.ds = currentDs;
    this.filter = currentFilter;
    this.#viewGen++;
    this.#listGen++;
    this.#detailGen++;
    this.#busyGen++;
    this.refreshing = false;
    this.loadingMore = false;
    this.busy = false;
    if (caller === null && sameView) return;
    if (resumes) {
      await Promise.all([this.refresh(false), this.open && this.#reload(this.open.id)]);
      return;
    }
    this.open = null;
    this.#clearReview();
    this.requests = [];
    this.next = null;
    this.partial = false;
    this.loadError = null;
    this.vocabularyError = null;
    if (caller === null) this.vocabularies = [];
    else if (owner !== this.#owner) {
      this.vocabularies = [];
      this.draft = emptyDraft();
      this.#createGen++;
      this.creating = false;
      this.#owner = owner;
    }
    await this.refresh(false);
  }

  /** The page closed: no answer changes it and nothing follows. */
  close(): void {
    void this.setContext(null, this.filter, null);
  }

  /** Read request `id` again, unless another one was chosen by the time it arrives. */
  async #reload(id: string): Promise<void> {
    if (!this.ds || this.#suspended) return;
    const gen = this.#detailGen;
    try {
      const loaded = await this.#deps.getRequest(this.ds, id);
      if (gen === this.#detailGen && this.open?.id === id) this.open = loaded;
    } catch (e) {
      if (gen !== this.#detailGen || this.open?.id !== id) return;
      // the caller may no longer read it, or it is gone
      if (e instanceof ApiError && (e.status === 403 || e.status === 404)) this.open = null;
      this.#deps.toastError('Could not read the change request again', e);
    }
  }

  async refresh(more = false): Promise<void> {
    if (!this.ds || this.#suspended) return;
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

  /**
   * Open `r`. With `keepReview` it is read again because a branch moved, and the review that
   * is being typed on it stays.
   */
  async show(r: ChangeRequest, { keepReview = false } = {}): Promise<void> {
    if (!this.ds || this.#suspended) return;
    const currentDs = this.ds;
    const gen = ++this.#detailGen;
    try {
      const loaded = await this.#deps.getRequest(currentDs, r.id);
      if (gen !== this.#detailGen || this.ds !== currentDs) return;
      const keeps = keepReview && this.open?.id === r.id;
      this.open = loaded;
      if (!keeps) this.#clearReview();
    } catch (e) {
      if (gen !== this.#detailGen || this.ds !== currentDs) return;
      this.#deps.toastError('Could not open the change request', e);
    }
  }

  #clearReview(): void {
    this.reviewBody = '';
    this.#reviewGen++;
  }

  /** What a decision pressed now sends, whatever is typed before it goes out. */
  typedReview(): TypedReview {
    return {
      text: this.reviewBody,
      head: this.open?.sourceHead ?? undefined,
      gen: this.#reviewGen,
    };
  }

  /**
   * Run `f` on the open request, then show it and the list as they are now. `sent` is the
   * review that `f` submits, if it does.
   */
  async act(
    f: (ds: string, r: ChangeRequest, beforeSend: () => void) => Promise<unknown>,
    done: string,
    { onMoved, sent }: { onMoved?: () => void; sent?: TypedReview } = {},
  ): Promise<void> {
    if (!this.ds || !this.open || this.busy) return;
    const currentDs = this.ds;
    const target = this.open;
    const viewAtStart = this.#viewGen;
    const lease = this.#deps.lease(currentDs, () => this.#viewGen === viewAtStart);
    if (!lease) return;
    const gen = ++this.#detailGen;
    const busyGen = ++this.#busyGen;
    this.busy = true;
    try {
      await f(currentDs, target, lease.beforeSend);
      if (lease.mine()) this.#deps.toastSuccess(done);
      // the sent review is done with, and one typed since then or never sent is not
      if (sent && this.#reviewGen === sent.gen && this.reviewBody === sent.text)
        this.#clearReview();
      if (!lease.stands()) return;
      if (this.open?.id === target.id) await this.#reload(target.id);
      if (lease.stands()) await this.refresh(false);
    } catch (e) {
      if (onMoved && e instanceof ApiError && e.code === 'head-moved') {
        if (gen === this.#detailGen && lease.stands() && this.open === target) {
          onMoved();
          await this.show(target, { keepReview: true });
        }
        return;
      }
      if (lease.mine()) this.#deps.toastError('The server refused', e);
    } finally {
      if (busyGen === this.#busyGen) {
        this.busy = false;
      }
    }
  }

  review(verdict: Verdict, sent = this.typedReview()): Promise<void> {
    return this.act(
      (d, r, beforeSend) =>
        this.#deps.reviewRequest(
          d,
          r.id,
          {
            verdict,
            body: sent.text.trim() || undefined,
            head: verdict === 'approve' ? sent.head : undefined,
          },
          beforeSend,
        ),
      verdict === 'approve' ? 'Approved' : verdict === 'changes' ? 'Changes asked' : 'Commented',
      { sent },
    );
  }

  move(status: RequestStatus, done: string): Promise<void> {
    return this.act(
      (d, r, beforeSend) => this.#deps.updateRequest(d, r.id, { status }, beforeSend),
      done,
    );
  }

  merge(target: number, onMoved: () => void): Promise<void> {
    return this.act(
      (d, r, beforeSend) => this.#deps.mergeRequest(d, r.id, { expect: { target } }, beforeSend),
      'Merged',
      { onMoved },
    );
  }

  async submit(): Promise<void> {
    if (!this.ds || this.creating) return;
    const currentDs = this.ds;
    const draft = this.draft;
    const sent = { ...draft, vocabulary: draft.vocabulary || this.editable[0]?.id || '' };
    const submitViewGen = this.#viewGen;
    const submitDetailGen = this.#detailGen;
    const owner = this.#owner;
    const lease = this.#deps.lease(currentDs, () => this.#owner === owner && this.ds === currentDs);
    if (!lease) return;
    const submitCreateGen = ++this.#createGen;
    this.creating = true;
    try {
      const r = await this.#deps.createRequest(
        currentDs,
        {
          vocabulary: sent.vocabulary,
          source: sent.source.trim(),
          title: sent.title.trim(),
          description: sent.description,
          review: sent.review,
        },
        lease.beforeSend,
      );
      if (lease.mine()) this.#deps.toastSuccess('Change request opened');
      // an opened request leaves no draft that would open it again, and one that was edited
      // or begun since then stays
      if (this.draft === draft && sameDraft(draft, sent)) this.draft = emptyDraft();
      if (this.#viewGen !== submitViewGen || !lease.stands()) return;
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
      if (lease.mine()) this.#deps.toastError('Could not open the change request', err);
    } finally {
      if (submitCreateGen === this.#createGen) {
        this.creating = false;
      }
    }
  }
}
