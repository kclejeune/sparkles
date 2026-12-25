// Helpers of the README's screenshots (tests/screenshots and tests/screenshots-mock): wait
// until a page stops changing, then write docs/images/<name>.png (dark) or
// docs/images/light/<name>.png (light).

import { expect, type Locator, type Page } from '@playwright/test';
import { mkdirSync } from 'node:fs';
import { join, resolve } from 'node:path';

export type ShotTheme = 'dark' | 'light';

export const OUT = resolve(import.meta.dirname, '../../docs/images');
export const OUT_LIGHT = join(OUT, 'light');
mkdirSync(OUT, { recursive: true });
mkdirSync(OUT_LIGHT, { recursive: true });

export function shotPath(name: string, theme: ShotTheme = 'dark'): string {
  return join(theme === 'light' ? OUT_LIGHT : OUT, `${name}.png`);
}

/** Install with page.addInitScript before Cytoscape chooses its initial positions. */
export function seedLayout() {
  let seed = 0x5eed;
  Math.random = () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** Waits for fonts, for spinners to go, and for `target` to look the same twice running. */
export async function settle(page: Page, target: Locator = page.locator('body'), spinners = 0) {
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
  await expect(page.locator('.spinner')).toHaveCount(spinners, { timeout: 15_000 });
  let last: Buffer | null = null;
  for (let i = 0; i < 60; i++) {
    await page.waitForTimeout(250);
    const now = await target.screenshot({ animations: 'disabled', scale: 'css' });
    if (last && now.equals(last)) return;
    last = now;
  }
  throw new Error('the page did not stop changing');
}

/**
 * Writes docs/images/`name`.png (dark) or docs/images/light/`name`.png (light) once the
 * page has settled, without a hover state (unless `hover`) or a focus ring (unless `focus`,
 * for a field whose popup needs the focus). `spinners` is the number of spinners the
 * picture shows. When `theme` is omitted, it follows `document.documentElement.dataset.theme`.
 */
export async function shoot(
  page: Page,
  name: string,
  o: { hover?: boolean; spinners?: number; focus?: boolean; theme?: ShotTheme } = {},
) {
  if (!o.hover) await page.mouse.move(0, 0);
  if (!o.focus) await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await settle(page, page.locator('body'), o.spinners ?? 0);
  const theme: ShotTheme =
    o.theme ??
    (await page.evaluate(() =>
      document.documentElement.dataset.theme === 'light' ? 'light' : 'dark',
    ));
  await page.screenshot({ path: shotPath(name, theme), animations: 'disabled' });
}
