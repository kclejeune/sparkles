// Shared Playwright locators and page actions for the Ontology workbench (trees, bulk
// edits, discussions, DL Query, entity history, imports), Thesaurus workbench, Ontology
// browser (read and edit mode), SHACL shape editor, and Watches.

import { expect, type APIRequestContext, type Locator, type Page } from '@playwright/test';

export type QueryParamMap = Record<string, string | null | undefined>;

function buildQuery(params: QueryParamMap): string {
  const search = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) {
    if (value != null && value !== '') search.set(key, value);
  }
  return search.toString();
}

/** Builds an ontology workbench URL preserving parameter insertion order. */
export const ontologyUrl = (params: QueryParamMap) =>
  `/ui/workbench/ontology?${buildQuery(params)}`;

/** The commit-preview dialog shared by the ontology, thesaurus, browse-edit and shape editors. */
export const previewDialog = (page: Page) => page.getByRole('dialog');

/** Waits for the preview dialog's dry run to succeed, commits it, and waits for it to close. */
export async function commitPreview(
  page: Page,
  options: { timeout?: number; exact?: boolean } = {},
) {
  const { timeout, exact } = options;
  const wait = timeout !== undefined ? { timeout } : undefined;
  const d = previewDialog(page);
  await expect(d.locator('[data-outcome]')).toHaveAttribute('data-outcome', 'commit', wait);
  await d
    .getByRole('button', { name: 'Commit', ...(exact !== undefined ? { exact } : {}) })
    .click();
  await expect(d).toBeHidden(wait);
}

/**
 * Opens an entity's co-editing stream only once the editor has read the entity. The stream
 * names the head as it connects, and a page whose frame has not loaded by then takes that
 * head for news and reads everything again, which closes an open commit, drops an inferred
 * tree and adds to the counted reads. Presence and the events of a connected stream stay as
 * they are. ontology-coedit.spec.ts asserts the second read, so it fails once the page no
 * longer makes it. Delete this helper then.
 */
export const coeditAfterFrame = (page: Page) =>
  page.route(/\/ontology\/coedit\/stream\?/, async (route) => {
    // the toggle counts the axioms of the frame, in every view, once the frame is read
    const read = page
      .getByRole('group', { name: 'Entity views' })
      .getByRole('button', { name: /^Usage \d/ });
    try {
      await read.waitFor();
      await route.continue();
    } catch {
      // the page closed, or the entity has no axioms and so no frame to protect
    }
  });

/**
 * Waits until the editor's header shows the head of `target`, a dataset or `dataset@branch`.
 * An editor reads its data again after a commit, and the next edit or undo is made against
 * the head it has read by then.
 */
export async function expectHeadShown(page: Page, request: APIRequestContext, target: string) {
  const head = (await request.head(`/${target}/data?default`)).headers()['sparkles-commit'];
  expect(head, `the head of ${target}`).toBeTruthy();
  await expect(page.locator('main h1 + p')).toContainText(new RegExp(`· commit ${head}\\b`));
}

/** Locates an ontology tree by its accessible name (default: asserted classes). */
export const classesTree = (page: Page, name = 'Classes (asserted)') =>
  page.getByRole('tree', { name });

/** Clicks the Expand button for `name` within `scope` (a page or tree locator). */
export const expandTreeItem = (
  scope: Page | Locator,
  name: string,
  options: { exact?: boolean; first?: boolean } = {},
) => {
  const button = scope.getByRole('button', {
    name: `Expand ${name}`,
    ...(options.exact !== undefined ? { exact: options.exact } : {}),
  });
  return (options.first ? button.first() : button).click();
};

/** Opens the ontology workbench Bulk edit tab and waits for its controls to render. */
export async function openBulkTab(page: Page, params: QueryParamMap) {
  const withTab = 'tab' in params ? params : { ...params, tab: 'bulk' };
  await page.goto(ontologyUrl(withTab));
  await expect(page.getByRole('group', { name: 'Bulk edit' })).toBeVisible({ timeout: 30_000 });
}

export const bulkChanges = (page: Page) => page.getByRole('region', { name: 'Changes' });

/** Pastes IRIs or prefixed names into the bulk-edit entity list and adds them. */
export async function pasteBulkEntities(page: Page, text: string) {
  await page.getByRole('textbox', { name: 'Paste IRIs or prefixed names' }).fill(text);
  await page.getByRole('button', { name: 'Add pasted' }).click();
}

/** Opens the entity frame's Discussion view and waits for its toggle to be pressed. */
export async function openDiscussionView(page: Page, params: QueryParamMap) {
  const withView = 'view' in params ? params : { ...params, view: 'discussion' };
  await page.goto(ontologyUrl(withView));
  await expect(page.getByRole('button', { name: 'Discussion', exact: true })).toHaveAttribute(
    'aria-pressed',
    'true',
    { timeout: 30_000 },
  );
}

export const entityThreads = (page: Page) =>
  page.getByRole('list', { name: 'Threads on the entity' });

export const dlQueryEditor = (page: Page) =>
  page.getByRole('textbox', { name: 'Class expression' });

/** Locates the DL query answers container by role (default) or accessible label. */
export const dlQueryAnswers = (page: Page, by: 'role' | 'label' = 'role') =>
  by === 'label'
    ? page.getByLabel('DL query answers')
    : page.getByRole('region', { name: 'DL query answers' });

/** Opens the entity frame's History view and waits for its toggle to be pressed. */
export async function openEntityHistory(page: Page, params: QueryParamMap) {
  const withView = 'view' in params ? params : { ...params, view: 'history' };
  await page.goto(ontologyUrl(withView));
  await expect(page.getByRole('button', { name: 'History', exact: true })).toHaveAttribute(
    'aria-pressed',
    'true',
    { timeout: 30_000 },
  );
}

export const entityHistoryList = (page: Page) =>
  page.getByRole('list', { name: 'Commits that changed the entity' });

/** Opens the ontology workbench Imports tab and waits for its region to render. */
export async function openImportsTab(page: Page, params: QueryParamMap) {
  const withTab = 'tab' in params ? params : { ...params, tab: 'imports' };
  await page.goto(ontologyUrl(withTab));
  await expect(page.getByRole('region', { name: 'Imports' })).toBeVisible({ timeout: 30_000 });
}

export const importsClosure = (page: Page) => page.getByLabel('Imports closure');
export const unresolvedImports = (page: Page) =>
  page.getByRole('list', { name: 'Unresolved imports' });
export const importMapTable = (page: Page) => page.getByRole('table', { name: 'Import map' });

export const conceptsTree = (page: Page) => page.getByRole('tree', { name: 'Concepts' });
export const conceptNode = (page: Page, name: string) =>
  conceptsTree(page).getByRole('button', { name, exact: true }).first();
export const thesaurusLabels = (page: Page) => page.getByRole('region', { name: 'Labels' });

/** Builds an ontology browser URL for `ds` and `iri` with optional query suffix `extra`. */
export const browseTermUrl = (ds: string, iri: string, extra = '') =>
  `/ui/browse?ds=${ds}&iri=${encodeURIComponent(iri)}${extra}`;

/** Navigates to a browse term page and waits for its title heading to appear. */
export async function openBrowseTerm(
  page: Page,
  ds: string,
  iri: string,
  extra = '',
  options?: { timeout?: number },
) {
  await page.goto(browseTermUrl(ds, iri, extra));
  await expect(page.locator('h1.term-title')).toBeVisible(options);
}

export const editModeBar = (page: Page) => page.getByRole('toolbar', { name: 'Edit mode' });

export const shapesTree = (page: Page) => page.getByRole('tree', { name: 'SHACL shapes' });

/** Opens the SHACL shape editor with `params` (preserving key order) and waits for its controls. */
export async function openShapeEditor(page: Page, params: QueryParamMap) {
  await page.goto(`/ui/workbench/shapes?${buildQuery(params)}`);
  await expect(shapesTree(page)).toBeVisible();
  await expect(page.getByRole('button', { name: 'New node shape', exact: true })).toBeEnabled();
}

/** Opens the Watch dialog from an entity frame and returns the dialog locator. */
export async function openWatchDialog(page: Page) {
  await page.getByRole('button', { name: 'Watch', exact: true }).click({ timeout: 30_000 });
  return page.getByRole('dialog', { name: 'Watch this entity' });
}

export const matchedCommitsList = (page: Page) =>
  page.getByRole('list', { name: 'Matched commits' });
