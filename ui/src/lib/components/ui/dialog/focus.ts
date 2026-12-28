const TABBABLE_SELECTOR = [
  'a[href]',
  'button:not([disabled])',
  'input:not([disabled]):not([type="hidden"])',
  'select:not([disabled])',
  'textarea:not([disabled])',
  '[tabindex]:not([tabindex="-1"])',
  '[contenteditable="true"]',
].join(',');

function isElementVisible(el: HTMLElement): boolean {
  if (el.hidden || el.closest('[hidden], [inert], [aria-hidden="true"]')) return false;
  const view = el.ownerDocument.defaultView;
  if (!view) return true;
  const style = view.getComputedStyle(el);
  return style.display !== 'none' && style.visibility !== 'hidden';
}

/**
 * Focus the first meaningful control inside a dialog or sheet, never focusing a built-in
 * Close button (`data-slot="dialog-close"` / `data-slot="sheet-close"`) first.
 * Falls back to the container itself (`tabindex="-1"`) when no other control is focusable.
 */
export function focusInitialDialogElement(container: HTMLElement | null): void {
  if (!container) return;

  const autofocus = container.querySelector<HTMLElement>(
    '[autofocus]:not([disabled]):not([data-slot="dialog-close"]):not([data-slot="sheet-close"])',
  );
  if (autofocus && isElementVisible(autofocus)) {
    autofocus.focus({ preventScroll: true });
    return;
  }

  for (const el of container.querySelectorAll<HTMLElement>(TABBABLE_SELECTOR)) {
    if (el.matches('[data-slot="dialog-close"], [data-slot="sheet-close"]')) continue;
    if (isElementVisible(el)) {
      el.focus({ preventScroll: true });
      return;
    }
  }

  container.focus({ preventScroll: true });
}
