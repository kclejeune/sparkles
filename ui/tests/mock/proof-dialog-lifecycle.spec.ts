import { expect, test } from '@playwright/test';

test.beforeEach(async ({ page }) => {
  // Mount the test fixture through the mock suite's Vite server.
  await page.route('**/ui/proof-dialog-fixture', (route) =>
    route.fulfill({
      contentType: 'text/html',
      body: `<!doctype html>
        <title>Proof dialog fixture</title>
        <main tabindex="-1"></main>
        <script type="module">
          import Fixture, { mount } from '/ui/src/lib/components/WhyDrawer.test-fixture.svelte';
          mount(Fixture, { target: document.querySelector('main') });
        </script>`,
    }),
  );
  await page.goto('/ui/proof-dialog-fixture');
});

test('a pointer opening without button focus returns to the activating control', async ({
  page,
}) => {
  const previous = page.getByRole('button', { name: 'Open class proof' });
  const opener = page.getByRole('button', { name: 'Open proof', exact: true });
  await previous.focus();
  // Match pointer activation in browsers that leave button focus unchanged.
  await opener.evaluate((button) => {
    button.addEventListener('mousedown', (event) => event.preventDefault(), { once: true });
  });
  await opener.click();
  const proof = page.getByTestId('why-drawer');
  await expect(proof.getByRole('heading')).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(proof).toHaveCount(0);
  await expect(opener).toBeFocused();
});

test('a keyboard opening without an explicit opener restores the active control', async ({
  page,
}) => {
  const opener = page.getByRole('button', { name: 'Open proof without an explicit opener' });
  await opener.focus();
  await page.keyboard.press('Enter');
  const proof = page.getByTestId('why-drawer');
  await expect(proof.getByRole('heading')).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(proof).toHaveCount(0);
  await expect(opener).toBeFocused();
});

test('an opening without a focused control returns to the workspace', async ({ page }) => {
  const control = page.getByRole('button', { name: 'Open proof without an explicit opener' });
  await control.evaluate((button) => (button as HTMLButtonElement).click());
  const proof = page.getByTestId('why-drawer');
  await expect(proof.getByRole('heading')).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(proof).toHaveCount(0);
  await expect(page.locator('main')).toBeFocused();
});

test('unmount returns focus to the originating control', async ({ page }) => {
  const opener = page.getByRole('button', { name: 'Open proof', exact: true });
  await opener.click();
  const proof = page.getByTestId('why-drawer');
  await expect(proof.getByRole('heading')).toBeFocused();
  await proof.getByRole('button', { name: 'ex:Subject' }).click();
  await expect(proof).toHaveCount(0);
  await expect(opener).toBeFocused();
});

test('unmount with a removed opener returns focus to its stable ancestor', async ({ page }) => {
  const opener = page.getByRole('button', { name: 'Open proof', exact: true });
  await opener.click();
  const proof = page.getByTestId('why-drawer');
  await proof.getByRole('button', { name: 'ex:Object' }).click();
  await expect(opener).toHaveCount(0);
  await proof.getByRole('button', { name: 'ex:Subject' }).click();
  await expect(proof).toHaveCount(0);
  await expect(page.getByTestId('proof-workspace')).toBeFocused();
});

test('proof over the shared Modal consumes one Escape and restores its inner opener', async ({
  page,
}) => {
  await page.getByRole('button', { name: 'Open lower dialog' }).click();
  const lower = page.getByRole('dialog', { name: 'Lower dialog' });
  const opener = lower.getByRole('button', { name: 'Open proof above lower dialog' });
  await opener.click();
  const proof = page.getByTestId('why-drawer');
  await expect(proof.getByRole('heading')).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(proof).toHaveCount(0);
  await expect(opener).toBeFocused();
  await expect(page.getByTestId('ambient-escapes')).toHaveText('0');
  await page.keyboard.press('Escape');
  await expect(lower).toBeHidden();
});

test('unmount restores focus inside the lower modal after the opener subtree is removed', async ({
  page,
}) => {
  await page.getByRole('button', { name: 'Open lower dialog' }).click();
  const lower = page.getByRole('dialog', { name: 'Lower dialog' });
  await lower.getByRole('button', { name: 'Open proof above lower dialog' }).click();
  const proof = page.getByTestId('why-drawer');
  await proof.getByRole('button', { name: 'ex:Object' }).click();
  await expect(page.getByTestId('lower-opener-wrapper')).toHaveCount(0);
  await proof.getByRole('button', { name: 'ex:Subject' }).click();
  await expect(proof).toHaveCount(0);
  await expect(lower).toBeVisible();
  await expect
    .poll(() => lower.evaluate((dialog) => dialog.contains(document.activeElement)))
    .toBe(true);
  await page.keyboard.press('Escape');
  await expect(lower).toBeHidden();
});

test('class and identity proofs focus their own labeled headings', async ({ page }) => {
  const opener = page.getByRole('button', { name: 'Open class proof' });
  await opener.click();
  const klass = page.getByRole('dialog', { name: 'Class proof' });
  await expect(klass.getByRole('heading', { name: 'Class proof' })).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(opener).toBeFocused();

  const identity = page.getByRole('button', { name: 'Open identity proof' });
  await identity.click();
  const same = page.getByRole('dialog', { name: 'Why are these owl:sameAs?' });
  await expect(same.getByRole('heading')).toBeFocused();
  const member = same
    .getByLabel('Equivalence cluster members')
    .getByRole('button', { name: 'ex:Another' });
  await member.click();
  await expect(member).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(identity).toBeFocused();
});
