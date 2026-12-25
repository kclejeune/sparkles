// The GraphQL configuration of one dataset and branch as the page edits it: the installed
// version, the form, and saving over the version the form was opened on. Edits are kept per
// target while the app is open, so a look at another dataset does not lose them.
import { ApiError, errorMessage } from './api';
import { configForm, formConfig, sameForm, type ConfigForm } from './graphql';
import {
  deleteGraphqlConfig,
  draftGraphqlSchema,
  graphqlConfig,
  graphqlVersions,
  putGraphqlConfig,
  type ConfigVersion,
  type StoredConfig,
} from './graphql-api';
import { isAbort, LatestRun } from './supersede';

type Kept = { base: StoredConfig | null; form: ConfigForm; message: string };
const kept = new Map<string, Kept>();

export type SaveError = { message: string; errors: { message: string; line?: number }[] };

export class GraphqlConfigState {
  target = $state('');
  loading = $state(false);
  loadError = $state<string | null>(null);
  /** The installed configuration that the form started from, or null when there is none. */
  base = $state.raw<StoredConfig | null>(null);
  versions = $state.raw<ConfigVersion[]>([]);
  form = $state<ConfigForm>(configForm(null));
  message = $state('');
  busy = $state<'' | 'save' | 'draft' | 'remove' | 'version'>('');
  error = $state.raw<SaveError | null>(null);
  /** Another caller installed a version after the form was opened. */
  conflict = $state(false);
  /** What the last action did, with the warnings of a save or the omissions of a draft. */
  note = $state.raw<{ text: string; details: string[] } | null>(null);
  /** The schema a draft replaced, to go back to. */
  replaced = $state<string | null>(null);

  readonly dirty = $derived(!sameForm(this.form, configForm(this.base?.config ?? null)));
  readonly checked = $derived(formConfig(this.form));

  #runs = new LatestRun();

  setTarget(target: string) {
    if (target === this.target) return;
    this.keep();
    this.#runs.abortAll();
    this.busy = '';
    this.target = target;
    this.#show(null);
    this.versions = [];
    void this.load();
  }

  /** Remember unsaved edits of the target on screen. */
  keep() {
    if (!this.target || this.loading) return;
    if (this.dirty)
      kept.set(this.target, {
        base: this.base,
        form: $state.snapshot(this.form),
        message: this.message,
      });
    else kept.delete(this.target);
  }

  #show(base: StoredConfig | null) {
    this.base = base;
    this.form = configForm(base?.config ?? null);
    this.message = '';
    this.error = null;
    this.note = null;
    this.replaced = null;
    this.conflict = false;
  }

  /** Read the installed configuration. `discard` drops the edits, which otherwise return. */
  async load(discard = false) {
    const target = this.target;
    if (discard) kept.delete(target);
    if (!target) return;
    const owns = this.#runs.claim('load');
    const signal = this.#runs.signal('load');
    this.loading = true;
    this.loadError = null;
    try {
      const [stored, versions] = await Promise.all([
        graphqlConfig(target, undefined, signal),
        graphqlVersions(target, signal),
      ]);
      if (!owns()) return;
      this.#show(stored);
      this.versions = versions;
      const edits = kept.get(target);
      if (edits) {
        this.base = edits.base;
        this.form = structuredClone(edits.form);
        this.message = edits.message;
        this.conflict = (edits.base?.version ?? null) !== (stored?.version ?? null);
      }
    } catch (e) {
      if (owns() && !isAbort(e)) this.loadError = errorMessage(e);
    } finally {
      if (owns()) this.loading = false;
    }
  }

  async #act<T>(
    busy: 'save' | 'draft' | 'remove' | 'version',
    act: (target: string, signal: AbortSignal | undefined) => Promise<T>,
    done: (r: T) => void,
  ): Promise<boolean> {
    if (this.busy || this.loading || !this.target) return false;
    const owns = this.#runs.claim('act');
    this.busy = busy;
    this.error = null;
    this.note = null;
    try {
      const r = await act(this.target, this.#runs.signal('act'));
      if (!owns()) return false;
      done(r);
      return true;
    } catch (e) {
      if (!owns() || isAbort(e)) return false;
      if (e instanceof ApiError && e.status === 412) this.conflict = true;
      const list = e instanceof ApiError && Array.isArray(e.body?.errors) ? e.body.errors : [];
      this.error = { message: errorMessage(e), errors: list as SaveError['errors'] };
      return false;
    } finally {
      if (owns()) this.busy = '';
    }
  }

  /** Install the form over the version it was opened on. */
  save(): Promise<boolean> {
    const { config, error } = this.checked;
    if (!config) {
      this.error = { message: error, errors: [] };
      return Promise.resolve(false);
    }
    const base = this.base?.version ?? null;
    const message = this.message;
    return this.#act(
      'save',
      (target) => putGraphqlConfig(target, config, base, message),
      (saved) => {
        kept.delete(this.target);
        const { warnings, changed, ...stored } = saved;
        this.#show(stored);
        this.note = {
          text: changed
            ? `Version ${stored.version} is installed.`
            : `Version ${stored.version} already has this configuration.`,
          details: warnings ?? [],
        };
        if (changed) this.#prepend(stored);
      },
    );
  }

  #prepend({ config: _, dataset: __, ...version }: StoredConfig) {
    this.versions = [version, ...this.versions.filter((v) => v.version !== version.version)];
  }

  /** Put a drafted schema in the form. Nothing is installed until it is saved. */
  draft(source: 'shapes' | 'observed', support?: number): Promise<boolean> {
    return this.#act(
      'draft',
      (target, signal) => draftGraphqlSchema(target, { source, support }, signal),
      (d) => {
        this.replaced = this.form.sdl;
        this.form.sdl = d.sdl;
        this.note = {
          text: `Drafted from ${source === 'shapes' ? 'the SHACL shapes' : 'the data'}. Review it, then save it to install it.`,
          details: d.skipped ?? [],
        };
      },
    );
  }

  undoDraft() {
    if (this.replaced === null) return;
    this.form.sdl = this.replaced;
    this.replaced = null;
    this.note = null;
  }

  /** Put a kept version in the form, to read it or to install it again. */
  open(version: number): Promise<boolean> {
    return this.#act(
      'version',
      (target, signal) => graphqlConfig(target, version, signal),
      (stored) => {
        if (!stored) {
          this.error = { message: `Version ${version} is no longer kept.`, errors: [] };
          return;
        }
        this.form = configForm(stored.config);
        this.replaced = null;
        this.note = {
          text:
            version === this.base?.version
              ? `Version ${version} is the installed one.`
              : `The form shows version ${version}. Save it to install it again.`,
          details: [],
        };
      },
    );
  }

  remove(): Promise<boolean> {
    const version = this.base?.version;
    if (version === undefined) return Promise.resolve(false);
    return this.#act(
      'remove',
      (target) => deleteGraphqlConfig(target, version),
      () => {
        kept.delete(this.target);
        this.#show(null);
        this.versions = [];
        this.note = { text: 'The configuration and its versions are removed.', details: [] };
      },
    );
  }

  destroy() {
    this.keep();
    this.#runs.abortAll();
  }
}
