import assert from 'node:assert/strict';
import { readFile, mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import {
  generateOpenApiTypes,
  internEmptyParameters,
  OPENAPI_TYPES_PATH,
} from './generate-openapi.mjs';

const JS_DIR = resolve(dirname(fileURLToPath(import.meta.url)), '..');

function verifyInternEmptyParameters() {
  const docCommentAndSimilarId = [
    '/**',
    ' * Mentions EmptyParameters in JSDoc, including an unindented declaration example:',
    'type EmptyParameters = unknown;',
    ' */',
    '// type EmptyParameters = unknown;',
    'declare module "EmptyParameters" {}',
    'export type EmptyParameters$ = Record<string, never>;',
    'export interface paths {',
    '    "/api/v1/server/live": {',
    '        parameters: {',
    '            query?: never;',
    '            header?: never;',
    '            path?: never;',
    '            cookie?: never;',
    '        };',
    '        EmptyParameters?: string;',
    '    };',
    '}',
    '',
  ].join('\n');
  const interned = internEmptyParameters(docCommentAndSimilarId);
  assert.match(interned, /^type EmptyParameters = \{/m);
  assert.match(interned, /parameters: EmptyParameters;/);
  assert.match(interned, /EmptyParameters\?: string;/);
  assert.match(interned, /declare module "EmptyParameters" \{\}/);
  assert.match(interned, /export type EmptyParameters\$ = Record<string, never>;/);

  for (const conflict of [
    'export type EmptyParameters = Record<string, never>;\nexport interface paths {}',
    'interface EmptyParameters {}\nexport interface paths {}',
    'declare const EmptyParameters: number;\nexport interface paths {}',
    'declare namespace EmptyParameters {}\nexport interface paths {}',
    'import EmptyParameters = require("x");\nexport interface paths {}',
  ]) {
    assert.throws(() => internEmptyParameters(conflict), /already declare a top-level/);
  }
}

verifyInternEmptyParameters();

const temp = await mkdtemp(join(tmpdir(), 'sparkles-openapi-'));
try {
  // Exercise recursive parent directory creation beside atomic staging/rename.
  const target = join(temp, 'nested', 'out', 'openapi.d.ts');
  const generated = await generateOpenApiTypes(target);
  if (generated !== (await readFile(OPENAPI_TYPES_PATH, 'utf8')))
    throw new Error('Generated client types are stale: pnpm client:gen');
  execFileSync(
    'pnpm',
    [
      'exec',
      'tsc',
      '--ignoreConfig',
      '--noEmit',
      '--skipLibCheck',
      '--module',
      'esnext',
      '--moduleResolution',
      'bundler',
      '--target',
      'es2022',
      'scripts/explanation-contract.ts',
      'scripts/graphql-refusal-contract.ts',
      'scripts/index-status-contract.ts',
      'scripts/update-preview-contract.ts',
    ],
    { cwd: JS_DIR },
  );
} finally {
  await rm(temp, { recursive: true, force: true });
}
