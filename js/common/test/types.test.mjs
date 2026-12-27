// The published declarations, as a strict TypeScript consumer reads them.
import { spawnSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { it } from 'node:test';
import assert from 'node:assert/strict';

it('a strict TypeScript consumer compiles against the declarations', () => {
  const tsc = createRequire(import.meta.url).resolve('typescript/bin/tsc');
  const { status, stdout, stderr } = spawnSync(
    process.execPath,
    // prettier-ignore
    [tsc, '--ignoreConfig', '--noEmit', '--strict', '--target', 'es2023',
      '--module', 'nodenext', fileURLToPath(new URL('types.mts', import.meta.url))],
    { encoding: 'utf8' },
  );
  assert.equal(status, 0, stdout + stderr);
});
