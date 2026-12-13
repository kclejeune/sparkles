/** Discover existing elements once. Later mutations only visit inserted subtrees. */
export function observeElements<T extends HTMLElement>(
  root: HTMLElement,
  selector: string,
  visit: (el: T) => void,
) {
  const scan = (node: Element) => {
    if (node.matches(selector)) visit(node as T);
    if (node.firstElementChild) node.querySelectorAll<T>(selector).forEach(visit);
  };
  const observer = new MutationObserver((records) => {
    for (const record of records) {
      for (const node of record.addedNodes)
        if (node instanceof Element && node.isConnected) scan(node);
    }
  });
  observer.observe(root, { childList: true, subtree: true });
  scan(root);
  return () => observer.disconnect();
}
