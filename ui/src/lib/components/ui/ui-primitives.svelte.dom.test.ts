import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { flushSync, mount, tick, unmount } from 'svelte';
import { compile } from 'tailwindcss';
import { afterEach, describe, expect, it, vi } from 'vitest';
import ResultTable from '../ResultTable.svelte';
import { focusInitialDialogElement } from './dialog/focus';
import Fixture from './ui-primitives.test-fixture.svelte';

const mounted: ReturnType<typeof mount>[] = [];

function renderFixture(onaction = vi.fn()) {
  const host = document.createElement('div');
  document.body.appendChild(host);
  const instance = mount(Fixture, { target: host, props: { onaction } });
  mounted.push(instance);
  flushSync();
  return { host, onaction };
}

async function settle() {
  flushSync();
  await tick();
  await new Promise((r) => setTimeout(r, 15));
  flushSync();
  await tick();
}

function byTestId<T extends HTMLElement = HTMLElement>(id: string): T {
  const el = document.querySelector<T>(`[data-testid="${id}"]`);
  if (!el) throw new Error(`Missing [data-testid="${id}"]`);
  return el;
}

function pressKey(target: EventTarget, key: string) {
  target.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
  target.dispatchEvent(new KeyboardEvent('keyup', { key, bubbles: true, cancelable: true }));
}

afterEach(() => {
  while (mounted.length) {
    unmount(mounted.pop()!);
  }
  document.body.innerHTML = '';
  delete document.documentElement.dataset.theme;
  document.head.querySelectorAll('style[data-test-tokens]').forEach((s) => s.remove());
});

describe('shadcn-svelte UI primitives', () => {
  it('renders Button, Badge, and Separator with Sparkles semantic slots and variants', () => {
    const onaction = vi.fn();
    renderFixture(onaction);

    const primary = byTestId<HTMLButtonElement>('btn-primary');
    expect(primary.dataset.slot).toBe('button');
    expect(primary.type).toBe('button');
    expect(primary.className).toContain('tw:bg-primary');
    expect(primary.className).toContain('tw:text-primary-foreground');
    primary.click();
    expect(onaction).toHaveBeenCalledWith('primary');

    const link = byTestId<HTMLAnchorElement>('btn-link');
    expect(link.tagName).toBe('A');
    expect(link.getAttribute('href')).toBe('/ui/datasets');

    const disabledLink = byTestId<HTMLAnchorElement>('btn-disabled-link');
    expect(disabledLink.getAttribute('href')).toBeNull();
    expect(disabledLink.getAttribute('aria-disabled')).toBe('true');

    const badge = byTestId('badge-spark');
    expect(badge.dataset.slot).toBe('badge');
    expect(badge.className).toContain('tw:bg-spark-soft');
    expect(badge.className).toContain('tw:text-spark-ink');

    const badgeLink = byTestId('badge-link');
    expect(badgeLink.tagName).toBe('A');

    const sepH = byTestId('sep-h');
    const sepV = byTestId('sep-v');
    expect(sepH.dataset.orientation).toBe('horizontal');
    expect(sepV.dataset.orientation).toBe('vertical');
  });

  it('Dialog focuses body controls first (never Close) and restores focus on Escape', async () => {
    renderFixture();

    const trigger = byTestId<HTMLButtonElement>('dialog-trigger');
    trigger.focus();
    trigger.click();
    await settle();

    const content = byTestId('dialog-content');
    const input = byTestId<HTMLInputElement>('dialog-input');
    const closeBtn = content.querySelector<HTMLElement>('[data-slot="dialog-close"]');
    expect(closeBtn).toBeTruthy();
    expect(document.activeElement).toBe(input);
    expect(document.activeElement).not.toBe(closeBtn);

    pressKey(document.activeElement ?? content, 'Escape');
    await settle();

    expect(document.querySelector('[data-testid="dialog-content"]')).toBeNull();
    expect(document.activeElement).toBe(trigger);
  });

  it('Read-only Dialog never focuses its Close button first and restores focus on Escape', async () => {
    renderFixture();

    const trigger = byTestId<HTMLButtonElement>('readonly-dialog-trigger');
    trigger.focus();
    trigger.click();
    await settle();

    const content = byTestId('readonly-dialog-content');
    const closeBtn = content.querySelector<HTMLElement>('[data-slot="dialog-close"]');
    expect(closeBtn).toBeTruthy();
    expect(document.activeElement).toBe(content);
    expect(document.activeElement).not.toBe(closeBtn);

    pressKey(content, 'Escape');
    await settle();

    expect(document.querySelector('[data-testid="readonly-dialog-content"]')).toBeNull();
    expect(document.activeElement).toBe(trigger);
  });

  it('Sheet supports side and mobile bottom drawers, avoids focusing Close first, and restores focus on Escape', async () => {
    renderFixture();

    // Right side sheet with an input
    const rightTrigger = byTestId<HTMLButtonElement>('sheet-trigger');
    rightTrigger.focus();
    rightTrigger.click();
    await settle();

    const rightSheet = byTestId('sheet-content');
    expect(rightSheet.dataset.side).toBe('right');
    expect(document.activeElement).toBe(byTestId('sheet-input'));
    expect(document.activeElement).not.toBe(rightSheet.querySelector('[data-slot="sheet-close"]'));

    pressKey(document.activeElement ?? rightSheet, 'Escape');
    await settle();
    expect(document.querySelector('[data-testid="sheet-content"]')).toBeNull();
    expect(document.activeElement).toBe(rightTrigger);

    // Bottom sheet without inputs focuses container, never Close
    const bottomTrigger = byTestId<HTMLButtonElement>('bottom-sheet-trigger');
    bottomTrigger.focus();
    bottomTrigger.click();
    await settle();

    const bottomSheet = byTestId('bottom-sheet-content');
    expect(bottomSheet.dataset.side).toBe('bottom');
    expect(bottomSheet.className).toContain('tw:bottom-0');
    expect(bottomSheet.className).toContain('tw:rounded-t-lg');
    expect(document.activeElement).toBe(bottomSheet);

    pressKey(bottomSheet, 'Escape');
    await settle();
    expect(document.querySelector('[data-testid="bottom-sheet-content"]')).toBeNull();
    expect(document.activeElement).toBe(bottomTrigger);
  });

  it('DropdownMenu supports Arrow-key navigation, selection, and Escape focus restoration', async () => {
    const onaction = vi.fn();
    renderFixture(onaction);

    const trigger = byTestId<HTMLButtonElement>('menu-trigger');
    trigger.focus();
    pressKey(trigger, 'ArrowDown');
    await settle();

    const menu = byTestId('menu-content');
    expect(menu.getAttribute('role')).toBe('menu');

    const renameItem = byTestId('menu-item-rename');
    const deleteItem = byTestId('menu-item-delete');
    expect(renameItem.getAttribute('role')).toBe('menuitem');
    expect(deleteItem.dataset.variant).toBe('destructive');

    // Navigate with ArrowDown from first item to second item
    if (document.activeElement !== renameItem) renameItem.focus();
    pressKey(renameItem, 'ArrowDown');
    await settle();
    expect(document.activeElement).toBe(deleteItem);

    // Escape closes menu and restores focus to trigger
    pressKey(deleteItem, 'Escape');
    await settle();
    expect(document.querySelector('[data-testid="menu-content"]')).toBeNull();
    expect(document.activeElement).toBe(trigger);

    // Reopen and trigger item action
    trigger.click();
    await settle();
    byTestId('menu-item-rename').click();
    await settle();
    expect(onaction).toHaveBeenCalledWith('rename');
  });

  it('Select opens listbox, updates bound value, and restores focus on Escape', async () => {
    renderFixture();

    const trigger = byTestId<HTMLButtonElement>('select-trigger');
    expect(trigger.textContent?.trim()).toBe('sparql');
    trigger.focus();
    trigger.click();
    await settle();

    const content = byTestId('select-content');
    expect(content).toBeTruthy();
    const graphqlOption = byTestId('select-opt-graphql');
    expect(graphqlOption.getAttribute('role')).toBe('option');

    // Escape closes without changing selection and restores focus
    pressKey(content, 'Escape');
    await settle();
    expect(document.querySelector('[data-testid="select-content"]')).toBeNull();
    expect(trigger.textContent?.trim()).toBe('sparql');
    expect(document.activeElement).toBe(trigger);

    // Reopen and select GraphQL with keyboard ArrowDown + Enter on trigger (aria-activedescendant)
    trigger.click();
    await settle();
    expect(byTestId('select-content')).toBeTruthy();
    pressKey(trigger, 'ArrowDown');
    await settle();
    pressKey(trigger, 'Enter');
    await settle();
    expect(trigger.textContent?.trim()).toBe('graphql');

    // Reopen and select Cypher via pointer interaction
    trigger.click();
    await settle();
    const cypherOption = byTestId('select-opt-cypher');
    cypherOption.dispatchEvent(
      new PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' }),
    );
    cypherOption.dispatchEvent(
      new PointerEvent('pointerup', { bubbles: true, button: 0, pointerType: 'mouse' }),
    );
    await settle();
    expect(trigger.textContent?.trim()).toBe('cypher');
  });

  it('Tabs switches panels with click and ArrowRight/ArrowLeft keyboard navigation', async () => {
    renderFixture();

    const overviewTab = byTestId<HTMLButtonElement>('tab-overview');
    const graphsTab = byTestId<HTMLButtonElement>('tab-graphs');
    const settingsTab = byTestId<HTMLButtonElement>('tab-settings');

    expect(overviewTab.getAttribute('aria-selected')).toBe('true');
    expect(byTestId('panel-overview').hidden).toBe(false);

    overviewTab.focus();
    pressKey(overviewTab, 'ArrowRight');
    await settle();

    expect(document.activeElement).toBe(graphsTab);
    expect(graphsTab.getAttribute('aria-selected')).toBe('true');
    expect(byTestId('panel-graphs').hidden).toBe(false);

    pressKey(graphsTab, 'ArrowRight');
    await settle();
    expect(document.activeElement).toBe(settingsTab);
    expect(settingsTab.getAttribute('aria-selected')).toBe('true');

    pressKey(settingsTab, 'ArrowLeft');
    await settle();
    expect(document.activeElement).toBe(graphsTab);
  });

  it('Command wires aria-controls to CommandPrimitive.Viewport, ranks matching groups, and CommandDialog merges spacing overrides', async () => {
    const onaction = vi.fn();
    renderFixture(onaction);

    const input = byTestId<HTMLInputElement>('inline-command-input');
    const list = byTestId('inline-command-list');
    const viewport = list.querySelector<HTMLElement>('[data-slot="command-viewport"]');
    expect(viewport).toBeTruthy();
    expect(viewport?.id).toBeTruthy();
    expect(input.getAttribute('aria-controls')).toBe(viewport?.id);

    // Filter for "Graph": exact match in Datasets group should outrank partial match in Workspace
    input.value = 'Graph';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await settle();

    expect(byTestId('cmd-explore').hidden).toBe(false);
    expect(byTestId('cmd-graph-exact').hidden).toBe(false);
    const queryItem = document.querySelector<HTMLElement>('[data-testid="cmd-query"]');
    expect(queryItem === null || queryItem.hidden || queryItem.style.display === 'none').toBe(true);

    const orderedGroups = Array.from(
      viewport!.querySelectorAll<HTMLElement>('[data-command-group]'),
    ).map((g) => g.dataset.testid);
    expect(orderedGroups[0]).toBe('cmd-group-datasets');

    byTestId('cmd-explore').click();
    await settle();
    expect(onaction).toHaveBeenCalledWith('cmd-explore');

    // CommandDialog opens, focuses search input, resolves p-0/gap-0 overrides, and restores focus on Escape
    const trigger = byTestId<HTMLButtonElement>('command-dialog-trigger');
    trigger.focus();
    trigger.click();
    await settle();

    const dialogInput = byTestId<HTMLInputElement>('cmd-dialog-input');
    expect(document.activeElement).toBe(dialogInput);
    const dialogContent = dialogInput.closest<HTMLElement>('[data-slot="dialog-content"]');
    expect(dialogContent?.className).toContain('tw:p-0');
    expect(dialogContent?.className).toContain('tw:gap-0');
    expect(dialogContent?.className).not.toContain('tw:p-sp-4');
    expect(dialogContent?.className).not.toContain('tw:gap-sp-3');

    pressKey(dialogInput, 'Escape');
    await settle();
    expect(document.querySelector('[data-testid="cmd-dialog-input"]')).toBeNull();
    expect(document.activeElement).toBe(trigger);
  });

  it('Popover and Tooltip open and close cleanly with Escape focus restoration', async () => {
    renderFixture();

    const popoverTrigger = byTestId<HTMLButtonElement>('popover-trigger');
    popoverTrigger.focus();
    popoverTrigger.click();
    await settle();

    const popoverContent = byTestId('popover-content');
    expect(popoverContent.textContent).toContain('Popover body content');

    pressKey(popoverContent, 'Escape');
    await settle();
    expect(document.querySelector('[data-testid="popover-content"]')).toBeNull();
    expect(document.activeElement).toBe(popoverTrigger);

    // Tooltip renders on trigger focus
    const tooltipTrigger = byTestId<HTMLButtonElement>('tooltip-trigger');
    tooltipTrigger.dispatchEvent(new PointerEvent('pointermove', { bubbles: true }));
    tooltipTrigger.focus();
    await settle();
    expect(document.querySelector('[data-testid="tooltip-content"]')?.textContent).toContain(
      'Keyboard shortcut hint',
    );
  });

  it('Dialog and Sheet triggers and close wrappers default to type="button" while preserving explicit overrides', async () => {
    const onaction = vi.fn();
    renderFixture(onaction);

    const dialogTrigger = byTestId<HTMLButtonElement>('form-dialog-trigger');
    const dialogSubmitTrigger = byTestId<HTMLButtonElement>('form-dialog-submit-trigger');
    const sheetTrigger = byTestId<HTMLButtonElement>('form-sheet-trigger');
    const sheetSubmitTrigger = byTestId<HTMLButtonElement>('form-sheet-submit-trigger');

    expect(dialogTrigger.getAttribute('type')).toBe('button');
    expect(dialogSubmitTrigger.getAttribute('type')).toBe('submit');
    expect(sheetTrigger.getAttribute('type')).toBe('button');
    expect(sheetSubmitTrigger.getAttribute('type')).toBe('submit');

    // Clicking default triggers inside a <form> must open the overlay without submitting the form
    dialogTrigger.click();
    await settle();
    expect(onaction).not.toHaveBeenCalledWith('form-submit');
    const dialogContent = byTestId('form-dialog-content');
    const builtInDialogClose = dialogContent.querySelector<HTMLButtonElement>(
      'button[data-slot="dialog-close"][aria-label]',
    );
    expect(builtInDialogClose?.getAttribute('type')).toBe('button');
    expect(byTestId<HTMLButtonElement>('form-dialog-close').getAttribute('type')).toBe('button');
    expect(byTestId<HTMLButtonElement>('form-dialog-submit-close').getAttribute('type')).toBe(
      'submit',
    );
    byTestId<HTMLButtonElement>('form-dialog-close').click();
    await settle();
    expect(onaction).not.toHaveBeenCalledWith('form-submit');

    sheetTrigger.click();
    await settle();
    expect(onaction).not.toHaveBeenCalledWith('form-submit');
    const sheetContent = byTestId('form-sheet-content');
    const builtInSheetClose = sheetContent.querySelector<HTMLButtonElement>(
      'button[data-slot="sheet-close"][aria-label]',
    );
    expect(builtInSheetClose?.getAttribute('type')).toBe('button');
    expect(byTestId<HTMLButtonElement>('form-sheet-close').getAttribute('type')).toBe('button');
    expect(byTestId<HTMLButtonElement>('form-sheet-submit-close').getAttribute('type')).toBe(
      'submit',
    );
    byTestId<HTMLButtonElement>('form-sheet-close').click();
    await settle();
    expect(onaction).not.toHaveBeenCalledWith('form-submit');
  });

  it('opening a Dialog containing Tabs does not activate an unselected tab', async () => {
    renderFixture();

    const trigger = byTestId<HTMLButtonElement>('tabbed-dialog-trigger');
    trigger.focus();
    trigger.click();
    await settle();

    const firstTab = byTestId<HTMLButtonElement>('dialog-tab-first');
    const secondTab = byTestId<HTMLButtonElement>('dialog-tab-second');
    expect(firstTab.getAttribute('aria-selected')).toBe('false');
    expect(secondTab.getAttribute('aria-selected')).toBe('true');
    expect(document.activeElement).toBe(secondTab);
    expect(byTestId('dialog-panel-second').hidden).toBe(false);
  });

  it('focusInitialDialogElement filters out tabindex="-1", disabled fieldsets, CSS-hidden/inert ancestors, and unfocusable candidates', () => {
    // 1. Respects autofocus and skips close/hidden
    const container = document.createElement('div');
    container.tabIndex = -1;
    container.innerHTML = `
      <button data-slot="dialog-close">Close</button>
      <button hidden>Hidden</button>
      <input type="text" data-testid="first" />
      <input type="text" autofocus data-testid="auto" />
    `;
    document.body.appendChild(container);
    focusInitialDialogElement(container);
    expect(document.activeElement).toBe(container.querySelector('[data-testid="auto"]'));
    container.remove();

    // 2. Skips tabindex="-1", disabled fieldset controls, display:none/visibility:hidden/inert ancestors, and unselected tabs
    const filtered = document.createElement('div');
    filtered.tabIndex = -1;
    filtered.innerHTML = `
      <button tabindex="-1" data-testid="neg-tabindex">Not tabbable</button>
      <a href="/foo" tabindex="-1" data-testid="neg-link">Not tabbable link</a>
      <button role="tab" aria-selected="false" data-testid="unselected-tab">Tab 1</button>
      <fieldset disabled>
        <input type="text" data-testid="in-disabled-fieldset" />
        <button data-testid="btn-in-disabled-fieldset">Disabled by fieldset</button>
      </fieldset>
      <div style="display: none"><button data-testid="css-hidden-child">Hidden</button></div>
      <div style="visibility: hidden"><button data-testid="vis-hidden-child">Vis Hidden</button></div>
      <div inert><button data-testid="inert-child">Inert</button></div>
      <button data-testid="valid-target">Valid</button>
    `;
    document.body.appendChild(filtered);
    focusInitialDialogElement(filtered);
    expect(document.activeElement).toBe(filtered.querySelector('[data-testid="valid-target"]'));
    filtered.remove();

    // 3. Allows a control inside the first <legend> of a disabled <fieldset> per HTML spec
    const legendContainer = document.createElement('div');
    legendContainer.tabIndex = -1;
    legendContainer.innerHTML = `
      <fieldset disabled>
        <legend><input type="checkbox" data-testid="legend-toggle" /></legend>
        <input type="text" data-testid="fieldset-body" />
      </fieldset>
    `;
    document.body.appendChild(legendContainer);
    focusInitialDialogElement(legendContainer);
    expect(document.activeElement).toBe(
      legendContainer.querySelector('[data-testid="legend-toggle"]'),
    );
    legendContainer.remove();

    // 4. Verifies document.activeElement === candidate after .focus() before returning
    const fallbackContainer = document.createElement('div');
    fallbackContainer.tabIndex = -1;
    fallbackContainer.innerHTML = `
      <button data-testid="refuses-focus">Stubborn</button>
      <button data-testid="accepts-focus">Good</button>
    `;
    document.body.appendChild(fallbackContainer);
    const stubborn = fallbackContainer.querySelector<HTMLButtonElement>(
      '[data-testid="refuses-focus"]',
    )!;
    stubborn.focus = () => {
      // Simulate a candidate that refuses focus without throwing
    };
    focusInitialDialogElement(fallbackContainer);
    expect(document.activeElement).toBe(
      fallbackContainer.querySelector('[data-testid="accepts-focus"]'),
    );
    fallbackContainer.remove();
  });

  it('focusInitialDialogElement skips unchecked radios when a checked sibling exists in the same form or root', () => {
    // 1. Checked sibling in the same root (no form) skips earlier unchecked radios
    const rootRadios = document.createElement('div');
    rootRadios.tabIndex = -1;
    rootRadios.innerHTML = `
      <input type="radio" name="format" value="turtle" data-testid="root-radio-1" />
      <input type="radio" name="format" value="jsonld" checked data-testid="root-radio-2" />
      <input type="radio" name="format" value="ntriples" data-testid="root-radio-3" />
    `;
    document.body.appendChild(rootRadios);
    focusInitialDialogElement(rootRadios);
    expect(document.activeElement).toBe(rootRadios.querySelector('[data-testid="root-radio-2"]'));
    rootRadios.remove();

    // 2. Checked sibling in the same <form> skips earlier unchecked radios, while a different <form>
    //    with the same radio name remains an independent radio group
    const formRadios = document.createElement('div');
    formRadios.tabIndex = -1;
    formRadios.innerHTML = `
      <form id="form-a">
        <input type="radio" name="scope" value="a1" data-testid="form-a-1" />
        <input type="radio" name="scope" value="a2" data-testid="form-a-2" />
      </form>
      <form id="form-b">
        <input type="radio" name="scope" value="b1" data-testid="form-b-1" />
        <input type="radio" name="scope" value="b2" checked data-testid="form-b-2" />
      </form>
    `;
    document.body.appendChild(formRadios);
    // form-a has no checked sibling in form-a, so form-a-1 is focused
    focusInitialDialogElement(formRadios);
    expect(document.activeElement).toBe(formRadios.querySelector('[data-testid="form-a-1"]'));
    // Within form-b alone, form-b-1 is skipped in favor of checked form-b-2
    const formB = formRadios.querySelector<HTMLElement>('#form-b')!;
    formB.tabIndex = -1;
    focusInitialDialogElement(formB);
    expect(document.activeElement).toBe(formRadios.querySelector('[data-testid="form-b-2"]'));
    formRadios.remove();

    // 3. Radio outside a <form> is not grouped with a checked radio inside a <form>
    const mixedScope = document.createElement('div');
    mixedScope.tabIndex = -1;
    mixedScope.innerHTML = `
      <input type="radio" name="mode" value="outside" data-testid="outside-radio" />
      <form>
        <input type="radio" name="mode" value="inside" checked data-testid="inside-radio" />
      </form>
    `;
    document.body.appendChild(mixedScope);
    focusInitialDialogElement(mixedScope);
    expect(document.activeElement).toBe(mixedScope.querySelector('[data-testid="outside-radio"]'));
    mixedScope.remove();

    // 4. Unnamed radios are not grouped, so an unchecked unnamed radio remains focusable
    const unnamedRadios = document.createElement('div');
    unnamedRadios.tabIndex = -1;
    unnamedRadios.innerHTML = `
      <input type="radio" value="a" data-testid="unnamed-1" />
      <input type="radio" value="b" checked data-testid="unnamed-2" />
    `;
    document.body.appendChild(unnamedRadios);
    focusInitialDialogElement(unnamedRadios);
    expect(document.activeElement).toBe(unnamedRadios.querySelector('[data-testid="unnamed-1"]'));
    unnamedRadios.remove();

    // 5. Groups whose checked sibling is disabled still allow focusing the first enabled radio
    const edgeRadios = document.createElement('div');
    edgeRadios.tabIndex = -1;
    edgeRadios.innerHTML = `
      <input type="radio" name="tier" value="pro" data-testid="enabled-unchecked" />
      <input type="radio" name="tier" value="free" checked disabled data-testid="disabled-checked" />
    `;
    document.body.appendChild(edgeRadios);
    focusInitialDialogElement(edgeRadios);
    expect(document.activeElement).toBe(
      edgeRadios.querySelector('[data-testid="enabled-unchecked"]'),
    );
    edgeRadios.remove();
  });

  it('restores visible keyboard focus indicators on Tabs.Content and Command.Input', async () => {
    renderFixture();

    const tabPanel = byTestId('panel-overview');
    const cmdInput = byTestId('inline-command-input');
    for (const [name, el] of [
      ['Tabs.Content', tabPanel],
      ['Command.Input', cmdInput],
    ] as const) {
      expect(el.className, `${name} must not suppress outline via tw:outline-none`).not.toContain(
        'tw:outline-none',
      );
      expect(el.className, `${name} must set solid focus-visible outline`).toContain(
        'tw:focus-visible:outline-solid',
      );
      expect(el.className, `${name} must set 2px focus-visible outline`).toContain(
        'tw:focus-visible:outline-2',
      );
      expect(el.className, `${name} must set ring focus-visible outline color`).toContain(
        'tw:focus-visible:outline-ring',
      );
    }

    // Compile the actual focus classes with Tailwind v4 and verify outline-style is solid, not none
    const appCss = readFileSync(resolve(import.meta.dirname, '../../../app.css'), 'utf8');
    const compiler = await compile(appCss, {
      base: resolve(import.meta.dirname, '../../..'),
      loadStylesheet: async (id, base) => {
        const p = resolve(import.meta.dirname, '../../../../node_modules', id);
        return { path: p, base, content: readFileSync(p, 'utf8') };
      },
    });
    const generated = compiler.build([
      ...tabPanel.className.split(/\s+/),
      ...cmdInput.className.split(/\s+/),
    ]);
    expect(generated).toContain('--tw-outline-style: solid;');
    expect(generated).toContain('outline-style: solid;');
    expect(generated).not.toContain('--tw-outline-style: none;');
  });

  it('prevents Tailwind utilities from colliding with legacy ResultTable .grid container', async () => {
    const appCss = readFileSync(resolve(import.meta.dirname, '../../../app.css'), 'utf8');
    const compiler = await compile(appCss, {
      base: resolve(import.meta.dirname, '../../..'),
      loadStylesheet: async (id, base) => {
        const p = resolve(import.meta.dirname, '../../../../node_modules', id);
        return { path: p, base, content: readFileSync(p, 'utf8') };
      },
    });
    const generated = compiler.build(['grid', 'tw:grid', 'table', 'tw:table', 'flex', 'tw:flex']);
    expect(generated).toContain('.tw\\:grid');
    expect(generated).not.toMatch(/(?:^|[}\s])\.grid\s*\{/);

    const style = document.createElement('style');
    style.dataset.testTokens = 'true';
    style.textContent = generated;
    document.head.appendChild(style);

    const host = document.createElement('div');
    host.style.height = '320px';
    document.body.appendChild(host);
    const instance = mount(ResultTable, {
      target: host,
      props: {
        vars: ['s', 'label'],
        rows: [
          [
            { type: 'uri', value: 'http://example.org/a' },
            { type: 'literal', value: 'Alpha' },
          ],
          [
            { type: 'uri', value: 'http://example.org/b' },
            { type: 'literal', value: 'Beta' },
          ],
        ],
        prefixes: {},
      },
    });
    mounted.push(instance);
    flushSync();

    const gridEl = host.querySelector<HTMLElement>('[role="grid"]');
    expect(gridEl).toBeTruthy();
    expect(gridEl?.classList.contains('grid')).toBe(true);
    expect(getComputedStyle(gridEl!).display).toBe('block');
    expect(host.querySelectorAll('[role="gridcell"]').length).toBeGreaterThanOrEqual(4);
  });

  it('switches Sparkles light and dark CSS custom properties without Preflight regressions', () => {
    const appCss = readFileSync(resolve(import.meta.dirname, '../../../app.css'), 'utf8');

    // Ensure Tailwind v4 is loaded with prefix(tw) and without global Preflight resets
    expect(appCss).toContain("@import 'tailwindcss/theme.css' layer(theme) prefix(tw);");
    expect(appCss).toContain("@import 'tailwindcss/utilities.css' layer(utilities) prefix(tw)");
    expect(appCss).not.toContain('tailwindcss/preflight.css');
    expect(appCss).toContain('@theme inline');
    expect(appCss).toContain('--color-background: var(--bg);');
    expect(appCss).toContain('--color-surface: var(--surface);');
    expect(appCss).toContain('--color-foreground: var(--text);');
    expect(appCss).toContain('--color-primary: var(--spark);');
    expect(appCss).toContain('--color-border: var(--border);');

    // Inject the light and explicit dark :root rules into the DOM and verify computed tokens
    const lightBlock = appCss.match(/:root \{[^}]+\}/)?.[0];
    const darkBlock = appCss.match(/:root\[data-theme='dark'\] \{[^}]+\}/)?.[0];
    expect(lightBlock).toBeTruthy();
    expect(darkBlock).toBeTruthy();

    const style = document.createElement('style');
    style.dataset.testTokens = 'true';
    style.textContent = `${lightBlock}\n${darkBlock}`;
    document.head.appendChild(style);

    const readTokens = () => {
      const cs = getComputedStyle(document.documentElement);
      return {
        bg: cs.getPropertyValue('--bg').trim(),
        surface: cs.getPropertyValue('--surface').trim(),
        text: cs.getPropertyValue('--text').trim(),
        border: cs.getPropertyValue('--border').trim(),
        spark: cs.getPropertyValue('--spark').trim(),
      };
    };

    document.documentElement.dataset.theme = 'light';
    const light = readTokens();
    expect(light).toEqual({
      bg: '#f3f4f7',
      surface: '#ffffff',
      text: '#1a1f2b',
      border: '#dcdfe6',
      spark: '#e5a117',
    });

    document.documentElement.dataset.theme = 'dark';
    const dark = readTokens();
    expect(dark).toEqual({
      bg: '#14171e',
      surface: '#1a1e27',
      text: '#e3e6ed',
      border: '#2c3240',
      spark: '#f2b233',
    });
  });
});
