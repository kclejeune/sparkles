import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { describe, expect, it } from 'vitest';
import {
  AUDITED_MISSING_LICENSES,
  bundledDependencies,
  inferLicenseFromFiles,
  permissive,
} from './licenses.js';

describe('permissive', () => {
  it('accepts the allowed licenses', () => {
    for (const l of ['MIT', 'ISC', 'BSD-3-Clause', 'Apache-2.0', '0BSD', 'OFL-1.1', 'Apache-2.0+'])
      expect(permissive(l), l).toBe(true);
  });

  it('refuses copyleft, unknown and missing licenses', () => {
    for (const l of [
      'GPL-3.0-only',
      'LGPL-2.1-or-later',
      'MPL-2.0',
      'CC-BY-4.0',
      'SEE LICENSE',
      '',
    ])
      expect(permissive(l), l).toBe(false);
  });

  it('needs one side of OR and both sides of AND', () => {
    expect(permissive('MIT OR GPL-3.0-only')).toBe(true);
    expect(permissive('(GPL-2.0-only OR MPL-2.0) OR Apache-2.0')).toBe(true);
    expect(permissive('MIT AND ISC')).toBe(true);
    expect(permissive('MIT AND GPL-3.0-only')).toBe(false);
    expect(permissive('(MIT OR GPL-3.0-only) AND (BSD-2-Clause OR MPL-2.0)')).toBe(true);
    expect(permissive('Apache-2.0 WITH LLVM-exception')).toBe(true);
    expect(permissive('GPL-2.0-only WITH Classpath-exception-2.0')).toBe(false);
  });
});

describe('bundledDependencies', () => {
  it('finds the dependencies a prebuilt bundle carries, and theirs', () => {
    const require = createRequire(import.meta.url);
    const dir = dirname(require.resolve('maplibre-gl/package.json'));
    const names = bundledDependencies(dir).map((d) => require(`${d}/package.json`).name);
    expect(names).toEqual(expect.arrayContaining(['earcut', 'gl-matrix', 'kdbush', 'pbf']));
    // pbf through @mapbox/vector-tile as well: listed once
    expect(names.filter((n) => n === 'pbf')).toHaveLength(1);
    expect(names.some((n) => n.startsWith('@types/'))).toBe(false);
  });
});

function resolveToolbeltDir() {
  const require = createRequire(import.meta.url);
  const bitsEntry = require.resolve('bits-ui');
  const bitsRequire = createRequire(bitsEntry);
  const toolbeltEntry = bitsRequire.resolve('svelte-toolbelt');
  return toolbeltEntry.replace(/\/dist\/.*$/, '');
}

function withTempPkg(entries: Record<string, string | Buffer | null>, fn: (dir: string) => void) {
  const dir = mkdtempSync(join(tmpdir(), 'sparkles-licenses-'));
  try {
    for (const [name, content] of Object.entries(entries)) {
      if (content === null) {
        mkdirSync(join(dir, name));
      } else {
        writeFileSync(join(dir, name), content);
      }
    }
    fn(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

describe('inferLicenseFromFiles', () => {
  const toolbeltDir = resolveToolbeltDir();
  const toolbeltLicense = readFileSync(join(toolbeltDir, 'LICENSE'));
  const toolbeltPkgJson = JSON.stringify({ name: 'svelte-toolbelt', version: '0.10.7' });
  const baseToolbeltEntries = (): Record<string, string | Buffer | null> => ({
    'package.json': toolbeltPkgJson,
    LICENSE: toolbeltLicense,
    'README.md': '# svelte-toolbelt\n',
    dist: null,
  });

  it('accepts an exact root listing and SHA-256 match for an audited package omitting license', () => {
    const audited = AUDITED_MISSING_LICENSES['svelte-toolbelt@0.10.7'];
    expect(audited?.license).toBe('MIT');
    expect(audited?.rootEntries).toEqual(['LICENSE', 'README.md', 'dist', 'package.json']);
    expect(inferLicenseFromFiles(toolbeltDir)).toBe('MIT');

    withTempPkg(baseToolbeltEntries(), (dir) => {
      expect(inferLicenseFromFiles(dir)).toBe('MIT');
    });
  });

  it('rejects any 1-byte modification or same-line restriction in LICENSE', () => {
    const trailingSpace = Buffer.concat([toolbeltLicense, Buffer.from(' ')]);
    const crlfLicense = Buffer.from(
      toolbeltLicense.toString('utf8').replaceAll('\n', '\r\n'),
      'utf8',
    );
    const sameLineRestriction = toolbeltLicense
      .toString('utf8')
      .replace(/^Copyright .*$/m, 'Copyright (c) 2024 Example Corp, do not deploy to production.');
    const appendedRestriction = `${toolbeltLicense.toString('utf8')}\nNon-commercial use only.\n`;

    for (const [label, content] of [
      ['1-byte trailing space', trailingSpace],
      ['CRLF line endings', crlfLicense],
      ['same-line copyright restriction', sameLineRestriction],
      ['appended restriction', appendedRestriction],
    ] as const) {
      withTempPkg({ ...baseToolbeltEntries(), LICENSE: content }, (dir) => {
        expect(inferLicenseFromFiles(dir), label).toBe('');
      });
    }
  });

  it('rejects any unexpected or missing root entry alongside LICENSE', () => {
    for (const extraName of [
      'LICENSES.md',
      'THIRD-PARTY-LICENSES.txt',
      'LICENSE-EXTRA',
      'LICENSE.md',
      'NOTICE',
      'COPYING',
      'EXTRA.txt',
    ]) {
      withTempPkg(
        {
          ...baseToolbeltEntries(),
          [extraName]: 'Additional terms apply.\n',
        },
        (dir) => {
          expect(inferLicenseFromFiles(dir), extraName).toBe('');
        },
      );
    }

    withTempPkg({ ...baseToolbeltEntries(), 'extra-dir': null }, (dir) => {
      expect(inferLicenseFromFiles(dir), 'unexpected directory').toBe('');
    });

    withTempPkg({ 'package.json': toolbeltPkgJson, LICENSE: toolbeltLicense }, (dir) => {
      expect(inferLicenseFromFiles(dir), 'missing pinned root entries').toBe('');
    });

    withTempPkg(
      {
        'package.json': toolbeltPkgJson,
        'LICENSE.md': toolbeltLicense,
        'README.md': '# svelte-toolbelt\n',
        dist: null,
      },
      (dir) => {
        expect(inferLicenseFromFiles(dir), 'renamed LICENSE').toBe('');
      },
    );

    withTempPkg({ ...baseToolbeltEntries(), LICENSE: null }, (dir) => {
      expect(inferLicenseFromFiles(dir), 'LICENSE is a directory').toBe('');
    });
  });

  it('rejects unpinned packages, version bumps, and packages that declare license', () => {
    const cases: Array<[string, Record<string, unknown>]> = [
      ['unknown package', { name: 'unpinned-pkg', version: '0.10.7' }],
      ['version bump', { name: 'svelte-toolbelt', version: '0.10.8' }],
      ['explicit license field', { name: 'svelte-toolbelt', version: '0.10.7', license: '' }],
      ['explicit licenses array', { name: 'svelte-toolbelt', version: '0.10.7', licenses: [] }],
    ];

    for (const [label, pkg] of cases) {
      withTempPkg({ ...baseToolbeltEntries(), 'package.json': JSON.stringify(pkg) }, (dir) => {
        expect(inferLicenseFromFiles(dir), label).toBe('');
      });
    }
  });
});
