// Global UI state (Svelte 5 runes in a module).
import { desktop, instances } from './instances.svelte';
import * as api from './api';
import { auth } from './auth.svelte';
import { branchParam } from './branches';
import type { PollRetry } from './poll';
import type { TabQuestion } from './ask';
import { WELL_KNOWN, type PrefixMap } from './rdf';
import { loadRaw, saveRaw } from './storage';

export type Theme = 'system' | 'light' | 'dark';
export type Density = 'comfortable' | 'compact';

function savedTheme(): Theme {
  // Match the pre-paint script, including an old 'auto' value or corrupt storage.
  const value = loadRaw('sparkles.theme');
  return value === 'light' || value === 'dark' ? value : 'system';
}

function savedDensity(): Density {
  return loadRaw('sparkles.density') === 'compact' ? 'compact' : 'comfortable';
}

type PendingQuery = {
  destination?: URLSearchParams;
  query: string;
  title?: string;
  question?: TabQuestion;
  result?: api.SparklesResult;
  ask?: string;
  /** Open the Pattern pane on the query. */
  pattern?: boolean;
  /** Open the Save as example dialog for the question and its query. */
  saveExample?: boolean;
};

class AppState {
  get instances() {
    return instances.list;
  }

  async refreshInstances(signal: AbortSignal) {
    // Older deployments and restricted callers still have the full local UI.
    const info = desktop
      ? await desktop
          .instances()
          .then((r) => (r.ok ? r.json() : null))
          .catch(() => null)
      : await api.serverInstances(signal).catch(() => null);
    if (!signal.aborted) instances.list = info;
  }

  #datasets = $state<api.DatasetInfo[]>([]);
  /** The dataset behind each listed name, with a number that no later one gets. */
  #stays = new Map<string, { id?: string; stay: number }>();
  #lastStay = 0;

  get datasets(): api.DatasetInfo[] {
    return this.#datasets;
  }

  set datasets(list: api.DatasetInfo[]) {
    // here and not in an effect, which would miss a list that the next one replaces at once
    this.#stays = new Map(
      list.map(({ name, id }) => {
        const known = this.#stays.get(name);
        return [name, known && known.id === id ? known : { id, stay: ++this.#lastStay }];
      }),
    );
    this.#datasets = list;
  }

  /**
   * The stay of `name` in the list, or null when the list does not have it. It changes when
   * the dataset leaves the list, even if it returns, and when another one takes its name.
   */
  datasetStay(name: string): number | null {
    return this.#stays.get(name)?.stay ?? null;
  }

  /** Capture the list before a request that only names its datasets in the answer. */
  datasetStaySnapshot() {
    const stays = this.#stays;
    return (name: string) => stays.get(name)?.stay ?? null;
  }

  datasetsError = $state<string | null>(null);
  libraryVersion = $state(0);
  datasetsLoaded = $state(false);
  current = $state<string | null>(desktop ? desktop.dataset : loadRaw('sparkles.dataset'));
  online = $state<boolean | null>(null);
  checkedAt = $state<number | null>(null);
  lastPingMs = $state<number | null>(null);
  theme = $state<Theme>(savedTheme());
  density = $state<Density>(savedDensity());
  /** Prefix maps per dataset (well-known ∪ server-provided). */
  prefixMaps = $state<Record<string, PrefixMap>>({});
  /** Local names of predicates and classes per dataset, for autocomplete. */
  vocab = $state<Record<string, string[]>>({});

  /**
   * A query another page wants opened in a new Query tab, or with `ask` a question for the
   * Ask bar.
   */
  #handoff?: {
    payload: PendingQuery;
    dataset: string | null;
    branch: string | null;
    at: string;
    tenure: AbortSignal;
  };

  #discard = () => {
    this.#handoff?.tenure.removeEventListener('abort', this.#discard);
    this.#handoff = undefined;
  };

  set pendingQuery(payload: PendingQuery | null) {
    this.#discard();
    if (!payload || !auth.caller) return;
    // Links carry their own destination. Other producers set the selectors
    // before navigating. Neither may lend a result to a later caller.
    const { destination } = payload;
    this.#handoff = {
      payload,
      dataset: destination ? destination.get('ds') : this.current,
      branch: branchParam(destination ? destination.get('branch') : this.queryBranch),
      at: destination ? (destination.get('at') ?? '') : this.queryAt,
      tenure: auth.tenure,
    };
    auth.tenure.addEventListener('abort', this.#discard, { once: true });
  }

  get pendingQuery(): PendingQuery | null {
    const h = this.#handoff;
    return h &&
      h.dataset === this.current &&
      h.branch === branchParam(this.queryBranch) &&
      h.at === this.queryAt
      ? h.payload
      : null;
  }

  takePendingQuery() {
    const payload = this.pendingQuery;
    this.#discard();
    return payload;
  }

  /** The state the Query page reads (`at=`): empty for the head. */
  queryAt = $state('');

  /** The branch the Query page works on (`branch=`): empty for `main`. */
  queryBranch = $state('');

  setDataset(name: string | null) {
    if (name !== this.current) this.queryAt = this.queryBranch = '';
    this.current = name;
    saveRaw('sparkles.dataset', name);
    if (name) void this.loadPrefixes(name);
  }

  setTheme(t: Theme) {
    this.theme = t;
    saveRaw('sparkles.theme', t === 'system' ? null : t);
    if (typeof document !== 'undefined') {
      if (t === 'system') delete document.documentElement.dataset.theme;
      else document.documentElement.dataset.theme = t;
    }
  }

  setDensity(d: Density) {
    this.density = d;
    saveRaw('sparkles.density', d === 'comfortable' ? null : d);
    if (typeof document !== 'undefined') {
      if (d === 'comfortable') delete document.documentElement.dataset.density;
      else document.documentElement.dataset.density = d;
    }
  }

  #datasetsJson = '';
  #datasetRequest = 0;

  /** The refresh that `datasets` came from, counted as `datasetRequests` counts them. */
  datasetsRequest = $state(0);

  /** How many refreshes of the dataset list have begun. */
  get datasetRequests(): number {
    return this.#datasetRequest;
  }

  /** Loads the dataset list; true when it changed since the last load. */
  async refreshDatasets(retry?: PollRetry): Promise<boolean> {
    const request = ++this.#datasetRequest;
    const { tenure } = auth;
    try {
      const list = await api.listDatasets(retry, {
        signal: tenure,
        onUnauthorized: () => {
          if (!tenure.aborted) return auth.unauthorized();
        },
      });
      // A reply already on the way can outlive the caller or a newer snapshot.
      if (tenure.aborted || request < this.datasetsRequest) return false;
      this.datasetsRequest = request;
      const json = JSON.stringify(list);
      const changed = json !== this.#datasetsJson;
      this.#datasetsJson = json;
      if (changed || this.datasetsError) this.datasets = list;
      this.datasetsError = null;
      if (!this.current || !this.datasets.some((d) => d.name === this.current)) {
        this.setDataset(this.datasets[0]?.name ?? null);
      } else if (!this.prefixMaps[this.current]) {
        void this.loadPrefixes(this.current);
      }
      return changed;
    } catch (e) {
      if (!tenure.aborted && request > this.datasetsRequest)
        this.datasetsError = api.errorMessage(e);
      return false;
    } finally {
      if (!tenure.aborted) this.datasetsLoaded = true;
    }
  }

  prefixes(ds: string | null | undefined): PrefixMap {
    return (ds && this.prefixMaps[ds]) || WELL_KNOWN;
  }

  async loadPrefixes(ds: string, force = false) {
    if (!force && this.prefixMaps[ds]) return this.prefixMaps[ds];
    try {
      const p = await api.prefixes(ds);
      this.prefixMaps[ds] = { ...WELL_KNOWN, ...p };
    } catch {
      this.prefixMaps[ds] = { ...WELL_KNOWN };
    }
    return this.prefixMaps[ds];
  }

  async loadVocab(ds: string) {
    if (this.vocab[ds]) return this.vocab[ds];
    try {
      const s = await api.datasetStats(ds);
      this.vocab[ds] = [...s.predicates.map((p) => p.iri), ...s.classes.map((c) => c.iri)];
    } catch {
      this.vocab[ds] = [];
    }
    return this.vocab[ds];
  }

  #pingRequest = 0;
  async ping(retry?: PollRetry) {
    const request = ++this.#pingRequest;
    const t0 = performance.now();
    const ctrl = new AbortController();
    const timer = setTimeout(() => ctrl.abort(), 4000);
    try {
      await api.ping(ctrl.signal, retry);
      if (request !== this.#pingRequest) return;
      this.online = true;
      this.lastPingMs = performance.now() - t0;
    } catch {
      if (request !== this.#pingRequest) return;
      this.online = false;
      this.lastPingMs = null;
    } finally {
      if (request === this.#pingRequest) this.checkedAt = Date.now();
      clearTimeout(timer);
    }
  }
}

export const app = new AppState();

// --- toasts -------------------------------------------------------------------

export type Toast = {
  id: number;
  kind: 'info' | 'success' | 'error';
  text: string;
  detail?: string;
  /** The server's request id of a failed request, to look it up in the server log. */
  requestId?: string;
  owner?: symbol;
};

class Toasts {
  items = $state<Toast[]>([]);
  #seq = 0;
  push(
    kind: Toast['kind'],
    text: string,
    detail?: string,
    ttl = kind === 'error' ? 8000 : 3500,
    requestId?: string,
    owner?: symbol,
  ) {
    const id = ++this.#seq;
    this.items.push({ id, kind, text, detail, requestId, owner });
    setTimeout(() => this.dismiss(id), ttl);
  }
  dismiss(id: number) {
    this.items = this.items.filter((t) => t.id !== id);
  }
  dismissOwned(owner: symbol) {
    this.items = this.items.filter((toast) => toast.owner !== owner);
  }
  error(text: string, e?: unknown) {
    const requestId = e instanceof api.ApiError ? e.requestId : undefined;
    this.push('error', text, e ? api.errorMessage(e) : undefined, undefined, requestId);
  }
}

export const toasts = new Toasts();
