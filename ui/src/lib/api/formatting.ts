import { json, jsonBody, workspaceRead } from './client';

/** The languages `POST /api/v1/tools/format` knows. */
export type FormatLanguage =
  | 'sparql'
  | 'turtle'
  | 'trig'
  | 'ntriples'
  | 'nquads'
  | 'jsonld'
  | 'shaclc';

/** The style options (the `.sparklesfmt.toml` keys in camelCase); omitted ones take the defaults. */
export type FormatOptions = {
  lineWidth?: number;
  indentWidth?: number;
  sort?: boolean;
  prunePrefixes?: boolean;
  directiveStyle?: 'sparql' | 'turtle';
  prefixGroups?: string[][];
  typeShorthand?: boolean;
  compactIris?: boolean;
  quoteStyle?: 'double' | 'preserve';
  operatorPosition?: 'leading' | 'trailing';
  turtleLayout?: 'diff' | 'conventional';
  alignValues?: boolean;
};

export type FormatRequest = {
  text: string;
  /** sniffed from the text when absent */
  language?: FormatLanguage;
  /** the cursor, in UTF-16 code units (the editor's unit) */
  cursorOffset?: number;
  options?: FormatOptions;
};

export type FormatWarning = {
  code: string;
  message: string;
  line: number;
  column: number;
};

export type FormatResult = {
  text: string;
  changed: boolean;
  language: FormatLanguage;
  /** the cursor mapped into `text` (UTF-16 code units), `null` without one */
  cursorOffset: number | null;
  warnings: FormatWarning[];
};

/**
 * Format a document. Throws an `ApiError`: `400` with `code` `syntax` and the error's `line`
 * and `column`, `400` `bad-request`, `415` for a language that does not format, `422` when the
 * formatter refuses its own output (`unsafe-format`, `unstable-format`, `unsupported-syntax`).
 */
export const format = (req: FormatRequest, signal?: AbortSignal) =>
  json<FormatResult>('/api/v1/tools/format', { ...jsonBody(req), ...workspaceRead(signal) });

export type LintSeverity = 'error' | 'warning' | 'info' | 'hint';

/** `POST /api/v1/tools/lint` (and the browser module's `lint`): SPARQL, Turtle or TriG. */
export type LintRequest = {
  text: string;
  language?: FormatLanguage;
  /** rule levels over the defaults: a severity or `off` */
  rules?: Record<string, LintSeverity | 'off'>;
  /** apply the safe fixes and return the fixed `text` */
  fix?: boolean;
};

export type LintEdit = { from: number; to: number; insert: string };

export type LintDiagnostic = {
  rule: string;
  severity: LintSeverity;
  message: string;
  line: number;
  column: number;
  endLine: number;
  endColumn: number;
  /** the range in UTF-16 code units (the editor's unit) */
  from: number;
  to: number;
  /** a safe fix */
  fix?: { title: string; edits: LintEdit[] };
};

export type LintResult = {
  language: string;
  diagnostics: LintDiagnostic[];
  /** with `fix`: the fixed text and the number of fixes applied */
  text?: string;
  applied?: number;
};

/**
 * Lint a document. A syntax error is a finding (`rule: 'syntax'`), not an error. Throws an
 * `ApiError`: `400` `bad-request`, `415` for a language lint does not take, `404` when the
 * server turned formatting off.
 */
export const lint = (req: LintRequest, signal?: AbortSignal) =>
  json<LintResult>('/api/v1/tools/lint', { ...jsonBody(req), ...workspaceRead(signal) });
