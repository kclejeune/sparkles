import { createContext } from 'svelte';
import { SvelteMap } from 'svelte/reactivity';
import * as api from './api';
import { toasts } from './app.svelte';
import { auth } from './auth.svelte';
import { MAIN, splitTarget } from './branches';
import { receiptSummary } from './commits';
import { hasReceiptFields } from './reviewed-revision';
import { fmtCount } from './format';
import { loadRaw, saveRaw } from './storage';
import { followLoad } from './tasks.svelte';
import {
  loadStage,
  newRequestId,
  partialUpload,
  patchProblem,
  patchType,
  queueFiles,
  selectedForUpload,
  snapshotUpload,
  tableProblem,
  uploadBasePreferenceKey,
  uploadSessionKey,
  uploadStage,
  type UploadDestination,
  type UploadEntry,
  type UploadStage,
} from './upload';

type UploadOutcome =
  | { kind: 'accepted'; count: number; summary: string; receipt?: api.Receipt }
  | { kind: 'rejected'; message: string }
  | { kind: 'unknown'; graph?: string; files: string[]; message: string };

function draftKey(target: string, destination: UploadDestination) {
  return JSON.stringify(
    destination === 'unreviewed' ? [target] : [target, destination.datasetId, destination.branchId],
  );
}

export class UploadDraft {
  queue = $state.raw<UploadEntry[]>([]);
  graph = $state('');
  base = $state('');
  key = $state('');
  mapping = $state<File | null>(null);
  dragging = $state(false);
  stage = $state.raw<UploadStage | null>(null);
  outcome = $state.raw<UploadOutcome | null>(null);
  retryAcknowledged = $state(false);
  controller: AbortController | null = null;
  needsRefresh = false;

  constructor(
    readonly target: string,
    readonly identity: string,
    readonly datasetId?: string,
  ) {
    const key = this.basePreferenceKey;
    this.base = key ? (loadRaw(key) ?? '') : '';
  }

  get basePreferenceKey() {
    return uploadBasePreferenceKey(auth.who, splitTarget(this.target).name, this.datasetId);
  }

  get tables() {
    return { base: this.base, key: this.key, mapping: this.mapping };
  }

  get files() {
    return this.queue.filter(selectedForUpload).map(({ file }) => file);
  }

  get pendingDecisions() {
    return this.queue.some((entry) => entry.decision === 'review');
  }

  reviewedHead = $state<number | null>(null);
  needsCheck = $state(false);

  needsReview(destination: UploadDestination) {
    return (
      destination !== 'unreviewed' &&
      this.queue.length > 0 &&
      this.reviewedHead !== destination.head
    );
  }

  get blocked() {
    return this.outcome?.kind === 'unknown' && !this.retryAcknowledged;
  }

  discard() {
    this.controller?.abort();
    this.controller = null;
    this.queue = [];
    this.graph = '';
    this.base = '';
    this.key = '';
    this.mapping = null;
    this.stage = null;
    this.outcome = null;
    this.retryAcknowledged = false;
    this.needsRefresh = false;
  }
}

class UploadDrafts {
  #drafts = new SvelteMap<string, UploadDraft>();
  // The same name can refer to a replacement while a previous request is still in flight.
  #latest = new Map<string, string>();
  #nextId = 0;
  #toastOwner = Symbol();

  constructor(
    private readonly session: string | null,
    private readonly currentSession: () => string | null,
  ) {}

  get(target: string, destination: UploadDestination) {
    return this.#drafts.get(draftKey(target, destination));
  }

  hasIdentifiedDraft(name: string) {
    for (const draft of this.#drafts.values())
      if (draft.datasetId && splitTarget(draft.target).name === name) return true;
    return false;
  }

  previous(target: string, current: UploadDraft | null | undefined) {
    for (const draft of this.#drafts.values()) {
      if (
        draft.target === target &&
        draft !== current &&
        (draft.queue.length || draft.outcome || draft.stage)
      )
        return draft;
    }
  }

  ensure(target: string, destination: UploadDestination) {
    if (this.session == null || this.session !== this.currentSession()) return;
    const id = draftKey(target, destination);
    const previous = this.#latest.get(target);
    this.#latest.set(target, id);
    let draft = this.#drafts.get(id);
    if (!draft) {
      const owner = destination === 'unreviewed' ? undefined : destination.datasetId;
      draft = new UploadDraft(target, id, owner);
      if (destination !== 'unreviewed') draft.reviewedHead = destination.head;
      this.#drafts.set(id, draft);
    }
    if (destination !== 'unreviewed') {
      if ((previous && previous !== id) || draft.needsCheck || draft.needsReview(destination))
        draft.reviewedHead = null;
      else if (!draft.queue.length && draft.reviewedHead !== null)
        draft.reviewedHead = destination.head;
    }
    draft.needsCheck = false;
  }

  clear() {
    for (const draft of this.#drafts.values()) draft.discard();
    this.#drafts.clear();
    this.#latest.clear();
    toasts.dismissOwned(this.#toastOwner);
  }

  #owns(draft: UploadDraft) {
    return this.session === this.currentSession() && this.#drafts.get(draft.identity) === draft;
  }

  /** The existing transport can be stopped even while its destination is being checked. */
  activeTransfer(target: string) {
    let draft: UploadDraft | undefined;
    for (const entry of this.#drafts.values()) {
      if (entry.target === target && entry.stage) {
        draft = entry;
        break;
      }
    }
    if (!draft?.stage || !draft.controller || !this.#owns(draft)) return;
    const controller = draft.controller;
    return {
      stage: draft.stage,
      stop: () => {
        if (this.#owns(draft) && draft.controller === controller) controller.abort();
      },
    };
  }

  addFiles(draft: UploadDraft, list: FileList) {
    // A running request owns only its snapshot. Later additions belong to the next batch.
    if (!this.#owns(draft)) return;
    draft.queue = queueFiles(draft.queue, list, this.#nextId);
    this.#nextId += list.length;
  }

  async submit(draft: UploadDraft, reviewed: UploadDestination) {
    const destination = splitTarget(draft.target);
    if (
      !this.#owns(draft) ||
      this.get(draft.target, reviewed) !== draft ||
      (reviewed === 'unreviewed'
        ? destination.branch !== MAIN || this.hasIdentifiedDraft(destination.name)
        : !reviewed.supported) ||
      draft.needsCheck ||
      draft.needsReview(reviewed) ||
      this.activeTransfer(draft.target) ||
      draft.blocked ||
      draft.pendingDecisions ||
      !auth.can(destination.name, 'write')
    )
      return;
    const batch = snapshotUpload(draft.target, draft.queue, draft.graph, draft.tables, reviewed);
    if (
      !batch.files.length ||
      tableProblem(batch.files, draft.tables) ||
      patchProblem(batch.files, draft.graph, reviewed)
    )
      return;
    const patch = batch.files.find((file) => patchType(file.name));
    const baseKey = batch.tables ? draft.basePreferenceKey : null;
    if (baseKey) saveRaw(baseKey, batch.tables?.base?.trim() || null);

    const controller = new AbortController();
    const current = () => this.#owns(draft) && draft.controller === controller;
    const unknown = (message: string): UploadOutcome => ({
      kind: 'unknown',
      message,
      graph: batch.graph,
      files: batch.files.map((file) => file.name),
    });
    const count = batch.files.length;
    draft.stage = { kind: 'indeterminate' };
    draft.outcome = null;
    draft.retryAcknowledged = false;
    draft.controller = controller;
    draft.dragging = false;
    const requestId = newRequestId();
    const load = {
      requestId,
      dataset: destination.name,
      branch: destination.branch,
      branchId: batch.destination === 'unreviewed' ? undefined : batch.destination.branchId,
    };
    const unfollow = followLoad(load, (task) => {
      if (current() && !controller.signal.aborted) draft.stage = loadStage(task);
    });
    try {
      const res =
        patch && batch.destination !== 'unreviewed'
          ? await api.uploadPatch(batch.target, patch, batch.destination, controller.signal)
          : await api.upload(batch.target, batch.files, {
              revision: batch.destination,
              graph: batch.graph,
              tables: batch.tables,
              requestId,
              onProgress: (progress) => {
                const sending =
                  draft.stage?.kind === 'indeterminate' || draft.stage?.kind === 'sending';
                if (current() && !controller.signal.aborted && sending) {
                  draft.stage = uploadStage(progress);
                }
              },
              onUploadComplete: () => {
                if (current() && !controller.signal.aborted && draft.stage?.kind !== 'loading')
                  draft.stage = { kind: 'waiting' };
              },
              signal: controller.signal,
            });
      if (!current()) return;
      const result = typeof res === 'object' ? res : {};
      const quads = result.quadCount ?? result.tripleCount ?? result.count;
      const receipt = batch.destination === 'unreviewed' ? undefined : result.receipt;
      if (
        batch.destination === 'unreviewed'
          ? quads == null || !Number.isSafeInteger(quads) || quads < 0 || result.receipt
          : !receipt
      ) {
        draft.outcome = unknown('The upload response could not be verified.');
        return;
      }
      const tables = result.tables ?? [];
      const rows = tables.reduce((sum, table) => sum + (table.rows ?? 0), 0);
      const summary = [
        receipt ? receiptSummary(receipt) : quads != null ? fmtCount(quads, 'quad') + ' added' : '',
        result.aborted ? 'The patch aborts itself' : '',
        batch.graph ? `Target graph ${batch.graph}` : '',
        tables.length ? `${fmtCount(rows, 'row')} from ${fmtCount(tables.length, 'table')}` : '',
      ]
        .filter(Boolean)
        .join(' · ');

      draft.queue = draft.queue.filter(({ id }) => !batch.ids.has(id));
      if (batch.tables?.mapping) draft.mapping = null;
      draft.needsRefresh = true;
      draft.outcome = { kind: 'accepted', count, summary, receipt };
      if (this.#latest.get(draft.target) !== draft.identity) return;
      toasts.push(
        'success',
        `Uploaded ${fmtCount(count, 'file')} to ${destination.name} · ${destination.branch}`,
        summary || undefined,
        undefined,
        undefined,
        this.#toastOwner,
      );
    } catch (e) {
      if (!current()) return;
      if (e instanceof api.ApiError && e.status === 401) await auth.unauthorized();
      if (!current()) return;
      // A lost response, including a gateway timeout, can arrive after the server commits.
      const refusal =
        e instanceof api.ApiError && e.body && !hasReceiptFields(e.body) && !partialUpload(e.body);
      if (
        refusal &&
        batch.destination !== 'unreviewed' &&
        ((e.status === 412 && e.code === 'precondition-failed') ||
          (e.status === 404 && e.code === 'no-such-branch'))
      ) {
        draft.needsCheck = true;
        draft.reviewedHead = null;
        draft.outcome = {
          kind: 'rejected',
          message:
            e.status === 412
              ? 'The reviewed branch or head changed. Check the destination and review it again.'
              : 'The reviewed branch is unavailable. Check the destination and review it again.',
        };
        return;
      }
      const rejected =
        refusal &&
        typeof e.body?.error === 'string' &&
        e.status >= 400 &&
        e.status < 500 &&
        (![404, 408, 412].includes(e.status) || e.code === 'prev-mismatch');
      const message = controller.signal.aborted
        ? 'The upload request was interrupted.'
        : api.errorMessage(e);
      draft.outcome = rejected ? { kind: 'rejected', message } : unknown(message);
    } finally {
      unfollow();
      if (current()) {
        draft.stage = null;
        draft.controller = null;
      }
    }
  }
}

const [useUploadDrafts, setUploadDrafts] = createContext<() => UploadDrafts>();
export { useUploadDrafts };

/** Keep drafts for this document and its active principal, including outside dataset routes. */
export function provideUploadDrafts() {
  const session = $derived(uploadSessionKey(auth.who));
  const drafts = $derived(new UploadDrafts(session, () => session));
  setUploadDrafts(() => drafts);
  $effect(() => {
    const active = drafts;
    const clear = () => active.clear();
    window.addEventListener('pagehide', clear);
    return () => {
      window.removeEventListener('pagehide', clear);
      clear();
    };
  });
}
