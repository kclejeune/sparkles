import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { flushSync, mount, tick, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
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
    expect(primary.className).toContain('bg-primary');
    expect(primary.className).toContain('text-primary-foreground');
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
    expect(badge.className).toContain('bg-spark-soft');
    expect(badge.className).toContain('text-spark-ink');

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
    expect(bottomSheet.className).toContain('bottom-0');
    expect(bottomSheet.className).toContain('rounded-t-lg');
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

  it('Command filters items and CommandDialog focuses its input and restores focus on Escape', async () => {
    const onaction = vi.fn();
    renderFixture(onaction);

    const input = byTestId<HTMLInputElement>('inline-command-input');
    input.value = 'Graph';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    await settle();

    expect(byTestId('cmd-explore').hidden).toBe(false);
    const queryItem = document.querySelector<HTMLElement>('[data-testid="cmd-query"]');
    expect(queryItem === null || queryItem.hidden || queryItem.style.display === 'none').toBe(true);

    byTestId('cmd-explore').click();
    await settle();
    expect(onaction).toHaveBeenCalledWith('cmd-explore');

    // CommandDialog opens, focuses search input, and restores focus to trigger on Escape
    const trigger = byTestId<HTMLButtonElement>('command-dialog-trigger');
    trigger.focus();
    trigger.click();
    await settle();

    const dialogInput = byTestId<HTMLInputElement>('cmd-dialog-input');
    expect(document.activeElement).toBe(dialogInput);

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

  it('focusInitialDialogElement respects autofocus and skips hidden or close elements', () => {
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
  });

  it('switches Sparkles light and dark CSS custom properties without Preflight regressions', () => {
    const appCss = readFileSync(resolve(import.meta.dirname, '../../../app.css'), 'utf8');

    // Ensure Tailwind v4 is loaded without global Preflight resets that break native <dialog>/lists
    expect(appCss).toContain("@import 'tailwindcss/theme.css' layer(theme);");
    expect(appCss).toContain("@import 'tailwindcss/utilities.css' layer(utilities)");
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
