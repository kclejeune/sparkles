// The command palette against a real server (ROADMAP item 631): the page's commands with
// the real formatter and query engine, entities through the server's ranking, a saved
// query from `/api/v1/server/queries`, the dataset's branches, and the phone.

import type { Page } from '@playwright/test';
import { expect, server, test } from './fixtures';
import { DATASET } from './data';
import { editor, selectDataset, setEditorText } from '../helpers/query';
import {
  openPalette as palette,
  paletteList as list,
  paletteOption as option,
  paletteTitles as titles,
  VIEWPORTS,
  visitPage,
} from '../helpers/shell';

async function visit(page: Page, url: string) {
  await selectDataset(page, DATASET);
  await visitPage(page, url);
}

test.describe('at 1440 pixels', () => {
  test.use({ viewport: VIEWPORTS.LARGE });

  test('formats and runs the query, and the focus goes back to the editor', async ({ page }) => {
    await visit(page, '/ui/query');
    await setEditorText(page, 'select ?s where { ?s ?p ?o } limit 2', { clear: true });
    await palette(page, '>form');
    await expect(titles(page)).toHaveText(['Format query', 'Open dataset settings']);
    await page.keyboard.press('Enter');
    await expect(editor(page)).toContainText('SELECT ?s');
    await expect(editor(page)).toBeFocused();
    await palette(page, '>run');
    await page.keyboard.press('Enter');
    await expect(page.getByRole('tab', { name: /^Table/ })).toBeVisible();
  });

  test('`@` finds entities with the server ranking', async ({ page }) => {
    await visit(page, '/ui/admin/server');
    await palette(page, '@pers');
    await expect(list(page).getByRole('group', { name: `Entities in ${DATASET}` })).toBeVisible();
    await expect(option(page, 'Person')).toBeVisible();
    await expect(list(page).getByRole('group', { name: 'Go to' })).toHaveCount(0);
  });

  test('`?` opens a stored query', async ({ page, request }) => {
    const put = await request.put(
      `${server.url}/api/v1/datasets/${DATASET}/stored-queries/palette-people`,
      {
        headers: { Authorization: `Bearer ${server.token}` },
        data: { query: 'SELECT ?s WHERE { ?s ?p ?o } LIMIT 4', description: 'Some subjects' },
      },
    );
    expect(put.ok(), await put.text()).toBe(true);
    await visit(page, '/ui/datasets');
    await palette(page, '?palette');
    await expect(option(page, 'palette-people')).toContainText('Some subjects');
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(/\/ui\/query/);
    await expect(page.locator('.cm-content')).toContainText('LIMIT 4');
  });

  test('`#` lists the datasets and the page branches', async ({ page }) => {
    await visit(page, '/ui/workbench/ontology?ds=' + DATASET);
    await palette(page, '#');
    await expect(list(page).getByRole('group', { name: 'Datasets' })).toBeVisible();
    await expect(list(page).getByRole('group', { name: `Branches of ${DATASET}` })).toBeVisible();
    await expect(option(page, 'main')).toBeVisible();
  });

  test('`/` filters the ontology tree; Ctrl+K stays the palette', async ({ page }) => {
    await visit(page, '/ui/workbench/ontology?ds=' + DATASET);
    const filter = page.getByRole('searchbox', { name: 'Filter' });
    await expect(filter).toBeVisible();
    await page.locator('main h1').click();
    await page.keyboard.press('/');
    await expect(filter).toBeFocused();
    await page.locator('main h1').click();
    await palette(page);
    await expect(list(page).getByRole('group', { name: 'This page' })).toBeVisible();
  });
});

test.describe('at 390 pixels', () => {
  test.use({ viewport: VIEWPORTS.PHONE, hasTouch: true, isMobile: true });

  test('the commands are a tap away', async ({ page }) => {
    await visit(page, '/ui/query');
    await page.getByRole('button', { name: 'Open search' }).tap();
    await expect(list(page).getByRole('group', { name: 'This page' })).toBeVisible();
    await page
      .getByRole('toolbar', { name: 'Show' })
      .getByRole('button', { name: /^Commands/ })
      .tap();
    await option(page, 'Theme: dark').tap();
    await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
  });
});
