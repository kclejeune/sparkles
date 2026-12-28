// The state of the release board (ui/src/routes/datasets/[name]/releases/+page.svelte): the
// merge preview with its gate verdict, the stored answers compared on both branches, the
// evidence of an opened answer and the vocabulary lock proposals of the source. Every read is
// pinned to the commits of the preview, and a reply that a newer view superseded is dropped.
// The rules are in `release-board.ts`.

import * as api from './api';
import { onBranch, remainingConflicts } from './branches';
import { completeResult } from './query-result';
import {
  applyComparison,
  basisOf,
  buildGroups,
  CHECK_LIMIT,
  checksQuery,
  compareAnswers,
  evidenceTerms,
  failureOf,
  gatesComplete,
  membershipQuery,
  ofHeads,
  parseChecks,
  pinProblem,
  PROPOSAL_LIMIT,
  proposalIds,
  PROPOSALS_QUERY,
  readProposals,
  staleReasons,
  upToDateReason,
  type AnswerRead,
  type Basis,
  type Cell,
  type Comparison,
  type Failure,
  type Group,
  type Loaded,
  type LockProposals,
  type RequiredSuite,
  type RowEvidence,
  type SuiteCheck,
} from './release-board';
import { ROW_DIFF_LIMIT, type Row } from './rowdiff';
import { isAbort, LatestRun } from './supersede';

/** The answers compared without being asked for, and with each "Compare more". */
export const COMPARE_BATCH = 50;
/** The comparisons that run at once. */
const PARALLEL = 3;
/** The most bytes one answer may take. */
const ANSWER_BYTES = 16 * 1024 * 1024;
/** The graph of gate run records. A merge leaves the source's records out. */
const RUNS_GRAPH = 'urn:x-sparkles:checks:runs';
/** The changed statements listed for a row. */
const EVIDENCE_LIMIT = 50;

export type BoardDeps = {
  mergePreview: typeof api.mergePreview;
  branches: typeof api.branches;
  catalog: typeof api.storedQueryCatalog;
  definition: typeof api.storedQuery;
  requiredSuites: (ds: string, branch: string, signal?: AbortSignal) => Promise<RequiredSuite[]>;
  select: typeof api.select;
  answer: (
    target: string,
    read: AnswerRead,
    at: string,
    opts: { signal?: AbortSignal; nocache?: boolean },
  ) => Promise<api.SparklesResult>;
  diff: typeof api.diff;
};

const defaultDeps: BoardDeps = {
  mergePreview: api.mergePreview,
  branches: api.branches,
  catalog: api.storedQueryCatalog,
  definition: api.storedQuery,
  requiredSuites: async (ds, branch, signal) =>
    (
      await api.json<{ suites: RequiredSuite[] }>(
        `/api/v1/datasets/${encodeURIComponent(ds)}/branches/${encodeURIComponent(branch)}/gate`,
        { signal, cache: 'no-store' },
      )
    ).suites,
  // a list the server cut short must not pass for the whole
  select: async (ds, sparql, opts) => {
    const r = await api.query(ds, sparql, opts);
    if (!completeResult(r)) throw new Error('The server listed only part of the answer.');
    return api.bindings(r);
  },
  answer: async (target, read, at, { signal, nocache }) => {
    const r = await api.queryWithReplay(
      target,
      {
        name: read.name,
        version: read.version,
        digest: read.digest,
        owner: read.owner,
        values: {},
      },
      {
        at,
        // a merge leaves the materialized inferences out, so only asserted data is comparable
        reasoning: false,
        send: ROW_DIFF_LIMIT,
        maxResponseBytes: ANSWER_BYTES,
        nocache,
        signal,
      },
    );
    if (r.identityConflict) throw new Error('The server answered from another state.');
    return r.result;
  },
  diff: api.diff,
};

export class ReleaseBoardState {
  ds = $state('');
  source = $state('');
  target = $state('');

  phase = $state<'idle' | 'loading' | 'ready' | Failure>('idle');
  message = $state('');
  /** A read of the same branches is replacing the board in view. */
  refreshing = $state(false);
  preview = $state.raw<api.MergeOutcome | null>(null);
  groups = $state<Group[]>([]);
  /** The parts of the board that could not be read, each with its reason. */
  problems = $state<{ part: string; state: Failure; message: string }[]>([]);
  /** Every check of the required suites was read, so the other answers are known to be ungated. */
  gatesKnown = $state(false);
  /** Why the source head may differ from the merge candidate, or null when it holds its data. */
  headsOnly = $state<string | null>(null);
  /** Why the board no longer describes the branches. Empty while it does. */
  stale = $state<string[]>([]);
  /** The last freshness check failed. */
  unchecked = $state<string | null>(null);

  branchList = $state.raw<api.Branch[] | null>(null);

  selectedKey = $state<string | null>(null);
  /** The row of the selected answer whose changed statements are open. */
  evidenceRow = $state<number | null>(null);
  evidence = $state<Loaded<RowEvidence> | null>(null);

  proposals = $state<Loaded<LockProposals> | null>(null);

  #deps: BoardDeps;
  #runs = new LatestRun();
  #basis: Basis | null = null;
  /** The cells that may be compared: raised by a batch at a time. */
  #allowed = COMPARE_BATCH;

  constructor(deps: Partial<BoardDeps> = {}) {
    this.#deps = { ...defaultDeps, ...deps };
  }

  readonly cells: Cell[] = $derived(this.groups.flatMap((g) => g.cells));
  readonly selected: Cell | null = $derived(
    this.cells.find((c) => c.key === this.selectedKey) ?? null,
  );
  /** The answers left out of the batches run so far. */
  readonly waiting: number = $derived(this.cells.filter((c) => c.status === 'pending').length);
  readonly comparing: boolean = $derived(this.cells.some((c) => c.running));

  /** Show other branches: every reply for the ones before is dropped. */
  setContext(ds: string, source: string, target: string): Promise<void> {
    this.#runs.abortAll();
    if (ds !== this.ds) this.branchList = null;
    this.ds = ds;
    this.source = source;
    this.target = target;
    this.#basis = null;
    this.#allowed = COMPARE_BATCH;
    this.phase = 'idle';
    this.message = '';
    this.refreshing = false;
    this.preview = null;
    this.groups = [];
    this.problems = [];
    this.stale = [];
    this.unchecked = null;
    this.gatesKnown = false;
    this.headsOnly = null;
    this.proposals = null;
    this.close();
    if (!ds) return Promise.resolve();
    if (!source || source === target) return this.#loadBranches();
    return this.load();
  }

  async #loadBranches() {
    const owns = this.#runs.claim('branches');
    try {
      const l = await this.#deps.branches(this.ds, this.#runs.signal('branches'));
      if (owns()) this.branchList = l.branches;
    } catch (e) {
      if (!owns() || isAbort(e)) return;
      const f = failureOf(e);
      this.phase = f.state;
      this.message = f.message;
    }
  }

  /** Read the board. One in view stays there, marked stale, until the new one is complete. */
  async load(): Promise<void> {
    const { ds, source, target } = this;
    if (!ds || !source || source === target) return this.#loadBranches();
    const owns = this.#runs.claim('board');
    const signal = this.#runs.signal('board');
    this.#runs.claim('fresh');
    const keep = this.phase === 'ready';
    if (keep) this.refreshing = true;
    else this.phase = 'loading';
    this.message = '';

    const read = <T>(p: Promise<T>) =>
      p.then(
        (value) => ({ value }),
        (error: unknown) => ({ error }),
      );
    const [branches, preview, suites, queries] = await Promise.all([
      read(
        this.#deps.branches(ds, signal).then((l) => {
          // the menus need not wait for the gates, which can run for minutes
          if (owns()) this.branchList = l.branches;
          return l;
        }),
      ),
      read(this.#deps.mergePreview(ds, source, target, signal, 1)),
      read(this.#deps.requiredSuites(ds, target, signal)),
      read(this.#deps.catalog(ds, signal)),
    ]);
    if (!owns()) return;
    if ('error' in preview) {
      const names = 'value' in branches ? branches.value.branches.map((b) => b.name) : [];
      const f = failureOf(preview.error, names.includes(source) && names.includes(target));
      this.refreshing = false;
      if (keep && f.state === 'unavailable') {
        // the board in view is still true of its commits
        this.stale = [`The board could not be read again: ${f.message}`];
        return;
      }
      this.#runs.abortAll();
      this.close();
      this.preview = null;
      this.groups = [];
      this.problems = [];
      this.stale = [];
      this.proposals = null;
      this.phase = f.state;
      this.message = f.message;
      return;
    }

    const p = preview.value;
    const problems: { part: string; state: Failure; message: string }[] = [];
    const part = <T>(name: string, r: { value: T } | { error: unknown }): T | null => {
      if ('value' in r) return r.value;
      problems.push({ part: name, ...failureOf(r.error, true) });
      return null;
    };
    const required = part('The required gate suites', suites);
    const catalog = part('The stored queries', queries);
    if (catalog?.warning)
      problems.push({
        part: 'The stored queries',
        state: 'unavailable',
        message: catalog.warning,
      });
    // the server lists nothing when it could not read its catalog
    const listed = catalog && (catalog.queries.length || !catalog.warning) ? catalog.queries : null;
    const iris = [
      ...new Set([
        ...(required ?? []).map((s) => s.suite),
        ...(p.gate?.suites ?? []).map((s) => s.suite),
      ]),
    ];
    // it runs beside the checks, and it never rejects
    const equivalence = this.#headsOnly(p, signal);
    let checks: SuiteCheck[] = [];
    let allChecks = true;
    if (iris.length) {
      const rows = part(
        'The checks of the gate suites',
        await read(
          // the gate reads its suites from the target's head as well
          this.#deps.select(onBranch(ds, target), checksQuery(iris), {
            at: `commit:${p.target.seq}`,
            reasoning: false,
            send: CHECK_LIMIT + 1,
            signal,
          }),
        ),
      );
      if (!owns()) return;
      allChecks = !!rows && rows.length <= CHECK_LIMIT;
      if (rows && !allChecks)
        problems.push({
          part: 'The checks of the gate suites',
          state: 'unavailable',
          message: `Only the first ${CHECK_LIMIT} are listed.`,
        });
      checks = parseChecks((rows ?? []).slice(0, CHECK_LIMIT));
    }

    const headsOnly = await equivalence;
    if (!owns()) return;

    this.#runs.claim('compare');
    this.preview = p;
    this.headsOnly = headsOnly;
    this.gatesKnown = gatesComplete(required, allChecks ? checks : null, p.gate?.suites ?? []);
    this.problems = problems;
    this.groups = buildGroups({
      preview: p,
      required: required ?? [],
      checks,
      queries: listed,
    });
    this.#basis = basisOf(p, this.branchList, required, listed);
    this.stale = [];
    this.unchecked = null;
    this.phase = 'ready';
    this.refreshing = false;
    // the rows an open answer listed may be gone
    this.#closeRow();
    if (!this.cells.some((c) => c.key === this.selectedKey)) this.close();
    void this.#loadProposals();
    void this.#compare();
  }

  /**
   * Why the source head cannot stand for the merge candidate, or null. A fast-forward merge
   * takes every asserted change of the source but those of the run records, so the heads must
   * agree on that graph.
   */
  async #headsOnly(p: api.MergeOutcome, signal?: AbortSignal): Promise<string | null> {
    if (p.upToDate || !p.fastForward || remainingConflicts(p) > 0) return null;
    try {
      const d = await this.#deps.diff(this.ds, {
        fromBranch: p.target.branch,
        from: `commit:${p.target.seq}`,
        toBranch: p.source.branch,
        to: `commit:${p.source.seq}`,
        graph: RUNS_GRAPH,
        signal,
      });
      return d.added + d.removed === 0
        ? null
        : `The branches hold different gate run records in ${RUNS_GRAPH}, which a merge leaves on their own branch.`;
    } catch (e) {
      return `The gate run records of the branches could not be compared: ${failureOf(e).message}`;
    }
  }

  // --- the comparisons ------------------------------------------------------------------

  /** Compare the next batch of answers, once the running one has ended. */
  compareMore(): Promise<void> {
    if (this.comparing) return Promise.resolve();
    this.#allowed += COMPARE_BATCH;
    return this.#compare();
  }

  /** Compare one answer again, after a failure or ahead of its batch. */
  async compareCell(key: string): Promise<void> {
    const cell = this.cells.find((c) => c.key === key);
    const p = this.preview;
    if (!cell?.read || !p || cell.running) return;
    if (!cell.judged) cell.status = 'pending';
    cell.comparison = undefined;
    // it belongs to the board in view, so a new board drops it
    const signal = this.#runs.signal('compare');
    if (signal) await this.#compareOne(cell, p, signal);
  }

  async #compare(): Promise<void> {
    const p = this.preview;
    if (!p) return;
    // `load` claims the run, and every comparison of its board shares it
    const signal = this.#runs.signal('compare');
    if (!signal) return;
    const runnable = this.cells.filter((c) => c.read);
    const queue = runnable.slice(0, this.#allowed).filter((c) => !c.comparison);
    const worker = async () => {
      for (let c = queue.shift(); c && !signal.aborted; c = queue.shift())
        // it may have been compared on its own while it waited here
        if (!c.comparison) await this.#compareOne(c, p, signal);
    };
    await Promise.all(Array.from({ length: PARALLEL }, worker));
  }

  /** Compare one answer, unless a comparison of it is running already. */
  async #compareOne(cell: Cell, p: api.MergeOutcome, signal: AbortSignal) {
    if (cell.running) return;
    cell.running = true;
    if (!cell.judged) cell.status = 'comparing';
    const outcome = await this.#outcome(cell, p, signal);
    cell.running = false;
    if (signal.aborted) {
      if (cell.status === 'comparing') cell.status = 'pending';
      return;
    }
    applyComparison(cell, this.headsOnly == null ? outcome : ofHeads(outcome));
  }

  async #outcome(cell: Cell, p: api.MergeOutcome, signal: AbortSignal): Promise<Comparison> {
    const before = onBranch(this.ds, p.target.branch);
    const after = onBranch(this.ds, p.source.branch);
    let read = $state.snapshot(cell.read!) as AnswerRead;
    try {
      if (read.pin) {
        const d = await this.#deps.definition(this.ds, read.name, {
          version: read.version,
          signal,
        });
        const problem = pinProblem(read, d);
        if (problem) return problem;
        read = { ...read, digest: d.version.digest };
        if (!signal.aborted) cell.read = read;
        if (p.upToDate) return { status: 'unchanged', reason: upToDateReason(p) };
      }
      const [a, b] = await Promise.all([
        this.#deps.answer(before, read, `commit:${p.target.seq}`, { signal }),
        this.#deps.answer(after, read, `commit:${p.source.seq}`, { signal }),
      ]);
      const outcome = compareAnswers(a, b);
      if (outcome.status === 'changed') {
        // NOW, RAND or UUID give another answer at the same commit too
        const again = await this.#deps.answer(before, read, `commit:${p.target.seq}`, {
          signal,
          nocache: true,
        });
        if (compareAnswers(a, again).status === 'changed')
          return {
            status: 'unsupported',
            reason:
              'The query gives another answer each time it runs at one commit, so a difference says nothing about the merge.',
          };
      }
      return outcome;
    } catch (e) {
      const f = failureOf(e);
      return {
        status: 'unavailable',
        reason:
          f.state === 'unauthorized'
            ? `You may not read this answer: ${f.message}`
            : `The answer could not be read: ${f.message}`,
      };
    }
  }

  // --- the opened answer ------------------------------------------------------------------

  open(key: string) {
    if (key === this.selectedKey) return;
    this.#closeRow();
    this.selectedKey = key;
  }

  close() {
    this.selectedKey = null;
    this.#closeRow();
  }

  #closeRow() {
    this.#runs.claim('evidence');
    this.evidenceRow = null;
    this.evidence = null;
  }

  /** Read the statements the merge changes that mention a row's terms. */
  async openRow(index: number): Promise<void> {
    const p = this.preview;
    const row: Row | undefined = this.selected?.comparison?.changes?.rows[index];
    if (!p || !row) return;
    this.#closeRow();
    this.evidenceRow = index;
    const terms = evidenceTerms($state.snapshot(row) as Row);
    if (!terms.length) {
      this.evidence = {
        state: 'unsupported',
        message: 'The row has no IRI or literal to look for in the changed statements.',
      };
      return;
    }
    const owns = this.#runs.claim('evidence');
    this.evidence = { state: 'loading' };
    try {
      const d = await this.#deps.diff(this.ds, {
        fromBranch: p.target.branch,
        from: `commit:${p.target.seq}`,
        toBranch: p.source.branch,
        to: `commit:${p.source.seq}`,
        quads: true,
        limit: EVIDENCE_LIMIT,
        terms,
        signal: this.#runs.signal('evidence'),
      });
      if (!owns()) return;
      this.evidence = {
        state: 'ready',
        value: { quads: d.quads ?? [], total: d.added + d.removed },
      };
    } catch (e) {
      if (owns()) this.evidence = failureOf(e, true);
    }
  }

  closeRow() {
    this.#closeRow();
  }

  // --- the vocabulary locks -----------------------------------------------------------------

  async #loadProposals() {
    const p = this.preview;
    if (!p) return;
    const owns = this.#runs.claim('proposals');
    const signal = this.#runs.signal('proposals');
    this.proposals = { state: 'loading' };
    const read = (side: { branch: string; seq: number }, sparql: string) =>
      this.#deps.select(onBranch(this.ds, side.branch), sparql, {
        at: `commit:${side.seq}`,
        reasoning: false,
        send: PROPOSAL_LIMIT + 1,
        signal,
      });
    try {
      const source = await read(p.source, PROPOSALS_QUERY);
      const ids = proposalIds(source);
      const target = ids.length ? await read(p.target, membershipQuery(ids)) : [];
      if (owns())
        this.proposals = {
          state: 'ready',
          value: readProposals(source, target),
        };
    } catch (e) {
      if (owns()) this.proposals = failureOf(e, true);
    }
  }

  // --- freshness ----------------------------------------------------------------------------

  /** Compare the board with the branches, suites and queries as they are now. */
  async checkFresh(): Promise<void> {
    const basis = this.#basis;
    if (this.phase !== 'ready' || this.refreshing || !basis || this.stale.length) return;
    const owns = this.#runs.claim('fresh');
    const signal = this.#runs.signal('fresh');
    try {
      const [branches, suites, queries] = await Promise.all([
        this.#deps.branches(this.ds, signal),
        basis.suites == null ? null : this.#deps.requiredSuites(this.ds, this.target, signal),
        basis.queries == null ? null : this.#deps.catalog(this.ds, signal),
      ]);
      if (!owns()) return;
      this.branchList = branches.branches;
      this.unchecked = null;
      this.stale = staleReasons(basis, {
        branches: branches.branches,
        suites,
        queries: queries && queries.queries,
      });
    } catch (e) {
      if (owns()) this.unchecked = failureOf(e).message;
    }
  }

  /** The view is gone: stop its reads and drop their replies. */
  destroy() {
    this.#runs.abortAll();
  }
}
