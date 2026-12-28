// The same course before and after drawing ten pages of enrolments. Keep the normal
// grouping and WebGL thresholds so the counts in the guide match the controls.
import { expect, test, type Page } from '@playwright/test';
import type { Core } from 'cytoscape';
import { seedLayout, settle, shoot } from '../shoot';

const course = 'http://example.org/campus/logic';

test.describe.configure({ mode: 'serial' });

test.beforeAll(async ({ request }) => {
  const created = await request.post('/api/v1/datasets', {
    data: { dbName: 'campus', dbType: 'persistent' },
  });
  expect(created.status()).toBe(201);
  const students = Array.from({ length: 1000 }, (_, i) => {
    const id = String(i + 1).padStart(4, '0');
    const kind = i % 4 === 0 ? 'Graduate' : 'Undergraduate';
    return `c:logic c:student c:s${id} . c:s${id} a c:${kind} ; rdfs:label "Student ${id}" .`;
  });
  const turtle = `@prefix c: <http://example.org/campus/> .
        @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
        c:logic a c:Course ; rdfs:label "Logic 101" ; c:taughtBy c:ada ;
          c:department c:cs ; c:venue c:hall .
        c:ada rdfs:label "Ada Lovelace" .
        c:cs rdfs:label "Computer science" .
        c:hall rdfs:label "North Hall" .
        ${students.join('\n')}`;
  const loaded = await request.post('/campus/upload', {
    multipart: {
      file: { name: 'campus.ttl', mimeType: 'text/turtle', buffer: Buffer.from(turtle) },
    },
  });
  expect(loaded.ok()).toBe(true);
});

test.afterAll(async ({ request }) => {
  expect((await request.delete('/api/v1/datasets/campus')).ok()).toBe(true);
});

test.use({ viewport: { width: 1600, height: 880 }, reducedMotion: 'reduce' });

test.beforeEach(async ({ page, colorScheme }) => {
  const theme = colorScheme === 'light' ? 'light' : 'dark';
  await page.addInitScript(seedLayout);
  await page.addInitScript((t) => {
    localStorage.setItem('sparkles.theme', t);
    localStorage.setItem('sparkles.dataset', 'campus');
  }, theme);
  await page.goto(`/ui/explore?ds=campus&iri=${encodeURIComponent(course)}`);
  await expect(page.getByTestId('graph-counts')).toContainText('6 nodes, 5 edges', {
    timeout: 30_000,
  });
});

// Pin the small graph like a manual drag, leaving room for each edge label.
async function arrange(page: Page) {
  const graph = page.locator('.wrap[data-graph]');
  await settle(page, graph);
  await graph.evaluate((el) => {
    const cy = (el as HTMLElement & { __cy: Core }).__cy;
    const positions: Record<string, [number, number]> = {
      'Logic 101': [0, 0],
      'Ada Lovelace': [-195, -135],
      'Computer science': [-195, 135],
      'c:Course': [195, -135],
      'North Hall': [195, 135],
      '1,000 via c:student': [0, 215],
    };
    cy.nodes().positions((node) => {
      const [x, y] = positions[node.data('label')];
      return { x, y };
    });
    cy.zoom(1.2);
    cy.center();
  });
}

test('explore-filters', async ({ page }) => {
  await page.getByRole('button', { name: 'Filters', exact: true }).click();
  await page
    .getByTestId('explore-filters')
    .getByRole('checkbox', { name: /student/ })
    .uncheck();
  const list = page.getByRole('button', { name: 'List', exact: true });
  await list.click();
  await page.getByRole('button', { name: 'Ada Lovelace', exact: true }).click();
  await list.click();
  await page.keyboard.press('Escape');
  await expect(page.getByRole('heading', { name: 'Ada Lovelace' })).toBeVisible();
  await expect(page.getByTestId('filter-counts')).toContainText('5 of 6 nodes and 4 of 5 edges');
  await arrange(page);
  await shoot(page, 'explore-filters');
});

async function openGroup(page: Page) {
  await page.getByRole('button', { name: 'List', exact: true }).click();
  await page.getByRole('button', { name: /^1,000 via .*student/ }).click();
  await expect(page.getByTestId('group-range')).toHaveText('1–100 of 1,000');
  await page.keyboard.press('Escape');
  return page.getByTestId('group-panel');
}

test('explore-group', async ({ page }) => {
  const group = await openGroup(page);
  await group.getByRole('button', { name: /Graduate/ }).click();
  await expect(page.getByTestId('group-range')).toHaveText('1–100 of 250');
  await page.getByRole('button', { name: 'List', exact: true }).click();
  await arrange(page);
  await shoot(page, 'explore-group');
});

test('explore-webgl', async ({ page }) => {
  const group = await openGroup(page);
  // Stay in the list while paging so ForceAtlas2 starts with the whole graph.
  for (let i = 1; i <= 10; i++) {
    if (i > 1) await group.getByRole('button', { name: 'Next' }).click();
    await group.getByRole('button', { name: /^Draw this page \(100\)/ }).click();
    await expect(page.getByTestId('graph-counts')).toContainText(`${100 * i + 6} nodes`);
  }
  await page.getByRole('button', { name: 'List', exact: true }).click();
  await expect(page.getByTestId('graph-counts')).toContainText(/1006 nodes, 1005 edges\s*WebGL/);
  await expect(page.locator('.lg-host canvas').first()).toBeVisible();
  await expect(page.locator('.lg-overlay')).toHaveAttribute('data-layout-runs', /[1-9]/);
  await expect(page.locator('.lg-progress')).toBeHidden();
  await shoot(page, 'explore-webgl');
});
