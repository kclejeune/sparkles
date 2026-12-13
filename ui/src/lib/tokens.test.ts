// Contrast of the shared paints, including translucent layers over the editor and badges.
import { readdirSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { syncDarkTheme } from '../../scripts/sync-dark-theme.mjs';

const src = resolve(import.meta.dirname, '..');
const css = readFileSync(resolve(src, 'app.css'), 'utf8');
const declarations = (rule: string) =>
  Object.fromEntries([...rule.matchAll(/(--[\w-]+):\s*([^;]+);/g)].map((m) => [m[1], m[2]]));
const light = declarations(css.split('}')[0]);
const dark = {
  ...light,
  ...declarations(css.split(":root[data-theme='dark'] {")[1].split('}')[0]),
};

function rgb(hex: string) {
  if (!/^#[0-9a-f]{6}$/i.test(hex)) throw new Error(`Expected opaque hex, got ${hex}`);
  return [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16));
}

function over(background: number[], tint: string, opacity?: number) {
  const rgba = tint
    .match(/^rgba\((.+)\)$/)?.[1]
    .split(',')
    .map(Number);
  const channels = rgba ?? rgb(tint);
  const alpha = opacity ?? channels[3];
  return background.map((v, i) => v * (1 - alpha) + channels[i] * alpha);
}

function luminance(channels: number[]) {
  const [r, g, b] = channels.map((c) => {
    const v = c / 255;
    return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function check(ink: string, bg: number[], label: string, minimum = 4.5) {
  const [x, y] = [luminance(rgb(ink)), luminance(bg)].sort((p, q) => q - p);
  expect((x + 0.05) / (y + 0.05), label).toBeGreaterThanOrEqual(minimum);
}

const syntax = [
  '--text',
  '--text-2',
  '--text-3',
  '--comment',
  '--kw',
  '--num',
  '--iri',
  '--literal',
  '--bnode',
  '--var',
];

for (const [name, tokens] of Object.entries({ light, dark })) {
  // Resolve single-token aliases against the selected theme, including inherited aliases.
  const value = (key: string) => {
    const alias = tokens[key].match(/^var\((--[\w-]+)\)$/);
    return alias ? tokens[alias[1]] : tokens[key];
  };

  describe(name, () => {
    it('keeps text, field edges and focus visible on the page and panels', () => {
      for (const bg of ['--bg', '--surface', '--surface-2', '--surface-3']) {
        const base = rgb(value(bg));
        for (const t of [...syntax, '--spark-ink', '--ok', '--warn', '--danger', '--inferred'])
          check(value(t), base, `${t} on ${bg}`);
        for (const t of ['--control-edge', '--focus-ring'])
          check(value(t), base, `${t} on ${bg}`, 3);
        for (const t of ['--ok', '--warn', '--danger'])
          check(value(t), over(base, value(t + '-soft')), `${t} badge on ${bg}`);
        check(value('--spark-ink'), over(base, value('--spark-soft')), `selection on ${bg}`);
        check(value('--iri'), over(base, value('--iri'), 0.14), `IRI badge on ${bg}`);
        check(value('--inferred'), over(base, value('--inferred'), 0.16), `inference on ${bg}`);
      }
    });

    it('keeps all syntax legible on active, diagnostic and selected lines', () => {
      const base = rgb(value('--surface'));
      const selected = (bg: number[]) => over(bg, value('--iri'), 0.22);
      expect(css).toMatch(/\.cm-editor\s*\{\s*--text-3: var\(--text-2\)/);
      for (const token of syntax) {
        const ink = value(token === '--text-3' ? '--text-2' : token);
        check(ink, selected(base), token + ' selected');
        for (const layer of ['--hover', '--danger-soft']) {
          const line = over(base, value(layer));
          check(ink, line, `${token} on ${layer}`);
          check(ink, selected(line), `${token} selected on ${layer}`);
          check(ink, over(selected(base), value(layer)), `${token} under ${layer} on selection`);
        }
      }
    });

    it('pairs solid actions with readable text in every state', () => {
      check(value('--on-spark'), rgb(value('--spark')), 'primary');
      check(value('--text-2'), rgb(value('--surface-3')), 'disabled');
      const fills = ['--danger-fill', '--danger-hover', '--danger-pressed'].map(value);
      expect(new Set(fills).size).toBe(3);
      for (const fill of fills) check(value('--on-danger'), rgb(fill), 'danger on ' + fill);
    });
  });
}

describe('the shared stylesheet', () => {
  it('emits the complete explicit dark palette for system dark unless light is pinned', () => {
    expect(css, 'Run node ui/scripts/sync-dark-theme.mjs').toBe(syncDarkTheme(css));
  });

  it('applies the destructive pairs and field edge to the shared controls', () => {
    expect(css).toMatch(
      /\.btn\.danger\.solid \{\s*background: var\(--danger-fill\);\s*color: var\(--on-danger\);/,
    );
    expect(css).toMatch(
      /\.btn\.danger\.solid:hover:enabled \{\s*background: var\(--danger-hover\)/,
    );
    expect(css).toMatch(
      /\.btn\.danger\.solid:active:enabled \{\s*background: var\(--danger-pressed\)/,
    );
    expect(css).toMatch(
      /\.input,\s*\.select,\s*\.textarea \{[^}]*border: 1px solid var\(--control-edge\)/,
    );
  });

  it('uses an outline for keyboard focus, including when shadows are suppressed', () => {
    expect(css).toMatch(
      /:focus-visible,[^{]*\.input[^{]*\{\s*outline: 2px solid var\(--focus-ring\);\s*outline-offset: 2px;/,
    );
    expect(css).toMatch(
      /@media \(forced-colors: active\)\s*\{\s*:root\s*\{\s*--focus-ring: Highlight;/,
    );
  });

  it('resolves CSS variable references including nested fallbacks and runtime assignments', () => {
    const files = readdirSync(src, { recursive: true, encoding: 'utf8' }).filter(
      (f) => /\.(css|svelte|html|ts)$/.test(f) && !f.endsWith('.test.ts'),
    );
    const sources = files.map((file) => readFileSync(resolve(src, file), 'utf8')).join('\n');
    const declared = new Set([...sources.matchAll(/(--[\w-]+)\s*:/g)].map((m) => m[1]));
    for (const match of sources.matchAll(/(?:style:|\.setProperty\(['"])(--[\w-]+)/g))
      declared.add(match[1]);
    // Only complete, static names. Lens and commit lane palettes build names by index.
    const used = new Set([...sources.matchAll(/var\(\s*(--[\w-]+)\s*[,)]/g)].map((m) => m[1]));
    expect([...used].filter((key) => !declared.has(key))).toEqual([]);
  });

  it('defines the spacing, control and shell tokens', () => {
    for (const t of [
      '--sp-1',
      '--sp-2',
      '--sp-3',
      '--sp-4',
      '--sp-6',
      '--gutter',
      '--gap',
      '--ctl-h',
      '--ctl-h-sm',
      '--topbar-h',
      '--rail-w',
      '--r-pill',
      '--shadow-overlay',
    ])
      expect(light[t], t).toBeTruthy();
  });
});
