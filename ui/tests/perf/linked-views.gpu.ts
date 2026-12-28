// A9 of docs/specs/U11-linked-views.md on a GPU: the embedding map with 50,000 points and the
// density shading pans at 30 frames per second or more, and a lasso over 20,000 points updates
// the selection within 100 ms. Run it with `mise run ui:perf:gpu` on a host with a GPU and
// little other work. The renderer, the load average and every sample go into the JSON.

import { expect, test, type Page } from '@playwright/test';
import { openEmbeddingMap } from '../helpers/explore';
import { FRAME_STATS_JS, frameSummary, meta, median, save } from './measure';

const POINTS = 50_000;
const LASSO = 20_000;
const RUNS = 5;

/** WebGL renderers that draw on the CPU, whose times say nothing about a GPU. */
const SOFTWARE = /swiftshader|llvmpipe|softpipe|swrast|software|basic render|^none$|^unknown$/i;

async function openOnGpu(page: Page) {
  await page.goto('/ui/');
  const { webgl } = await meta(page);
  expect(webgl, 'WebGL must be drawn by a GPU, not in software').not.toMatch(SOFTWARE);
  await openEmbeddingMap(page, 'world', 'shipments', { timeout: 120_000 });
  const map = page.locator('.emap');
  await expect(map).toHaveAttribute('data-points', String(POINTS), { timeout: 120_000 });
  await expect(map).toHaveAttribute('data-transform', /,/);
  // the camera's reset, the density grid and the legend have settled
  await page.waitForTimeout(1500);
  return map;
}

test('A9. 50,000 points with density shading pan at 30 frames per second', async ({
  page,
}, info) => {
  const map = await openOnGpu(page);
  const before = await map.getAttribute('data-transform');
  // a drag of the mouse, one step per frame, through the map's own handlers
  const driver = `(() => {
    const el = document.querySelector('.emap .sigma-mouse');
    const b = el.getBoundingClientRect();
    const at = (i) => ({
      bubbles: true, cancelable: true, button: 0, buttons: 1,
      clientX: b.left + b.width / 2 + 180 * Math.sin(i / 18),
      clientY: b.top + b.height / 2 + 90 * Math.sin(i / 11),
    });
    el.dispatchEvent(new MouseEvent('mousedown', at(0)));
    window.__moved = new Set();
    return (i) => {
      document.dispatchEvent(new MouseEvent('mousemove', at(i + 1)));
      window.__moved.add(document.querySelector('.emap').dataset.transform);
      return false;
    };
  })()`;
  const runs = [];
  for (let rep = 0; rep < RUNS; rep++) {
    const dts = (await page.evaluate(FRAME_STATS_JS(driver, 4000))) as number[];
    // every frame drew the map at another place, so that no idle frame is counted
    const places = await page.evaluate('window.__moved.size');
    await page.evaluate("document.dispatchEvent(new MouseEvent('mouseup', { bubbles: true }))");
    const s = frameSummary(dts);
    runs.push({ ...s, places });
    expect(Number(places)).toBeGreaterThan(dts.length * 0.9);
    await save(page, info, 'embedding-pan', rep, { points: POINTS, ...s, places, dts });
    await page.waitForTimeout(800);
  }
  expect(await map.getAttribute('data-transform')).not.toBe(before);
  console.log(`pan: ${JSON.stringify(runs)}`);
  expect(median(runs.map((r) => r.meanFps))).toBeGreaterThanOrEqual(30);
});

test('A9. A lasso over 20,000 points updates the selection within 100 ms', async ({
  page,
}, info) => {
  const map = await openOnGpu(page);
  const r = await page.request.get('/api/v1/datasets/world/indexes/vector/shipments/projection');
  const xs = ((await r.json()).points as { x: number }[]).map((p) => p.x).sort((a, b) => a - b);
  expect(xs).toHaveLength(POINTS);
  const [ax, bx] = (await map.getAttribute('data-transform'))!.split(',').map(Number);
  const box = (await map.boundingBox())!;
  // everything left of this vertical line: 20,000 points
  const right = box.x + ax * ((xs[LASSO - 1] + xs[LASSO]) / 2) + bx;
  await page.getByRole('radio', { name: 'Lasso' }).click();

  // from the release of the button to the first frame after the selection was drawn
  await page.evaluate(`(() => {
    window.__lasso = [];
    let t0 = 0;
    addEventListener('pointerup', () => { t0 = performance.now(); }, { capture: true });
    new MutationObserver(() => {
      if (!t0) return;
      const from = t0;
      t0 = 0;
      const drawn = performance.now() - from;
      requestAnimationFrame(() => {
        const c = new MessageChannel();
        c.port1.onmessage = () => window.__lasso.push({ drawn, painted: performance.now() - from });
        c.port2.postMessage(0);
      });
    }).observe(document.querySelector('.emap'), { attributeFilter: ['data-selected'] });
  })()`);
  const samples: { drawn: number; painted: number; selected: number }[] = [];
  for (let rep = 0; rep < RUNS + 1; rep++) {
    const b = (await map.boundingBox())!;
    const [l, t, bottom] = [b.x + 1, b.y + 1, b.y + b.height - 2];
    await page.mouse.move(l, t);
    await page.mouse.down();
    await page.mouse.move(right, t, { steps: 8 });
    await page.mouse.move(right, bottom, { steps: 8 });
    await page.mouse.move(l, bottom, { steps: 8 });
    await page.mouse.up();
    await page.waitForFunction(`window.__lasso.length > ${rep}`);
    const s = (await page.evaluate(`window.__lasso[${rep}]`)) as (typeof samples)[number];
    samples.push({ ...s, selected: Number(await map.getAttribute('data-selected')) });
    // the next lasso starts without a selection
    await page
      .getByRole('region', { name: 'Selection' })
      .getByRole('button', { name: 'Clear' })
      .click();
    await expect(map).toHaveAttribute('data-selected', '');
    await page.waitForTimeout(600);
    await page.evaluate(`window.__lasso.length = ${rep + 1}`);
  }
  console.log(`lasso: ${JSON.stringify(samples)}`);
  await save(page, info, 'embedding-lasso', 0, { points: POINTS, samples });
  for (const s of samples) expect(Math.abs(s.selected - LASSO)).toBeLessThan(LASSO * 0.05);
  // the first one also compiles the code
  expect(median(samples.slice(1).map((s) => s.painted))).toBeLessThanOrEqual(100);
});
