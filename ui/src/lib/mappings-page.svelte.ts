// The Mappings page's list, open mapping, editor draft and version history. Mappings belong
// to a dataset and not to a branch, so this state follows the dataset only. The run history
// comes from the commits of the branch on the screen.

import { ApiError, errorMessage } from './api';
import {
  deleteMapping,
  getMapping,
  KINDS,
  listMappings,
  mappingVersions,
  putMapping,
  runHistory,
  validMappingName,
  type MappingDraft,
  type MappingKind,
  type MappingVersion,
  type RecordedRun,
  type StoredMapping,
} from './mappings';

export type MappingsDeps = {
  list: typeof listMappings;
  get: typeof getMapping;
  versions: typeof mappingVersions;
  put: typeof putMapping;
  remove: typeof deleteMapping;
  history: typeof runHistory;
};

const defaults: MappingsDeps = {
  list: listMappings,
  get: getMapping,
  versions: mappingVersions,
  put: putMapping,
  remove: deleteMapping,
  history: runHistory,
};

export type RunHistory = {
  runs: RecordedRun[];
  scanned: number;
  before: number | null;
  loading: boolean;
  error: string | null;
};

const noHistory = (): RunHistory => ({
  runs: [],
  scanned: 0,
  before: null,
  loading: false,
  error: null,
});

const draftOf = (m: StoredMapping): MappingDraft => ({
  name: m.name,
  kind: m.kind,
  text: m.text ?? '',
  description: m.description ?? '',
  message: '',
});

export class MappingsPageState {
  ds = $state<string | null>(null);
  mappings = $state.raw<StoredMapping[]>([]);
  loading = $state(false);
  loadError = $state<string | null>(null);
  /** Why the server could not read its catalogue. */
  warning = $state<string | null>(null);

  /** The stored mapping on the screen, or null while a new one is written. */
  open = $state.raw<StoredMapping | null>(null);
  opening = $state(false);
  draft = $state<MappingDraft | null>(null);
  saving = $state(false);
  editError = $state<string | null>(null);
  /** A save was refused because another version was stored meanwhile. */
  conflict = $state(false);

  versions = $state.raw<MappingVersion[]>([]);
  versionsError = $state<string | null>(null);
  history = $state<RunHistory>(noHistory());

  #deps: MappingsDeps;
  #seq = 0;
  /** Moves on with every change of the draft, so that a late restore overwrites none. */
  #draftSeq = 0;
  #listSeq = 0;
  #historySeq = 0;

  constructor(deps: Partial<MappingsDeps> = {}) {
    this.#deps = { ...defaults, ...deps };
  }

  /** Whether the draft differs from the stored version it started from. */
  get dirty(): boolean {
    const d = this.draft;
    if (!d) return false;
    const m = this.open;
    if (!m) return !!d.name || !!d.description || d.text !== KINDS[d.kind].starter;
    return d.text !== m.text || d.kind !== m.kind || d.description !== (m.description ?? '');
  }

  /** Why the draft cannot be saved, or null when it can. */
  get invalid(): string | null {
    const d = this.draft;
    if (!d) return 'Nothing is open.';
    if (!validMappingName(d.name))
      return 'A name has letters, digits, _ and -, starts with a letter or a digit and has at most 64 characters.';
    if (!this.open && this.mappings.some((m) => m.name === d.name))
      return `A mapping named ${d.name} exists.`;
    if (!d.text.trim()) return 'The mapping is empty.';
    return this.dirty ? null : 'There is nothing to save.';
  }

  async setDataset(ds: string | null) {
    if (ds === this.ds) return;
    this.ds = ds;
    this.mappings = [];
    this.warning = null;
    this.loadError = null;
    this.close();
    if (ds) await this.refresh();
  }

  close() {
    this.#seq++;
    this.#draftSeq++;
    this.#historySeq++;
    this.open = null;
    this.opening = false;
    this.draft = null;
    this.saving = false;
    this.editError = null;
    this.conflict = false;
    this.versions = [];
    this.versionsError = null;
    this.history = noHistory();
  }

  async refresh() {
    const ds = this.ds;
    if (!ds) return;
    const seq = ++this.#listSeq;
    this.loading = true;
    try {
      const r = await this.#deps.list(ds);
      if (seq !== this.#listSeq || ds !== this.ds) return;
      this.mappings = r.mappings;
      this.warning = r.warning ?? null;
      this.loadError = null;
      // the counts of the last run, without touching the text under edit
      const now = r.mappings.find((m) => m.name === this.open?.name);
      if (now && this.open && now.version.version === this.open.version.version)
        this.open = { ...now, text: this.open.text };
    } catch (e) {
      if (seq === this.#listSeq && ds === this.ds) this.loadError = errorMessage(e);
    } finally {
      if (seq === this.#listSeq) this.loading = false;
    }
  }

  startNew(kind: MappingKind = 'rml') {
    this.close();
    this.draft = { name: '', kind, text: KINDS[kind].starter, description: '', message: '' };
  }

  /** Change the kind of a new mapping. An untouched starter follows the kind. */
  setKind(kind: MappingKind) {
    const d = this.draft;
    if (!d) return;
    const text = d.text === KINDS[d.kind].starter ? KINDS[kind].starter : d.text;
    this.#draftSeq++;
    this.draft = { ...d, kind, text };
  }

  edit(change: Partial<MappingDraft>) {
    if (!this.draft) return;
    this.#draftSeq++;
    this.draft = { ...this.draft, ...change };
  }

  async show(name: string) {
    const ds = this.ds;
    if (!ds) return;
    this.close();
    const seq = this.#seq;
    this.opening = true;
    try {
      const m = await this.#deps.get(ds, name);
      if (seq !== this.#seq) return;
      this.open = m;
      this.draft = draftOf(m);
      void this.#loadVersions(ds, name, seq);
    } catch (e) {
      if (seq === this.#seq) this.editError = errorMessage(e);
    } finally {
      if (seq === this.#seq) this.opening = false;
    }
  }

  async #loadVersions(ds: string, name: string, seq: number) {
    try {
      const v = await this.#deps.versions(ds, name);
      if (seq !== this.#seq) return;
      this.versions = v;
      this.versionsError = null;
    } catch (e) {
      if (seq === this.#seq) this.versionsError = errorMessage(e);
    }
  }

  /**
   * Put an older version's text in the editor. A save then stores it as a new version. Another
   * restore, an edit or a save that comes before the answer takes the draft over.
   */
  async restore(version: number) {
    const { ds, open } = this;
    if (!ds || !open) return;
    const seq = ++this.#draftSeq;
    try {
      const m = await this.#deps.get(ds, open.name, { version });
      if (seq !== this.#draftSeq) return;
      this.draft = { ...draftOf(m), message: `Restore version ${version}` };
      this.editError = null;
    } catch (e) {
      if (seq === this.#draftSeq) this.editError = errorMessage(e);
    }
  }

  revert() {
    this.#draftSeq++;
    if (this.open) this.draft = draftOf(this.open);
    this.editError = null;
  }

  /** Store the draft. Returns the stored mapping, or null when the server refused it. */
  async save(): Promise<(StoredMapping & { changed: boolean }) | null> {
    const { ds, draft, open } = this;
    if (!ds || !draft || this.saving || this.invalid) return null;
    const seq = this.#seq;
    this.#draftSeq++;
    this.saving = true;
    this.editError = null;
    this.conflict = false;
    try {
      const saved = await this.#deps.put(ds, $state.snapshot(draft), open?.version.version ?? null);
      if (ds !== this.ds) return saved;
      if (seq === this.#seq) {
        // the text may have changed while the save ran, and stays in the editor as a draft
        const later = this.draft;
        this.open = { ...saved, text: draft.text };
        if (later) this.draft = { ...later, name: saved.name, message: '' };
        void this.#loadVersions(ds, saved.name, seq);
      }
      void this.refresh();
      return saved;
    } catch (e) {
      if (seq === this.#seq) {
        this.conflict = e instanceof ApiError && (e.status === 412 || e.status === 409);
        this.editError = this.conflict
          ? 'Another version of this mapping was stored after this one was opened. Nothing was saved.'
          : errorMessage(e);
      }
      return null;
    } finally {
      if (seq === this.#seq) this.saving = false;
    }
  }

  /** Delete the open mapping at the version on the screen. */
  async remove(): Promise<boolean> {
    const { ds, open } = this;
    if (!ds || !open || this.saving) return false;
    const seq = this.#seq;
    this.saving = true;
    this.editError = null;
    try {
      await this.#deps.remove(ds, open.name, open.version.version);
      if (seq === this.#seq) this.close();
      if (ds === this.ds) await this.refresh();
      return true;
    } catch (e) {
      if (seq === this.#seq) this.editError = errorMessage(e);
      return false;
    } finally {
      if (seq === this.#seq) this.saving = false;
    }
  }

  /** Read the runs of the open mapping from the commits of `target`, or the next page. */
  async loadHistory(target: string, more = false) {
    const name = this.open?.name;
    if (!name) return;
    const seq = ++this.#historySeq;
    const from = more ? this.history : noHistory();
    this.history = { ...from, loading: true, error: null };
    try {
      const page = await this.#deps.history(target, name, from.before ?? undefined);
      if (seq !== this.#historySeq) return;
      this.history = {
        runs: [...from.runs, ...page.runs],
        scanned: from.scanned + page.scanned,
        before: page.before,
        loading: false,
        error: null,
      };
    } catch (e) {
      if (seq === this.#historySeq)
        this.history = { ...from, loading: false, error: errorMessage(e) };
    }
  }
}
