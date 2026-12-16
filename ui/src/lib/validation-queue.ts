import type { ShaclResult, ShaclReport, ShexReport, ValidationCheck } from './api';
import { firstResult } from './write-validation';

export type ValidationInputs = {
  target: string;
  shapes: string;
  map?: string;
  options: {
    graph: string;
    reasoning?: boolean;
    syntax?: 'turtle' | 'shaclc';
    onlyNonconformant?: boolean;
  };
};
export type ValidationRun<T extends ShaclReport | ShexReport = ShaclReport | ShexReport> =
  ValidationInputs & {
    report: T;
    elapsed: number;
    started: string;
  };

export function sameInputs(run: ValidationInputs, current: ValidationInputs) {
  return (
    run.target === current.target &&
    run.shapes === current.shapes &&
    run.map === current.map &&
    run.options.graph === current.options.graph &&
    run.options.syntax === current.options.syntax &&
    run.options.reasoning === current.options.reasoning &&
    run.options.onlyNonconformant === current.options.onlyNonconformant
  );
}

export function downloadValidation(blob: Blob, target: string, suffix: string) {
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = target.replace(/[^\w.-]+/g, '_') + '-' + suffix;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export function findingText(r: ShaclResult) {
  return [
    r.focusNode,
    r.resultPath,
    r.sourceShape,
    r.sourceConstraintComponent,
    r.value,
    r.severity,
  ]
    .map((t) => (t?.type === 'triple' ? JSON.stringify(t.value) : t?.value))
    .concat(r.messages)
    .join(' ');
}

export function rejectionText(r: ValidationCheck) {
  const first = firstResult(r);
  return [first?.node, first?.shape, r.kind, r.strategy, r.status].join(' ');
}

export function filterFindings<T>(rows: readonly T[], text: (row: T) => string, query: string) {
  const q = query.trim().toLowerCase();
  return q ? rows.filter((row) => text(row).toLowerCase().includes(q)) : rows;
}
