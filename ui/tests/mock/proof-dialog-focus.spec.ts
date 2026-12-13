import { expect, test, type Page } from '@playwright/test';
import { expectNoSidewaysScroll, phone } from '../phone';

test.use({ colorScheme: 'light' });

const UNI = 'http://example.org/uni#';

async function openAxiom(page: Page, pointer = false) {
  await page.goto(
    `/ui/workbench/ontology?ds=uni&inferred=1&iri=${encodeURIComponent(UNI + 'Professor')}`,
  );
  await page.getByRole('button', { name: 'Classify tree', exact: true }).click();
  const why = page
    .getByRole('region', { name: 'Details' })
    .getByTitle(/^Explain why .*Employee is an inferred superclass$/);
  if (pointer) {
    await page.getByRole('tree', { name: 'Classes (asserted)' }).focus();
    await why.evaluate((button) => {
      button.addEventListener('mousedown', (event) => event.preventDefault(), { once: true });
    });
    await why.click();
  } else {
    await why.focus();
    await page.keyboard.press('Enter');
  }
  return why;
}

test('the ontology proof owns focus and returns it to the originating axiom', async ({ page }) => {
  const why = await openAxiom(page);
  const proof = page.getByTestId('why-drawer');
  const heading = proof.getByRole('heading', { name: 'Why is this inferred?' });
  const close = proof.getByRole('button', { name: 'Close Why?' });
  await expect(heading).toBeFocused();
  await expect(proof.and(page.locator('dialog:modal'))).toHaveCount(1);
  await expect(proof).toHaveCSS('color-scheme', 'light');

  const tree = page.locator('[role="tree"][aria-label="Classes (asserted)"]');
  await tree.focus();
  await expect(heading).toBeFocused();
  await page.keyboard.press('Tab');
  await expect(close).toBeFocused();
  await page.keyboard.press('Tab');
  await expect(proof.getByRole('button', { name: 'Professor' }).first()).toBeFocused();
  await page.keyboard.press('Shift+Tab');
  await expect(close).toBeFocused();

  // A second native dialog must get the first Escape. It returns focus to its opener in
  // the proof, which remains modal until the next Escape.
  await close.evaluate((opener) => {
    const top = document.createElement('dialog');
    top.setAttribute('aria-label', 'Second layer');
    top.innerHTML = '<button autofocus>Second layer control</button>';
    top.addEventListener('close', () => top.remove(), { once: true });
    opener.closest('dialog')!.after(top);
    top.showModal();
  });
  const top = page.getByRole('dialog', { name: 'Second layer' });
  await expect(top.getByRole('button')).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(top).toHaveCount(0);
  await expect(close).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(proof).toHaveCount(0);
  await expect(why).toBeFocused();
});

test('only a pointer click entirely on the backdrop dismisses the desktop proof', async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: 'reduce' });
  const why = await openAxiom(page, true);
  const proof = page.getByTestId('why-drawer');
  await expect(proof).toBeVisible();
  const box = (await proof.boundingBox())!;
  const border = { x: box.x, y: box.y + 100 };
  const backdrop = { x: box.x - 8, y: border.y };

  await page.mouse.click(border.x, border.y);
  await expect(proof).toBeVisible();

  await page.mouse.move(box.x + 16, border.y);
  await page.mouse.down();
  await page.mouse.move(backdrop.x, backdrop.y);
  await page.mouse.up();
  await expect(proof).toBeVisible();

  await page.mouse.click(backdrop.x, backdrop.y);
  await expect(proof).toHaveCount(0);
  await expect(why).toBeFocused();
});

test.describe('narrow proof dialog', () => {
  test.use({
    ...phone,
    viewport: { width: 390, height: 844 },
    colorScheme: 'dark',
    reducedMotion: 'reduce',
  });

  test('keeps its heading, controls, and surface inside the viewport', async ({ page }) => {
    const why = await openAxiom(page);
    const proof = page.getByRole('dialog', { name: 'Why is this inferred?' });
    await expect(proof.getByRole('heading')).toBeFocused();
    await expect(proof).toHaveCSS('color-scheme', 'dark');
    const box = await proof.boundingBox();
    expect(box?.width).toBeCloseTo(390);
    expect(box?.height).toBeCloseTo(844);
    await expectNoSidewaysScroll(page, 'the proof dialog');

    await proof.getByRole('button', { name: 'Close Why?' }).tap();
    await expect(proof).toHaveCount(0);
    await expect(why).toBeFocused();
  });
});
