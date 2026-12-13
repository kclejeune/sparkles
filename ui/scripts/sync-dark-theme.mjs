// CSS cannot group a media condition and an attribute selector. Keep the stylesheet
// usable before JS runs and the hex properties readable by canvas and map consumers.
import { readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

/** @param {string} css */
export function syncDarkTheme(css) {
  const dark = css.match(/:root\[data-theme='dark'\] \{\n([^{}]+)\n\}/);
  const system =
    /(@media \(prefers-color-scheme: dark\) \{\n  :root:not\(\[data-theme='light'\]\) \{\n)[^{}]*(  \}\n\})/;
  if (!dark || !system.test(css)) throw new Error('Missing dark theme in app.css');
  const declarations = dark[1].replace(/^  /gm, '    ');
  return css.replace(system, `$1${declarations}\n$2`);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const path = new URL('../src/app.css', import.meta.url);
  writeFileSync(path, syncDarkTheme(readFileSync(path, 'utf8')));
}
