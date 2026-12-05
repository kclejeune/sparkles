// Shared Playwright locators and page actions for the Query page, CodeMirror editor,
// Pattern pane, Plan overlay, History time slider, and agent handoff links.

import { expect, type Locator, type Page } from '@playwright/test';
import { encodeHandoff, type Handoff } from '../../src/lib/handoff';
import { selectAll } from '../phone';

export type EditorSelectMode = 'ControlOrMeta+a' | 'ControlOrMeta+A' | 'phone';
export type SetEditorTextOptions = {
  select?: EditorSelectMode;
  clear?: boolean;
};
export type RunQueryOptions = SetEditorTextOptions & {
  button?: RegExp;
};

/** Sets the shell's active dataset in localStorage before navigation. */
export async function selectDataset(page: Page, dataset: string) {
  await page.addInitScript((d) => localStorage.setItem('sparkles.dataset', d), dataset);
}

/** Seeds localStorage with the active dataset and a single query tab before navigation. */
export async function seedQueryTab(
  page: Page,
  dataset: string,
  query: string,
  options: { limit?: number; once?: boolean } = {},
) {
  const { limit, once = false } = options;
  await page.addInitScript(
    ([ds, q, lim, guard]) => {
      if (guard) {
        if (sessionStorage.getItem('seeded')) return;
        sessionStorage.setItem('seeded', '1');
      }
      localStorage.setItem('sparkles.dataset', ds as string);
      const payload: Record<string, unknown> = {
        tabs: [{ id: 't1', title: 'Query 1', query: q }],
        active: 't1',
      };
      if (lim !== undefined) payload.limit = lim;
      localStorage.setItem('sparkles.queryTabs', JSON.stringify(payload));
    },
    [dataset, query, limit, once] as const,
  );
}

/** The CodeMirror editor content element on the query page. */
export const editor = (page: Page) => page.locator('.cm-content');

/** Replaces the CodeMirror editor's text in one insertion so brackets are not auto-closed. */
export async function setEditorText(page: Page, text: string, options: SetEditorTextOptions = {}) {
  const { select = 'ControlOrMeta+a', clear = false } = options;
  await editor(page).click();
  if (select === 'phone') {
    await selectAll(page);
  } else {
    await page.keyboard.press(select);
  }
  if (clear) await page.keyboard.press('Delete');
  await page.keyboard.insertText(text);
}

/** Reads the CodeMirror editor's text line by line (an empty line holds only a `<br>`). */
export async function editorText(page: Page): Promise<string> {
  return (await editor(page).locator('.cm-line').allInnerTexts())
    .map((l) => l.replace(/\n$/, ''))
    .join('\n');
}

/** Reads the CodeMirror editor's lines by joining each DOM line's `textContent`. */
export async function editorLineText(page: Page): Promise<string> {
  return page.evaluate(() =>
    [...document.querySelectorAll('.cm-content .cm-line')].map((l) => l.textContent).join('\n'),
  );
}

export const resultsRegion = (page: Page) => page.getByRole('region', { name: 'Results' });
export const resultsGrid = (page: Page) => page.getByRole('grid');
export const tableTab = (scope: Page | Locator) => scope.getByRole('tab', { name: /Table/ });
export const runQueryButton = (page: Page, name: RegExp = /^Run\b/) =>
  page.getByRole('button', { name });

/** Clicks the query page's Run button, optionally replacing the editor's text first. */
export async function runQuery(page: Page, query?: string, options: RunQueryOptions = {}) {
  const { button = /^Run\b/, select, clear } = options;
  if (query !== undefined) await setEditorText(page, query, { select, clear });
  await runQueryButton(page, button).click();
}

/** Opens `/ui/query` on `dataset`, inserts `query`, and runs it. */
export async function openAndRunQuery(
  page: Page,
  dataset: string,
  query: string,
  options: RunQueryOptions = {},
) {
  await selectDataset(page, dataset);
  await page.goto('/ui/query');
  await runQuery(page, query, options);
}

export const patternPane = (page: Page) =>
  page.getByRole('region', { name: 'Pattern', exact: true });
export const patternCanvas = (page: Page) => patternPane(page).locator('.pcanvas');
export const ranPatternPane = (page: Page) =>
  resultsRegion(page).getByRole('region', { name: 'Pattern of the query that ran' });

export type PatternOverlay = {
  edges: [string, string, boolean, number][];
  nodes: [string, string[]][];
  lit: string[] | null;
};

/** Reads the JSON plan overlay exposed on a pattern canvas element. */
export async function planOverlayOf(canvas: Locator): Promise<PatternOverlay | null> {
  const raw = await canvas.getAttribute('data-overlay');
  return raw ? JSON.parse(raw) : null;
}

/** Opens `/ui/query`, loads `text` into the editor, opens the Pattern pane, and waits for it. */
export async function openPatternPane(
  page: Page,
  text: string,
  options: { dataset?: string; select?: EditorSelectMode } = {},
) {
  const { dataset, select = 'ControlOrMeta+a' } = options;
  if (dataset) {
    // `at` makes the page take its dataset from the address
    await page.goto(`/ui/query?ds=${dataset}&at=`);
    await expect(page.getByRole('button', { name: new RegExp(dataset) })).toBeVisible();
  } else {
    await page.goto('/ui/query');
  }
  await setEditorText(page, text, { select, clear: true });
  await page.getByRole('button', { name: 'Pattern', exact: true }).click();
  await expect(patternPane(page)).toHaveAttribute('data-state', 'ok');
}

export const historySlider = (page: Page, name = 'History time slider') =>
  page.getByRole('region', { name });
export const sliderRight = (page: Page, slider: Locator = historySlider(page)) =>
  slider.getByRole('slider', { name: /^(Commit|Compared to)$/ });
export const sliderLeft = (page: Page, slider: Locator = historySlider(page)) =>
  slider.getByRole('slider', { name: 'Compared from' });
export const atField = (page: Page) => page.locator('input[list="at-options"]');

/** Opens `/ui/query`, runs the pre-seeded query, waits for `expectedText`, and opens History. */
export async function openHistorySlider(page: Page, expectedText: string, expectedCommit?: number) {
  await page.goto('/ui/query');
  await page.getByRole('button', { name: /^Run/ }).click();
  await expect(resultsGrid(page)).toContainText(expectedText);
  await page.getByRole('button', { name: 'History', exact: true }).click();
  if (expectedCommit !== undefined) {
    await expect(sliderRight(page)).toHaveAttribute('aria-valuenow', String(expectedCommit));
  } else {
    await expect(historySlider(page)).toBeVisible();
  }
}

/** Builds a query-page URL carrying an encoded agent handoff fragment. */
export const handoffUrl = (dataset: string, handoff: Omit<Handoff, 'dataset'>) =>
  `/ui/query?ds=${dataset}#ask=${encodeHandoff({ dataset, ...handoff })}`;

export const questionHeader = (page: Page) => page.getByRole('region', { name: 'Question' });
