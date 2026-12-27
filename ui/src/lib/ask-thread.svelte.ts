// The one live Ask thread of the app (C18 §6.2), which the drawer docked on any page and
// the page at /ui/ask both show, so "Open as page" only navigates. It runs each question
// as `POST /{ds}/ask` over server-sent events and folds the events into the thread's
// turns. A page lends its context with `useAskContext`, and the Query page attaches a
// sink so that each answer also opens in a query tab, as the Ask bar's did.

import { onMount } from 'svelte';
import * as api from './api';
import { RESULT_BYTES } from './query-stream';
import { reasoningPref } from './reasoning-pref.svelte';
import * as askApi from './ask-api';
import { MAIN, onBranch } from './branches';
import {
  askFailure as askFailureText,
  FIRST_STEP,
  loadAskPrefs,
  saveAskPrefs,
  type RunMode,
  type TabQuestion,
  type Turn,
} from './ask';
import {
  chipAbout,
  reduceTurn,
  threadContext,
  threadsFromRecords,
  turnFromRecord,
  turnKey,
  turnRevision,
  type AskContextChip,
  type AskTarget,
  type Thread,
  type ThreadSummary,
  type ThreadTurn,
} from './ask-thread';

/** The Query page's part in an ask: a tab that follows the turn's events. */
export interface AskSink {
  /**
   * What the request carries from the page: its state, branch, reasoning and row limit,
   * or null when the page's state is not valid, which asks nothing.
   */
  extras(): Partial<askApi.AskRequest> | null;
  /** A question starts; the returned consumer sees its events and its end. */
  begin(o: {
    question: string;
    context: Turn[];
    run: boolean;
    controller: AbortController;
  }): { on(e: askApi.AskEvent): void; end(error?: unknown): void } | null;
  /** Open a turn in a tab of the page, or its Save as example dialog. */
  open(o: {
    query: string;
    question: TabQuestion;
    save: boolean;
    result?: api.SparklesResult;
  }): void;
}

/** One thread per principal and dataset, so that a sign-in never shows another's. */
const STORE_KEY = (principal: string | null, ds: string) =>
  `sparkles.askThread:${JSON.stringify([principal ?? '', ds])}`;

function loadSession(principal: string | null, ds: string): Thread | null {
  try {
    const raw = globalThis.sessionStorage?.getItem(STORE_KEY(principal, ds));
    if (!raw) return null;
    const t = JSON.parse(raw) as Thread;
    if (!Array.isArray(t?.turns)) return null;
    // a reload stops what was running
    for (const turn of t.turns)
      if (turn.status === 'running') {
        turn.status = 'stopped';
        turn.step = undefined;
      }
    return t;
  } catch {
    return null;
  }
}

function saveSession(principal: string | null, ds: string, t: Thread) {
  try {
    // rows can be large: a reload shows them again with Show rows
    const slim = {
      ...t,
      turns: t.turns.map((x) =>
        x.result?.results
          ? { ...x, rowsDropped: true, result: { ...x.result, results: undefined } }
          : x,
      ),
    };
    globalThis.sessionStorage?.setItem(STORE_KEY(principal, ds), JSON.stringify(slim));
  } catch {
    /* ignore */
  }
}

class AskThreadState {
  /** Whether the drawer shows. */
  open = $state(false);
  /** The dataset the thread belongs to. */
  ds = $state<string | null>(null);
  thread = $state<Thread>({ turns: [] });
  /** What the page on screen lends, and whether its chip was removed. */
  pageContext = $state<AskContextChip | null>(null);
  /** The branch and state of the page on screen, with or without a chip. */
  pageTarget = $state<AskTarget | null>(null);
  chipRemoved = $state(false);
  /** The field's text, shared by the drawer and the page. */
  draft = $state('');
  /** What the server says about asking the dataset. */
  status = $state<askApi.AssistantStatus | null>(null);
  /** The run mode and the source of an answer. */
  mode = $state<RunMode>('preview');
  source = $state<askApi.AskMode>('auto');
  /** The history's threads, newest first, when the dataset keeps one. */
  history = $state<ThreadSummary[] | null>(null);
  historyError = $state<string | null>(null);
  /** The principal whose preferences apply. */
  #principal: string | null | undefined = undefined;
  #controller: AbortController | null = null;
  /**
   * Which person and dataset the state belongs to: a response that comes back after
   * either changed is dropped, so that one person's answers never land in another's.
   */
  #gen = 0;
  #selection = 0;
  #historyRequest = 0;
  #feedback = new WeakMap<ThreadTurn, symbol>();
  #reruns = new WeakMap<ThreadTurn, symbol>();
  deleting = $state(false);
  #failedDeletes = $state<Record<string, string[]>>({});
  get remaining() {
    const id = this.thread.id;
    const ids = id && Object.hasOwn(this.#failedDeletes, id) && this.#failedDeletes[id];
    return id && ids ? { id, ids } : null;
  }
  #sink: AskSink | null = null;
  /** Where the focus was before the drawer opened. */
  #returnFocus: (() => void) | null = null;
  /** The composer's field, to focus. */
  #focus: (() => void) | null = null;

  get chip(): AskContextChip | null {
    return this.chipRemoved ? null : this.pageContext;
  }
  get running(): boolean {
    return this.thread.turns.some((t) => t.status === 'running');
  }
  get runningTurn(): ThreadTurn | undefined {
    return this.thread.turns.find((t) => t.status === 'running');
  }
  get canAsk(): boolean {
    return !!this.status?.ask;
  }
  get model(): string | null {
    const d = this.status?.draft?.[0];
    return d ? `${d.provider} · ${d.model}` : null;
  }

  /** Follow the open dataset: its status, its thread of this tab and its history. */
  async setDataset(ds: string | null, principal: string | null) {
    const someoneElse = principal !== this.#principal;
    if (ds === this.ds && !someoneElse) return;
    this.stop();
    if (someoneElse) {
      this.#principal = principal;
      this.mode = loadAskPrefs(principal).mode;
    }
    // another dataset, or another person: nothing of the last one stays on screen
    this.#gen++;
    this.#selection++;
    this.#failedDeletes = {};
    this.deleting = false;
    this.ds = ds;
    this.status = null;
    this.history = null;
    this.historyError = null;
    this.draft = '';
    this.thread = (ds && loadSession(principal ?? null, ds)) || { turns: [] };
    if (!ds) return;
    const gen = this.#gen;
    try {
      const s = await askApi.assistantSettings(ds);
      if (gen === this.#gen) this.status = s?.status ?? null;
    } catch {
      if (gen === this.#gen) this.status = null;
    }
  }

  setMode(m: RunMode) {
    this.mode = m;
    const p = loadAskPrefs(this.#principal);
    saveAskPrefs(this.#principal, { ...p, mode: m });
  }

  bindFocus(f: (() => void) | null) {
    this.#focus = f;
  }

  focus() {
    this.#focus?.();
  }

  /** Open the drawer, optionally with a question to ask at once. */
  show(question?: string) {
    if (!this.open && typeof document !== 'undefined') {
      const el = document.activeElement;
      const input = el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement ? el : null;
      const start = input?.selectionStart,
        end = input?.selectionEnd,
        direction = input?.selectionDirection;
      const selection = document.getSelection();
      const range =
        selection?.rangeCount && el?.contains(selection.anchorNode)
          ? selection.getRangeAt(0).cloneRange()
          : null;
      this.#returnFocus = () => {
        if (!(el instanceof HTMLElement) || !el.isConnected) return;
        el.focus({ preventScroll: true });
        if (input && start != null && end != null)
          input.setSelectionRange(start, end, direction ?? undefined);
        else if (selection && range && el.contains(range.commonAncestorContainer)) {
          selection.removeAllRanges();
          selection.addRange(range);
        }
      };
    }
    this.open = true;
    if (question?.trim()) {
      this.draft = '';
      void this.ask(question.trim());
    } else queueMicrotask(() => this.focus());
  }

  close() {
    this.open = false;
    const el = this.#returnFocus;
    this.#returnFocus = null;
    if (el)
      queueMicrotask(() => {
        if (!this.open) el();
      });
  }

  /** The Query page attaches while it is mounted. */
  attach(sink: AskSink): () => void {
    this.#sink = sink;
    return () => {
      if (this.#sink === sink) this.#sink = null;
    };
  }
  get attached(): boolean {
    return this.#sink != null;
  }

  /** Hand a turn to the attached Query page; false when none is attached. */
  openInQuery(o: Parameters<AskSink['open']>[0]): boolean {
    if (!this.#sink) return false;
    this.#sink.open(o);
    return true;
  }

  #persist() {
    if (this.ds) saveSession(this.#principal ?? null, this.ds, this.thread);
  }

  newThread(draft = '') {
    this.#selection++;
    this.stop();
    this.thread = { turns: [] };
    this.chipRemoved = false;
    this.draft = draft;
    this.#persist();
    queueMicrotask(() => this.focus());
  }

  stop() {
    const turn = this.runningTurn;
    if (turn) {
      turn.status = 'stopped';
      turn.step = undefined;
      this.#persist();
    }
    this.#controller?.abort();
    this.#controller = null;
  }

  /**
   * Ask a question in the thread. `retry` asks an earlier turn again in place, for a
   * clarification, Try harder or another source.
   */
  async ask(
    question: string,
    o: {
      retry?: ThreadTurn;
      clarification?: { id: string; value: string };
      tryHarder?: string;
      mode?: askApi.AskMode;
    } = {},
  ) {
    const ds = this.ds;
    if (
      !ds ||
      !question.trim() ||
      this.deleting ||
      (o.retry && !this.thread.turns.includes(o.retry))
    )
      return;
    // the Query page's state, or the branch and state of the page on screen with the shared
    // reasoning mode; a retry keeps the mode of its turn; a state the
    // Query page cannot read asks nothing
    const chip = o.retry ? o.retry.chip : (this.chip ?? undefined);
    const extras: Partial<askApi.AskRequest> | null = o.retry
      ? {
          ...targetBody({ branch: o.retry.branch, at: turnRevision(o.retry) }),
          reasoning: o.retry.reasoning,
          reasoningProfile: o.retry.reasoningProfile,
          maxRows: o.retry.maxRows,
        }
      : this.#sink
        ? this.#sink.extras()
        : { ...targetBody(this.pageTarget), ...reasoningPref.body() };
    if (!extras) return;
    if (chip?.kind === 'commit') extras.at = `commit:${chip.commit}`;
    this.#selection++;
    this.stop();
    const earlier = o.retry
      ? this.thread.turns.slice(0, this.thread.turns.indexOf(o.retry))
      : this.thread.turns;
    const context =
      o.retry?.context ??
      threadContext(
        earlier.filter(
          (t) =>
            (t.branch ?? '') === (extras.branch ?? '') && (t.readAt ?? '') === (extras.at ?? ''),
        ),
        chip,
      );
    const run = o.retry?.run ?? this.mode === 'run';
    const summary = !!this.status?.summary;
    const turn: ThreadTurn = {
      key: turnKey(),
      run,
      context,
      reasoning: extras.reasoning,
      reasoningProfile: extras.reasoningProfile,
      maxRows: extras.maxRows,
      question,
      chip,
      status: 'running',
      step: FIRST_STEP,
      trail: [],
      at: new Date().toISOString(),
      ...(extras.branch ? { branch: extras.branch } : {}),
      ...(extras.at ? { readAt: extras.at } : {}),
    };
    if (o.retry) {
      const i = this.thread.turns.indexOf(o.retry);
      this.thread.turns[i] = turn;
    } else this.thread.turns.push(turn);
    // the state proxy of the turn
    const t = this.thread.turns.find((x) => x.key === turn.key)!;
    this.#persist();
    const controller = new AbortController();
    this.#controller = controller;
    const sink = o.retry
      ? null
      : (this.#sink?.begin({ question, context, run, controller }) ?? null);
    const mode = o.mode ?? (this.source === 'auto' ? undefined : this.source);
    const body: askApi.AskRequest = {
      ...extras,
      question,
      run,
      ...(context.length ? { context } : {}),
      ...(this.thread.id ? { thread: this.thread.id } : {}),
      ...(chipAbout(chip) ? { about: chipAbout(chip) } : {}),
      ...(chip?.kind === 'commit' ? { at: `commit:${chip.commit}` } : {}),
      ...(mode ? { mode } : {}),
      ...(o.clarification ? { clarification: o.clarification } : {}),
      ...(o.tryHarder ? { tryHarder: o.tryHarder } : {}),
    };
    let error: unknown;
    const gen = this.#gen;
    try {
      await askApi.askStream(
        ds,
        body,
        (e) => {
          if (gen !== this.#gen || this.#controller !== controller || controller.signal.aborted)
            return;
          reduceTurn(t, e, { run, summary });
          if (e.event === 'usage' && e.data.threadId && !this.thread.id)
            this.thread.id = e.data.threadId;
          sink?.on(e);
        },
        controller.signal,
      );
    } catch (e) {
      // whatever ends the stream of a question that was given up, it is no failure of it
      error = controller.signal.aborted ? controller.signal.reason : e;
      if (error instanceof DOMException && error.name === 'AbortError') {
        t.status = 'stopped';
      } else {
        const err = e instanceof api.ApiError ? e : null;
        t.failure = failureOf(err, e);
      }
    } finally {
      const current = gen === this.#gen && this.#controller === controller;
      if (current) this.#controller = null;
      if (t.status === 'running') t.status = t.failure ? 'failed' : 'done';
      t.step = undefined;
      sink?.end(error);
      if (current) {
        this.#persist();
        if (this.status?.historyDays) void this.loadHistory();
      }
    }
  }

  /** The history's threads. */
  async loadHistory() {
    const request = ++this.#historyRequest;
    const ds = this.ds;
    if (!ds || !this.status?.historyDays) {
      this.history = null;
      return;
    }
    const gen = this.#gen;
    try {
      const list = await askApi.askHistory(ds, undefined, { limit: 500 });
      if (gen === this.#gen && request === this.#historyRequest) {
        this.history = threadsFromRecords(list);
        this.historyError = null;
      }
    } catch (e) {
      if (gen === this.#gen && request === this.#historyRequest)
        this.historyError = api.errorMessage(e);
    }
  }

  /** Reopen a thread of the history, its turns from their stored answers. */
  async reopen(id: string) {
    const ds = this.ds;
    if (!ds || this.deleting) return;
    this.stop();
    const selection = ++this.#selection;
    try {
      const list = await askApi.askHistory(ds, undefined, { thread: id, limit: 1000 });
      if (selection !== this.#selection) return;
      if (list.some((r) => (r.thread ?? r.id) !== id))
        throw new Error('History returned another thread.');
      this.thread = { id, turns: list.map(turnFromRecord) };
      this.chipRemoved = true;
      this.draft = '';
      this.#persist();
    } catch (e) {
      if (selection === this.#selection) throw e;
    }
  }

  /** Retry only the IDs left in the confirmed set, never newer turns. */
  async deleteThread(id: string) {
    const ds = this.ds;
    if (!ds || this.deleting || this.thread.id !== id || this.running) return;
    const gen = this.#gen;
    const selection = ++this.#selection;
    this.deleting = true;
    try {
      let ids = this.remaining?.id === id ? this.remaining.ids : null;
      if (!ids) {
        const list = await askApi.askHistory(ds, undefined, { thread: id, limit: 1000 });
        if (selection !== this.#selection) return;
        if (list.some((r) => !r.id || (r.thread ?? r.id) !== id))
          throw new Error('History returned another thread.');
        ids = [...new Set(list.map((r) => r.id))];
      }
      const pending = new Set(ids);
      for (const record of ids) {
        if (gen !== this.#gen) return;
        try {
          await askApi.deleteAsk(ds, record);
          pending.delete(record);
        } catch (e) {
          if (e instanceof api.ApiError && e.status === 404) pending.delete(record);
        }
      }
      if (gen !== this.#gen) return;
      if (pending.size) this.#failedDeletes = { ...this.#failedDeletes, [id]: [...pending] };
      else delete this.#failedDeletes[id];
      if (this.thread.id === id) {
        this.thread.turns = this.thread.turns.filter(
          (t) => !t.id || pending.has(t.id) || !ids.includes(t.id),
        );
        if (!this.thread.turns.length && !pending.size && selection === this.#selection)
          this.newThread(this.draft);
        else this.#persist();
      }
      await this.loadHistory();
    } finally {
      if (gen === this.#gen) this.deleting = false;
    }
  }

  async feedback(t: ThreadTurn, outcome: askApi.Feedback) {
    if (!this.ds || !t.id || !this.thread.turns.includes(t)) return;
    const token = Symbol();
    this.#feedback.set(t, token);
    await askApi.askFeedback(this.ds, t.id, outcome);
    if (!this.thread.turns.includes(t) || this.#feedback.get(t) !== token) return;
    t.feedback = outcome;
    this.#persist();
  }

  /** Run a turn's stored query again, read-only, at its commit when that state is kept. */
  async rerun(t: ThreadTurn): Promise<string | null> {
    const ds = this.ds && onBranch(this.ds, t.branch);
    const q = t.result?.query;
    if (!ds || !q || !this.thread.turns.includes(t)) return null;
    const token = Symbol();
    this.#reruns.set(t, token);
    const thread = this.thread;
    const gen = this.#gen;
    const current = () =>
      this.#reruns.get(t) === token &&
      gen === this.#gen &&
      this.thread === thread &&
      thread.turns.includes(t) &&
      t.result?.query === q;
    t.rerun = 'loading';
    const commit = t.result?.commit ?? t.commit ?? t.result?.results?.meta?.commit;
    try {
      let note: string | null = null;
      let res: api.SparklesResult;
      try {
        res = await api.query(ds, q, {
          send: 200,
          preview: { rows: 200, bytes: RESULT_BYTES },
          at: turnRevision(t),
          reasoning: t.reasoning,
          reasoningProfile: t.reasoningProfile,
        });
      } catch (e) {
        // only a state the server no longer keeps falls back to the current one
        const gone = e instanceof api.ApiError && (e.status === 410 || e.code === 'history-gone');
        if (!current()) return null;
        if (commit == null || !gone) throw e;
        res = await api.query(ds, q, {
          reasoning: t.reasoning,
          reasoningProfile: t.reasoningProfile,
          send: 200,
          preview: { rows: 200, bytes: RESULT_BYTES },
        });
        note = `Commit ${commit} is no longer kept, so these rows are from the current state.`;
      }
      if (!current()) return null;
      t.fallbackRows = note != null;
      t.result = { ...(t.result ?? {}), results: res };
      t.rerun = 'done';
      t.rowsDropped = false;
      this.#persist();
      return note;
    } catch (e) {
      if (!current()) return null;
      t.rerun = 'failed';
      throw e;
    }
  }
}

function failureOf(err: api.ApiError | null, e: unknown): string {
  const body = err?.body as { resetAt?: unknown } | undefined;
  return askFailureText(
    err?.code ?? '',
    err?.message ?? api.errorMessage(e),
    typeof body?.resetAt === 'string' ? body.resetAt : undefined,
  );
}

/** The branch and state a page reads, which an ask from it reads too. */
function targetBody(c: AskTarget | null | undefined): Partial<askApi.AskRequest> {
  return {
    ...(c?.branch && c.branch !== MAIN ? { branch: c.branch } : {}),
    ...(c?.at ? { at: c.at } : {}),
  };
}

/** Lends the branch and state the page reads to questions asked while it is mounted. */
export function useAskTarget(target: () => AskTarget) {
  $effect(() => {
    const t = target();
    const prev = askThread.pageTarget;
    if (!prev || prev.branch !== t.branch || prev.at !== t.at) askThread.pageTarget = t;
  });
  onMount(() => () => {
    askThread.pageTarget = null;
  });
}

export const askThread = new AskThreadState();

/** Lends the page's context to questions asked while the page is mounted. */
export function useAskContext(ctx: () => AskContextChip | null) {
  $effect(() => {
    const c = ctx();
    const prev = askThread.pageContext;
    const same =
      !!c && !!prev && c.kind === prev.kind && JSON.stringify(c) === JSON.stringify(prev);
    if (!same) {
      askThread.pageContext = c;
      askThread.chipRemoved = false;
    }
  });
  onMount(() => () => {
    askThread.pageContext = null;
  });
}
