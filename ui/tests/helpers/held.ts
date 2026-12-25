// A request whose answer a test holds back, to let a newer request overtake it.

import type { Page, Route } from '@playwright/test';

export type Held = {
  /** Resolves when the page sent the request. */
  asked: Promise<void>;
  /** Answers it, and resolves once the page had time to handle the answer. */
  release: () => Promise<void>;
};

/**
 * Hold the first request that matches `url` until `release`, and answer it with `reply`.
 * Later requests go to the routes and the server behind it.
 */
export async function hold(
  page: Page,
  url: string | RegExp | ((url: URL) => boolean),
  reply: (route: Route) => Promise<void>,
): Promise<Held> {
  const asked = Promise.withResolvers<void>();
  const gate = Promise.withResolvers<void>();
  const answered = Promise.withResolvers<void>();
  let first = true;
  await page.route(url, async (route) => {
    if (!first) return route.fallback();
    first = false;
    asked.resolve();
    await gate.promise;
    // the page may have given the request up, which refuses the answer
    await reply(route).catch(() => {});
    answered.resolve();
  });
  return {
    asked: asked.promise,
    release: async () => {
      gate.resolve();
      await answered.promise;
      await page.evaluate(() => new Promise((r) => setTimeout(r, 100)));
    },
  };
}

/** Answer with a server error that says `offline`. */
export const offline = (route: Route) => route.fulfill({ status: 500, json: { error: 'offline' } });

/** Follow a link inside the running app, which keeps the page's components mounted. */
export async function follow(page: Page, href: string) {
  await page.evaluate((to) => {
    const a = document.createElement('a');
    a.href = to;
    document.body.append(a);
    a.click();
    a.remove();
  }, href);
}
