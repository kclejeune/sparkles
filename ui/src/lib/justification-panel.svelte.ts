import { untrack } from 'svelte';
import * as api from './api';
import { formatJustificationError } from './reasoning-ux';

export type JustificationPanelProps = {
  ds: string;
  finding?: api.DiagnosticFinding;
  commit: number;
  initial?: api.Justification | null;
  initials?: api.Justification[];
  initialComplete?: boolean;
  classIri?: string;
  profile?: string;
  inputs?: api.JustificationInputs;
  autoStart?: boolean;
};

export function justificationTargetKey(p: {
  ds: string;
  commit: number;
  classIri?: string;
  finding?: api.DiagnosticFinding;
  profile?: string;
  inputs?: api.JustificationInputs;
}): string {
  const inputsKey = p.inputs
    ? `${p.inputs.dataGraphs.join(',')}|${(p.inputs.ontologyGraphs ?? []).join(',')}|${p.inputs.imports ?? ''}`
    : '';
  const findingKey = p.finding
    ? `${p.finding.check}|${p.finding.rule}|${p.finding.focus.type}:${p.finding.focus.value}`
    : '';
  return `${p.ds}\0${p.commit}\0${p.classIri ?? ''}\0${findingKey}\0${p.profile ?? ''}\0${inputsKey}`;
}

/**
 * Reactive controller for `JustificationPanel.svelte`.
 * Tracks the last synced and auto-started target keys non-reactively and updates
 * internal `$state` inside `untrack()` so mutating `results` never re-triggers the
 * sync `$effect` or causes `effect_update_depth_exceeded`.
 */
export class JustificationPanelState {
  results = $state<api.Justification[]>([]);
  complete = $state<boolean | null>(null);
  busy = $state(false);
  error = $state('');

  #controller: AbortController | null = null;
  #generation = 0;
  #lastTargetKey = '';
  #lastAutoStartedKey = '';
  #current: JustificationPanelProps | null = null;

  constructor(private runJustify: typeof api.justify = api.justify) {}

  sync(props: JustificationPanelProps) {
    const key = justificationTargetKey(props);
    const seed = props.initials ?? (props.initial ? [props.initial] : []);
    const seedComplete = props.initialComplete ?? null;
    const shouldAuto = Boolean(
      props.autoStart && !seed.length && (props.classIri || props.finding),
    );
    untrack(() => {
      this.#current = props;
      if (key !== this.#lastTargetKey) {
        this.#lastTargetKey = key;
        this.#lastAutoStartedKey = '';
        this.#controller?.abort();
        this.#generation++;
        this.results = seed;
        this.complete = seedComplete;
        this.error = '';
        this.busy = false;
      } else if (seed.length > 0 && this.results.length === 0 && !this.busy) {
        this.results = seed;
        this.complete = seedComplete;
      }
      if (shouldAuto && this.#lastAutoStartedKey !== key) {
        this.#lastAutoStartedKey = key;
        void this.justify();
      }
    });
  }

  async justify() {
    const p = this.#current;
    if (!p) return;
    const query = p.classIri ? { class: p.classIri } : p.finding ? { finding: p.finding } : null;
    if (!query) return;
    this.#controller?.abort();
    const ctl = new AbortController();
    this.#controller = ctl;
    const current = ++this.#generation;
    this.busy = true;
    this.error = '';
    try {
      const report = await this.runJustify(p.ds, query, {
        at: String(p.commit),
        profile: p.profile,
        inputs: p.inputs,
        signal: ctl.signal,
      });
      if (this.#generation === current) {
        this.results = report.results[0]?.justifications ?? [];
        this.complete = report.complete;
      }
    } catch (failure) {
      if (
        this.#generation === current &&
        !(failure instanceof DOMException && failure.name === 'AbortError')
      ) {
        this.error = formatJustificationError(failure);
      }
    } finally {
      if (this.#generation === current) this.busy = false;
    }
  }

  destroy() {
    this.#generation++;
    this.#controller?.abort();
    this.#controller = null;
  }
}
