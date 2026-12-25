// What the context bar of a workbench editor offers: the graphs that hold its vocabulary and
// the dataset's branches. The editor also learns from the branches whether the one it shows is
// protected, so a list that could not be read is an error of its own and not an empty list.
import * as api from './api';
import { onBranch } from './branches';
import { LatestRun } from './supersede';

export class WorkbenchSide {
  graphs = $state<string[]>([]);
  branches = $state<api.Branch[]>([]);
  graphsError = $state<string | null>(null);
  branchesError = $state<string | null>(null);
  #runs = new LatestRun();
  #target = '';
  #ds = '';

  constructor(
    /** The query for the vocabulary's graphs, which it binds as `?g`. */
    private query: string,
    private keep: (graph: string) => boolean = () => true,
  ) {}

  /**
   * Read both lists for `branch` of `ds`. A newer call takes the place of one in flight, and
   * a list that fails to read again keeps what the same scope showed before.
   */
  async load(ds: string, branch: string | null): Promise<void> {
    const owns = this.#runs.claim('side');
    const signal = this.#runs.signal('side');
    const target = ds ? onBranch(ds, branch) : '';
    if (target !== this.#target) this.graphs = [];
    if (ds !== this.#ds) this.branches = [];
    this.#target = target;
    this.#ds = ds;
    this.graphsError = null;
    this.branchesError = null;
    if (!ds) return;
    await Promise.all([
      api.select(target, this.query, { nocache: true, signal }).then(
        (rows) => {
          if (!owns()) return;
          this.graphs = rows
            .flatMap((r) => (r.g?.type === 'uri' ? [r.g.value] : []))
            .filter(this.keep);
        },
        (e: unknown) => {
          if (owns()) this.graphsError = api.errorMessage(e);
        },
      ),
      api.branches(ds, signal).then(
        (list) => {
          if (owns()) this.branches = list.branches;
        },
        (e: unknown) => {
          if (!owns()) return;
          // a server without branches has none to protect
          if (api.routeMissing(e)) this.branches = [];
          else this.branchesError = api.errorMessage(e);
        },
      ),
    ]);
  }
}
