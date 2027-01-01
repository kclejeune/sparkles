// Build a static Tauri v2 manifest from the artifacts of this release only.
import { execFileSync } from 'node:child_process';
import { readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { basename, join } from 'node:path';

export function versionFor(tag) {
  if (!/^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(tag)) {
    throw new Error('Expected a stable vX.Y.Z release');
  }
  return tag.slice(1);
}

function sign(file, version) {
  const cli = join(import.meta.dirname, 'node_modules/@tauri-apps/cli/tauri.js');
  execFileSync(process.execPath, [cli, 'signer', 'sign', '--app-version', version, file],
    { stdio: ['ignore', 'ignore', 'inherit'] });
  const encoded = readFileSync(file + '.sig', 'utf8').trim();
  // Check the configured public key against the actual signer before publication.
  writeFileSync(file + '.minisig', Buffer.from(encoded, 'base64'));
  execFileSync('minisign', ['-V', '-q', '-H', '-p', 'updater.pub', '-m', file, '-x', file + '.minisig']);
  return encoded;
}

export function generate(directory, tag, repository, signer = sign) {
  const version = versionFor(tag);
  const files = readdirSync(directory, { recursive: true });
  const platforms = {};
  // Tauri selects the Windows payload by the installed bundle type. The
  // macOS updater replaces the .app inside the DMG, never the disk image.
  const targets = {
    'darwin-aarch64': ['.app.tar.gz', 'aarch64'],
    'linux-x86_64': ['.AppImage', 'amd64'],
    'windows-x86_64-msi': ['.msi', 'x64'],
    'windows-x86_64-nsis': ['.exe', 'x64'],
  };
  for (const [target, [extension, arch]] of Object.entries(targets)) {
    const matches = files.filter(file => file.endsWith(extension));
    if (matches.length !== 1) throw new Error(`Expected one ${extension} update`);
    const file = join(directory, matches[0]);
    const name = basename(file);
    const stats = statSync(file);
    const prefix = `sparkles_${version}_${arch}`;
    if (!stats.isFile() || !stats.size || !name.toLowerCase().startsWith(prefix)) {
      throw new Error(`Invalid update for ${tag}: ${name}`);
    }
    const signature = signer(file, version);
    if (!signature?.trim()) throw new Error(`Missing signature for ${name}`);
    platforms[target] = {
      signature,
      url: `https://github.com/${repository}/releases/download/${tag}/${encodeURIComponent(name)}`,
    };
  }
  const latest = join(directory, 'latest.json');
  writeFileSync(latest, JSON.stringify({ version, platforms }, null, 2) + '\n');
  if (!signer(latest, version)?.trim()) throw new Error('Missing manifest signature');
}

if (import.meta.main) {
  const { TAG, GITHUB_REPOSITORY, TAURI_SIGNING_PUBLIC_KEY } = process.env;
  if (process.argv[2] === 'version') {
    // Use the stable tag for the running version as well as the installer.
    const path = new URL('./src-tauri/tauri.conf.json', import.meta.url);
    const config = JSON.parse(readFileSync(path));
    config.version = versionFor(TAG);
    writeFileSync(path, JSON.stringify(config));
  } else {
    writeFileSync('updater.pub', Buffer.from(TAURI_SIGNING_PUBLIC_KEY, 'base64'));
    generate('desktop-dist', TAG, GITHUB_REPOSITORY);
  }
}
