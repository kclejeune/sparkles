// The Leiden colouring of the embedding map (docs/specs/U11-linked-views.md, section 2.4): a
// view-only Leiden run over a projection of the dataset, read for the entities the map
// draws. The server keeps the run's result, so the points of a region read it again without
// another run. Nothing is written to the dataset.

import type { ReadonlyURLSearchParams } from '$app/state';
import * as api from './api';
import {
  ALGOS,
  cancelRun,
  projections as listProjections,
  runParams,
  runProjection,
  summaryText,
  type AlgoRows,
  type ProjectionRef,
} from './algo';
import type { CommunityRows } from './embedding';
import { isAbort, LatestRun } from './supersede';
import { resolvePredicate } from './vectors';

/** The relations a run follows: every one, a typed list, or a stored projection's. */
export type Relations = 'all' | 'predicates' | `stored:${string}`;

export type CommunityDeps = {
  projections: typeof listProjections;
  run: typeof runProjection;
  cancel: typeof cancelRun;
};

/** What a run reads: the dataset or branch, the map's commit and its drawn entities. */
export type CommunityTarget = {
  ds: string;
  commit: number;
  entities: readonly string[];
  prefixes: Record<string, string>;
};

const DEFAULTS = Object.fromEntries(ALGOS.leiden.params.map((p) => [p.key, p.default]));

const isRelations = (s: string): s is Relations =>
  s === 'all' || s === 'predicates' || /^stored:./.test(s);

export class CommunityState {
  #deps: CommunityDeps;
  #runs = new LatestRun();

  /** The dataset's stored projections, by name. */
  stored = $state<string[]>([]);
  relations = $state<Relations>('all');
  /** The typed predicates, IRIs or prefixed names separated by spaces or commas. */
  predicates = $state('');
  resolution = $state(DEFAULTS.resolution);
  seed = $state(DEFAULTS.seed);

  // raw: a result has a value per drawn point and is replaced whole
  rows = $state.raw<AlgoRows | null>(null);
  running = $state(false);
  task = $state<api.Task | null>(null);
  error = $state<string | null>(null);

  constructor(deps: Partial<CommunityDeps> = {}) {
    this.#deps = {
      projections: listProjections,
      run: runProjection,
      cancel: cancelRun,
      ...deps,
    };
  }

  /** The communities of the drawn entities, for the map's colours and legend. */
  get communities(): CommunityRows | null {
    return this.rows ? { of: this.rows.values, sizes: this.rows.sizes } : null;
  }

  /** The run's facts, such as "modularity 0.41, 12 in all". */
  get summary(): string {
    return summaryText(this.rows?.summary ?? null) ?? '';
  }

  /** Read the settings that `save` wrote to an address. */
  restore(p: ReadonlyURLSearchParams) {
    const r = p.get('relations');
    if (r && isRelations(r)) this.relations = r;
    this.predicates = p.get('predicates') ?? this.predicates;
    for (const key of ['resolution', 'seed'] as const) {
      const text = p.get(key);
      if (text && this.#valid(key, Number(text))) this[key] = Number(text);
    }
  }

  /** Write the settings that differ from the defaults, so that an address keeps them. */
  save(p: URLSearchParams) {
    if (this.relations !== 'all') p.set('relations', this.relations);
    if (this.relations === 'predicates' && this.predicates.trim())
      p.set('predicates', this.predicates.trim());
    if (this.resolution !== DEFAULTS.resolution) p.set('resolution', String(this.resolution));
    if (this.seed !== DEFAULTS.seed) p.set('seed', String(this.seed));
  }

  #valid(key: 'resolution' | 'seed', n: number): boolean {
    const spec = ALGOS.leiden.params.find((p) => p.key === key);
    return Number.isFinite(n) && n >= (spec?.min ?? 0) && (key !== 'seed' || Number.isInteger(n));
  }

  /** The projection to run over, or why the settings name none. */
  projection(prefixes: Record<string, string>): ProjectionRef | { problem: string } {
    if (this.relations === 'all') return { all: true };
    if (this.relations !== 'predicates') return { name: this.relations.slice('stored:'.length) };
    const words = this.predicates.split(/[\s,]+/).filter(Boolean);
    if (!words.length) return { problem: 'Type the predicates that join the entities.' };
    const iris: string[] = [];
    for (const w of words) {
      const iri = resolvePredicate(w, prefixes);
      if (!iri) return { problem: `${w} is not an IRI or a known prefixed name.` };
      iris.push(iri);
    }
    return { predicates: [...new Set(iris)] };
  }

  /** Forget the results and list the stored projections of another dataset. */
  async open(ds: string) {
    this.reset();
    this.stored = [];
    const owns = this.#runs.claim('stored');
    const names = await this.#deps.projections(ds, this.#runs.signal('stored'));
    if (owns() && names) this.stored = names;
  }

  /** Run Leiden, or read its kept result, for the drawn entities. */
  async run(target: CommunityTarget) {
    const owns = this.#runs.claim('run');
    this.error = null;
    this.task = null;
    this.running = false;
    const projection = this.projection(target.prefixes);
    const problem =
      'problem' in projection
        ? projection.problem
        : !this.#valid('resolution', this.resolution)
          ? 'The resolution must be a number of at least 0.'
          : !this.#valid('seed', this.seed)
            ? 'The seed must be a whole number of at least 0.'
            : null;
    if (problem || 'problem' in projection) {
      this.rows = null;
      this.error = problem;
      return;
    }
    this.running = true;
    try {
      const rows = await this.#deps.run(
        {
          ds: target.ds,
          // the communities describe the state whose vectors the map draws
          at: `commit:${target.commit}`,
          signal: this.#runs.signal('run'),
          onTask: (t) => {
            if (owns()) this.task = t;
          },
        },
        ALGOS.leiden,
        projection,
        target.entities.filter((e) => !e.startsWith('_:')),
        runParams(ALGOS.leiden, { resolution: this.resolution, seed: this.seed }),
      );
      if (owns()) this.rows = rows;
    } catch (e) {
      if (!owns() || isAbort(e)) return;
      this.rows = null;
      this.error = api.errorMessage(e);
    } finally {
      if (owns()) {
        this.running = false;
        this.task = null;
      }
    }
  }

  /** Stop the background run. False when there is none or the server refused. */
  async cancel(): Promise<boolean> {
    return this.task ? this.#deps.cancel(this.task.id) : false;
  }

  /** Drop the result and any run in flight. */
  reset() {
    this.#runs.abortAll();
    this.rows = null;
    this.running = false;
    this.task = null;
    this.error = null;
  }
}
