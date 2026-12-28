import { flushSync, mount, tick, unmount, type Component } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/paths', () => ({ resolve: (p: string) => `/ui${p === '/' ? '' : p}` }));
vi.mock('$app/state', () => ({
  page: {
    url: new URL('http://localhost/ui/query?ds=uni'),
  },
}));

import { app } from './app.svelte';
import DisplayMenu from './components/DisplayMenu.svelte';
import KeyboardShortcutsDialog from './components/KeyboardShortcutsDialog.svelte';
import { Kbd } from './components/ui/kbd';
import { iriForm } from './iri-form.svelte';
import { hasOpenModal, KEYMAP_REGISTRY } from './keymap';
import { launcher } from './launcher.svelte';
import ScopedKeymapFixture from './ScopedKeymap.test-fixture.svelte';
import { shortcutsSheet } from './shortcuts.svelte';

const mounted: ReturnType<typeof mount>[] = [];

function mountIntoBody<P extends Record<string, any>>(Comp: Component<P>, props: P) {
  const host = document.createElement('div');
  document.body.appendChild(host);
  const instance = mount(Comp, { target: host, props });
  mounted.push(instance);
  flushSync();
  return host;
}

async function settle() {
  flushSync();
  await tick();
  await new Promise((r) => setTimeout(r, 15));
  flushSync();
  await tick();
}

function pressKey(target: EventTarget, key: string, init: Omit<KeyboardEventInit, 'key'> = {}) {
  target.dispatchEvent(
    new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init }),
  );
  target.dispatchEvent(
    new KeyboardEvent('keyup', { key, bubbles: true, cancelable: true, ...init }),
  );
}

beforeEach(() => {
  app.current = 'uni';
  app.setTheme('system');
  app.setDensity('comfortable');
  iriForm.update('label', []);
  iriForm.setRaw(false);
  launcher.close();
  shortcutsSheet.close();
  shortcutsSheet.pendingChord = null;
});

afterEach(() => {
  while (mounted.length) {
    unmount(mounted.pop()!);
  }
  document.body.innerHTML = '';
  delete document.documentElement.dataset.theme;
  delete document.documentElement.dataset.density;
  vi.useRealTimers();
});

describe('<Kbd> platform formatting', () => {
  it('renders macOS symbols vs Linux/Windows key names and sequence chords', () => {
    const macHost = mountIntoBody(Kbd, { binding: 'query.run', mac: true });
    expect(Array.from(macHost.querySelectorAll('kbd')).map((el) => el.textContent)).toEqual([
      '⌘',
      '↵',
    ]);

    const linuxHost = mountIntoBody(Kbd, { binding: 'query.run', mac: false });
    expect(Array.from(linuxHost.querySelectorAll('kbd')).map((el) => el.textContent)).toEqual([
      'Ctrl',
      'Enter',
    ]);

    const macComplex = mountIntoBody(Kbd, { binding: 'query.format', mac: true });
    expect(Array.from(macComplex.querySelectorAll('kbd')).map((el) => el.textContent)).toEqual([
      '⇧',
      '⌥',
      'F',
    ]);

    const seqHost = mountIntoBody(Kbd, { binding: 'nav.query', mac: false });
    expect(Array.from(seqHost.querySelectorAll('kbd')).map((el) => el.textContent)).toEqual([
      'G',
      'Q',
    ]);
    expect(seqHost.textContent).toContain('then');
  });
});

describe('? Keyboard Shortcuts sheet and G chord navigation', () => {
  it('opens on `?`, renders bindings from keymap.ts, focuses filter (never Close), filters, and restores focus on Escape', async () => {
    const opener = document.createElement('button');
    opener.type = 'button';
    opener.textContent = 'Focus target';
    document.body.appendChild(opener);
    opener.focus();

    mountIntoBody(KeyboardShortcutsDialog, { mac: false, pathname: '/ui/query' });

    pressKey(opener, '?', { shiftKey: true });
    await settle();

    const dialog = document.querySelector<HTMLElement>('[data-testid="shortcuts-dialog"]');
    expect(dialog).toBeTruthy();
    const filter = document.querySelector<HTMLInputElement>('[data-testid="shortcuts-filter"]')!;
    const closeBtn = dialog!.querySelector<HTMLElement>('[data-slot="dialog-close"]');
    expect(document.activeElement).toBe(filter);
    expect(document.activeElement).not.toBe(closeBtn);

    // Every entry in KEYMAP_REGISTRY is dynamically present in the dialog
    const renderedIds = Array.from(dialog!.querySelectorAll<HTMLElement>('[data-shortcut-id]')).map(
      (el) => el.dataset.shortcutId,
    );
    expect(new Set(renderedIds)).toEqual(new Set(KEYMAP_REGISTRY.map((e) => e.id)));

    // Typing filters shortcuts dynamically
    filter.value = 'leiden';
    filter.dispatchEvent(new Event('input', { bubbles: true }));
    await settle();
    const filteredIds = Array.from(dialog!.querySelectorAll<HTMLElement>('[data-shortcut-id]')).map(
      (el) => el.dataset.shortcutId,
    );
    expect(filteredIds).toEqual(['embedding.leiden']);

    // Escape closes the sheet and restores focus to the element active before `?`
    pressKey(filter, 'Escape');
    await settle();
    expect(document.querySelector('[data-testid="shortcuts-dialog"]')).toBeNull();
    expect(document.activeElement).toBe(opener);
  });

  it('does not leak `?` or `G` chords when focus is inside text inputs or editors', async () => {
    const onnavigate = vi.fn();
    mountIntoBody(KeyboardShortcutsDialog, { mac: false, onnavigate });

    const input = document.createElement('input');
    document.body.appendChild(input);
    input.focus();

    pressKey(input, '?', { shiftKey: true });
    pressKey(input, 'g');
    pressKey(input, 'q');
    await settle();

    expect(document.querySelector('[data-testid="shortcuts-dialog"]')).toBeNull();
    expect(document.querySelector('[data-testid="chord-indicator"]')).toBeNull();
    expect(onnavigate).not.toHaveBeenCalled();

    // Also cancels a pending G chord if focus moves into an input before the second key
    const btn = document.createElement('button');
    document.body.appendChild(btn);
    btn.focus();
    pressKey(btn, 'g');
    await settle();
    expect(document.querySelector('[data-testid="chord-indicator"]')).toBeTruthy();

    input.focus();
    pressKey(input, 'q');
    await settle();
    expect(document.querySelector('[data-testid="chord-indicator"]')).toBeNull();
    expect(onnavigate).not.toHaveBeenCalled();
  });

  it('navigates on Linear-style G chords and cancels cleanly on Escape or timeout', async () => {
    const onnavigate = vi.fn();
    mountIntoBody(KeyboardShortcutsDialog, { mac: false, chordTimeoutMs: 60, onnavigate });

    // G then Q -> Query with active dataset
    pressKey(window, 'g');
    await settle();
    expect(document.querySelector('[data-testid="chord-indicator"]')).toBeTruthy();
    pressKey(window, 'q');
    await settle();
    expect(onnavigate).toHaveBeenCalledWith('/ui/query?ds=uni');
    expect(document.querySelector('[data-testid="chord-indicator"]')).toBeNull();

    // G then D -> Datasets (no dataset param)
    pressKey(window, 'g');
    pressKey(window, 'd');
    await settle();
    expect(onnavigate).toHaveBeenCalledWith('/ui/datasets');

    // G then O -> Ontology workbench with active dataset
    pressKey(window, 'g');
    pressKey(window, 'o');
    await settle();
    expect(onnavigate).toHaveBeenCalledWith('/ui/workbench/ontology?ds=uni');

    // G then M -> Memory with active dataset
    pressKey(window, 'g');
    pressKey(window, 'm');
    await settle();
    expect(onnavigate).toHaveBeenCalledWith('/ui/memory?ds=uni');

    // G then Escape -> cancels without navigating
    onnavigate.mockClear();
    pressKey(window, 'g');
    await settle();
    expect(document.querySelector('[data-testid="chord-indicator"]')).toBeTruthy();
    pressKey(window, 'Escape');
    await settle();
    expect(document.querySelector('[data-testid="chord-indicator"]')).toBeNull();
    pressKey(window, 'e');
    await settle();
    expect(onnavigate).not.toHaveBeenCalled();

    // G then wait past timeout -> expires without navigating
    pressKey(window, 'g');
    await settle();
    expect(document.querySelector('[data-testid="chord-indicator"]')).toBeTruthy();
    await new Promise((r) => setTimeout(r, 90));
    await settle();
    expect(document.querySelector('[data-testid="chord-indicator"]')).toBeNull();
    pressKey(window, 'e');
    await settle();
    expect(onnavigate).not.toHaveBeenCalled();
  });

  it('gives pending G chords precedence over real document-level useKeymap handlers and page Escape handlers', async () => {
    const onnavigate = vi.fn();
    const onBox = vi.fn();
    const onLasso = vi.fn();
    const onEdit = vi.fn();
    const onPageEscape = vi.fn();
    const onDocEscape = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onPageEscape();
    };
    document.addEventListener('keydown', onDocEscape);

    try {
      mountIntoBody(KeyboardShortcutsDialog, {
        mac: false,
        pathname: '/ui/similar/map',
        onnavigate,
      });
      mountIntoBody(ScopedKeymapFixture, { onBox, onLasso, onEdit });

      const target = document.createElement('button');
      target.type = 'button';
      target.textContent = 'Canvas focus';
      document.body.appendChild(target);
      target.focus();

      // G then B on the embedding map navigates to Browse instead of toggling Box selection
      pressKey(target, 'g');
      await settle();
      expect(shortcutsSheet.pendingChord).toBe('G');
      pressKey(target, 'b');
      await settle();
      expect(onnavigate).toHaveBeenCalledWith('/ui/browse?ds=uni');
      expect(onBox).not.toHaveBeenCalled();
      expect(shortcutsSheet.pendingChord).toBeNull();

      // G then E navigates to Explore instead of triggering browse.edit
      onnavigate.mockClear();
      pressKey(target, 'g');
      await settle();
      pressKey(target, 'e');
      await settle();
      expect(onnavigate).toHaveBeenCalledWith('/ui/explore?ds=uni');
      expect(onEdit).not.toHaveBeenCalled();

      // Plain B without a pending G chord still triggers embedding.box
      pressKey(target, 'b');
      await settle();
      expect(onBox).toHaveBeenCalledTimes(1);

      // G then Escape cancels the pending chord without letting Escape reach page handlers
      onnavigate.mockClear();
      pressKey(target, 'g');
      await settle();
      expect(shortcutsSheet.pendingChord).toBe('G');
      pressKey(target, 'Escape');
      await settle();
      expect(shortcutsSheet.pendingChord).toBeNull();
      expect(onPageEscape).not.toHaveBeenCalled();
      expect(onnavigate).not.toHaveBeenCalled();

      // Plain Escape reaches page handlers once no chord is pending
      pressKey(target, 'Escape');
      await settle();
      expect(onPageEscape).toHaveBeenCalledTimes(1);

      // G then G cancels cleanly without immediately re-arming a pending chord
      pressKey(target, 'g');
      await settle();
      expect(shortcutsSheet.pendingChord).toBe('G');
      pressKey(target, 'g');
      await settle();
      expect(shortcutsSheet.pendingChord).toBeNull();
    } finally {
      document.removeEventListener('keydown', onDocEscape);
    }
  });

  it('guards visible ARIA role="dialog" and aria-modal="true" containers without data-state', async () => {
    const onnavigate = vi.fn();
    const onBox = vi.fn();
    mountIntoBody(KeyboardShortcutsDialog, { mac: false, onnavigate });
    mountIntoBody(ScopedKeymapFixture, { onBox });

    const trigger = document.createElement('button');
    trigger.type = 'button';
    document.body.appendChild(trigger);
    trigger.focus();

    expect(hasOpenModal()).toBe(false);

    // Closed native dialog, closed bits-ui dialog, hidden dialogs, and non-modal inspector do not block
    const closedNative = document.createElement('dialog');
    closedNative.setAttribute('role', 'dialog');
    const closedBits = document.createElement('div');
    closedBits.setAttribute('role', 'dialog');
    closedBits.setAttribute('data-state', 'closed');
    const hiddenAttr = document.createElement('div');
    hiddenAttr.setAttribute('role', 'dialog');
    hiddenAttr.hidden = true;
    const displayNone = document.createElement('div');
    displayNone.setAttribute('role', 'dialog');
    displayNone.style.display = 'none';
    const visibilityHidden = document.createElement('div');
    visibilityHidden.setAttribute('role', 'dialog');
    visibilityHidden.style.visibility = 'hidden';
    const ariaHidden = document.createElement('div');
    ariaHidden.setAttribute('role', 'dialog');
    ariaHidden.setAttribute('aria-hidden', 'true');
    const nonModal = document.createElement('div');
    nonModal.setAttribute('role', 'dialog');
    nonModal.setAttribute('aria-modal', 'false');
    const displayNoneAncestor = document.createElement('div');
    displayNoneAncestor.style.display = 'none';
    const childInDisplayNone = document.createElement('div');
    childInDisplayNone.setAttribute('role', 'dialog');
    displayNoneAncestor.appendChild(childInDisplayNone);
    const visibilityHiddenAncestor = document.createElement('div');
    visibilityHiddenAncestor.style.visibility = 'hidden';
    const visibilityHiddenMid = document.createElement('div');
    const childInVisibilityHidden = document.createElement('div');
    childInVisibilityHidden.setAttribute('role', 'dialog');
    visibilityHiddenMid.appendChild(childInVisibilityHidden);
    visibilityHiddenAncestor.appendChild(visibilityHiddenMid);
    const hiddenAttrAncestor = document.createElement('div');
    hiddenAttrAncestor.hidden = true;
    const childInHiddenAttr = document.createElement('div');
    childInHiddenAttr.setAttribute('role', 'dialog');
    hiddenAttrAncestor.appendChild(childInHiddenAttr);
    document.body.append(
      closedNative,
      closedBits,
      hiddenAttr,
      displayNone,
      visibilityHidden,
      ariaHidden,
      nonModal,
      displayNoneAncestor,
      visibilityHiddenAncestor,
      hiddenAttrAncestor,
    );
    expect(hasOpenModal()).toBe(false);

    // Visible ARIA role="dialog" without data-state (e.g. LensMenu or PatternPane sheet) blocks shortcuts
    const lensPanel = document.createElement('div');
    lensPanel.setAttribute('role', 'dialog');
    lensPanel.setAttribute('aria-label', 'Lenses');
    document.body.appendChild(lensPanel);
    expect(hasOpenModal()).toBe(true);

    pressKey(trigger, '?', { shiftKey: true });
    pressKey(trigger, 'g');
    pressKey(trigger, 'q');
    pressKey(trigger, 'b');
    await settle();
    expect(document.querySelector('[data-testid="shortcuts-dialog"]')).toBeNull();
    expect(shortcutsSheet.pendingChord).toBeNull();
    expect(onnavigate).not.toHaveBeenCalled();
    expect(onBox).not.toHaveBeenCalled();

    lensPanel.remove();
    expect(hasOpenModal()).toBe(false);

    // Visible aria-modal="true" container without role="dialog" also blocks shortcuts
    const ariaModal = document.createElement('div');
    ariaModal.setAttribute('aria-modal', 'true');
    document.body.appendChild(ariaModal);
    expect(hasOpenModal()).toBe(true);
    ariaModal.remove();
    expect(hasOpenModal()).toBe(false);

    // Once dialogs are closed, shortcuts resume normally
    pressKey(trigger, 'b');
    await settle();
    expect(onBox).toHaveBeenCalledTimes(1);
  });
});

describe('Unified DisplayMenu (P1-12)', () => {
  it('supports keyboard navigation, Escape focus restoration, and updates entity names, theme, and density', async () => {
    mountIntoBody(DisplayMenu, {});

    const trigger = document.querySelector<HTMLButtonElement>(
      '[data-testid="display-menu-trigger"]',
    )!;
    expect(trigger.getAttribute('aria-label')).toBe('Display');

    // Open with keyboard ArrowDown
    trigger.focus();
    pressKey(trigger, 'ArrowDown');
    await settle();

    const menu = document.querySelector<HTMLElement>('[data-testid="display-menu-content"]');
    expect(menu).toBeTruthy();
    expect(menu!.getAttribute('role')).toBe('menu');

    const labelItem = document.querySelector<HTMLElement>('[data-testid="display-names-label"]')!;
    const prefixedItem = document.querySelector<HTMLElement>(
      '[data-testid="display-names-prefixed"]',
    )!;
    expect(labelItem.getAttribute('role')).toBe('menuitemradio');
    expect(labelItem.getAttribute('aria-checked')).toBe('true');

    // ArrowDown navigates to next radio item
    if (document.activeElement !== labelItem) labelItem.focus();
    pressKey(labelItem, 'ArrowDown');
    await settle();
    expect(document.activeElement).toBe(prefixedItem);

    // Escape closes menu and restores focus to Display trigger
    pressKey(prefixedItem, 'Escape');
    await settle();
    expect(document.querySelector('[data-testid="display-menu-content"]')).toBeNull();
    expect(document.activeElement).toBe(trigger);

    // Switch entity names to Prefixed
    trigger.click();
    await settle();
    document.querySelector<HTMLElement>('[data-testid="display-names-prefixed"]')!.click();
    await settle();
    expect(iriForm.mode).toBe('prefixed');

    // Toggle Raw RDF on and off (disables entity name choices while active)
    trigger.click();
    await settle();
    const rawItem = document.querySelector<HTMLElement>('[data-testid="display-raw-rdf"]')!;
    expect(rawItem.getAttribute('role')).toBe('menuitemcheckbox');
    expect(rawItem.getAttribute('aria-checked')).toBe('false');
    rawItem.click();
    await settle();
    expect(iriForm.raw).toBe(true);

    trigger.click();
    await settle();
    expect(
      document
        .querySelector<HTMLElement>('[data-testid="display-names-prefixed"]')!
        .getAttribute('aria-disabled'),
    ).toBe('true');
    const rawItemChecked = document.querySelector<HTMLElement>('[data-testid="display-raw-rdf"]')!;
    expect(rawItemChecked.getAttribute('aria-checked')).toBe('true');
    rawItemChecked.click();
    await settle();
    expect(iriForm.raw).toBe(false);

    // Switch Theme to Dark
    trigger.click();
    await settle();
    document.querySelector<HTMLElement>('[data-testid="display-theme-dark"]')!.click();
    await settle();
    expect(app.theme).toBe('dark');
    expect(document.documentElement.dataset.theme).toBe('dark');

    // Switch Density to Compact
    trigger.click();
    await settle();
    document.querySelector<HTMLElement>('[data-testid="display-density-compact"]')!.click();
    await settle();
    expect(app.density).toBe('compact');
    expect(document.documentElement.dataset.density).toBe('compact');

    // Open Rendering preferences dialog from Display menu and update language order
    trigger.click();
    await settle();
    document.querySelector<HTMLElement>('[data-testid="display-rendering-prefs"]')!.click();
    await settle();

    const prefsDialog = document.querySelector<HTMLElement>(
      '[role="dialog"][aria-label="Rendering preferences"]',
    );
    expect(prefsDialog).toBeTruthy();
    const closeBtn = prefsDialog!.querySelector<HTMLElement>('[data-slot="dialog-close"]');
    expect(document.activeElement).not.toBe(closeBtn);

    const langInput = prefsDialog!.querySelector<HTMLInputElement>(
      'input[aria-label="Language order"]',
    )!;
    langInput.value = 'fr, en';
    langInput.dispatchEvent(new Event('input', { bubbles: true }));
    await settle();
    prefsDialog!.querySelector<HTMLButtonElement>('button[type="submit"]')!.click();
    await settle();
    expect(iriForm.languageText).toBe('fr, en');

    // Open Keyboard shortcuts from Display menu
    trigger.click();
    await settle();
    document.querySelector<HTMLElement>('[data-testid="display-shortcuts"]')!.click();
    await settle();
    expect(shortcutsSheet.open).toBe(true);
  });
});
