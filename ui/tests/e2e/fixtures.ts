// `test` runs signed in as the local user (the session made by global-setup.ts);
// `anonymous` starts without cookies. Both point at the server with auth that
// global-setup started; `open` points at the one without auth. Every test fails on a
// Content Security Policy violation of the page. A retry deletes a dataset that the failed
// attempt left behind before it creates the dataset again, and `attemptName` keeps the
// server's other state, such as backup repositories and policies, apart between attempts.

import { test as plain, expect } from '@playwright/test';

export { expect };

const base = plain.extend<{ cspViolations: string[] }>({
  // The server's operation catalog gives its UI routes no `at` and no `branch`, so it
  // answers 400 when a browser loads or reloads a page whose address has one.
  // addresses.spec.ts asserts that answer. Once it fails because the server serves the page,
  // delete this override, which asks for the same page without the query and leaves the
  // page's address as it is.
  context: async ({ context }, use) => {
    await context.route(
      (url) =>
        url.pathname.startsWith('/ui/') &&
        (url.searchParams.has('at') || url.searchParams.has('branch')),
      async (route) => {
        if (route.request().resourceType() !== 'document') return route.fallback();
        const url = new URL(route.request().url());
        url.search = '';
        await route.fulfill({ response: await route.fetch({ url: url.href }) });
      },
    );
    // The catalog gives the classifier no `at` either, and the Classify buttons send the
    // commit they show, which is the head in these tests. Delete this with the one above.
    await context.route(/\/ontology\/classify\?/, (route) => {
      const url = new URL(route.request().url());
      url.searchParams.delete('at');
      return route.continue({ url: url.href });
    });
    await use(context);
  },
  // The servers outlive an attempt, and most tests create a dataset under a fixed name.
  request: async ({ request }, use, testInfo) => {
    if (testInfo.retry > 0) {
      const post = request.post.bind(request);
      request.post = async (url, options) => {
        const name = (options?.data as { dbName?: string } | undefined)?.dbName;
        if (url === '/api/v1/datasets' && name) {
          const left = await request.delete(`${url}/${name}`, { headers: options?.headers });
          expect([200, 404], `deleting ${name} before a retry`).toContain(left.status());
        }
        return post(url, options);
      };
    }
    await use(request);
  },
  /** Fails the test if the page reports a Content Security Policy violation. */
  cspViolations: [
    async ({ page }, use) => {
      const seen: string[] = [];
      page.on('console', (m) => {
        if (/Content Security Policy/i.test(m.text())) seen.push(m.text());
      });
      await use(seen);
      expect(seen, 'Content Security Policy violations').toEqual([]);
    },
    { auto: true },
  ],
});

function env(name: string): string {
  const v = process.env[name];
  if (!v) throw new Error(`${name} is not set: run the tests with \`pnpm e2e\``);
  return v;
}

/** The server's base URL and the static API token (server-admin). */
export const server = {
  get url() {
    return env('SPARKLES_E2E_URL');
  },
  get token() {
    return env('SPARKLES_E2E_TOKEN');
  },
  /**
   * A static token whose grant covers only the default graph of `overlay-limited` and
   * `embedding-limited`, and the hr and inferred graphs of `why-limited`.
   */
  get limitedToken() {
    return env('SPARKLES_E2E_LIMITED_TOKEN');
  },
  /** Where the open server's API may register `fs` backup repositories. */
  get repos() {
    return env('SPARKLES_E2E_REPOS');
  },
};

/**
 * `name` in the first attempt at a test and a name of its own in each retry, for state that a
 * failed attempt may leave on the server and that deleting its datasets does not remove. The
 * attempt comes first, so that a pattern such as `backed*` of one attempt does not match the
 * names of another.
 */
export function attemptName(name: string) {
  const { retry } = plain.info();
  return retry > 0 ? `retry${retry}-${name}` : name;
}

export const anonymous = base.extend({
  baseURL: async ({}, use) => use(server.url),
});

export const test = anonymous.extend({
  storageState: async ({}, use) => use(env('SPARKLES_E2E_STATE')),
});

/** The server without `--auth-config`: every caller is the local principal. */
export const open = base.extend({
  baseURL: async ({}, use) => use(env('SPARKLES_E2E_OPEN_URL')),
});
