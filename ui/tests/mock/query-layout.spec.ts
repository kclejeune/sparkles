import { expect, test, type Locator } from '@playwright/test';
import { expectNoSidewaysScroll } from '../phone';
import { editor, resultsGrid, runQueryButton, seedQueryTab } from '../helpers/query';
import { VIEWPORTS } from '../helpers/shell';

const rows = Array.from({ length: 40 }, (_, i) => `"Row ${i} ${'wide result '.repeat(20)}"`);
const query = `SELECT ?a (?a AS ?b) (?a AS ?c) (?a AS ?d) WHERE {
  VALUES ?a {
    ${rows.join('\n    ')}
  }
}`;

async function expectScrollable(scroller: Locator) {
  await expect
    .poll(() =>
      scroller.evaluate((el) => {
        el.scrollLeft = 100;
        el.scrollTop = 100;
        return el.scrollLeft > 0 && el.scrollTop > 0;
      }),
    )
    .toBe(true);
}

for (const viewport of [VIEWPORTS.PHONE, VIEWPORTS.LARGE]) {
  test(`Query actions and panes fit at ${viewport.width} pixels`, async ({ page }) => {
    await page.setViewportSize(viewport);
    await seedQueryTab(page, 'foaf', query);
    await page.goto('/ui/query');
    await expect(editor(page)).toBeAttached({ timeout: 15_000 });
    await expectNoSidewaysScroll(page, 'Query before running');

    const options = page.getByRole('button', { name: /^Options/ });
    await options.click();
    const reasoning = page.getByRole('combobox', { name: 'Reasoning', exact: true });
    await reasoning.selectOption('auto');
    const profile = page.getByRole('combobox', { name: 'Reasoning profile' });
    const explain = page.getByRole('button', { name: 'Explain', exact: true });
    const run = runQueryButton(page);
    const examples = page.getByRole('button', { name: 'Library', exact: true });
    await expect(profile).toBeInViewport();
    await options.click();
    for (const control of [explain, run, examples]) {
      await expect(control).toBeInViewport({ ratio: 1 });
    }
    await expectNoSidewaysScroll(page, 'Query with the reasoning profile visible');

    if (viewport === VIEWPORTS.LARGE) {
      const explainBox = (await explain.boundingBox())!;
      const runBox = (await run.boundingBox())!;
      expect(Math.abs(explainBox.y - runBox.y)).toBeLessThanOrEqual(1);
    }

    await expectScrollable(page.locator('.editor-cell .cm-scroller'));
    await explain.focus();
    await page.keyboard.press('Tab');
    await expect(run).toBeFocused();
    await expect(run).toBeInViewport({ ratio: 1 });
    await expect
      .poll(() =>
        run.evaluate((el) => {
          const style = getComputedStyle(el);
          return (
            el.matches(':focus-visible') &&
            (style.outlineStyle !== 'none' || style.boxShadow !== 'none')
          );
        }),
      )
      .toBe(true);
    await page.keyboard.press('Enter');

    const grid = resultsGrid(page);
    await expect(grid).toHaveAttribute('aria-rowcount', '41');
    await grid.scrollIntoViewIfNeeded();
    await expect(grid).toBeInViewport();
    await expectScrollable(grid);
    await expectNoSidewaysScroll(page, 'Query with wide results');
  });
}
