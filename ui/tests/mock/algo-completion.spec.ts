// Completion of graph algorithms in the query editor while a name is typed (F14 §2.7): the
// open list has to follow from the prefixes to the terms of the namespace at the colon.
import { expect, test } from '@playwright/test';

test('the open completion list follows a typed algo: name', async ({ page }) => {
  await page.goto('/ui/query');
  const editor = page.locator('.cm-content');
  const options = page.locator('.cm-tooltip-autocomplete li');
  await editor.click();
  await page.keyboard.press('ControlOrMeta+a');
  await page.keyboard.insertText('PREFIX ex: <urn:ex:> SELECT * { SERVICE ');
  await page.keyboard.type('algo');
  await expect(options.filter({ hasText: 'algo:' }).first()).toBeVisible();
  await page.keyboard.type(':');
  await expect(options.filter({ hasText: 'algo:wcc' })).toBeVisible();
  await page.keyboard.type('p');
  await options.filter({ hasText: 'algo:pageRank' }).click();
  await expect(editor).toContainText(
    'PREFIX ex: <urn:ex:> PREFIX algo: <urn:x-sparkles:algo#> SELECT * { SERVICE algo:pageRank',
  );

  await page.keyboard.insertText(' { [] algo:direction ');
  await page.keyboard.type('algo:');
  await expect(options).toHaveText([/algo:backward/, /algo:forward/, /algo:undirected/]);
  await page.keyboard.type('f');
  await expect(options).toHaveText([/algo:forward/]);
});
