import { flushSync, mount, tick, unmount } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { Term } from './api';
import DisplayMenu from './components/DisplayMenu.svelte';
import ResultTable from './components/ResultTable.svelte';
import TermView from './components/TermView.svelte';
import { iriForm, RAW_RDF_KEY } from './iri-form.svelte';
import { WELL_KNOWN } from './rdf';

const XSD = WELL_KNOWN.xsd;
const target = document.body;
const mounted: object[] = [];
const literal = (value: string, type?: string, more = {}): Term => ({
  type: 'literal',
  value,
  datatype: type && XSD + type,
  ...more,
});
function view(term: Term | null, props = {}) {
  target.replaceChildren();
  mounted.push(mount(TermView, { target, props: { term, prefixes: WELL_KNOWN, ...props } }));
  flushSync();
  return target;
}

beforeEach(() => iriForm.update('label', ['en']));
afterEach(async () => {
  iriForm.setRaw(false);
  for (const c of mounted.splice(0)) await unmount(c);
  target.replaceChildren();
});

it('shows a string without quotes and its syntax on hover', () => {
  const el = view(literal('Ada', 'string'));
  expect(el.textContent?.trim()).toBe('Ada');
  expect(el.querySelector('.lit')?.getAttribute('title')).toBe('"Ada"');
});

it('says that a string is empty', () => {
  expect(view(literal('')).querySelector('.blank')?.textContent).toBe('empty text');
});

it.each([
  ['1234567', 'integer', '1,234,567'],
  ['2026-01-02T15:04:00Z', 'dateTime', 'Jan 2, 2026, 15:04 UTC'],
  ['P2D', 'duration', '2 days'],
])('shows %s for reading and its datatype only on hover', (value, type, text) => {
  const el = view(literal(value, type));
  expect(el.textContent?.trim()).toBe(text);
  expect(el.querySelector('.lit')?.getAttribute('title')).toBe(`"${value}"^^<${XSD}${type}>`);
});

it('shows a boolean as a pill', () => {
  expect(view(literal('1', 'boolean')).querySelector('.badge.ok')?.textContent).toBe('true');
  expect(view(literal('false', 'boolean')).querySelector('.badge.ok')).toBeNull();
});

it('marks a malformed value with its datatype', () => {
  const el = view(literal('soon', 'date'));
  expect(el.querySelector('.lit')?.textContent).toBe('soon');
  expect(el.querySelector('.malformed')?.textContent).toBe('xsd:date');
  expect(el.querySelector('.malformed')?.getAttribute('title')).toContain('not a valid xsd:date');
});

it('puts language and direction in a chip and on the text', () => {
  const el = view(literal('Hello', undefined, { 'xml:lang': 'en', 'its:dir': 'ltr' }));
  expect(el.querySelector('.lit')?.textContent).toBe('Hello');
  expect(el.querySelector('.lit')?.getAttribute('lang')).toBe('en');
  expect(el.querySelector('.lit')?.getAttribute('dir')).toBe('ltr');
  expect(el.querySelector('.tag')?.textContent).toBe('en--ltr');
});

it('names an IRI by label, then prefix, then its shortened text', () => {
  const iri = WELL_KNOWN.foaf + 'Person';
  const labels = new Map([[iri, [{ '@value': 'Person label', '@language': 'en' }]]]);
  expect(view({ type: 'uri', value: iri }, { labels }).textContent?.trim()).toBe('Person label');
  expect(view({ type: 'uri', value: iri }).textContent?.trim()).toBe('foaf:Person');
  const long = `http://example.org/${'a/'.repeat(60)}end`;
  const el = view({ type: 'uri', value: long });
  expect(el.textContent?.trim()).toMatch(/^http:\/\/example\.org.*….*end$/);
  expect(el.querySelector('.t-iri')?.getAttribute('title')).toBe(long);
  iriForm.update('iri', ['en']);
  flushSync();
  expect(el.textContent?.trim()).toBe(long);
});

it('switches every kind of term to RDF 1.2 syntax and back, and saves the choice', async () => {
  const triple: Term = {
    type: 'triple',
    value: {
      subject: { type: 'bnode', value: 'b0' },
      predicate: { type: 'uri', value: WELL_KNOWN.foaf + 'age' },
      object: literal('12345', 'integer'),
    },
  };
  const el = view(triple);
  mounted.push(mount(DisplayMenu, { target }));
  flushSync();
  const settle = async () => {
    flushSync();
    await tick();
    await new Promise((r) => setTimeout(r, 15));
    flushSync();
    await tick();
  };
  const openRawToggle = async () => {
    const trigger = document.querySelector<HTMLButtonElement>(
      '[data-testid="display-menu-trigger"]',
    )!;
    trigger.click();
    await settle();
    return document.querySelector<HTMLElement>('[data-testid="display-raw-rdf"]')!;
  };
  const text = () => el.querySelector('.quoted')?.textContent;
  expect(text()).toBe('«_:b0 foaf:age 12,345»');
  let toggle = await openRawToggle();
  expect(toggle.getAttribute('aria-checked')).toBe('false');
  toggle.click();
  await settle();
  expect(text()).toBe(`<<( _:b0 <${WELL_KNOWN.foaf}age> "12345"^^<${XSD}integer> )>>`);
  expect(localStorage.getItem(RAW_RDF_KEY)).toBe('1');
  toggle = await openRawToggle();
  expect(toggle.getAttribute('aria-checked')).toBe('true');
  toggle.click();
  await settle();
  expect(text()).toBe('«_:b0 foaf:age 12,345»');
  expect(localStorage.getItem(RAW_RDF_KEY)).toBeNull();
});

it('lets its caller choose the syntax over the Raw RDF switch', () => {
  const age = literal('12345', 'integer');
  const exact = `"12345"^^<${XSD}integer>`;
  expect(view(age, { raw: true }).textContent?.trim()).toBe(exact);
  iriForm.setRaw(true);
  expect(view(age).textContent?.trim()).toBe(exact);
  expect(view(age, { raw: false }).textContent?.trim()).toBe('12,345');
});

it('restores the saved choice', async () => {
  localStorage.setItem(RAW_RDF_KEY, '1');
  vi.resetModules();
  const fresh = await import('./iri-form.svelte');
  expect(fresh.iriForm.raw).toBe(true);
  localStorage.removeItem(RAW_RDF_KEY);
});

it('keeps the sort, the cursor and dragged widths of a result table', () => {
  const rows = ['10', '9', '20000'].map((v) => [literal(v, 'integer'), literal(`n${v}`)]);
  mounted.push(
    mount(ResultTable, { target, props: { vars: ['n', 's'], rows, prefixes: WELL_KNOWN } }),
  );
  flushSync();
  const first = () =>
    [...target.querySelectorAll('.td:nth-child(2) .val')].map((c) => c.textContent?.trim());
  const width = () => target.querySelector('[role=separator]')?.getAttribute('aria-valuenow');
  expect(target.querySelectorAll('.td.number')).toHaveLength(3);
  expect(target.querySelectorAll('.th.number')).toHaveLength(1);
  target.querySelector<HTMLButtonElement>('.sort')!.click();
  target
    .querySelector('[role=separator]')!
    .dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
  target
    .querySelectorAll('.td')[2]
    .dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));
  flushSync();
  const dragged = width();
  const cursor = target.querySelector('.current')?.id;
  expect(first()).toEqual(['9', '10', '20,000']);
  iriForm.setRaw(true);
  flushSync();
  expect(first()).toEqual(['9', '10', '20000'].map((v) => `"${v}"^^<${XSD}integer>`));
  expect(target.querySelectorAll('.td.number')).toHaveLength(0);
  expect(width()).toBe(dragged);
  expect(target.querySelector('.current')?.id).toBe(cursor);
  iriForm.setRaw(false);
  flushSync();
  expect(first()).toEqual(['9', '10', '20,000']);
  expect(target.querySelector('[aria-sort=ascending]')).not.toBeNull();
});
