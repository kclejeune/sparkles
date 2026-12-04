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
  const docAndField = [
    '/** Mentions EmptyParameters in JSDoc. */',
    'export interface paths {',
    '    "/$/ping": {',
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
  const interned = internEmptyParameters(docAndField);
  assert.match(interned, /^type EmptyParameters = \{/m);
  assert.match(interned, /parameters: EmptyParameters;/);
  assert.match(interned, /EmptyParameters\?: string;/);

  for (const conflict of [
    'export type EmptyParameters = Record<string, never>;\nexport interface paths {}',
    'interface EmptyParameters {}\nexport interface paths {}',
  ]) {
    assert.throws(() => internEmptyParameters(conflict), /already declare a top-level/);
  }
}

verifyInternEmptyParameters();

const temp = await mkdtemp(join(tmpdir(), 'sparkles-openapi-'));
try {
  const target = join(temp, 'openapi.d.ts');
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
    ],
    { cwd: JS_DIR },
  );
} finally {
  await rm(temp, { recursive: true, force: true });
}
