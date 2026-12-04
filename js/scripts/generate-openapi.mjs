import { readFile, writeFile } from 'node:fs/promises';
import { execFileSync } from 'node:child_process';
import { dirname, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const JS_DIR = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const SPEC_PATH = resolve(JS_DIR, '../docs/openapi.json');
export const OPENAPI_TYPES_PATH = resolve(JS_DIR, 'client/src/openapi.d.ts');

const EMPTY_PARAMETERS_ALIAS_NAME = 'EmptyParameters';
const EMPTY_PARAMETERS_ALIAS_DECL = [
  `type ${EMPTY_PARAMETERS_ALIAS_NAME} = {`,
  '    query?: never;',
  '    header?: never;',
  '    path?: never;',
  '    cookie?: never;',
  '};',
].join('\n');

const EMPTY_PARAMETERS_BLOCK =
  /^([ \t]*)parameters: \{\n\1    query\?: never;\n\1    header\?: never;\n\1    path\?: never;\n\1    cookie\?: never;\n\1\};$/gm;

const PATHS_ANCHOR = 'export interface paths {';

export function internEmptyParameters(source) {
  const normalized = source.replaceAll('\r\n', '\n');
  if (new RegExp(`\\b${EMPTY_PARAMETERS_ALIAS_NAME}\\b`).test(normalized)) {
    throw new Error(
      `Generated OpenAPI types already define or reference ${EMPTY_PARAMETERS_ALIAS_NAME}`,
    );
  }

  let replacements = 0;
  const interned = normalized.replace(EMPTY_PARAMETERS_BLOCK, (_match, indent) => {
    replacements += 1;
    return `${indent}parameters: ${EMPTY_PARAMETERS_ALIAS_NAME};`;
  });

  if (replacements === 0) {
    return interned;
  }

  const anchorIndex = interned.indexOf(PATHS_ANCHOR);
  if (anchorIndex === -1) {
    throw new Error(`Could not find \`${PATHS_ANCHOR}\` in generated OpenAPI types`);
  }

  return (
    interned.slice(0, anchorIndex) +
    `${EMPTY_PARAMETERS_ALIAS_DECL}\n` +
    interned.slice(anchorIndex)
  );
}

export async function generateOpenApiTypes(outputPath = OPENAPI_TYPES_PATH) {
  execFileSync('pnpm', ['exec', 'openapi-typescript', SPEC_PATH, '-o', outputPath], {
    cwd: JS_DIR,
  });
  const raw = await readFile(outputPath, 'utf8');
  const processed = internEmptyParameters(raw);
  await writeFile(outputPath, processed, 'utf8');
  return processed;
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  await generateOpenApiTypes(process.argv[2] ? resolve(process.argv[2]) : OPENAPI_TYPES_PATH);
}
