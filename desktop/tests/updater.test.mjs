import assert from 'node:assert/strict';
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, join } from 'node:path';
import test from 'node:test';
import { generate, versionFor } from '../updater.mjs';

const assets = {
  'darwin-aarch64': 'macos/Sparkles_1.2.3_aarch64.app.tar.gz',
  'linux-x86_64': 'appimage/Sparkles_1.2.3_amd64.AppImage',
  'windows-x86_64-msi': 'msi/Sparkles_1.2.3_x64_en-US.msi',
  'windows-x86_64-nsis': 'nsis/Sparkles_1.2.3_x64-setup.exe',
};

function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), 'desktop-update-'));
  t.after(() => rmSync(dir, { recursive: true }));
  for (const path of [...Object.values(assets), 'deb/Sparkles.deb', 'dmg/Sparkles.dmg']) {
    mkdirSync(join(dir, path.split('/')[0]));
    writeFileSync(join(dir, path), 'package');
  }
  return dir;
}

test('each standalone installer has its own signed payload, then latest.json is signed', t => {
  const dir = fixture(t);
  const signed = [];
  generate(dir, 'v1.2.3', 'kclejeune/sparkles', (path, version) => {
    assert.equal(version, '1.2.3');
    signed.push(basename(path));
    if (path.endsWith('latest.json')) {
      const manifest = JSON.parse(readFileSync(path));
      assert.equal(manifest.version, version);
      assert.deepEqual(Object.keys(manifest.platforms).sort(), Object.keys(assets).sort());
      for (const [platform, asset] of Object.entries(assets)) {
        assert.deepEqual(manifest.platforms[platform], {
          url: 'https://github.com/kclejeune/sparkles/releases/download/v1.2.3/' + basename(asset),
          signature: 'signature-' + basename(asset),
        });
      }
    }
    return 'signature-' + basename(path);
  });
  assert.equal(signed.length, 5);
  assert.equal(signed.at(-1), 'latest.json');
});

test('release candidates and malformed tags cannot advertise a stable update', () => {
  for (const tag of ['v1.2.3-rc.1', '1.2.3', 'v1.2.03', 'v1.2.3/other', 'v1.2']) {
    assert.throws(() => versionFor(tag), /stable/);
  }
});

test('missing, duplicate, empty, stale and unsigned assets fail publication', t => {
  const dir = fixture(t);
  const run = (sign = () => 'signature') => generate(dir, 'v1.2.3', 'owner/repo', sign);
  assert.throws(() => run(() => ''), /Missing signature/);
  assert.throws(() => run(path => path.endsWith('latest.json') ? '' : 'sig'), /manifest signature/);
  const image = join(dir, assets['linux-x86_64']);
  writeFileSync(image, '');
  assert.throws(() => run(), /Invalid update/);
  writeFileSync(join(dir, 'Sparkles_1.0.0_amd64.AppImage'), 'other');
  assert.throws(() => run(), /Expected one/);
  rmSync(image);
  assert.throws(() => run(), /Invalid update/);
  rmSync(join(dir, 'Sparkles_1.0.0_amd64.AppImage'));
  assert.throws(() => run(), /Expected one/);
  writeFileSync(join(dir, 'Sparkles_1.2.3_arm64.AppImage'), 'wrong architecture');
  assert.throws(() => run(), /Invalid update/);
});
