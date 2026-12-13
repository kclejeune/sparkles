// Shared Playwright locators and page actions for Explore, the graph canvas, Lenses,
// the Diff graph, Path finder, Why? derivations, Validation overlay, and Facets.

import { expect, type Locator, type Page } from '@playwright/test';
import { selectDataset } from './query';

export type GraphLook = { size?: number; colour?: number; badge?: number };
export type DrawnGraph<L = GraphLook> = {
  nodes: [string, string, L?][];
  edges: [string, string, string?][];
};

/** Builds an Explore URL for `dataset` and `iri` with optional query suffix `extra`. */
export const exploreUrl = (dataset: string, iri: string, extra = '') =>
  `/ui/explore?ds=${dataset}&iri=${encodeURIComponent(iri)}${extra}`;

/** Reads the graph snapshot exposed on `.wrap[data-graph]`. */
export async function drawnGraph<L = GraphLook>(
  page: Page,
  root?: Locator,
): Promise<DrawnGraph<L>> {
  const raw = await (root ?? page).locator('.wrap[data-graph]').getAttribute('data-graph');
  return raw ? JSON.parse(raw) : { nodes: [], edges: [] };
}

/** Looks up the style entry of the drawn node matching `match`. */
export async function drawnNodeLook(
  page: Page,
  match: string | RegExp,
): Promise<GraphLook | undefined> {
  const predicate =
    typeof match === 'string'
      ? (label: string) => label === match
      : (label: string) => match.test(label);
  return (await drawnGraph(page)).nodes.find(([label]) => predicate(label))?.[2];
}

/** Opens Explore on `dataset` and `iri`, optionally waiting until more than `minNodes` draw. */
export async function openExplore(
  page: Page,
  dataset: string,
  iri: string,
  options: { extra?: string; minNodes?: number; selectInStorage?: boolean } = {},
) {
  const { extra = '', minNodes, selectInStorage = true } = options;
  if (selectInStorage) await selectDataset(page, dataset);
  await page.goto(exploreUrl(dataset, iri, extra));
  if (minNodes !== undefined) {
    await expect.poll(async () => (await drawnGraph(page)).nodes.length).toBeGreaterThan(minNodes);
  }
}

export const lensesMenu = (page: Page) => page.getByRole('dialog', { name: 'Lenses' });

export const diffView = (page: Page) => page.locator('.dg');

/** Reads the drawn graph inside the Diff graph container. */
export const diffDrawnGraph = (page: Page) => drawnGraph<never>(page, diffView(page));

export const pathsPanel = (page: Page) => page.getByRole('region', { name: 'Paths' });
export const pathsList = (page: Page) =>
  pathsPanel(page).getByRole('listbox', { name: 'Paths found' });

/** Fills a path-finder endpoint combobox and selects the matching option. */
export async function choosePathEnd(
  page: Page,
  end: 'From' | 'To',
  text: string,
  option: string | RegExp = new RegExp(`^${text}\\b`),
) {
  await pathsPanel(page).getByRole('combobox', { name: end }).fill(text);
  await pathsPanel(page).getByRole('option', { name: option }).first().click();
}

export const whyPanel = (page: Page) => page.getByTestId('why-panel');

/** Check the computed ring after scoped component styles and forced colors take effect. */
export async function expectKeyboardRing(stop: Locator, bin?: Locator) {
  const page = stop.page();
  await expect(stop).toBeFocused();
  for (const colorScheme of ['light', 'dark'] as const) {
    for (const forcedColors of ['none', 'active'] as const) {
      await page.emulateMedia({ colorScheme, forcedColors });
      const expected = await page.evaluate(() => {
        const probe = document.createElement('span');
        probe.style.outline = '2px solid var(--focus-ring)';
        document.body.append(probe);
        const outline = getComputedStyle(probe).outline;
        probe.remove();
        return outline;
      });
      expect(expected).toContain('solid 2px');
      await expect(stop).toHaveCSS('outline', expected);
      if (bin) {
        const marker = await bin.evaluate((el) => getComputedStyle(el, '::after').outline);
        expect(marker).toBe(expected);
      }
    }
  }
  await page.emulateMedia({ colorScheme: null, forcedColors: null });
}

/**
 * Returns the viewport coordinates of the midpoint of the Cytoscape edge from `from` to `to`.
 * Matches labels strictly by default; set `matchPrefixed: true` to also accept `:${want}`.
 */
export async function cyEdgeMidpoint(
  page: Page,
  from: string,
  to: string,
  options: { matchPrefixed?: boolean } = {},
) {
  const { matchPrefixed = false } = options;
  return page
    .locator('.wrap canvas')
    .first()
    .evaluate(
      (canvas, [src, dst, allowSuffix]) => {
        type Node = { data(k: string): unknown };
        type Edge = {
          source(): Node;
          target(): Node;
          renderedMidpoint(): { x: number; y: number };
        };
        let el: HTMLElement | null = canvas.parentElement;
        while (el && !('_cyreg' in el)) el = el.parentElement;
        const cy = (el as unknown as { _cyreg: { cy: { edges(): Edge[] } } })._cyreg.cy;
        const matches = (n: Node, want: string) => {
          const raw = n.data('label');
          if (!allowSuffix) return raw === want;
          const v = String(raw);
          return v === want || v.endsWith(`:${want}`);
        };
        const e = [...cy.edges()].find(
          (x) => matches(x.source(), src) && matches(x.target(), dst),
        )!;
        const p = e.renderedMidpoint();
        const box = el!.getBoundingClientRect();
        return { x: box.left + p.x, y: box.top + p.y };
      },
      [from, to, matchPrefixed] as const,
    );
}

/** Reads the validation-overlay badges exposed on `.wrap[data-badges]`. */
export async function validationBadges(page: Page): Promise<Record<string, string>> {
  const raw = await page.locator('.wrap[data-badges]').getAttribute('data-badges');
  return Object.fromEntries(raw ? JSON.parse(raw) : []);
}

export const validationResultsDialog = (page: Page) =>
  page.getByRole('dialog', { name: /Validation results of/ });

export const facetPanel = (page: Page) => page.getByTestId('facet-panel');

/** Locates a single facet section by full property IRI inside `panel`. */
export const facetSection = (panel: Locator, propertyIri: string) =>
  panel.locator(`[data-testid="facet"][data-property="${propertyIri}"]`);

/** Opens the embedding map for `dataset` and `index`, optionally waiting for map and facts. */
export async function openEmbeddingMap(
  page: Page,
  dataset: string,
  index: string,
  options: { waitForReady?: boolean; timeout?: number } = {},
) {
  const { waitForReady = true, timeout } = options;
  await page.goto(`/ui/similar/map?ds=${dataset}&index=${index}`);
  const map = page.locator('.emap[data-ready="true"]');
  if (waitForReady) {
    const wait = timeout !== undefined ? { timeout } : undefined;
    await expect(map).toBeVisible(wait);
    await expect(page.getByTestId('facts')).toBeVisible(wait);
  }
  return map;
}
