// Verify what npm selected, including the optional native dependency, before importing it.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { createReadStream, readFileSync } from 'node:fs';
import { resolve } from 'node:path';

const [, , version, target, directory = '.'] = process.argv;
const { packages } = JSON.parse(readFileSync('node_modules/.package-lock.json', 'utf8'));
for (const name of ['common', 'client', 'engine', `engine-${target}`]) {
  const path = `node_modules/@sparkles-rdf/${name}`;
  const installed = packages[path];
  assert.equal(installed?.version, version, path);
  const hash = createHash('sha512');
  const archive = resolve(directory, `sparkles-rdf-${name}-${version}.tgz`);
  for await (const chunk of createReadStream(archive)) hash.update(chunk);
  assert.equal(installed.integrity, 'sha512-' + hash.digest('base64'), archive);
}
