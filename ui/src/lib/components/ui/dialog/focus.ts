const TABBABLE_SELECTOR = [
  'a[href]',
  'button:not([disabled])',
  'input:not([disabled]):not([type="hidden"])',
  'select:not([disabled])',
  'textarea:not([disabled])',
  '[tabindex]:not([tabindex="-1"])',
  '[contenteditable="true"]',
].join(',');

const CLOSE_BUTTON_SELECTOR = '[data-slot="dialog-close"], [data-slot="sheet-close"]';

function hasNegativeTabIndex(el: HTMLElement): boolean {
  const attr = el.getAttribute('tabindex');
  if (attr === null) return false;
  const parsed = Number.parseInt(attr.trim(), 10);
  return Number.isNaN(parsed) || parsed < 0;
}

function isInDisabledFieldset(el: HTMLElement): boolean {
  if (!el.matches('button, input, select, textarea, fieldset')) return false;
  let fieldset = el.closest('fieldset[disabled]');
  while (fieldset) {
    const firstLegend = Array.from(fieldset.children).find((child) => child.tagName === 'LEGEND');
    if (!firstLegend || !firstLegend.contains(el)) {
      return true;
    }
    fieldset = fieldset.parentElement?.closest('fieldset[disabled]') ?? null;
  }
  return false;
}

function isDisabledControl(el: HTMLElement): boolean {
  if (el.hasAttribute('disabled') || el.getAttribute('aria-disabled') === 'true') return true;
  if (el.matches('input[type="hidden"]')) return true;
  try {
    if (el.matches(':disabled')) return true;
  } catch {
    // ignore environments where :disabled is unsupported for some elements
  }
  return isInDisabledFieldset(el);
}

function isElementVisibleAndActive(el: HTMLElement): boolean {
  const view = el.ownerDocument.defaultView;
  let cur: HTMLElement | null = el;
  let isSelf = true;
  while (cur) {
    if (
      cur.hidden ||
      cur.hasAttribute('hidden') ||
      cur.inert ||
      cur.hasAttribute('inert') ||
      cur.getAttribute('aria-hidden') === 'true'
    ) {
      return false;
    }
    if (view) {
      const style = view.getComputedStyle(cur);
      if (style.display === 'none') return false;
      if (isSelf && (style.visibility === 'hidden' || style.visibility === 'collapse')) {
        return false;
      }
      if (!isSelf && style.getPropertyValue('content-visibility') === 'hidden') {
        return false;
      }
    }
    isSelf = false;
    cur = cur.parentElement;
  }
  return true;
}

function isUnselectedTab(el: HTMLElement): boolean {
  return el.getAttribute('role') === 'tab' && el.getAttribute('aria-selected') === 'false';
}

function isRadioInput(el: Element): el is HTMLInputElement {
  return el.tagName === 'INPUT' && (el as HTMLInputElement).type === 'radio';
}

function isUncheckedRadioInCheckedGroup(el: HTMLElement): boolean {
  if (!isRadioInput(el) || el.checked || !el.name) return false;

  const root = el.getRootNode();
  const scope =
    root && 'querySelectorAll' in root
      ? (root as Document | ShadowRoot | Element)
      : el.ownerDocument;
  const form = el.form;

  for (const candidate of scope.querySelectorAll<HTMLInputElement>('input[name]')) {
    if (
      candidate !== el &&
      isRadioInput(candidate) &&
      candidate.checked &&
      candidate.name === el.name &&
      candidate.form === form &&
      !isDisabledControl(candidate) &&
      !hasNegativeTabIndex(candidate) &&
      isElementVisibleAndActive(candidate)
    ) {
      return true;
    }
  }
  return false;
}

function isFocusableCandidate(el: HTMLElement): boolean {
  if (el.matches(CLOSE_BUTTON_SELECTOR)) return false;
  if (hasNegativeTabIndex(el)) return false;
  if (isDisabledControl(el)) return false;
  if (isUnselectedTab(el)) return false;
  if (isUncheckedRadioInCheckedGroup(el)) return false;
  return isElementVisibleAndActive(el);
}

function tryFocus(candidate: HTMLElement): boolean {
  candidate.focus({ preventScroll: true });
  return candidate.ownerDocument.activeElement === candidate;
}

/**
 * Focus the first meaningful control inside a dialog or sheet, never focusing a built-in
 * Close button (`data-slot="dialog-close"` / `data-slot="sheet-close"`), an unselected tab,
 * or an unchecked radio button that has a checked sibling in its group. Falls back to the
 * container itself (`tabindex="-1"`) when no other control accepts focus.
 */
export function focusInitialDialogElement(container: HTMLElement | null): void {
  if (!container) return;

  for (const autofocus of container.querySelectorAll<HTMLElement>('[autofocus]')) {
    if (isFocusableCandidate(autofocus) && tryFocus(autofocus)) {
      return;
    }
  }

  for (const el of container.querySelectorAll<HTMLElement>(TABBABLE_SELECTOR)) {
    if (isFocusableCandidate(el) && tryFocus(el)) {
      return;
    }
  }

  container.focus({ preventScroll: true });
}
