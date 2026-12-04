// Shared Playwright locators and page actions for the app shell, command palette,
// viewport presets, and page settle waits.

import { expect, type Locator, type Page } from '@playwright/test';

export const VIEWPORTS = {
  LARGE: { width: 1440, height: 900 },
  MEDIUM: { width: 900, height: 900 },
  PHONE: { width: 390, height: 844 },
} as const;

/** Opens `url` and waits for the page's main heading to attach so shell shortcuts answer. */
export async function visitPage(page: Page, url: string, options?: { timeout?: number }) {
  await page.goto(url);
  await expect(page.locator('main h1')).toBeAttached(options);
}

/** Waits for network activity and any main-area loading spinner to finish. */
export async function waitForSettled(page: Page) {
  await page.waitForLoadState('networkidle');
  await expect(page.locator('main .spinner')).toHaveCount(0, { timeout: 15_000 });
}

export const shellSearch = (page: Page) => page.getByRole('combobox', { name: /^Search/ });
export const paletteSearch = (page: Page) => page.locator('.scope-search input[role="combobox"]');
export const paletteList = (page: Page) => page.getByRole('listbox', { name: 'Search results' });

/** The option titles inside the command palette, without shortcuts or tags. */
export const paletteTitles = (page: Page, within?: Locator) =>
  (within ?? paletteList(page)).getByRole('option').locator('.title');

/** A mode filter chip above the command palette results. */
export const paletteChip = (page: Page, name: string) =>
  page.getByRole('toolbar', { name: 'Show' }).getByRole('button', { name: new RegExp(`^${name}`) });

export const paletteGroup = (page: Page, name: string | RegExp) =>
  paletteList(page).getByRole('group', { name });

export const paletteOption = (page: Page, name: string | RegExp) =>
  paletteList(page).getByRole('option', {
    name: typeof name === 'string' ? new RegExp(`^${name}`) : name,
  });

/** Opens the command palette with `shortcut` and optionally types `text`. */
export async function openPalette(
  page: Page,
  text = '',
  shortcut: 'ControlOrMeta+k' | 'Control+k' = 'ControlOrMeta+k',
) {
  await page.keyboard.press(shortcut);
  await expect(paletteSearch(page)).toBeFocused();
  if (text) await page.keyboard.type(text);
}
