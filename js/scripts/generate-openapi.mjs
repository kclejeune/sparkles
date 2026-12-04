import { mkdtemp, readFile, rename, rm, writeFile } from 'node:fs/promises';
import { execFileSync } from 'node:child_process';
import { dirname, join, resolve } from 'node:path';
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

// Only reject conflicting top-level declarations, never JSDoc text or indented schema fields.
const TOP_LEVEL_COLLISION = new RegExp(
  `^(?:export\\s+)?(?:declare\\s+)?(?:type|interface|class|enum|namespace|const|let|var|function)\\s+${EMPTY_PARAMETERS_ALIAS_NAME}\\b`,
  'm',
);

const PATHS_ANCHOR = 'export interface paths {';

export function internEmptyParameters(source) {
  const normalized = source.replaceAll('\r\n', '\n');
  if (TOP_LEVEL_COLLISION.test(normalized)) {
    throw new Error(
      `Generated OpenAPI types already declare a top-level ${EMPTY_PARAMETERS_ALIAS_NAME}`,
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
  const outDir = dirname(outputPath);
  const stagingDir = await mkdtemp(join(outDir, '.openapi-gen-'));
  try {
    const rawPath = join(stagingDir, 'raw.d.ts');
    const stagedPath = join(stagingDir, 'openapi.d.ts');
    execFileSync('pnpm', ['exec', 'openapi-typescript', SPEC_PATH, '-o', rawPath], {
      cwd: JS_DIR,
    });
    const raw = await readFile(rawPath, 'utf8');
    const processed = internEmptyParameters(raw);
    await writeFile(stagedPath, processed, 'utf8');
    await rename(stagedPath, outputPath);
    return processed;
  } finally {
    await rm(stagingDir, { recursive: true, force: true });
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  await generateOpenApiTypes(process.argv[2] ? resolve(process.argv[2]) : OPENAPI_TYPES_PATH);
}
