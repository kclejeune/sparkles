/**
 * Shared DOM helpers for paired `.sp-themed-shot` wrappers, `<picture>`
 * elements, and standalone `<img>` elements across UiGallery, ImageZoom, and
 * the landing page showcase.
 */
export const THEMED_SHOT_SELECTOR = ".sp-themed-shot";

export interface ThemedElementLike {
  readonly tagName: string;
  readonly alt?: string;
  matches(selector: string): boolean;
  getAttribute(name: string): string | null;
  querySelector<T = ThemedElementLike>(selector: string): T | null;
  querySelectorAll<T = ThemedElementLike>(selector: string): Iterable<T>;
}

export function isDarkMode(
  root: Pick<Element, "getAttribute"> = document.documentElement,
): boolean {
  return root.getAttribute("data-mode") === "dark";
}

export function activeThemedImage<T = HTMLImageElement>(
  root: ThemedElementLike,
  dark: boolean = isDarkMode(),
): T | null {
  if (root.tagName.toUpperCase() === "IMG") return root as unknown as T;
  return (
    root.querySelector<T>(dark ? "img.sp-shot-dark" : "img.sp-shot-light") ??
    root.querySelector<T>("img")
  );
}

export function themedImageAlt(root: ThemedElementLike): string {
  if (root.tagName.toUpperCase() === "IMG") {
    return (root.alt ?? root.getAttribute("alt") ?? "").trim();
  }
  const themed = root.matches(THEMED_SHOT_SELECTOR)
    ? root
    : root.querySelector<ThemedElementLike>(THEMED_SHOT_SELECTOR);
  const label = themed?.getAttribute("aria-label")?.trim();
  if (label) return label;
  for (const img of root.querySelectorAll<ThemedElementLike>("img")) {
    const alt = (img.alt ?? img.getAttribute("alt") ?? "").trim();
    if (alt) return alt;
  }
  return "";
}
