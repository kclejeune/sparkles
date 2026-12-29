import { observeElements } from './observe-elements';
// Every tab strip is one row that scrolls sideways inside itself (ROADMAP item
// 633). This watches the document for strips: each gets `data-more-start` and
// `data-more-end` while tabs are off screen on that side, which app.css draws as a fade,
// and keeps its selected tab scrolled into view.

/** The strips: the `.tabs` class, and the underline variant of the Tabs component. */
const STRIP = '.tabs, [data-slot="tabs-list"][data-variant="underline"]';
const SEEN = new WeakSet<Element>();

function edges(el: HTMLElement) {
  const start = el.scrollLeft > 1;
  const end = el.scrollLeft + el.clientWidth < el.scrollWidth - 1;
  el.toggleAttribute('data-more-start', start);
  el.toggleAttribute('data-more-end', end);
}

function reveal(el: HTMLElement) {
  const sel = el.querySelector<HTMLElement>('[aria-selected="true"], [aria-current="page"]');
  if (!sel || el.scrollWidth <= el.clientWidth) return;
  const a = sel.offsetLeft - el.offsetLeft;
  const b = a + sel.offsetWidth;
  if (a < el.scrollLeft) el.scrollLeft = a - 16;
  else if (b > el.scrollLeft + el.clientWidth) el.scrollLeft = b - el.clientWidth + 16;
}

function attach(el: HTMLElement, resize: ResizeObserver, sel: MutationObserver) {
  if (SEEN.has(el)) return;
  SEEN.add(el);
  el.addEventListener('scroll', () => edges(el), { passive: true });
  resize.observe(el);
  sel.observe(el, {
    subtree: true,
    // a tab that appears later can push the selected one off screen
    childList: true,
    attributes: true,
    attributeFilter: ['aria-selected', 'aria-current'],
  });
  reveal(el);
  edges(el);
}

/** WAI-ARIA horizontal tablist keyboard navigation: Left/Right wrap, Home/End jump. */
export function tabListKeyMove(count: number, current: number, key: string): number | null {
  if (count <= 0) return null;
  const idx = Math.min(Math.max(current, 0), count - 1);
  switch (key) {
    case 'ArrowRight':
      return (idx + 1) % count;
    case 'ArrowLeft':
      return (idx - 1 + count) % count;
    case 'Home':
      return 0;
    case 'End':
      return count - 1;
    default:
      return null;
  }
}

/** Watch `root` for tab strips; returns the function that stops. */
export function watchTabStrips(root: HTMLElement = document.body): () => void {
  const resize = new ResizeObserver((es) => {
    for (const e of es) {
      reveal(e.target as HTMLElement);
      edges(e.target as HTMLElement);
    }
  });
  const sel = new MutationObserver((ms) => {
    for (const m of ms) {
      const strip = (m.target as HTMLElement).closest<HTMLElement>(STRIP);
      if (strip) (reveal(strip), edges(strip));
    }
  });
  const stop = observeElements(root, STRIP, (el) => attach(el, resize, sel));
  // Let components with their own navigation handle the event first.
  function move(event: KeyboardEvent) {
    if (event.defaultPrevented || event.metaKey || event.altKey || event.ctrlKey) return;
    const tab = event.target;
    if (!(tab instanceof HTMLElement) || !tab.matches('[role="tab"]')) return;
    const list = tab.closest('[role="tablist"]');
    if (!list) return;
    const tabs = [
      ...list.querySelectorAll<HTMLElement>(
        '[role="tab"]:not(:disabled):not([aria-disabled="true"])',
      ),
    ].filter((t) => t.closest('[role="tablist"]') === list && t.getClientRects().length);
    const index = tabListKeyMove(tabs.length, tabs.indexOf(tab), event.key);
    if (index == null) return;
    event.preventDefault();
    tabs[index].focus();
    tabs[index].click();
  }
  root.addEventListener('keydown', move);
  return () => {
    root.removeEventListener('keydown', move);
    stop();
    sel.disconnect();
    resize.disconnect();
  };
}
