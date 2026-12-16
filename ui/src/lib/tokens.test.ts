// Contrast of the shared paints, including translucent layers over the editor and badges.
import { readdirSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { lensSwatch, LENS_TOKENS, nodeSwatch, OTHER } from './lens';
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
        check(value('--danger'), over(base, value('--hover')), `destructive hover on ${bg}`);
        check(value('--focus-ring'), over(base, value('--spark-soft')), `tree cursor on ${bg}`, 3);
        check(value('--spark-ink'), over(base, value('--spark-soft')), `selection on ${bg}`);
        check(value('--iri'), over(base, value('--iri'), 0.14), `IRI badge on ${bg}`);
        check(value('--inferred'), over(base, value('--inferred'), 0.16), `inference on ${bg}`);
      }
    });

    it('keeps all syntax legible on active, diagnostic and selected lines', () => {
      const base = rgb(value('--surface'));
      const mix = value('--selection').match(
        /^color-mix\(in srgb, var\((--[\w-]+)\) ([\d.]+)%, transparent\)$/,
      );
      if (!mix) throw new Error('Expected a translucent selection colour');
      const selected = (bg: number[]) => over(bg, value(mix[1]), Number(mix[2]) / 100);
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
    const sources = files.map((file) => {
      const source = readFileSync(resolve(src, file), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
      const local = new Set([...source.matchAll(/(--[\w-]+)\s*:/g)].map((m) => m[1]));
      for (const m of source.matchAll(/(?:style:|\.setProperty\(\s*['"])(--[\w-]+)/g))
        local.add(m[1]);
      return { file, source, local };
    });
    const errors: string[] = [];
    for (const { file, source, local } of sources) {
      // A declaration in another component cannot supply a shared theme colour.
      // Optional layout variables supplied by a parent also have a local fallback.
      for (const match of source.matchAll(/var\(\s*(--[\w-]+)\s*([,)])|['"](--[\w-]+)['"]/g)) {
        const key = match[1] ?? match[3];
        if (key in light || (file !== 'app.css' && local.has(key))) continue;
        if (match[2] === ',' && sources.some((s) => s.local.has(key))) continue;
        errors.push(`${file}: ${key}`);
      }
      // Dynamic names must go through the bounded palette lookup tested below.
      for (const match of source.matchAll(/var\(\s*(?!['"])([^,)]*)/g)) {
        if (/^--[\w-]+\s*$/.test(match[1])) continue;
        if (file === 'lib/lens.ts' && match[1].startsWith('${LENS_TOKENS[')) continue;
        errors.push(`${file}: ${match[0]}`);
      }
    }
    expect(errors).toEqual([]);
  });

  it('resolves the graph list and legend swatches, including groups and quoted triples', () => {
    expect(nodeSwatch('group')).toBe('var(--spark-ink)');
    expect(nodeSwatch('triple')).toBe('var(--text-2)');
    for (const kind of ['iri', 'bnode', 'literal'] as const)
      expect(nodeSwatch(kind)).toBe(`var(--${kind})`);
    for (const [index, key] of LENS_TOKENS.entries()) {
      expect(lensSwatch(index)).toBe(`var(${key})`);
      expect(nodeSwatch('iri', index)).toBe(lensSwatch(index));
      expect(light[key]).toBeTruthy();
      expect(dark[key]).toBeTruthy();
    }
    expect(lensSwatch(-1)).toBe(lensSwatch(OTHER));
  });

  it('has no circular references in either theme', () => {
    for (const tokens of [light, dark]) {
      function visit(key: string, path: string[]) {
        if (path.includes(key)) throw new Error([...path, key].join(' → '));
        for (const [, name] of tokens[key].matchAll(/var\(\s*(--[\w-]+)/g))
          visit(name, [...path, key]);
      }
      for (const key of Object.keys(tokens)) visit(key, []);
    }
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
      '--target-size',
      '--icon-stroke',
      '--scrim',
      '--shadow-pop',
      '--topbar-h',
      '--rail-w',
      '--r-pill',
      '--shadow-overlay',
    ])
      expect(light[t], t).toBeTruthy();
  });
});
