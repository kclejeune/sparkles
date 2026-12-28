// A Vite plugin that writes licenses.txt into the client build: the license and notice
// files of every npm package with code or assets in the bundle (devDependencies included:
// the Svelte runtime and SvelteKit's client ship, the compilers and test tools do not).
//
// The packages come from the bundle itself: the modules of the output chunks (JavaScript
// that survived tree shaking, and stylesheets) and the source files of the emitted assets
// (fonts), each attributed to the package under the last `node_modules/` of its path.
// Everything is read from node_modules, so the output depends only on the lockfile and
// is reproducible; `mise run licenses` copies it to THIRD_PARTY_LICENSES-UI.md and
// `mise run licenses:check` fails when the copy is out of date.
//
// The build fails when a shipped package has no license that PERMISSIVE allows.
import { createHash } from 'node:crypto';
import { existsSync, readdirSync, readFileSync, realpathSync, statSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join, resolve } from 'node:path';

/** @typedef {{ dir: string, name: string, version: string, license: string, author: string }} Package */

/**
 * SPDX identifiers a shipped package may be used under. All of them only ask for the
 * copyright and license text to travel with the code. OFL-1.1 is the fonts' license
 * (@fontsource-variable/*): it allows bundling the fonts with any software.
 */
export const PERMISSIVE = new Set([
  '0BSD',
  'Apache-2.0',
  'BlueOak-1.0.0',
  'BSD-2-Clause',
  'BSD-3-Clause',
  'CC0-1.0',
  'ISC',
  'MIT',
  'MIT-0',
  'OFL-1.1',
  'Unlicense',
  'Zlib',
]);

/** File names (case-insensitive) that carry a license or a notice, not scripts. */
const LICENSE_FILE = /^(licen[cs]e|copying|copyright|notice|unlicense)([-._].*)?$/i;
const SCRIPT = /\.([cm]?[jt]s|json)$/i;

/**
 * Where a license file goes on to list the licenses of the code that the package's own
 * published files bundle (Vite's LICENSE.md): that code is not in the UI bundle.
 */
const BUNDLED = /^# Licenses of bundled dependencies$/m;

/**
 * Packages behind the bundler's virtual modules (`\0name/...`): runtime helpers that
 * Vite and Rolldown write into the output.
 */
const VIRTUAL = ['vite', 'rolldown'];

/**
 * Whether an SPDX expression can be satisfied with PERMISSIVE licenses alone (`OR`: one
 * side, `AND`: both, `WITH`: the exception's base license).
 * @param {string} expr
 */
export function permissive(expr) {
  const tokens = expr.match(/\(|\)|[^\s()]+/g) ?? [];
  let i = 0;
  /** @returns {boolean} */
  const or = () => {
    let ok = and();
    while (tokens[i] === 'OR') {
      i++;
      ok = and() || ok;
    }
    return ok;
  };
  /** @returns {boolean} */
  const and = () => {
    let ok = atom();
    while (tokens[i] === 'AND') {
      i++;
      ok = atom() && ok;
    }
    return ok;
  };
  /** @returns {boolean} */
  const atom = () => {
    const t = tokens[i++];
    if (t === '(') {
      const ok = or();
      if (tokens[i++] !== ')') throw new Error(`unbalanced SPDX expression ${expr}`);
      return ok;
    }
    if (tokens[i] === 'WITH') i += 2;
    return t !== undefined && PERMISSIVE.has(t.replace(/\+$/, ''));
  };
  const ok = or();
  return ok && i === tokens.length;
}

/**
 * Packages whose published files already hold the code of their dependencies (MapLibre's
 * dist bundles them, without imports the bundle would show): those dependencies ship too.
 */
const PREBUNDLED = new Set(['maplibre-gl']);

/**
 * The directories of a package's dependencies and theirs in turn (installed next to it,
 * as pnpm and npm lay them out), real paths; type declarations, which ship no code, left
 * out.
 * @param {string} dir
 * @returns {string[]}
 */
export function bundledDependencies(dir) {
  /** @type {Set<string>} */
  const seen = new Set();
  const todo = [realpathSync(dir)];
  while (todo.length) {
    const d = /** @type {string} */ (todo.pop());
    const pkg = JSON.parse(readFileSync(join(d, 'package.json'), 'utf8'));
    for (const name of Object.keys(pkg.dependencies ?? {})) {
      if (name.startsWith('@types/')) continue;
      // next to the package in its node_modules, or in one further up
      let found = null;
      for (let up = d; !found;) {
        const m = /^(.*\/node_modules)\//.exec(up.replaceAll('\\', '/'));
        if (!m) break;
        const cand = join(m[1], name);
        if (existsSync(join(cand, 'package.json'))) found = realpathSync(cand);
        up = m[1];
      }
      if (!found) throw new Error(`licenses: ${pkg.name} depends on ${name}, not installed`);
      if (!seen.has(found)) {
        seen.add(found);
        todo.push(found);
      }
    }
  }
  return [...seen].sort();
}

/**
 * The package directory of a file under node_modules (the last `node_modules/` of its
 * path, then the scope and the name), or null.
 * @param {string} file
 */
function packageDir(file) {
  const m = /^(.*\/node_modules\/(?:@[^/]+\/)?[^/]+)\//.exec(file.replaceAll('\\', '/'));
  return m ? m[1] : null;
}

/** The MIT License, for packages that declare it without a license file. */
const MIT = `MIT License

Copyright (c) {holders}

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.`;

const MIT_BODY_NORMALIZED = MIT.slice(MIT.indexOf('Permission is hereby granted'))
  .replace(/\s+/g, ' ')
  .trim();
const MIT_TITLE_LINE = /^(?:the\s+)?mit\s+license(?:\s*\(mit\))?$/i;
const COPYRIGHT_LINE =
  /^copyright(?:\s+(?:\(c\)|©))?\s+(?:(?:19|20)\d{2}(?:\s*[-–]\s*(?:(?:19|20)\d{2}|present)|\s*,\s*(?:19|20)\d{2})*,?\s+)(.+)$/i;
const TRAILING_CONTACT =
  /\s+(?:<https?:\/\/[^\s<>]+>|<[^\s<>@]+@[^\s<>@]+>|\(https?:\/\/[^\s()]+\))$/i;
const COPYRIGHT_FORBIDDEN_PUNCT = /[;:!?()[\]<>—–]|--|\s-\s/;
const COPYRIGHT_SENTENCE_BREAK = /(?<!\b[A-Za-z])\.\s+\S/;
const COPYRIGHT_RESTRICTION_WORDS =
  /\b(?:non-?commercial|commercial|licen[cs]e[ds]?|restrict(?:ed|ion|ions)?|prohibit(?:ed|s)?|forbid(?:den|s)?|permission|terms?|conditions?|redistribut(?:e|ion)|modif(?:y|ication)|patent|trademark|warranty|except|unless|only|subject\s+to|all\s+rights\s+reserved|personal\s+use|academic|educational|internal\s+use|evaluation|proprietary|confidential|gpl|agpl|lgpl|mpl|apache|bsd|copyleft)\b/i;

/**
 * Whether a preamble line is a plain single-clause copyright notice
 * (`Copyright (c)? <years> <holder>`) with no trailing restriction sentence or license terms.
 * @param {string} line
 */
function isStandardCopyrightLine(line) {
  const match = COPYRIGHT_LINE.exec(line);
  if (!match) return false;
  const holder = match[1].replace(TRAILING_CONTACT, '').trim();
  if (!holder) return false;
  if (COPYRIGHT_FORBIDDEN_PUNCT.test(holder)) return false;
  if (COPYRIGHT_SENTENCE_BREAK.test(holder)) return false;
  if (COPYRIGHT_RESTRICTION_WORDS.test(holder)) return false;
  return true;
}

/**
 * Whether `text` matches the complete standard MIT license text, allowing only an optional
 * standard MIT title and one or more plain copyright-holder/year lines before the grant.
 * @param {string} text
 */
export function isStandardMitText(text) {
  const lines = text
    .replaceAll('\r\n', '\n')
    .split('\n')
    .map((line) => line.trim());
  const grantIndex = lines.findIndex((line) => /^Permission is hereby granted\b/.test(line));
  if (grantIndex === -1) return false;

  const preamble = lines.slice(0, grantIndex).filter(Boolean);
  let sawCopyright = false;
  for (let i = 0; i < preamble.length; i++) {
    const line = preamble[i];
    if (i === 0 && MIT_TITLE_LINE.test(line)) continue;
    if (isStandardCopyrightLine(line)) {
      sawCopyright = true;
      continue;
    }
    return false;
  }
  if (!sawCopyright) return false;

  const body = lines.slice(grantIndex).join(' ').replace(/\s+/g, ' ').trim();
  return body === MIT_BODY_NORMALIZED;
}

/**
 * Infer a permissive SPDX identifier from a package's shipped LICENSE file when
 * `package.json` omits the `license` field (e.g. `svelte-toolbelt`).
 * Only matches when every license file in the package carries the complete standard MIT text.
 * @param {string} dir
 */
export function inferLicenseFromFiles(dir) {
  const candidates = licenseFiles(dir).filter(([name]) => !name.toLowerCase().startsWith('notice'));
  if (candidates.length === 0) return '';
  return candidates.every(([, text]) => isStandardMitText(text)) ? 'MIT' : '';
}

/**
 * @param {string} dir
 * @returns {Package}
 */
function readPackage(dir) {
  const pkg = JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8'));
  // the old `licenses: [{ type }]` form means any of them
  const license =
    typeof pkg.license === 'string'
      ? pkg.license
      : Array.isArray(pkg.licenses)
        ? pkg.licenses.map((/** @type {{ type: string }} */ l) => l.type).join(' OR ')
        : inferLicenseFromFiles(dir);
  // `author`: a string ("Name <mail> (url)") or { name }
  const author = (typeof pkg.author === 'string' ? pkg.author : (pkg.author?.name ?? ''))
    .replace(/\s*[<(].*$/, '')
    .trim();
  return { dir, name: pkg.name, version: pkg.version, license, author };
}

/**
 * (name, text) of the license and notice files at the top of a package.
 * @param {string} dir
 * @returns {[string, string][]}
 */
function licenseFiles(dir) {
  return readdirSync(dir)
    .filter((f) => LICENSE_FILE.test(f) && !SCRIPT.test(f) && statSync(join(dir, f)).isFile())
    .sort()
    .map((f) => [
      f,
      readFileSync(join(dir, f), 'utf8')
        .replaceAll('\r\n', '\n')
        .split(BUNDLED)[0]
        .replace(/^\n+|\s+$/g, ''),
    ]);
}

/**
 * The license texts of a package: its files, or, without any, the standard text of its
 * license (MIT only), as `[file, text]` pairs.
 * @param {Package} p
 * @returns {[string, string][]}
 */
function licenseTexts(p) {
  const files = licenseFiles(p.dir);
  if (files.length > 0) return files;
  if (/\bMIT\b/.test(p.license))
    return [['MIT (standard text)', MIT.replace('{holders}', p.author || `the ${p.name} authors`)]];
  throw new Error(`${p.name} ${p.version}: no license file`);
}

/**
 * Texts that differ only in white space are the same text.
 * @param {string} text
 */
const key = (text) =>
  createHash('sha256').update(text.split(/\s+/).filter(Boolean).join(' ')).digest('hex');

/**
 * A code fence longer than any backtick run in `text`.
 * @param {string} text
 */
const fence = (text) =>
  '`'.repeat(Math.max(3, ...(text.match(/`+/g) ?? []).map((m) => m.length + 1)));

/**
 * The notices, as Markdown (THIRD_PARTY_LICENSES-UI.md).
 * @param {Package[]} pkgs
 */
export function render(pkgs) {
  /** @type {Map<string, { text: string, file: string, users: string[] }>} */
  const byText = new Map();
  /** @type {[Package, string[]][]} */
  const rows = [];
  for (const p of pkgs) {
    const files = licenseTexts(p);
    rows.push([p, files.map(([f]) => f)]);
    for (const [file, text] of files) {
      const k = key(text);
      if (!byText.has(k)) byText.set(k, { text, file, users: [] });
      byText.get(k)?.users.push(`${p.name} ${p.version}`);
    }
  }
  const o = [
    '# Third-party licenses: web UI\n',
    'The web UI embedded in the `sparkles` binary (served under `/ui/`) bundles code and ' +
      'fonts from the npm packages below. Their licenses and notices follow, each text once, ' +
      'with the packages that ship it. The running server serves this file at ' +
      '`/ui/licenses.txt`.\n',
    'Generated by the UI build (`ui/scripts/licenses.js`) from the packages in the bundle; ' +
      '`mise run licenses` copies it here. Do not edit.\n',
    '## Packages\n',
    '| Package | Version | License | Files |',
    '|---|---|---|---|',
    ...rows.map(
      ([p, files]) =>
        `| ${p.name} | ${p.version} | ${p.license.replaceAll('|', '\\|')} | ${files.join(', ')} |`,
    ),
    '',
    '## Texts\n',
  ];
  // notices first: Apache-2.0 asks for them to travel with the code
  const isNotice = (/** @type {string} */ f) => f.toLowerCase().startsWith('notice');
  const texts = [...byText.values()].sort(
    (a, b) =>
      Number(isNotice(b.file)) - Number(isNotice(a.file)) ||
      cmp(a.users[0], b.users[0]) ||
      cmp(a.file, b.file),
  );
  for (const { text, file, users } of texts) {
    const f = fence(text);
    o.push(`### ${file}: ${users.join(', ')}\n`, `${f}text\n${text}\n${f}\n`);
  }
  return o.join('\n');
}

/** Code point order, independent of the locale. */
const cmp = (/** @type {string} */ a, /** @type {string} */ b) => (a < b ? -1 : a > b ? 1 : 0);

/**
 * The package directories of a bundle's modules and assets, added to `dirs`.
 * @param {{ error: (message: string) => never }} ctx
 * @param {Record<string, any>} bundle
 * @param {string} root
 * @param {Set<string>} dirs
 */
function collect(ctx, bundle, root, dirs) {
  const require = createRequire(join(root, 'package.json'));
  /** @param {string} file */
  const add = (file) => {
    const dir = packageDir(file);
    if (dir) dirs.add(dir);
  };
  for (const out of Object.values(bundle)) {
    if (out.type === 'asset') {
      for (const f of out.originalFileNames) add(resolve(root, f));
      continue;
    }
    for (const [id, m] of Object.entries(out.modules)) {
      if (id.startsWith('\0')) {
        const name = VIRTUAL.find((n) => id.startsWith(`\0${n}/`));
        if (!name) ctx.error(`licenses: no package known for the virtual module ${id}`);
        // rolldown is Vite's dependency
        const from =
          name === 'vite' ? require : createRequire(require.resolve('vite/package.json'));
        dirs.add(dirname(from.resolve(`${name}/package.json`)));
      } else if (/** @type {any} */ (m).renderedLength > 0 || /\.css($|\?)/.test(id)) {
        add(id);
      }
    }
  }
}

/**
 * The packages of the web workers' bundles. Vite bundles a worker while it transforms the
 * module that starts it, so they are known before the client bundle is generated.
 * @type {Set<string>}
 */
const workerDirs = new Set();

/**
 * The plugin for `worker.plugins`: it records the packages of each worker bundle for the
 * client bundle's notices.
 * @returns {import('vite').Plugin}
 */
export function licensesWorker() {
  return {
    name: 'sparkles-licenses-worker',
    apply: 'build',
    generateBundle(_options, bundle) {
      collect(/** @type {any} */ (this), bundle, this.environment.config.root, workerDirs);
    },
  };
}

/** @returns {import('vite').Plugin} */
export function licenses() {
  return {
    name: 'sparkles-licenses',
    apply: 'build',
    applyToEnvironment: (env) => env.name === 'client',
    generateBundle(_options, bundle) {
      const root = this.environment.config.root;
      /** @type {Set<string>} */
      const dirs = new Set(workerDirs);
      collect(/** @type {any} */ (this), bundle, root, dirs);
      for (const dir of [...dirs])
        if (PREBUNDLED.has(readPackage(dir).name))
          for (const dep of bundledDependencies(dir)) dirs.add(dep);
      const pkgs = [...dirs]
        .map(readPackage)
        .sort((a, b) => cmp(a.name, b.name) || cmp(a.version, b.version));
      const bad = pkgs.filter((p) => !permissive(p.license));
      if (bad.length > 0) {
        this.error(
          'licenses: packages in the bundle without a license that PERMISSIVE allows: ' +
            bad.map((p) => `${p.name} ${p.version} (${p.license || 'none'})`).join(', '),
        );
      }
      this.emitFile({ type: 'asset', fileName: 'licenses.txt', source: render(pkgs) });
    },
  };
}
