import { test, expect } from '@playwright/test';
import { execFileSync, type ChildProcess } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fetchLocal, startServer, stopServer } from '../../scripts/server-process.mjs';
import { USER, PASSWORD } from './data';

test('switching hosts preserves independent sessions and a path-prefixed workbench', async ({
  page,
  context,
}) => {
  test.setTimeout(90_000);
  const bin =
    process.env.SPARKLES_BIN ?? resolve(import.meta.dirname, '../../../target/debug/sparkles');
  const dir = mkdtempSync(join(tmpdir(), 'sparkles-peers-'));
  const children: ChildProcess[] = [];
  const east = 'https://east.test';
  const qa = 'https://qa.test/graphs';
  const traffic: string[] = [];
  const invalid: string[] = [];
  const cookieHeaders: string[] = [];
  try {
    const hash = execFileSync(bin, ['auth', 'hash'], {
      input: PASSWORD + '\n',
      encoding: 'utf8',
    }).trim();
    for (const [name, base, other, destination] of [
      ['east', east, 'qa', qa],
      ['qa', qa, 'east', east],
    ]) {
      const auth = join(dir, name + '.toml');
      const config = join(dir, name + '.json');
      const origin = new URL(base).origin;
      writeFileSync(
        auth,
        `version = 1
[server]
public_url = "${origin}"
[[users]]
name = "${USER}"
password = "${hash}"
datasets = { books = "write" }
`,
      );
      writeFileSync(
        config,
        JSON.stringify({
          version: 1,
          auth,
          instances: { [other]: { kind: 'remote', environment: 'staging', url: destination } },
          web: { name, environment: name === 'east' ? 'prod' : 'local', publish: [other] },
        }),
      );
      const server = await startServer(
        bin,
        [
          'serve',
          '--data',
          join(dir, name),
          '--host',
          '127.0.0.1',
          '--port',
          '0',
          '--config',
          config,
          '--mem',
          'books',
        ],
        join(dir, name + '.log'),
      );
      children.push(server.child);
      // A path-stripping ingress. Chromium owns cookies and sees only the
      // public HTTPS hosts. Both origins serve the same unmodified UI bundle.
      await context.route(origin + '/**', async (route) => {
        const request = route.request();
        const url = request.url();
        traffic.push(url);
        if (!url.startsWith(base + '/')) {
          invalid.push(url);
          return route.abort();
        }
        const headers = new Headers(await request.allHeaders());
        if (!cookieHeaders.length && request.isNavigationRequest() && url === qa + '/ui/') {
          expect(headers.get('referer')).toBeNull();
          cookieHeaders.push(headers.get('cookie') ?? '');
        }
        headers.set('host', new URL(base).host);
        headers.set('accept-encoding', 'identity');
        if (
          headers.has('authorization') ||
          (request.isNavigationRequest() &&
            headers.has('referer') &&
            !headers.get('referer')!.startsWith(origin + '/'))
        )
          invalid.push(url);
        const response = await fetchLocal(
          new Request(server.url + url.slice(base.length), {
            method: request.method(),
            headers,
            body: request.postData(),
          }),
        );
        await route.fulfill({
          status: response.status,
          headers: Object.fromEntries(response.headers),
          body: Buffer.from(await response.arrayBuffer()),
        });
      });
    }

    const account = page.getByRole('button', { name: 'Account: ' + USER });
    async function login() {
      await page.getByLabel('User').fill(USER);
      await page.getByLabel('Password').fill(PASSWORD);
      await page.getByRole('button', { name: 'Sign in', exact: true }).click();
      await expect(account).toBeVisible();
    }
    await page.goto(east + '/ui/query?ds=books');
    await login();
    await expect(page.locator('.shell')).toHaveAttribute('data-current-dataset', 'books');
    const choose = page.getByRole('button', { name: /east Production/ });
    await choose.press('Enter');
    const link = page.getByRole('link', { name: /qa staging/ });
    await expect(link).toHaveAttribute('href', qa + '/ui/');
    await page.evaluate(() =>
      window.addEventListener('beforeunload', (e) => e.preventDefault(), { once: true }),
    );
    const guarded = page.waitForEvent('dialog').then(async (dialog) => {
      await dialog.dismiss();
      expect(dialog.type()).toBe('beforeunload');
    });
    await Promise.all([guarded, link.press('Enter')]);
    await expect(page).toHaveURL(east + '/ui/query?ds=books');
    await link.press('Enter');
    await expect(page).toHaveURL(
      /^https:\/\/qa\.test\/graphs\/ui\/login\?return_to=%2Fgraphs%2Fui%2F/,
    );
    expect(cookieHeaders).toEqual(['']);
    traffic.length = 0;
    await login();
    await expect(page.locator('.shell')).toHaveAttribute('data-current-dataset', 'books');
    await expect(page.getByRole('button', { name: /qa local/ })).toBeVisible();
    await expect(page).toHaveURL(qa + '/ui/query');
    const sessions = async () =>
      (await context.cookies())
        .filter((c) => c.name.startsWith('__Host-'))
        .map((c) => c.domain)
        .sort();
    expect(await sessions()).toEqual(['east.test', 'qa.test']);
    await account.click();
    await page.getByRole('menuitem', { name: 'Sign out' }).click();
    await expect(page.getByLabel('Password')).toBeVisible();
    expect(await sessions()).toEqual(['east.test']);
    expect(traffic.every((url) => url.startsWith(qa + '/'))).toBe(true);
    await page.goto(east + '/ui/query');
    await expect(account).toBeVisible();
    expect(invalid).toEqual([]);
  } finally {
    await Promise.all(children.map((child) => stopServer(child)));
    rmSync(dir, { recursive: true, force: true });
  }
});
