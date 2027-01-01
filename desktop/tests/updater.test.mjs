import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import {
  existsSync, mkdtempSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, delimiter, join } from 'node:path';
import test from 'node:test';
import { generate, verify, versionFor } from '../updater.mjs';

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

const script = join(import.meta.dirname, '../updater.mjs');
const cli = join(import.meta.dirname, '../node_modules/@tauri-apps/cli/tauri.js');

function run(command, args, options = {}) {
  const result = spawnSync(command, args, { encoding: 'utf8', ...options });
  assert.ifError(result.error);
  return result;
}

function disposableKey(dir, name) {
  const file = join(dir, name);
  const result = run(process.execPath, [cli, 'signer', 'generate', '--ci', '-p', 'disposable', '-w', file]);
  assert.equal(result.status, 0, result.stderr);
  return { secret: readFileSync(file, 'utf8'), public: readFileSync(file + '.pub', 'utf8') };
}

function publish(cwd, secret, publicKey, tag = 'v1.2.3') {
  return run(process.execPath, [script], {
    cwd,
    env: {
      ...process.env,
      TAG: tag,
      GITHUB_REPOSITORY: 'owner/repo',
      TAURI_SIGNING_PRIVATE_KEY: secret,
      TAURI_SIGNING_PRIVATE_KEY_PASSWORD: 'disposable',
      TAURI_SIGNING_PUBLIC_KEY: publicKey,
    },
  });
}

test('the release command signs with the real signer and binds every payload to its version', t => {
  const keys = mkdtempSync(join(tmpdir(), 'desktop-update-keys-'));
  t.after(() => rmSync(keys, { recursive: true }));
  const key = disposableKey(keys, 'release');
  const other = disposableKey(keys, 'other');
  const root = mkdtempSync(join(tmpdir(), 'desktop-update-release-'));
  t.after(() => rmSync(root, { recursive: true }));
  const dir = join(root, 'desktop-dist');
  for (const path of Object.values(assets)) {
    mkdirSync(join(dir, path.split('/')[0]), { recursive: true });
    writeFileSync(join(dir, path), 'package ' + path);
  }

  // A public key from another pair stops before a manifest exists.
  const mismatch = publish(root, key.secret, other.public);
  assert.notEqual(mismatch.status, 0);
  assert.match(mismatch.stderr, /does not match the updater public key/);
  assert.ok(!existsSync(join(dir, 'latest.json')));
  assert.notEqual(publish(root, key.secret, '').status, 0);
  assert.notEqual(publish(root, '', key.public).status, 0);
  assert.ok(!existsSync(join(dir, 'latest.json')));

  const result = publish(root, key.secret, key.public);
  assert.equal(result.status, 0, result.stderr);
  const latest = join(dir, 'latest.json');
  const manifest = JSON.parse(readFileSync(latest));
  assert.equal(manifest.version, '1.2.3');
  const signed = Object.entries(assets)
    .map(([platform, path]) => [join(dir, path), manifest.platforms[platform].signature]);
  signed.push([latest, readFileSync(latest + '.sig', 'utf8')]);
  assert.equal(signed.length, 5);
  for (const [file, signature] of signed) {
    verify(file, signature, key.public, '1.2.3');
    assert.throws(() => verify(file, signature, key.public, '1.2.4'), /does not cover version/);
    assert.throws(() => verify(file, signature, other.public, '1.2.3'), /does not match/);

    // The version lives in the trusted comment. Editing it must fail the
    // second signature even though the payload signature still holds.
    const edited = Buffer.from(signature, 'base64').toString()
      .replace('version:1.2.3', 'version:1.2.4');
    const forged = Buffer.from(edited).toString('base64');
    assert.throws(() => verify(file, forged, key.public, '1.2.4'), /Invalid signature/);

    writeFileSync(file, Buffer.concat([readFileSync(file), Buffer.from('x')]));
    assert.throws(() => verify(file, signature, key.public, '1.2.3'), /Invalid signature/);
  }
  assert.throws(() => verify(latest, '', key.public, '1.2.3'), /does not match/);
  assert.throws(() => verify(latest, signed[0][1], '', '1.2.3'), /Invalid updater public key/);
});

// Run the shell text from the workflow itself, so these tests follow its edits.
const workflow = readFileSync(
  join(import.meta.dirname, '../../.github/workflows/desktop.yml'), 'utf8').replaceAll('\r\n', '\n');
const updaterJob = workflow.split(/\n  (?=[\w-]+:\n)/).find(job => job.startsWith('publish-updater:\n'));
const updaterSteps = updaterJob.split('\n      - ').slice(1);

function shell(name) {
  const step = updaterSteps.find(step => step.startsWith(`name: ${name}\n`));
  return step.split('        run: |\n')[1].replace(/^ {10}/gm, '');
}

// Windows runners can resolve bash to WSL. The release job runs on Linux.
const posix = { skip: process.platform === 'win32' && 'the release job runs on Linux' };

test('every later updater step depends on the signing key check', () => {
  assert.match(updaterJob.split('    steps:')[0], /vars\.TAURI_SIGNING_PUBLIC_KEY != ''/);
  assert.match(updaterSteps[0], /^name: Check updater signing configuration\n {8}id: signing\n/);
  assert.ok(updaterSteps.length > 5);
  for (const step of updaterSteps.slice(1)) {
    assert.match(step, /^ {8}if: steps\.signing\.outputs\.enabled == 'true'$/m);
  }
});

test('an absent signing key skips publication without failing the release', posix, t => {
  const dir = mkdtempSync(join(tmpdir(), 'desktop-update-key-'));
  t.after(() => rmSync(dir, { recursive: true }));
  for (const [key, expected] of [['', ''], ['disposable-secret', 'enabled=true\n']]) {
    const output = join(dir, 'output');
    writeFileSync(output, '');
    const result = run('bash', ['-e', '-c', shell('Check updater signing configuration')], {
      env: { ...process.env, GITHUB_OUTPUT: output, TAURI_SIGNING_PRIVATE_KEY: key },
    });
    assert.equal(result.status, 0, result.stderr);
    assert.equal(readFileSync(output, 'utf8'), expected);
    assert.equal(result.stdout.includes('Skipping update publication'), !key);
    assert.ok(!(result.stdout + result.stderr).includes('disposable-secret'));
  }
});

// A release in a directory. FAIL_AT stops one upload the way a dropped
// connection does, after GitHub has created an unreadable asset.
const fakeGh = `#!/usr/bin/env node
const { appendFileSync, copyFileSync, existsSync, readFileSync, readdirSync, rmSync, writeFileSync } = require('node:fs');
const { basename, join } = require('node:path');
const { RELEASE, LOG, FAIL_AT } = process.env;
const [, command, , ...args] = process.argv.slice(2);
const option = name => args[args.indexOf(name) + 1];
const die = message => { console.error(message); process.exit(1); };
const broken = file => readFileSync(file, 'utf8') === 'BROKEN';
if (command === 'view') {
  console.log(JSON.stringify({ assets: readdirSync(RELEASE).map(name => ({ name })) }));
} else if (command === 'download') {
  const file = join(RELEASE, option('-p'));
  if (!existsSync(file) || broken(file)) die('download failed');
  copyFileSync(file, join(option('-D'), option('-p')));
} else if (command === 'delete-asset') {
  rmSync(join(RELEASE, args[0]));
  appendFileSync(LOG, 'delete ' + args[0] + '\\n');
} else if (command === 'upload') {
  const files = args.filter((arg, i) => !arg.startsWith('-') && args[i - 1] !== '-R');
  for (const file of files) {
    const target = join(RELEASE, basename(file));
    if (existsSync(target) && !args.includes('--clobber')) die('already_exists');
    if (basename(file) === FAIL_AT) { writeFileSync(target, 'BROKEN'); die('upload failed'); }
    copyFileSync(file, target);
    appendFileSync(LOG, 'upload ' + basename(file) + '\\n');
  }
} else die('unexpected gh ' + command);
`;

test('a partial updater upload can be retried with newly signed files', posix, t => {
  const archive = basename(assets['darwin-aarch64']);
  const names = [archive, 'latest.json.sig', 'latest.json'];
  const root = mkdtempSync(join(tmpdir(), 'desktop-update-upload-'));
  t.after(() => rmSync(root, { recursive: true }));
  const bin = join(root, 'bin');
  mkdirSync(bin);
  writeFileSync(join(bin, 'gh'), fakeGh, { mode: 0o755 });

  const release = join(root, 'release');
  const attempt = (id, failAt = '', archiveBytes = 'archive') => {
    // Every rerun starts on a clean runner with a new timestamped signature.
    const cwd = mkdtempSync(join(root, 'runner-'));
    const dist = join(cwd, 'desktop-dist');
    const macos = join(dist, 'sparkles-desktop-macos-latest/macos');
    mkdirSync(macos, { recursive: true });
    writeFileSync(join(macos, archive), archiveBytes);
    writeFileSync(join(dist, 'latest.json'), `manifest ${id}`);
    writeFileSync(join(dist, 'latest.json.sig'), `signature ${id}`);
    const log = join(cwd, 'log');
    writeFileSync(log, '');
    const result = run('bash', ['-e', '-c', shell('Attach the signed update to the release')], {
      cwd,
      env: {
        ...process.env,
        PATH: bin + delimiter + process.env.PATH,
        TAG: 'v1.2.3', GITHUB_REPOSITORY: 'owner/repo', RELEASE: release, LOG: log, FAIL_AT: failAt,
      },
    });
    return { ...result, log: readFileSync(log, 'utf8').trim().split('\n') };
  };
  const published = () => Object.fromEntries(
    readdirSync(release).map(name => [name, readFileSync(join(release, name), 'utf8')]));
  const complete = (id, bytes = 'archive') => ({
    [archive]: bytes, 'latest.json': `manifest ${id}`, 'latest.json.sig': `signature ${id}`,
  });

  for (const failAt of names) {
    rmSync(release, { recursive: true, force: true });
    mkdirSync(release);
    assert.notEqual(attempt(1, failAt).status, 0);
    assert.notEqual(published()['latest.json'], 'manifest 1');
    const retry = attempt(2);
    assert.equal(retry.status, 0, retry.stderr);
    assert.deepEqual(published(), complete(2));
    // An archive that arrived intact is not uploaded again.
    assert.equal(retry.log.includes('upload ' + archive), failAt === archive);
    assert.equal(retry.log.at(-1), 'upload latest.json');
  }

  // A complete release stays consistent. The old manifest leaves before any
  // of its files change, including when the retry itself fails.
  assert.notEqual(attempt(3, 'latest.json.sig').status, 0);
  assert.ok(!('latest.json' in published()));
  const replaced = attempt(4, '', 'rebuilt');
  assert.equal(replaced.status, 0, replaced.stderr);
  assert.deepEqual(published(), complete(4, 'rebuilt'));
  const repeated = attempt(5, '', 'rebuilt');
  assert.equal(repeated.status, 0, repeated.stderr);
  assert.deepEqual(repeated.log, ['delete latest.json', 'upload latest.json.sig', 'upload latest.json']);
  assert.deepEqual(published(), complete(5, 'rebuilt'));
});
