import { expect, test, type Locator } from '@playwright/test';
import { seedQueryTab } from '../helpers/query';
import { VIEWPORTS } from '../helpers/shell';
import { expectNoSidewaysScroll } from '../phone';

// tokens.test.ts checks the contrast ratios. Check that the rendered controls
// actually use those colours after the cascade and CodeMirror's injected rules.
async function paint(control: Locator, property: string, token: string) {
  const rgb = await control.evaluate((el, name) => {
    const hex = getComputedStyle(el).getPropertyValue(name).trim();
    if (!/^#[0-9a-f]{6}$/i.test(hex)) throw new Error(`Missing colour ${name}: ${hex}`);
    return `rgb(${[1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16)).join(', ')})`;
  }, token);
  await expect(control).toHaveCSS(property, rgb);
}

async function ring(control: Locator) {
  await expect(control).toHaveCSS('outline-style', 'solid');
  await expect(control).toHaveCSS('outline-width', '2px');
  await paint(control, 'outline-color', '--focus-ring');
}

// Computed styles cannot show that the gutters cover part of the ring. The overlay must
// span the editor and stack above them, and must not swallow clicks.
async function expectEditorRing(editor: Locator) {
  await expect(editor).toHaveClass(/cm-focused/);
  const overlay = await editor.evaluate((el) => {
    const style = getComputedStyle(el, '::after');
    const gutters = getComputedStyle(el.querySelector('.cm-gutters')!);
    const probe = el.appendChild(document.createElement('i'));
    probe.style.color = 'var(--focus-ring)';
    const ringColor = getComputedStyle(probe).color;
    probe.remove();
    return {
      outline: `${style.outlineStyle} ${style.outlineWidth} ${style.outlineOffset}`,
      ringColor: style.outlineColor === ringColor,
      fills:
        parseFloat(style.width) === el.clientWidth && parseFloat(style.height) === el.clientHeight,
      aboveGutters: Number(style.zIndex) > Number(gutters.zIndex),
      pointerEvents: style.pointerEvents,
    };
  });
  expect(overlay).toEqual({
    outline: 'solid 2px -2px',
    ringColor: true,
    fills: true,
    aboveGutters: true,
    pointerEvents: 'none',
  });
}

async function expectNoEditorRing(editor: Locator) {
  await expect(editor).toHaveClass(/cm-focused/);
  const drawn = await editor.evaluate((el) =>
    [
      getComputedStyle(el),
      getComputedStyle(el, '::after'),
      getComputedStyle(el.querySelector('.cm-content')!),
    ].map((style) => style.outlineStyle),
  );
  expect(drawn).toEqual(['none', 'none', 'none']);
}

for (const [layout, viewport, hasTouch] of [
  ['dense', VIEWPORTS.MEDIUM, false],
  ['phone', { width: 320, height: 720 }, true],
  ['tablet', VIEWPORTS.LARGE, true],
] as const) {
  test.describe(layout, () => {
    test.use({ viewport, hasTouch, colorScheme: 'light', reducedMotion: 'reduce' });

    async function target(control: Locator) {
      await expect(control).toBeVisible();
      const { width, height } = (await control.boundingBox())!;
      expect(Math.min(width, height), control.toString()).toBeGreaterThanOrEqual(
        hasTouch ? 44 : 24,
      );
    }

    test('system changes, pinned themes and editor focus', async ({ page }) => {
      if (layout === 'dense')
        await page.addInitScript(() => {
          if (localStorage.getItem('sparkles.theme') === null)
            localStorage.setItem('sparkles.theme', 'auto');
        });
      await seedQueryTab(page, 'foaf', '# Readable comment\nSELECT * WHERE { ?s ?p ?o }');
      await page.goto('/ui/query');
      const root = page.locator('html');
      const editor = page.getByRole('textbox', { name: 'SPARQL query' });
      const comment = editor.locator('.cm-line span').filter({ hasText: 'Readable comment' });
      const menu = page.locator('.menu-button');
      const display = page.getByRole('button', { name: 'Display', exact: true });
      async function showDisplay() {
        if (layout === 'phone') {
          await target(menu);
          await expect(menu).toHaveAttribute('aria-expanded', 'false');
          await menu.click();
          await expect(menu).toHaveAttribute('aria-expanded', 'true');
          await target(page.getByRole('button', { name: 'Close menu' }));
          await expectNoSidewaysScroll(page, 'Menu');
        }
        await target(display);
      }
      async function chooseTheme(name: 'System' | 'Light' | 'Dark') {
        await display.click();
        await page.getByRole('menuitemradio', { name, exact: true }).click();
      }
      async function expectThemeChecked(name: 'System' | 'Light' | 'Dark') {
        await display.click();
        await expect(page.getByRole('menuitemradio', { name, exact: true })).toHaveAttribute(
          'aria-checked',
          'true',
        );
        await page.keyboard.press('Escape');
      }
      async function scheme(expected: 'light' | 'dark') {
        await expect(root).toHaveCSS('color-scheme', expected);
        await paint(comment, 'color', '--comment');
        await paint(page.locator('.cm-editor'), 'background-color', '--surface');
      }
      await expect(editor).toBeVisible();
      await editor.click();
      await expectNoEditorRing(page.locator('.cm-editor'));
      await scheme('light');
      await page.emulateMedia({ colorScheme: 'dark' });
      await scheme('dark');
      await showDisplay();
      await expectThemeChecked('System');
      await chooseTheme('Light');
      await scheme('light');
      await page.reload();
      await showDisplay();
      await expectThemeChecked('Light');
      await scheme('light');
      await page.emulateMedia({ colorScheme: 'light' });
      await chooseTheme('Dark');
      await scheme('dark');
      await chooseTheme('System');
      await scheme('light');
      expect(await page.evaluate(() => localStorage.getItem('sparkles.theme'))).toBeNull();
      if (layout === 'phone') await page.getByRole('button', { name: 'Close menu' }).click();
      for (const name of ['New query tab', 'Close Query 1', 'Format options', 'Pattern']) {
        await target(page.getByRole('button', { name, exact: true }));
      }
      await expectNoSidewaysScroll(page, 'Query');
    });

    test('the query editor shows a focus ring for the keyboard only', async ({ page }) => {
      await seedQueryTab(page, 'foaf', 'SELECT * WHERE { ?s ?p ?o }');
      await page.goto('/ui/query');
      const content = page.getByRole('textbox', { name: 'SPARQL query' });
      const editor = page.locator('.cm-editor');
      await expect(content).toBeVisible();

      await content.click();
      await expectNoEditorRing(editor);

      // Escape lets the next Tab leave the editor instead of indenting
      await page.keyboard.press('Escape');
      await page.keyboard.press('Shift+Tab');
      await expect(content).not.toBeFocused();
      await page.keyboard.press('Tab');
      await expect(content).toBeFocused();
      await expectEditorRing(editor);

      await content.click();
      await expectNoEditorRing(editor);
      // typing does not turn a pointer focus into a keyboard focus
      await page.keyboard.press('End');
      await page.keyboard.type(' ');
      await expectNoEditorRing(editor);
    });

    test('tree actions expose selection, expansion and keyboard focus', async ({ page }) => {
      await page.goto('/ui/workbench/ontology?ds=uni');
      const filter = page.getByRole('searchbox', { name: 'Filter' });
      await target(filter);
      await paint(filter, 'border-top-color', '--control-edge');
      await filter.focus();
      await ring(filter);
      const tree = page.getByRole('tree', { name: 'Classes (asserted)' });
      const toggle = tree.getByRole('button', { name: 'Expand Agent', exact: true });
      await target(toggle);
      await target(tree.getByRole('button', { name: 'Agent', exact: true }));
      await expect(toggle).toHaveAttribute('aria-expanded', 'false');
      await toggle.click();
      await expect(tree.getByRole('button', { name: 'Collapse Agent' })).toHaveAttribute(
        'aria-expanded',
        'true',
      );
      await tree.press('ArrowDown');
      await ring(tree.locator('.node.cur'));
      const modes = page.getByRole('group', { name: 'Hierarchy mode' });
      const asserted = modes.getByRole('button', { name: 'Asserted' });
      await target(asserted);
      await expect(asserted).toHaveAttribute('aria-pressed', 'true');
      await modes.getByRole('button', { name: 'Inferred' }).click();
      await expect(asserted).toHaveAttribute('aria-pressed', 'false');
      await expectNoSidewaysScroll(page, 'Ontology');
    });

    test('presets expose their state and the upload field takes keyboard focus', async ({
      page,
    }) => {
      await page.goto('/ui/workbench/ontology?ds=uni');
      await page.getByRole('tab', { name: 'Patterns' }).click();
      const presets = page.getByRole('group', { name: 'Starter presets' });
      const robot = presets.getByRole('button', { name: 'ROBOT class hierarchy' });
      await expect(robot).toHaveAttribute('aria-pressed', 'true');
      const format = page.getByRole('combobox', { name: 'Table format' });
      await format.focus();
      await page.keyboard.press('Tab');
      const upload = page.getByLabel('Upload CSV/TSV');
      await expect(upload).toBeFocused();
      await ring(page.locator('.file-btn').filter({ has: upload }));
      const rows = page.getByRole('textbox', { name: 'Spreadsheet CSV or TSV rows' });
      await paint(rows, 'border-top-color', '--control-edge');
      await expectNoSidewaysScroll(page, 'ROBOT template');
      const pattern = presets.getByRole('button', { name: /DOSDP/ });
      await target(pattern);
      await pattern.click();
      await expect(pattern).toHaveAttribute('aria-pressed', 'true');
      await expect(robot).toHaveAttribute('aria-pressed', 'false');
      await expectNoSidewaysScroll(page, 'Manchester pattern');
    });

    test('destructive hover keeps the paired ink and the dialog stays operable', async ({
      page,
    }) => {
      await page.goto('/ui/datasets');
      for (const colorScheme of ['light', 'dark'] as const) {
        await page.emulateMedia({ colorScheme });
        const opener = page.getByRole('button', { name: 'Delete foaf' });
        await target(opener);
        await opener.click();
        const dialog = page.getByRole('dialog', { name: 'Delete dataset?' });
        const field = dialog.getByRole('textbox', { name: /Type the dataset name/ });
        const action = dialog.getByRole('button', { name: 'Delete foaf' });
        await expect(action).toBeDisabled();
        await target(field);
        await paint(field, 'border-top-color', '--control-edge');
        await field.fill('foaf');
        await ring(field);
        await target(action);
        await action.hover();
        await paint(action, 'background-color', '--danger-hover');
        await paint(action, 'color', '--on-danger');
        await expectNoSidewaysScroll(page, 'Delete confirmation');
        const close = dialog.getByRole('button', { name: 'Close' });
        await target(close);
        await close.click();
        await expect(dialog).toBeHidden();
      }
    });
  });
}
