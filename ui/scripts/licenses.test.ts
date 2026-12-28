import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { describe, expect, it } from 'vitest';
import {
  bundledDependencies,
  inferLicenseFromFiles,
  isStandardMitText,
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

const VALID_MIT = `MIT License

Copyright (c) 2024 Example Corp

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
SOFTWARE.
`;

function withTempPkg(files: Record<string, string>, fn: (dir: string) => void) {
  const dir = mkdtempSync(join(tmpdir(), 'sparkles-licenses-'));
  try {
    for (const [name, content] of Object.entries(files)) {
      writeFileSync(join(dir, name), content, 'utf8');
    }
    fn(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

describe('inferLicenseFromFiles', () => {
  it('recognizes a standard MIT LICENSE file when package.json omits license', () => {
    const require = createRequire(import.meta.url);
    const bitsEntry = require.resolve('bits-ui');
    const bitsRequire = createRequire(bitsEntry);
    const toolbeltEntry = bitsRequire.resolve('svelte-toolbelt');
    const dir = toolbeltEntry.replace(/\/dist\/.*$/, '');
    expect(inferLicenseFromFiles(dir)).toBe('MIT');
  });

  it('accepts standard MIT variants that vary only in title and copyright lines', () => {
    const multiHolder = VALID_MIT.replace(
      'MIT License\n\nCopyright (c) 2024 Example Corp',
      'The MIT License (MIT)\n\nCopyright (c) 2020-2024 Alice\nCopyright 2025 Bob <bob@example.com>',
    );
    const noTitle = VALID_MIT.replace('MIT License\n\n', '');
    expect(isStandardMitText(VALID_MIT)).toBe(true);
    expect(isStandardMitText(multiHolder)).toBe(true);
    expect(isStandardMitText(noTitle)).toBe(true);

    withTempPkg({ LICENSE: multiHolder }, (dir) => {
      expect(inferLicenseFromFiles(dir)).toBe('MIT');
    });
  });

  it('rejects altered grants, additional restrictions, and truncated MIT text', () => {
    const omittedRedistribution = VALID_MIT.replace(
      'to use, copy, modify, merge, publish, distribute, sublicense, and/or sell',
      'to use, copy, and modify',
    );
    const nonCommercialGrant = VALID_MIT.replace(
      'in the Software without restriction',
      'in the Software for non-commercial use only',
    );
    const prependedRestriction = VALID_MIT.replace(
      'Copyright (c) 2024 Example Corp\n',
      'Copyright (c) 2024 Example Corp\nNon-commercial use only.\n',
    );
    const sameLineRestriction = VALID_MIT.replace(
      'Copyright (c) 2024 Example Corp\n',
      'Copyright (c) 2024 Example Corp. Non-commercial use only.\n',
    );
    const sameLineClauseRestriction = VALID_MIT.replace(
      'Copyright (c) 2024 Example Corp\n',
      'Copyright (c) 2024 Example Corp, non-commercial use only\n',
    );
    const sameLineExtraSentence = VALID_MIT.replace(
      'Copyright (c) 2024 Example Corp\n',
      'Copyright (c) 2024 Example Corp. Do not deploy to production.\n',
    );
    const appendedRestriction = `${VALID_MIT}\nNon-commercial use only.\n`;
    const truncatedBody = VALID_MIT.slice(0, VALID_MIT.indexOf('IN NO EVENT SHALL'));
    const missingCopyright = VALID_MIT.replace('Copyright (c) 2024 Example Corp\n', '');

    for (const [label, text] of [
      ['omitted redistribution rights', omittedRedistribution],
      ['altered grant (non-commercial)', nonCommercialGrant],
      ['prepended restriction', prependedRestriction],
      ['same-line copyright restriction', sameLineRestriction],
      ['same-line comma copyright restriction', sameLineClauseRestriction],
      ['same-line extra sentence on copyright line', sameLineExtraSentence],
      ['appended restriction', appendedRestriction],
      ['truncated warranty disclaimer', truncatedBody],
      ['missing copyright notice', missingCopyright],
    ]) {
      expect(isStandardMitText(text), label).toBe(false);
      withTempPkg({ LICENSE: text }, (dir) => {
        expect(inferLicenseFromFiles(dir), label).toBe('');
      });
    }

    withTempPkg({ LICENSE: VALID_MIT, 'LICENSE-EXTRA': 'Non-commercial use only.' }, (dir) => {
      expect(inferLicenseFromFiles(dir)).toBe('');
    });
  });
});
