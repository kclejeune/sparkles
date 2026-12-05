import { mkdir, mkdtemp, readFile, rename, rm, writeFile } from 'node:fs/promises';
import { execFileSync } from 'node:child_process';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import ts from 'typescript';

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

function hasTopLevelDeclaration(source, name) {
  const sourceFile = ts.createSourceFile(
    'openapi.d.ts',
    source,
    ts.ScriptTarget.Latest,
    false,
    ts.ScriptKind.TS,
  );
  for (const stmt of sourceFile.statements) {
    if (
      (ts.isTypeAliasDeclaration(stmt) ||
        ts.isInterfaceDeclaration(stmt) ||
        ts.isClassDeclaration(stmt) ||
        ts.isEnumDeclaration(stmt) ||
        ts.isFunctionDeclaration(stmt)) &&
      stmt.name?.text === name
    ) {
      return true;
    }
    if (ts.isModuleDeclaration(stmt) && ts.isIdentifier(stmt.name) && stmt.name.text === name) {
      return true;
    }
    if (ts.isImportEqualsDeclaration(stmt) && stmt.name.text === name) {
      return true;
    }
    if (ts.isVariableStatement(stmt)) {
      for (const decl of stmt.declarationList.declarations) {
        if (ts.isIdentifier(decl.name) && decl.name.text === name) {
          return true;
        }
      }
    }
    if (ts.isImportDeclaration(stmt) && stmt.importClause) {
      if (stmt.importClause.name?.text === name) {
        return true;
      }
      const bindings = stmt.importClause.namedBindings;
      if (bindings && ts.isNamespaceImport(bindings) && bindings.name.text === name) {
        return true;
      }
      if (
        bindings &&
        ts.isNamedImports(bindings) &&
        bindings.elements.some((el) => el.name.text === name)
      ) {
        return true;
      }
    }
    if (
      ts.isExportDeclaration(stmt) &&
      stmt.exportClause &&
      ts.isNamedExports(stmt.exportClause) &&
      stmt.exportClause.elements.some((el) => el.name.text === name)
    ) {
      return true;
    }
  }
  return false;
}

export function internEmptyParameters(source) {
  const normalized = source.replaceAll('\r\n', '\n');
  if (hasTopLevelDeclaration(normalized, EMPTY_PARAMETERS_ALIAS_NAME)) {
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
  await mkdir(outDir, { recursive: true });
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
