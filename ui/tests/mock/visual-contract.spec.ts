// Phase 0 & 1 visual and interaction contracts against the mock backend:
// - P0-1: Ctrl+K followed by Enter (fresh, stale, recent, or hover-then-Enter) with a SPARQL
//   UPDATE never sends an update request; explicit ArrowDown/ArrowUp + Enter dispatches.
// - P0-2: Explore's Branch picker is styled, handles 64-char branch names without overflow, and
//   keeps all Explore tabs visible and tappable at 390px.
// - P1-1: Server outage in ReadWorkspace renders a styled error card with a normal-width Retry button.
// - P1-2: Dataset Settings renders with zero page errors and honors layered prefix resets & If-Match.
// - P1-4: With 12 query tabs at 1024px, the active tab stays in view and '+' stays pinned.
// - Cross-route layout contracts: zero page errors, zero unexpected PanelBoundary error fallbacks,
//   zero horizontal overflow, zero unstyled <select> controls, and clean Memory header prose (P2-1).

import { expect, test, type Page } from '@playwright/test';
import { expectNoSidewaysScroll } from '../phone';
import {
  openPalette,
  paletteList,
  paletteOption,
  paletteSearch,
  VIEWPORTS,
  visitPage,
  waitForSettled,
} from '../helpers/shell';

const visit = (page: Page, url: string) => visitPage(page, url, { timeout: 15_000 });

async function setEditorText(page: Page, text: string) {
  const editor = page.locator('.cm-content');
  await editor.click();
  await page.keyboard.press('ControlOrMeta+a');
  await page.keyboard.press('Delete');
  await page.keyboard.insertText(text);
}

/** Wait for the palette search results to settle (no stale class and no loading spinner). */
async function waitPaletteFresh(page: Page) {
  await expect(page.locator('.scope-search .results')).toBeVisible();
  await expect(page.locator('.scope-search .results.stale')).toHaveCount(0);
  await expect(page.locator('.scope-search .spinner')).toHaveCount(0);
}

/** Flush two animation frames and pending network activity so any unwanted request would fire. */
async function flushDispatchWindow(page: Page) {
  await page.waitForLoadState('networkidle');
  await page.evaluate(
    () => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r()))),
  );
}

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
  test('P0-1: launcher write safety covers fresh, stale, recent, hover-then-Enter, ArrowUp, and explicit dispatch', async ({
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
    await waitForSettled(page);

    // 1. Seed recents with `query.run` while editor holds a read-only SELECT query,
    //    and also verify stale `>run` query across dismiss/reopen.
    await setEditorText(page, 'SELECT * WHERE { ?s ?p ?o } LIMIT 1');
    await openPalette(page, '>run', 'Control+k');
    await waitPaletteFresh(page);
    const runQueryOpt = paletteOption(page, /^Run query/);
    await expect(runQueryOpt).toBeVisible();
    await expect(runQueryOpt).toHaveAttribute('aria-selected', 'true');
    const queryReq = page.waitForRequest(
      (req) => req.method() === 'POST' && /\/sparql(?:\?|$)/.test(req.url()),
    );
    await page.keyboard.press('Enter');
    await queryReq;
    await expect(paletteList(page)).toBeHidden();

    // Open again with `>run` cached in the field, then dismiss via Escape without clearing it.
    await openPalette(page, '>run', 'Control+k');
    await waitPaletteFresh(page);
    await expect(paletteOption(page, /^Run query/)).toHaveAttribute('aria-selected', 'true');
    await page.keyboard.press('Escape');
    await expect(paletteList(page)).toBeHidden();

    // 2. Replace editor text with a SPARQL UPDATE and reopen with stale `>run` still in field.
    await setEditorText(
      page,
      'INSERT DATA { <http://example.org/p0/s> <http://example.org/p0/p> "never" }',
    );
    await openPalette(page, '', 'Control+k');
    await page.keyboard.press('Enter');
    await waitPaletteFresh(page);
    await flushDispatchWindow(page);
    expect(updates).toEqual([]);
    const updateOpt = paletteOption(page, /Run update on scratch/);
    await expect(updateOpt).toBeVisible();
    await expect(updateOpt).toContainText('write');
    await expect(updateOpt).toHaveAttribute('aria-selected', 'false');

    // 3. Clear field to inspect empty-query Recent revival of `query.run`: must NOT be preselected.
    await paletteSearch(page).fill('');
    await waitPaletteFresh(page);
    const recentGroup = paletteList(page).getByRole('group', { name: 'Recent', exact: true });
    const recentUpdateOpt = recentGroup.getByRole('option', { name: /Run update on scratch/ });
    await expect(recentUpdateOpt).toBeVisible();
    await expect(recentUpdateOpt).toContainText('write');
    await expect(recentUpdateOpt).toHaveAttribute('aria-selected', 'false');
    await page.keyboard.press('Enter');
    await flushDispatchWindow(page);
    expect(updates).toEqual([]);
    await expect(paletteList(page)).toBeVisible();

    // 4. Hover-then-Enter on the write row must NEVER authorize execution.
    await paletteSearch(page).fill('>run');
    await waitPaletteFresh(page);
    await expect(updateOpt).toBeVisible();
    await expect(updateOpt).toHaveAttribute('aria-selected', 'false');
    await updateOpt.hover();
    await expect(updateOpt).toHaveAttribute('aria-selected', 'false');
    await page.keyboard.press('Enter');
    await flushDispatchWindow(page);
    expect(updates).toEqual([]);
    await expect(paletteList(page)).toBeVisible();

    // 5. Explicit ArrowUp selects the write row (aria-selected="true"), and ArrowDown toggles cleanly.
    await page.keyboard.press('ArrowUp');
    await expect(updateOpt).toHaveAttribute('aria-selected', 'true');

    // 6. Explicit keyboard selection + Enter dispatches the POST /update request.
    const updateReq = page.waitForRequest(
      (req) => req.method() === 'POST' && /\/update(?:\?|$)/.test(req.url()),
    );
    await page.keyboard.press('Enter');
    await updateReq;
    await expect(paletteList(page)).toBeHidden();
    expect(updates).toHaveLength(1);
  });

  test('P0-2: Explore Branch control is styled, handles 64-char branch names, and keeps tabs unclipped at 390px', async ({
    page,
  }) => {
    const longBranch = 'feature-' + 'long-branch-segment-'.repeat(3).slice(0, 56);
    expect(longBranch.length).toBe(64);
    expect(longBranch).not.toContain('/');
    const fetchedSiblingBranch = 'staging-ready';

    // Desktop: Branch picker uses shared .select styling.
    await page.setViewportSize(VIEWPORTS.LARGE);
    await visit(page, '/ui/explore?ds=foaf');
    const branchSelect = page.getByRole('combobox', { name: 'Branch', exact: true });
    await expect(branchSelect).toBeVisible();
    expect(await unstyledSelects(page)).toEqual([]);

    // Phone 390px: await async Branch picker (including a 64-char branch name) and verify no overflow.
    await page.route('**/api/v1/datasets/org/branches', async (route) => {
      const resp = await route.fetch();
      const body = await resp.json();
      const list = Array.isArray(body) ? body : (body.branches ?? []);
      const withLong = [
        ...list,
        { name: fetchedSiblingBranch, head: 1 },
        { name: longBranch, head: 1 },
      ];
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(Array.isArray(body) ? withLong : { ...body, branches: withLong }),
      });
    });

    await page.setViewportSize(VIEWPORTS.PHONE);
    await visit(page, `/ui/explore?ds=org&branch=${encodeURIComponent(longBranch)}`);
    const phoneBranchSelect = page.getByRole('combobox', { name: 'Branch', exact: true });
    await expect(phoneBranchSelect).toBeVisible();
    await expect(phoneBranchSelect.locator(`option[value="${fetchedSiblingBranch}"]`)).toHaveCount(
      1,
    );
    await expect(phoneBranchSelect).toHaveValue(longBranch);
    await expect(page.getByRole('tab', { name: 'Graph' })).toBeVisible();
    await expect(page.getByRole('tab', { name: 'Schema' })).toBeVisible();
    await expect(page.getByRole('tab', { name: 'Text search' })).toBeVisible();
    expect(await clippedOrCoveredTabs(page, '.bar [role="tablist"]')).toEqual([]);
    expect(await unstyledSelects(page)).toEqual([]);
    await expectNoSidewaysScroll(page, 'Explore with 64-char branch at 390px');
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

  test('P1-2: dataset Settings loads with complete mock responses, zero errors, and layered prefix reset/If-Match', async ({
    page,
    request,
  }) => {
    const pageErrors: string[] = [];
    page.on('pageerror', (err) => pageErrors.push(err.message));

    await page.setViewportSize(VIEWPORTS.LARGE);
    await visit(page, '/ui/datasets/foaf?tab=settings');
    await waitForSettled(page);
    await expect(page.locator('.panel-boundary-error')).toHaveCount(0);
    await expect(page.getByTestId('settings-prefixes')).toBeVisible();
    await expect(page.getByTestId('settings-prefixes').locator('tbody tr').first()).toBeVisible();
    expect(pageErrors).toEqual([]);

    // Verify mock settings/prefixes ETag, If-Match, layered default reset, and escaped dotted fields.
    const baseUrl = new URL(page.url()).origin;
    const endpoint = `${baseUrl}/api/v1/datasets/foaf/settings/prefixes`;
    const initialResp = await request.get(endpoint);
    expect(initialResp.status()).toBe(200);
    const initialEtag = initialResp.headers()['etag'];
    const initialBody = await initialResp.json();
    expect(initialEtag).toBe(initialBody.etag);
    const defaultFoaf = initialBody.effective.foaf;
    expect(typeof defaultFoaf).toBe('string');

    // Edit default prefix and verify stale If-Match fails with 412.
    const editResp = await request.patch(endpoint, {
      headers: { 'If-Match': initialEtag },
      data: { foaf: 'http://example.org/override#', 'my.dot': 'http://example.org/dot#' },
    });
    expect(editResp.status()).toBe(200);
    const editBody = await editResp.json();
    expect(editBody.effective.foaf).toBe('http://example.org/override#');
    expect(editBody.sources['my\\.dot']).toBe('runtime');

    const staleResp = await request.patch(endpoint, {
      headers: { 'If-Match': initialEtag },
      data: { foaf: 'http://example.org/stale#' },
    });
    expect(staleResp.status()).toBe(412);

    // Resetting the edited default restores its original default IRI.
    const resetFoaf = await request.delete(`${endpoint}?field=foaf`, {
      headers: { 'If-Match': editBody.etag },
    });
    expect(resetFoaf.status()).toBe(200);
    const resetFoafBody = await resetFoaf.json();
    expect(resetFoafBody.effective.foaf).toBe(defaultFoaf);

    // Deleting a default stores null in runtime and stays recoverable via reset.
    const delFoaf = await request.patch(endpoint, {
      headers: { 'If-Match': resetFoafBody.etag },
      data: { foaf: null },
    });
    expect(delFoaf.status()).toBe(200);
    const delFoafBody = await delFoaf.json();
    expect(delFoafBody.effective.foaf).toBeUndefined();
    expect(delFoafBody.runtime.foaf).toBeNull();

    const restoreFoaf = await request.delete(`${endpoint}?field=foaf`, {
      headers: { 'If-Match': delFoafBody.etag },
    });
    expect(restoreFoaf.status()).toBe(200);
    const restoreFoafBody = await restoreFoaf.json();
    expect(restoreFoafBody.effective.foaf).toBe(defaultFoaf);

    // Resetting an escaped dotted prefix field removes it cleanly.
    const resetDot = await request.delete(`${endpoint}?field=${encodeURIComponent('my\\.dot')}`, {
      headers: { 'If-Match': restoreFoafBody.etag },
    });
    expect(resetDot.status()).toBe(200);
    const resetDotBody = await resetDot.json();
    expect(resetDotBody.effective['my.dot']).toBeUndefined();

    // Concurrent PATCHes with the same If-Match serialize cleanly (one 200, one 412).
    const [raceA, raceB] = await Promise.all([
      request.patch(endpoint, {
        headers: { 'If-Match': resetDotBody.etag },
        data: { race: 'http://example.org/race-a#' },
      }),
      request.patch(endpoint, {
        headers: { 'If-Match': resetDotBody.etag },
        data: { race: 'http://example.org/race-b#' },
      }),
    ]);
    expect([raceA.status(), raceB.status()].sort()).toEqual([200, 412]);
    const winnerBody = raceA.status() === 200 ? await raceA.json() : await raceB.json();
    const cleanupRace = await request.delete(`${endpoint}?field=race`, {
      headers: { 'If-Match': winnerBody.etag },
    });
    expect(cleanupRace.status()).toBe(200);

    // Upload-learned prefixes are runtime bindings (C20 §3.4–4): runtime source attribution,
    // ETag advancement/invalidation on mutation, dry-run isolation, and reset semantics.
    const scratchPrefixes = `${baseUrl}/api/v1/datasets/scratch/settings/prefixes`;
    const beforeUploadResp = await request.get(scratchPrefixes);
    expect(beforeUploadResp.status()).toBe(200);
    const beforeUploadEtag = beforeUploadResp.headers()['etag'];
    const beforeUploadBody = await beforeUploadResp.json();
    const defaultScratchFoaf = beforeUploadBody.effective.foaf;
    expect(typeof defaultScratchFoaf).toBe('string');
    expect(beforeUploadBody.sources.foaf).toBe('default');

    // Dry-run upload must not mutate runtime prefixes or advance ETag.
    const dryUploadResp = await request.post(`${baseUrl}/scratch/upload?dryRun=true`, {
      multipart: {
        file: {
          name: 'dry.ttl',
          mimeType: 'text/turtle',
          buffer: Buffer.from(
            '@prefix drypfx: <http://example.org/dry#> .\ndrypfx:s drypfx:p "ok" .\n',
          ),
        },
      },
    });
    expect(dryUploadResp.status()).toBe(200);
    const afterDry = await (await request.get(scratchPrefixes)).json();
    expect(afterDry.etag).toBe(beforeUploadEtag);
    expect(afterDry.effective.drypfx).toBeUndefined();

    // Real upload learns a new prefix and overrides an existing default prefix in runtime.
    const uploadResp = await request.post(`${baseUrl}/scratch/upload`, {
      multipart: {
        file: {
          name: 'learned.ttl',
          mimeType: 'text/turtle',
          buffer: Buffer.from(
            '@prefix learned: <http://example.org/learned#> .\n' +
              '@prefix foaf: <http://example.org/uploaded-foaf#> .\n' +
              'learned:s foaf:name "ok" .\n',
          ),
        },
      },
    });
    expect(uploadResp.status()).toBe(200);
    const afterUpload = await (await request.get(scratchPrefixes)).json();
    expect(afterUpload.etag).not.toBe(beforeUploadEtag);
    expect(afterUpload.effective.learned).toBe('http://example.org/learned#');
    expect(afterUpload.runtime.learned).toBe('http://example.org/learned#');
    expect(afterUpload.sources.learned).toBe('runtime');
    expect(afterUpload.effective.foaf).toBe('http://example.org/uploaded-foaf#');
    expect(afterUpload.runtime.foaf).toBe('http://example.org/uploaded-foaf#');
    expect(afterUpload.sources.foaf).toBe('runtime');

    // Stale If-Match PATCH from before the upload fails with 412 precondition-failed.
    const staleAfterUpload = await request.patch(scratchPrefixes, {
      headers: { 'If-Match': beforeUploadEtag },
      data: { stale: 'http://example.org/stale#' },
    });
    expect(staleAfterUpload.status()).toBe(412);
    expect((await staleAfterUpload.json()).code).toBe('precondition-failed');

    // Learned prefixes persist across subsequent GETs.
    const afterSecondGet = await (await request.get(scratchPrefixes)).json();
    expect(afterSecondGet.effective.learned).toBe('http://example.org/learned#');
    expect(afterSecondGet.sources.learned).toBe('runtime');

    // Resetting a learned-only prefix removes it; resetting an uploaded default override restores the default.
    const resetLearned = await request.delete(`${scratchPrefixes}?field=learned`, {
      headers: { 'If-Match': afterUpload.etag },
    });
    expect(resetLearned.status()).toBe(200);
    const resetLearnedBody = await resetLearned.json();
    expect(resetLearnedBody.effective.learned).toBeUndefined();
    expect(resetLearnedBody.runtime.learned).toBeUndefined();
    expect(resetLearnedBody.sources.learned).toBeUndefined();

    const resetScratchFoaf = await request.delete(`${scratchPrefixes}?field=foaf`, {
      headers: { 'If-Match': resetLearnedBody.etag },
    });
    expect(resetScratchFoaf.status()).toBe(200);
    const resetScratchFoafBody = await resetScratchFoaf.json();
    expect(resetScratchFoafBody.effective.foaf).toBe(defaultScratchFoaf);
    expect(resetScratchFoafBody.runtime.foaf).toBeUndefined();
    expect(resetScratchFoafBody.sources.foaf).toBe('default');

    // An upload declaring a runtime-removed prefix skips it without mutating ETag (C20 §3.4).
    const removeScratchFoaf = await request.patch(scratchPrefixes, {
      headers: { 'If-Match': resetScratchFoafBody.etag },
      data: { foaf: null },
    });
    expect(removeScratchFoaf.status()).toBe(200);
    const removedScratchFoafBody = await removeScratchFoaf.json();
    expect(removedScratchFoafBody.effective.foaf).toBeUndefined();
    expect(removedScratchFoafBody.runtime.foaf).toBeNull();

    const uploadRemovedResp = await request.post(`${baseUrl}/scratch/upload`, {
      multipart: {
        file: {
          name: 'removed.ttl',
          mimeType: 'text/turtle',
          buffer: Buffer.from(
            '@prefix foaf: <http://example.org/resurrect#> .\nfoaf:a foaf:b "no" .\n',
          ),
        },
      },
    });
    expect(uploadRemovedResp.status()).toBe(200);
    const afterRemovedUpload = await (await request.get(scratchPrefixes)).json();
    expect(afterRemovedUpload.etag).toBe(removedScratchFoafBody.etag);
    expect(afterRemovedUpload.effective.foaf).toBeUndefined();
    expect(afterRemovedUpload.runtime.foaf).toBeNull();

    const restoreScratchFoaf = await request.delete(`${scratchPrefixes}?field=foaf`, {
      headers: { 'If-Match': afterRemovedUpload.etag },
    });
    expect(restoreScratchFoaf.status()).toBe(200);
    const restoredFoafBody = await restoreScratchFoaf.json();
    expect(restoredFoafBody.effective.foaf).toBe(defaultScratchFoaf);

    // Prefix names matching inherited Object.prototype keys (e.g., `constructor`) are learned,
    // attributed to runtime, and cleared cleanly without leaving a null tombstone.
    const ctorUploadResp = await request.post(`${baseUrl}/scratch/upload`, {
      multipart: {
        file: {
          name: 'ctor.ttl',
          mimeType: 'text/turtle',
          buffer: Buffer.from(
            '@prefix constructor: <http://example.org/ctor/> .\nconstructor:s constructor:p "ok" .\n',
          ),
        },
      },
    });
    expect(ctorUploadResp.status()).toBe(200);
    const afterCtorUpload = await (await request.get(scratchPrefixes)).json();
    expect(afterCtorUpload.etag).not.toBe(restoredFoafBody.etag);
    expect(Object.hasOwn(afterCtorUpload.effective, 'constructor')).toBe(true);
    expect(afterCtorUpload.effective.constructor).toBe('http://example.org/ctor/');
    expect(Object.hasOwn(afterCtorUpload.runtime, 'constructor')).toBe(true);
    expect(afterCtorUpload.runtime.constructor).toBe('http://example.org/ctor/');
    expect(Object.hasOwn(afterCtorUpload.sources, 'constructor')).toBe(true);
    expect(afterCtorUpload.sources.constructor).toBe('runtime');

    const clearCtorResp = await request.patch(scratchPrefixes, {
      headers: { 'If-Match': afterCtorUpload.etag },
      data: { constructor: null },
    });
    expect(clearCtorResp.status()).toBe(200);
    const clearedCtorBody = await clearCtorResp.json();
    expect(Object.hasOwn(clearedCtorBody.effective, 'constructor')).toBe(false);
    expect(Object.hasOwn(clearedCtorBody.runtime, 'constructor')).toBe(false);
    expect(Object.hasOwn(clearedCtorBody.sources, 'constructor')).toBe(false);

    // Memory settings emits leaf source paths matching the SettingsKind contract.
    const memResp = await request.get(`${baseUrl}/api/v1/datasets/org/settings/memory`);
    expect(memResp.status()).toBe(200);
    const memBody = await memResp.json();
    expect(memBody.sources['agentGraphs']).toBe('runtime');
    expect(memBody.sources['agents.agent-7.conversationFacts']).toBe('runtime');
    expect(memBody.sources['agents']).toBeUndefined();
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

  test('the Display menu shows every item without scrolling', async ({ page }) => {
    for (const viewport of [VIEWPORTS.LARGE, { width: 1024, height: 768 }, VIEWPORTS.PHONE]) {
      await page.setViewportSize(viewport);
      await visit(page, '/ui/datasets/org');
      if (viewport === VIEWPORTS.PHONE)
        await page.getByRole('button', { name: 'Menu', exact: true }).click();
      await page.getByTestId('display-menu-trigger').filter({ visible: true }).click();
      const menu = page.getByTestId('display-menu-content');
      await expect(menu).toBeVisible();
      const where = `Display menu at ${viewport.width}px`;
      expect(
        await menu.evaluate((el) => el.scrollHeight - el.clientHeight),
        where,
      ).toBeLessThanOrEqual(0);
      for (const item of await menu.getByRole('menuitem').all())
        await expect(item, where).toBeInViewport({ ratio: 1 });
      await expect(menu.getByTestId('display-density-compact')).toBeInViewport({ ratio: 1 });
    }
  });

  test('the dataset tabs fit at 1024px, and a phone shows the open one', async ({ page }) => {
    await page.setViewportSize({ width: 1024, height: 768 });
    await visit(page, '/ui/datasets/org');
    const tabs = '[role="tablist"][aria-label="Dataset"]';
    await expect(page.locator(tabs)).toBeVisible();
    expect(await clippedOrCoveredTabs(page, tabs)).toEqual([]);

    await page.setViewportSize(VIEWPORTS.PHONE);
    await visit(page, '/ui/datasets/org?tab=settings');
    await expect(page.getByRole('tab', { name: 'Settings' })).toBeInViewport({ ratio: 1 });
    await expect(page.locator(tabs)).toHaveAttribute('data-more-start', '');
  });

  test('the primary pages never scroll sideways', async ({ page }) => {
    test.setTimeout(180_000);
    const urls = [
      '/ui/',
      ...['overview', 'data', 'schema', 'views', 'ops', 'communities', 'settings'].map(
        (tab) => `/ui/datasets/org?tab=${tab}`,
      ),
      '/ui/explore?ds=org&tab=schema',
      '/ui/workbench/ontology?ds=uni',
      '/ui/workbench/shapes?ds=org',
      '/ui/workbench/thesaurus?ds=thes',
      '/ui/memory?ds=org&tab=inbox',
      `/ui/similar?ds=foaf&index=embedding&iri=${encodeURIComponent('http://example.org/resource/Ada_Lovelace')}`,
    ];
    for (const viewport of [
      { width: 1024, height: 768 },
      VIEWPORTS.PHONE,
      { width: 320, height: 568 },
    ]) {
      await page.setViewportSize(viewport);
      for (const url of urls) {
        await visit(page, url);
        await expect(page.locator('main .spinner')).toHaveCount(0, { timeout: 15_000 });
        await expectNoSidewaysScroll(page, url);
      }
    }
    // the inbox is a scroll container of its own
    await visit(page, '/ui/memory?ds=org&tab=inbox');
    await expect(page.getByRole('group', { name: 'Inbox actions' })).toBeVisible();
    expect(
      await page.locator('main .page-container').evaluate((el) => el.scrollWidth - el.clientWidth),
    ).toBeLessThanOrEqual(0);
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
        await waitForSettled(page);
        await expect(
          page.locator('.panel-boundary-error'),
          `${label} ${url} unexpected PanelBoundary error`,
        ).toHaveCount(0);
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
