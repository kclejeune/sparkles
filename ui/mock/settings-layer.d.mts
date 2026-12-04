// The types of mock/settings-layer.mjs for TypeScript tests that import it, so that the
// type checker reads these declarations instead of checking the mock's JavaScript.
export type JsonObject = Record<string, unknown>;
export type Pruned<T> = T extends readonly unknown[]
  ? T
  : T extends Record<string, unknown>
    ? { [K in keyof T]?: Pruned<T[K]> }
    : T;

export function isObj(v: unknown): v is JsonObject;
export function clone<T>(v: T): T;
export function esc(k: string): string;
export function pathOf(p: readonly string[]): string;
export function parse(s: string): string[];
export function merge(target: unknown, patch: unknown): unknown;
export function prune<T>(v: T): Pruned<T>;
export function at(v: unknown, p: readonly string[]): unknown;
export function setAt(v: JsonObject, p: readonly string[], x: unknown): void;
export function removeAt(v: JsonObject, p: readonly string[]): void;
export function covers(layer: unknown, p: readonly string[]): boolean;
export function leaves(
  v: unknown,
  base?: string[],
  isLeaf?: (v: unknown, base: string[]) => boolean,
): string[][];
export function diff(from: unknown, to: unknown): unknown;
export class Refused extends Error {
  field: string;
  constructor(field: string, message: string);
}
export function readBody(req: unknown): Promise<string>;
export function effectiveLayer(opts: {
  base: JsonObject;
  declared: JsonObject;
  locked: readonly string[];
  runtime: JsonObject;
}): JsonObject;
export function keepRemovedDeclared(
  next: JsonObject,
  patch: JsonObject,
  declared: JsonObject,
  section: string,
): void;
export function buildSettingsKind(opts: {
  kind: string;
  effective: JsonObject;
  declared: JsonObject;
  runtime: JsonObject;
  locked: readonly string[];
  version: number;
  check: (effective: JsonObject) => void;
  isLeaf?: (v: unknown, base: string[]) => boolean;
  fallbackSource?: 'default' | 'declared';
  removedSection?: string;
  skipLockedOverrides?: boolean;
}): {
  scope: 'server';
  kind: string;
  effective: JsonObject;
  declared: JsonObject;
  runtime: JsonObject;
  sources: Record<string, 'locked' | 'runtime' | 'declared' | 'default'>;
  locked: readonly string[];
  overridden: string[];
  overrides: { path: string; declared: unknown; runtime: unknown }[];
  status: { valid: boolean; error?: string };
  etag: string;
};
