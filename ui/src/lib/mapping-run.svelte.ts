// One run of a stored mapping from the Mappings page: a dry run first, then the run itself
// with the inputs the dry run read. Changing an input discards the preview, so a run always
// follows a preview of the same request.

import { ApiError, cancelTask, errorMessage, getTask, type Task } from './api';
import { sleep } from './algo';
import {
  canReplace,
  previewMapping,
  requiredFiles,
  RUN_DEFAULTS,
  runMapping,
  runOfTask,
  runParts,
  type MappingPreview,
  type MappingRun,
  type RunOptions,
  type StoredMapping,
} from './mappings';
import type { Revision } from './reviewed-revision';

export type MappingRunDeps = {
  preview: typeof previewMapping;
  run: typeof runMapping;
  getTask: typeof getTask;
  cancelTask: typeof cancelTask;
  /** Milliseconds between two reads of a running task. */
  poll: number;
};

const defaults: MappingRunDeps = {
  preview: previewMapping,
  run: runMapping,
  getTask,
  cancelTask,
  poll: 1000,
};

export class MappingRunState {
  /** The dataset and branch the run writes to, as `ds` or `ds@branch`. */
  target = $state('');
  mapping = $state.raw<StoredMapping | null>(null);
  options = $state<RunOptions>({ ...RUN_DEFAULTS });
  files = $state.raw<Record<string, File | undefined>>({});
  extra = $state.raw<File[]>([]);

  busy = $state<'preview' | 'run' | null>(null);
  preview = $state.raw<MappingPreview | null>(null);
  result = $state.raw<MappingRun | null>(null);
  task = $state.raw<Task | null>(null);
  error = $state<string | null>(null);

  /** The head the preview read, which the run requires with `If-Match`. */
  #revision = $state.raw<Revision | null>(null);
  #seq = 0;
  #ctl: AbortController | null = null;
  #deps: MappingRunDeps;

  /** Called after a run finished, while its mapping and target are still on the screen. */
  onfinished: ((target: string, name: string) => void) | null = null;

  constructor(deps: Partial<MappingRunDeps> = {}) {
    this.#deps = { ...defaults, ...deps };
  }

  get required(): string[] {
    return requiredFiles(this.mapping?.summary);
  }

  get missing(): string[] {
    return runParts(this.required, this.files, this.extra).missing;
  }

  get replaceable(): boolean {
    return canReplace(this.mapping?.summary, this.options.graph);
  }

  /** Why the dry run cannot start, or null when it can. */
  get blocked(): string | null {
    if (!this.mapping || !this.target) return 'Choose a mapping.';
    if (this.missing.length) return `Choose the file for ${this.missing.join(', ')}.`;
    if (this.options.mode === 'replace' && !this.replaceable)
      return 'The mapping computes its graphs from the data, so replacing needs a single graph.';
    return null;
  }

  /** Whether the preview on the screen found that the run would succeed. */
  get #accepted(): boolean {
    return !!this.preview && ['commit', 'no-change'].includes(this.preview.outcome);
  }

  /** The head to run on, or null when the server did not confirm the one the preview read. */
  get #reviewed(): Revision | null {
    return this.#revision && this.#revision.commit === this.preview?.head ? this.#revision : null;
  }

  /** Whether the preview on the screen allows the run. */
  get ready(): boolean {
    return !this.busy && this.#accepted && !!this.#reviewed;
  }

  /** Whether only the unconfirmed head of the preview holds the run back. */
  get unverified(): boolean {
    return this.#accepted && !this.#reviewed;
  }

  /** Point the form at a mapping and a branch. A run in flight keeps its own target. */
  open(target: string, mapping: StoredMapping | null) {
    const same =
      this.target === target &&
      this.mapping?.name === mapping?.name &&
      this.mapping?.version.version === mapping?.version.version;
    // a refreshed listing brings the same version with a newer last run
    this.mapping = mapping;
    if (same) return;
    const other = this.target.split('@')[0] !== target.split('@')[0];
    if (other || this.#name !== mapping?.name) {
      this.options = { ...RUN_DEFAULTS };
      this.files = {};
      this.extra = [];
    }
    this.#name = mapping?.name;
    this.target = target;
    this.#drop();
  }
  #name: string | undefined;

  set(change: Partial<RunOptions>) {
    this.options = { ...this.options, ...change };
    // the note goes into the commit message only, which the preview does not show
    if (Object.keys(change).some((k) => k !== 'note')) this.#drop();
  }

  setFile(name: string, file: File | undefined) {
    this.files = { ...this.files, [name]: file };
    this.#drop();
  }

  setExtra(files: File[]) {
    this.extra = files;
    this.#drop();
  }

  /** Forget the preview and the last answer, and stop following what is in flight. */
  #drop() {
    this.#seq++;
    this.#ctl?.abort();
    this.#ctl = null;
    this.#revision = null;
    this.preview = null;
    this.result = null;
    this.task = null;
    this.error = null;
    this.busy = null;
  }

  destroy() {
    this.#drop();
  }

  async dryRun() {
    const m = this.mapping;
    if (!m || this.blocked || this.busy) return;
    this.#drop();
    const seq = this.#seq;
    this.busy = 'preview';
    const ctl = (this.#ctl = new AbortController());
    try {
      const { parts } = runParts(this.required, this.files, this.extra);
      const r = await this.#deps.preview(
        this.target,
        m,
        { ...this.options, note: '' },
        parts,
        ctl.signal,
      );
      if (seq !== this.#seq) return;
      this.preview = r.preview;
      this.#revision = r.revision;
    } catch (e) {
      if (seq === this.#seq) this.error = errorMessage(e);
    } finally {
      if (seq === this.#seq) this.busy = null;
    }
  }

  /** Commit the previewed run. A write is never aborted here once it was sent. */
  async run() {
    const m = this.mapping;
    const revision = this.#reviewed;
    if (!m || !this.ready || !revision) return;
    // another mapping, target or input takes the form over, and this run's answer then
    // changes nothing on the screen
    const seq = this.#seq;
    const target = this.target;
    this.busy = 'run';
    this.error = null;
    try {
      const { parts } = runParts(this.required, this.files, this.extra);
      const r = await this.#deps.run(target, m, this.options, parts, revision);
      let run: MappingRun | null;
      if ('task' in r) {
        if (seq !== this.#seq) return;
        run = await this.#follow(r.task, seq);
      } else run = r.run;
      if (seq !== this.#seq) return;
      this.result = run;
      this.preview = null;
      this.#revision = null;
      this.onfinished?.(target, m.name);
    } catch (e) {
      if (seq !== this.#seq) return;
      this.preview = null;
      this.#revision = null;
      this.error =
        e instanceof ApiError && e.status === 412
          ? 'The branch changed after the dry run, so nothing was written. Preview the run again.'
          : e instanceof ApiError && e.status === 0
            ? 'The connection was lost during the run, which may have committed. Check the run history before running it again.'
            : errorMessage(e);
    } finally {
      if (seq === this.#seq) {
        this.busy = null;
        this.task = null;
      }
    }
  }

  async #follow(task: Task, seq: number): Promise<MappingRun | null> {
    let t = task;
    this.task = t;
    while (t.state === 'queued' || t.state === 'running') {
      await sleep(this.#deps.poll);
      if (seq !== this.#seq) return null;
      try {
        t = await this.#deps.getTask(t.id);
      } catch (e) {
        throw new Error(
          `The state of task ${t.id} could not be read, and the run may still finish. ${errorMessage(e)}`,
        );
      }
      if (seq !== this.#seq) return null;
      this.task = t;
    }
    if (t.state === 'cancelled') throw new Error('The run was cancelled.');
    if (t.state === 'failed') throw new Error(t.message ?? 'The run failed.');
    return runOfTask(t);
  }

  /** Ask the server to stop a run that became a task. */
  async cancel() {
    const t = this.task;
    if (!t) return;
    try {
      await this.#deps.cancelTask(t.id);
    } catch (e) {
      if (this.task?.id === t.id) this.error = errorMessage(e);
    }
  }
}
