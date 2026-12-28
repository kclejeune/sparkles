import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import {
  buildBaseline,
  checkShrinkAgainstGit,
  compareBaseline,
  compareBaselines,
  lintKeymapFile,
  lintScriptFile,
  lintSvelteFile,
  parseCliArgs,
  readBaselineFromGit,
  validateBaseline,
} from './design-lint.mjs';

describe('design-lint rules', () => {
  it('flags raw controls outside ui primitive directories and allows primitives', () => {
    const src = `
      <select><option>A</option></select>
      <select class="select sm"><option>B</option></select>
      <input type="file" />
      <dialog open></dialog>
      <div role="menu"></div>
    `;
    const violations = lintSvelteFile('src/routes/demo/+page.svelte', src);
    expect(violations.filter((v) => v.rule === 'no-raw-control')).toHaveLength(4);

    // Primitives under lib/ui and lib/components/ui are exempt
    expect(lintSvelteFile('src/lib/ui/Select.svelte', src)).toEqual([]);
    expect(lintSvelteFile('src/lib/components/ui/Dialog.svelte', src)).toEqual([]);
  });

  it('flags literal font-size, radius, z-index and spacing px in scoped CSS', () => {
    const src = `
      <div class="box">hi</div>
      <style>
        .box {
          font-size: 11px;
          border-radius: 6px;
          z-index: 50;
          padding: 8px 12px;
        }
        .ok {
          font-size: var(--fs-sm);
          border-radius: var(--r);
          padding: var(--sp-2) var(--sp-3);
          margin: 0;
        }
      </style>
    `;
    const violations = lintSvelteFile('src/routes/demo/+page.svelte', src);
    expect(violations.filter((v) => v.rule === 'no-literal-style')).toHaveLength(4);
  });

  it('enforces known media query breakpoints including range-style queries', () => {
    const src = `
      <style>
        @media (max-width: 760px) { .a { color: inherit; } }
        @media (min-width: 1200px) { .a { color: inherit; } }
        @media (width <= 760px) { .a { color: inherit; } }
        @media (761px <= width <= 1199px) { .a { color: inherit; } }
        @media (max-width: 900px) { .a { color: inherit; } }
        @media (width < 900px) { .a { color: inherit; } }
        @media (600px <= width <= 1024px) { .a { color: inherit; } }
      </style>
    `;
    const violations = lintSvelteFile('src/routes/demo/+page.svelte', src);
    expect(violations.map((v) => v.rule)).toEqual([
      'known-breakpoint',
      'known-breakpoint',
      'known-breakpoint',
      'known-breakpoint',
    ]);
  });

  it('flags class:primary and conditional class primary expressions without flagging static primary', () => {
    const bad = `
      <button class="btn" class:primary={selected}>A</button>
      <button class={selected ? 'btn primary' : 'btn'}>B</button>
      <button class="btn {selected ? 'primary' : ''}">C</button>
      <button class={['btn', selected && 'primary']}>D</button>
      <button class={{ btn: true, primary: selected }}>E</button>
    `;
    const violations = lintSvelteFile('src/routes/demo/+page.svelte', bad);
    expect(violations.map((v) => v.rule)).toEqual([
      'primary-is-action',
      'primary-is-action',
      'primary-is-action',
      'primary-is-action',
      'primary-is-action',
    ]);

    const good = `
      <button class="btn primary">Save</button>
      <button class={compact ? 'btn primary sm' : 'btn primary'}>Save</button>
    `;
    expect(lintSvelteFile('src/routes/demo/+page.svelte', good)).toEqual([]);
  });

  it('flags platform shortcut hints outside primitives', () => {
    const src = `<button title={err ?? 'Ctrl+Enter'}>Run <span>⌘K</span></button>`;
    const violations = lintSvelteFile('src/routes/demo/+page.svelte', src);
    expect(violations.filter((v) => v.rule === 'platform-hint')).toHaveLength(2);
    expect(lintSvelteFile('src/lib/ui/Kbd.svelte', src)).toEqual([]);
  });

  it('flags unregistered shortcut listeners in scripts, multiline chords, inline handlers, and conflicts in keymap.ts', () => {
    const ts = `
      window.addEventListener('keydown', (e) => {
        if ((e.ctrlKey || e.metaKey) && e.key === 'k') e.preventDefault();
        if (
          (e.ctrlKey || e.metaKey) &&
          e.key === 'p'
        ) {
          e.preventDefault();
        }
        // (e.ctrlKey || e.metaKey) && e.key === 'x'
      });
    `;
    expect(lintScriptFile('src/routes/demo/keys.ts', ts).map((v) => v.rule)).toEqual([
      'shortcut-registry',
      'shortcut-registry',
    ]);
    expect(lintScriptFile('src/lib/keymap.ts', ts)).toEqual([]);

    const svelteInline = `
      <svelte:window
        onkeydown={(ev) => {
          if (
            (ev.ctrlKey || ev.metaKey) &&
            ev.key === 'j'
          ) {
            ev.preventDefault();
          }
        }}
      />
      <div onkeydown={(k) => k.key === 'g' && open()}></div>
    `;
    expect(lintSvelteFile('src/routes/demo/+page.svelte', svelteInline).map((v) => v.rule)).toEqual(
      ['shortcut-registry', 'shortcut-registry'],
    );
    expect(lintSvelteFile('src/lib/ui/Shortcut.svelte', svelteInline)).toEqual([]);

    const keymapSrc = `
      export const keymap = {
        'query.history': 'H',
        'explore.history': 'H',
        'explore.map': 'Shift+M',
        'embedding.leiden': 'Shift+M',
      } as const;
    `;
    const conflicts = lintKeymapFile('src/lib/keymap.ts', keymapSrc);
    expect(conflicts).toHaveLength(1);
    expect(conflicts[0].rule).toBe('shortcut-conflict');
    expect(conflicts[0].message).toContain('explore.map');
    expect(conflicts[0].message).toContain('embedding.leiden');
  });

  it('validates baseline integrity and detects baseline growth across revisions', () => {
    const base = buildBaseline([
      { file: 'src/a.svelte', line: 1, rule: 'no-raw-control', message: 'a' },
      { file: 'src/a.svelte', line: 2, rule: 'no-raw-control', message: 'b' },
    ]);
    expect(validateBaseline(base)).toEqual([]);
    expect(
      validateBaseline({
        ...base,
        totals: { 'no-raw-control': 99 },
      }),
    ).toHaveLength(1);

    const smaller = buildBaseline([
      { file: 'src/a.svelte', line: 1, rule: 'no-raw-control', message: 'a' },
    ]);
    expect(compareBaselines(base, smaller).regressions).toEqual([]);
    expect(compareBaselines(base, smaller).totalRegressions).toEqual([]);
    expect(compareBaselines(base, smaller).reductions).toHaveLength(1);

    const grown = buildBaseline([
      { file: 'src/a.svelte', line: 1, rule: 'no-raw-control', message: 'a' },
      { file: 'src/a.svelte', line: 2, rule: 'no-raw-control', message: 'b' },
      { file: 'src/b.svelte', line: 3, rule: 'no-raw-control', message: 'c' },
    ]);
    expect(compareBaselines(base, grown).regressions).toEqual([
      { file: 'src/b.svelte', rule: 'no-raw-control', previous: 0, next: 1 },
    ]);
    expect(compareBaselines(base, grown).totalRegressions).toEqual([
      { rule: 'no-raw-control', previous: 2, next: 3 },
    ]);
  });

  it('enforces shrink-only baseline comparisons', () => {
    const base = buildBaseline([
      { file: 'src/a.svelte', line: 1, rule: 'no-raw-control', message: 'a' },
      { file: 'src/a.svelte', line: 2, rule: 'no-raw-control', message: 'b' },
    ]);

    // Fewer violations pass and record an improvement
    const shrunk = compareBaseline(
      [{ file: 'src/a.svelte', line: 1, rule: 'no-raw-control', message: 'a' }],
      base,
    );
    expect(shrunk.regressions).toEqual([]);
    expect(shrunk.improvements).toHaveLength(1);

    // A new violation in an existing or new file fails as a regression
    const regressed = compareBaseline(
      [
        { file: 'src/a.svelte', line: 1, rule: 'no-raw-control', message: 'a' },
        { file: 'src/a.svelte', line: 2, rule: 'no-raw-control', message: 'b' },
        { file: 'src/b.svelte', line: 5, rule: 'primary-is-action', message: 'c' },
      ],
      base,
    );
    expect(regressed.regressions).toHaveLength(1);
    expect(regressed.regressions[0]).toMatchObject({
      file: 'src/b.svelte',
      rule: 'primary-is-action',
      allowed: 0,
      actual: 1,
    });
  });

  it('enforces explicit --check-shrink mode vs auto-comparison mode against git refs', () => {
    const repo = mkdtempSync(join(tmpdir(), 'design-lint-git-'));
    const git = (...args: string[]) =>
      execFileSync('git', ['-c', 'commit.gpgsign=false', ...args], {
        cwd: repo,
        encoding: 'utf8',
        env: {
          ...process.env,
          GIT_AUTHOR_NAME: 'Test',
          GIT_AUTHOR_EMAIL: 'test@example.com',
          GIT_COMMITTER_NAME: 'Test',
          GIT_COMMITTER_EMAIL: 'test@example.com',
        },
        stdio: ['ignore', 'pipe', 'pipe'],
      }).trim();

    const smallBaseline = buildBaseline([
      { file: 'src/a.svelte', line: 1, rule: 'no-raw-control', message: 'a' },
    ]);
    const largerBaseline = buildBaseline([
      { file: 'src/a.svelte', line: 1, rule: 'no-raw-control', message: 'a' },
      { file: 'src/a.svelte', line: 2, rule: 'no-raw-control', message: 'b' },
    ]);

    try {
      git('init');
      writeFileSync(join(repo, 'README.md'), 'init\n');
      git('add', 'README.md');
      git('commit', '-m', 'initial without baseline');
      const noBaselineSha = git('rev-parse', 'HEAD');

      // 1. Unresolvable ref: auto mode skips; explicit --check-shrink mode fails.
      expect(readBaselineFromGit('refs/heads/does-not-exist', repo)).toMatchObject({
        ok: false,
        reason: 'unresolvable-ref',
      });
      expect(
        checkShrinkAgainstGit({
          baseline: smallBaseline,
          repoRoot: repo,
          shrinkRef: 'refs/heads/does-not-exist',
          requireBase: false,
        }),
      ).toEqual({ ok: true, skipped: true, error: null, shrink: null });
      expect(
        checkShrinkAgainstGit({
          baseline: smallBaseline,
          repoRoot: repo,
          shrinkRef: 'refs/heads/does-not-exist',
          requireBase: true,
        }),
      ).toMatchObject({ ok: false, skipped: false });

      // 2. Resolvable ref without baseline file: auto mode skips; explicit --check-shrink mode fails.
      expect(readBaselineFromGit(noBaselineSha, repo)).toMatchObject({
        ok: false,
        reason: 'missing-baseline',
      });
      expect(
        checkShrinkAgainstGit({
          baseline: smallBaseline,
          repoRoot: repo,
          shrinkRef: noBaselineSha,
          requireBase: false,
        }),
      ).toEqual({ ok: true, skipped: true, error: null, shrink: null });
      expect(
        checkShrinkAgainstGit({
          baseline: smallBaseline,
          repoRoot: repo,
          shrinkRef: noBaselineSha,
          requireBase: true,
        }),
      ).toMatchObject({ ok: false, skipped: false });

      // 3. Resolvable ref with baseline: both modes fail on growth and pass when shrunk/equal.
      mkdirSync(join(repo, 'ui/scripts'), { recursive: true });
      writeFileSync(
        join(repo, 'ui/scripts/design-lint-baseline.json'),
        JSON.stringify(smallBaseline, null, 2) + '\n',
      );
      git('add', 'ui/scripts/design-lint-baseline.json');
      git('commit', '-m', 'add baseline');
      const withBaselineSha = git('rev-parse', 'HEAD');

      for (const requireBase of [false, true]) {
        expect(
          checkShrinkAgainstGit({
            baseline: smallBaseline,
            repoRoot: repo,
            shrinkRef: withBaselineSha,
            requireBase,
          }).ok,
        ).toBe(true);
        const grew = checkShrinkAgainstGit({
          baseline: largerBaseline,
          repoRoot: repo,
          shrinkRef: withBaselineSha,
          requireBase,
        });
        expect(grew.ok).toBe(false);
        expect(grew.shrink?.totalRegressions).toHaveLength(1);
      }
    } finally {
      rmSync(repo, { recursive: true, force: true });
    }

    // 4. CLI check: explicit --check-shrink without =ref must fail when DESIGN_LINT_BASE cannot resolve.
    const scriptPath = resolve(process.cwd(), 'scripts/design-lint.mjs');
    expect(() =>
      execFileSync(process.execPath, [scriptPath, '--check-shrink'], {
        cwd: process.cwd(),
        env: { ...process.env, DESIGN_LINT_BASE: 'refs/heads/nonexistent-design-lint-ref' },
        stdio: ['ignore', 'pipe', 'pipe'],
      }),
    ).toThrow();
    // Auto mode without --check-shrink skips when DESIGN_LINT_BASE cannot resolve.
    const autoOut = execFileSync(process.execPath, [scriptPath], {
      cwd: process.cwd(),
      env: { ...process.env, DESIGN_LINT_BASE: 'refs/heads/nonexistent-design-lint-ref' },
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    expect(autoOut).toContain('design-lint passed');
  }, 20_000);

  it('rejects bare --base, empty --base=/--check-shrink=, conflicting refs, and unknown flags', () => {
    // Unit checks on parseCliArgs
    expect(parseCliArgs([])).toMatchObject({
      ok: true,
      requireBase: false,
      explicitShrinkRef: null,
    });
    expect(parseCliArgs(['--check-shrink'])).toMatchObject({
      ok: true,
      requireBase: true,
      explicitShrinkRef: null,
    });
    expect(parseCliArgs(['--base=origin/main'])).toMatchObject({
      ok: true,
      requireBase: true,
      explicitShrinkRef: 'origin/main',
    });
    expect(parseCliArgs(['--check-shrink=HEAD'])).toMatchObject({
      ok: true,
      requireBase: true,
      explicitShrinkRef: 'HEAD',
    });

    for (const badArgs of [
      ['--base'],
      ['--base', 'origin/main'],
      ['--base='],
      ['--base=   '],
      ['--check-shrink='],
      ['--unknown-flag'],
      ['origin/main'],
      ['--base=HEAD', '--check-shrink=origin/main'],
    ]) {
      expect(parseCliArgs(badArgs), `expected error for ${JSON.stringify(badArgs)}`).toMatchObject({
        ok: false,
      });
    }

    // CLI checks: invalid arguments exit non-zero with a usage error instead of falling through.
    const scriptPath = resolve(process.cwd(), 'scripts/design-lint.mjs');
    for (const badArgs of [
      ['--base'],
      ['--base', 'origin/main'],
      ['--base='],
      ['--check-shrink='],
      ['--bogus'],
    ]) {
      let status: number | null = null;
      let stderr = '';
      try {
        execFileSync(process.execPath, [scriptPath, ...badArgs], {
          cwd: process.cwd(),
          env: { ...process.env, DESIGN_LINT_BASE: 'refs/heads/nonexistent-design-lint-ref' },
          encoding: 'utf8',
          stdio: ['ignore', 'pipe', 'pipe'],
        });
      } catch (err) {
        const e = err as { status?: number; stderr?: string };
        status = e.status ?? null;
        stderr = String(e.stderr ?? '');
      }
      expect(status, `expected non-zero exit for ${JSON.stringify(badArgs)}`).not.toBeNull();
      expect(status, `expected non-zero exit for ${JSON.stringify(badArgs)}`).not.toBe(0);
      expect(stderr).toContain('usage error');
    }
  });
});
