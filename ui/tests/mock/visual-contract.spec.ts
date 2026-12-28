// Phase 1 visual and interaction contracts against the mock backend:
// - P0-1: Ctrl+K followed by Enter with a SPARQL UPDATE never sends an update request.
// - P0-2: Explore's Branch picker is styled and all Explore tabs are visible and tappable at 390px.
// - P1-1: Server outage in ReadWorkspace renders a styled error card with a normal-width Retry button.
// - P1-2: Dataset Settings renders with zero page errors against the complete mock response.
// - P1-4: With 12 query tabs at 1024px, the active tab stays in view and '+' stays pinned.
// - Cross-route layout contracts: zero page errors, zero horizontal overflow, zero unstyled
//   <select> controls, and clean Memory header prose (P2-1).

import { expect, test, type Page } from '@playwright/test';
import { expectNoSidewaysScroll } from '../phone';
import { openPalette, paletteList, paletteOption, VIEWPORTS, visitPage } from '../helpers/shell';

const visit = (page: Page, url: string) => visitPage(page, url, { timeout: 15_000 });

async function unstyledSelects(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const out: string[] = [];
    for (const el of document.querySelectorAll<HTMLSelectElement>('main select')) {
      const r = el.getBoundingClientRect();
      if (r.width <= 1 || r.height <= 1 || !el.checkVisibility({ visibilityProperty: true })) {
        continue;
      }
      const style = getComputedStyle(el);
      const usesTokenFont =
        style.fontFamily.includes('Instrument') || style.fontFamily.includes('JetBrains');
      if (style.appearance !== 'none' || !usesTokenFont) {
        const label =
          el.getAttribute('aria-label') ||
          el.closest('label')?.textContent?.trim().slice(0, 32) ||
          'select';
        out.push(
          `${label} (appearance=${style.appearance}, font=${style.fontFamily.slice(0, 24)})`,
        );
      }
    }
    return out;
  });
}

async function clippedOrCoveredTabs(
  page: Page,
  tablistSelector = 'main [role="tablist"]',
): Promise<string[]> {
  return page.evaluate((sel) => {
    const problems: string[] = [];
    const list = document.querySelector<HTMLElement>(sel);
    if (!list) return problems;
    const listRect = list.getBoundingClientRect();
    for (const tab of list.querySelectorAll<HTMLElement>('[role="tab"]')) {
      const r = tab.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) {
        problems.push(`${tab.innerText.trim()}: zero-sized`);
        continue;
      }
      if (
        r.left < listRect.left - 1 ||
        r.right > listRect.right + 1 ||
        r.right > window.innerWidth + 1
      ) {
        problems.push(
          `${tab.innerText.trim()}: clipped (${Math.round(r.left)}..${Math.round(r.right)} vs strip ${Math.round(listRect.left)}..${Math.round(listRect.right)})`,
        );
        continue;
      }
      const cx = r.left + r.width / 2;
      const cy = r.top + r.height / 2;
      const hit = document.elementFromPoint(cx, cy);
      if (!hit || (!tab.contains(hit) && !hit.contains(tab))) {
        problems.push(`${tab.innerText.trim()}: covered by ${hit?.tagName ?? 'nothing'}`);
      }
    }
    return problems;
  }, tablistSelector);
}

test.describe('Phase 0 & 1 visual and interaction contracts', () => {
  test('P0-1: Ctrl+K then Enter with an UPDATE in the editor never dispatches a write', async ({
    page,
  }) => {
    await page.setViewportSize(VIEWPORTS.LARGE);
    const updates: string[] = [];
    page.on('request', (req) => {
      if (req.method() === 'POST' && /\/update(?:\?|$)/.test(req.url())) {
        updates.push(req.url());
      }
    });

    await visit(page, '/ui/query?ds=scratch');
    const editor = page.locator('.cm-content');
    await editor.click();
    await page.keyboard.press('ControlOrMeta+a');
    await page.keyboard.press('Delete');
    await page.keyboard.insertText(
      'INSERT DATA { <http://example.org/p0/s> <http://example.org/p0/p> "never" }',
    );

    await openPalette(page, '', 'Control+k');
    const updateOpt = paletteOption(page, /Run update on scratch/);
    await expect(updateOpt).toBeVisible();
    await expect(updateOpt).toContainText('write');
    await expect(updateOpt).toHaveAttribute('aria-selected', 'false');

    await page.keyboard.press('Enter');
    await page.waitForTimeout(300);
    expect(updates).toEqual([]);
    await expect(paletteList(page)).toBeVisible();

    // Typing >run still does not preselect the write command.
    await page.keyboard.type('>run');
    await expect(updateOpt).toBeVisible();
    await expect(updateOpt).toHaveAttribute('aria-selected', 'false');
    await page.keyboard.press('Enter');
    await page.waitForTimeout(300);
    expect(updates).toEqual([]);

    // Explicit ArrowDown selects the row.
    await page.keyboard.press('ArrowDown');
    await expect(updateOpt).toHaveAttribute('aria-selected', 'true');
  });

  test('P0-2: Explore Branch control is styled and tabs are never clipped at 390px', async ({
    page,
  }) => {
    // Desktop: Branch picker uses shared .select styling.
    await page.setViewportSize(VIEWPORTS.LARGE);
    await visit(page, '/ui/explore?ds=foaf');
    const branchSelect = page.getByRole('combobox', { name: 'Branch', exact: true });
    await expect(branchSelect).toBeVisible();
    expect(await unstyledSelects(page)).toEqual([]);

    // Phone 390px: Graph, Schema, and Text search tabs are all unclipped and tappable.
    await page.setViewportSize(VIEWPORTS.PHONE);
    await visit(page, '/ui/explore?ds=org');
    await expect(page.getByRole('tab', { name: 'Graph' })).toBeVisible();
    await expect(page.getByRole('tab', { name: 'Schema' })).toBeVisible();
    await expect(page.getByRole('tab', { name: 'Text search' })).toBeVisible();
    expect(await clippedOrCoveredTabs(page, '.bar [role="tablist"]')).toEqual([]);
    expect(await unstyledSelects(page)).toEqual([]);
    await expectNoSidewaysScroll(page, 'Explore at 390px');
  });

  test('P1-1: server outage in ReadWorkspace renders a styled error card with normal Retry button', async ({
    page,
  }) => {
    await page.setViewportSize(VIEWPORTS.LARGE);
    await page.route('**/api/v1/auth/me', (route) =>
      route.fulfill({ status: 502, contentType: 'text/plain', body: '502 Bad Gateway' }),
    );
    await page.goto('/ui/query?ds=foaf');
    const alert = page.locator('.panel.workspace-state[role="alert"]');
    await expect(alert).toBeVisible({ timeout: 15_000 });
    await expect(alert).toContainText('The server is not responding');
    const retry = alert.getByRole('button', { name: 'Retry' });
    await expect(retry).toBeVisible();
    const box = await retry.boundingBox();
    expect(box).not.toBeNull();
    expect(box!.width).toBeLessThan(260);
  });

  test('P1-2: dataset Settings loads with complete mock responses and zero page errors', async ({
    page,
  }) => {
    const pageErrors: string[] = [];
    page.on('pageerror', (err) => pageErrors.push(err.message));

    await page.setViewportSize(VIEWPORTS.LARGE);
    await visit(page, '/ui/datasets/foaf?tab=settings');
    await expect(page.getByTestId('settings-prefixes')).toBeVisible();
    await expect(page.getByTestId('settings-prefixes').locator('tbody tr').first()).toBeVisible();
    expect(pageErrors).toEqual([]);
  });

  test('P1-4: with 12 query tabs at 1024px, active tab stays in view and + stays pinned', async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1024, height: 768 });
    await visit(page, '/ui/query?ds=foaf');
    const addBtn = page.getByRole('button', { name: 'New query tab' });
    for (let i = 0; i < 11; i++) {
      await addBtn.click();
    }
    await expect(addBtn).toBeInViewport({ ratio: 1 });
    const activeTab = page.locator('.qtab.active [role="tab"]');
    await expect(activeTab).toHaveText('Query 12');
    await expect(activeTab).toBeInViewport({ ratio: 1 });
    await expectNoSidewaysScroll(page, 'Query with 12 tabs at 1024px');
  });

  test('cross-route contracts hold across light/dark themes and desktop/phone viewports', async ({
    page,
  }) => {
    test.setTimeout(90_000);
    const routes = [
      '/ui/query?ds=foaf',
      '/ui/explore?ds=org',
      '/ui/datasets',
      '/ui/datasets/foaf',
      '/ui/datasets/foaf?tab=settings',
      '/ui/memory?ds=org',
      '/ui/admin/server',
      '/ui/admin/tokens',
    ];
    const pageErrors: string[] = [];
    page.on('pageerror', (err) => pageErrors.push(`${page.url()}: ${err.message}`));

    for (const [label, viewport, scheme] of [
      ['desktop-light', VIEWPORTS.LARGE, 'light'] as const,
      ['desktop-dark', VIEWPORTS.LARGE, 'dark'] as const,
      ['phone-dark', VIEWPORTS.PHONE, 'dark'] as const,
    ]) {
      await page.emulateMedia({ colorScheme: scheme });
      await page.setViewportSize(viewport);
      for (const url of routes) {
        await visit(page, url);
        await expectNoSidewaysScroll(page, `${label} ${url}`);
        expect(await unstyledSelects(page), `${label} ${url} unstyled selects`).toEqual([]);
        if (url.startsWith('/ui/memory')) {
          await expect(page.locator('.page-head p').first()).not.toContainText('>.');
        }
      }
    }
    expect(pageErrors).toEqual([]);
  });
});
