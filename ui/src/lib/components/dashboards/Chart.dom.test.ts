import { mount, unmount } from 'svelte';
import { expect, test } from 'vitest';
import type { DashboardPanel, Term } from '$lib/api';
import Chart from './Chart.svelte';

const literal = (value: string): Term => ({ type: 'literal', value });
const panel = (kind: 'bar' | 'bargauge'): DashboardPanel => ({
  id: 'p',
  title: 'Totals',
  kind,
  grid: { x: 0, y: 0, w: 12, h: 8 },
  targets: [],
  options: { categoryField: 'team', valueFields: ['open', 'closed'] },
  overrides: [
    { match: { field: 'open' }, color: 'red' },
    { match: { field: 'closed' }, color: 'blue' },
  ],
});

test.each(['bar', 'bargauge'] as const)(
  'a missing measure leaves every later %s on its own category',
  async (kind) => {
    const target = document.createElement('div');
    const component = mount(Chart, {
      target,
      props: {
        panel: panel(kind),
        data: {
          cols: ['team', 'open', 'closed'],
          rows: [
            [literal('first'), null, literal('10')],
            [literal('second'), literal('4'), null],
            [literal('third'), literal('8'), literal('5')],
            [literal('last'), null, literal('2')],
          ],
        },
      },
    });
    const bars = [...target.querySelectorAll('.bar')].map((bar) => [
      bar.querySelector('span')?.textContent,
      ...[...bar.querySelectorAll('i')].map((i) => [i.style.backgroundColor, i.style.width]),
    ]);
    expect(bars).toEqual([
      ['first', ['blue', '100%']],
      ['second', ['red', '40%']],
      ['third', ['red', '80%'], ['blue', '50%']],
      ['last', ['blue', '20%']],
    ]);
    await unmount(component);
  },
);
