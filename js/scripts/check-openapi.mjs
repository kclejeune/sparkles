import { readFile, mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { generateOpenApiTypes, OPENAPI_TYPES_PATH } from './generate-openapi.mjs';

const JS_DIR = resolve(dirname(fileURLToPath(import.meta.url)), '..');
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
