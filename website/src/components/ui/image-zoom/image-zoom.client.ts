/** Wraps each content image that would get meaningfully bigger in a button
 *  that opens it in the zoom dialog, and keeps that right as images load,
 *  appear (a tab or disclosure opening) or the viewport changes. */

import { lockScroll, mount, unlockScroll } from "@cloudflare/nimbus-docs/client";

// Below this gain, zooming isn't worth a button (a phone screenshot already
// fills the column).
const MIN_GAIN = 1.2;
const TRIGGER = "[data-nb-zoom-trigger]";
const THEMED = ".sp-themed-shot";

const isDarkMode = () => document.documentElement.getAttribute("data-mode") === "dark";

const activeImageOf = (target: HTMLElement): HTMLImageElement | null => {
  if (target.matches(THEMED)) {
    return (
      target.querySelector<HTMLImageElement>(isDarkMode() ? "img.sp-shot-dark" : "img.sp-shot-light") ??
      target.querySelector<HTMLImageElement>("img")
    );
  }
  return target instanceof HTMLImageElement ? target : target.querySelector<HTMLImageElement>("img");
};

const altOf = (target: HTMLElement): string => {
  const imgs =
    target instanceof HTMLImageElement
      ? [target]
      : [...target.querySelectorAll<HTMLImageElement>("img")];
  for (const img of imgs) {
    const alt = img.alt.trim();
    if (alt) return alt;
  }
  return "";
};

mount("[data-nb-image-zoom]", (root) => {
  const dialog = root as HTMLDialogElement;
  const content = document.querySelector<HTMLElement>("article.docs-content");
  const initial = dialog.querySelector<HTMLElement>(".nb-zoom-img");
  if (!content || !initial) return () => {};
  let media: HTMLElement = initial;
  let opener: HTMLElement | null = null;

  const worthZooming = (target: HTMLElement): boolean => {
    const img = activeImageOf(target);
    if (!img) return false;
    if (img.closest(`a, button:not(${TRIGGER}), [data-nb-zoom="off"]`)) return false;
    // The dialog shows the file at its own size, which can beat the attribute.
    const width = Math.max(Number(img.getAttribute("width")) || 0, img.naturalWidth);
    const height = Math.max(Number(img.getAttribute("height")) || 0, img.naturalHeight);
    if (!width || !height) return false;
    const shown = img.getBoundingClientRect().width;
    if (!shown) return false;
    const fit = Math.min((innerWidth * 0.95) / width, (innerHeight * 0.95) / height, 1);
    return width * fit >= shown * MIN_GAIN;
  };

  const wrap = (target: HTMLElement, display: string) => {
    const alt = altOf(target);
    const button = document.createElement("button");
    button.type = "button";
    button.setAttribute("data-nb-zoom-trigger", "");
    button.setAttribute("aria-haspopup", "dialog");
    button.setAttribute("aria-label", alt ? `Enlarge image: ${alt}` : "Enlarge image");
    button.style.display = display === "inline" ? "inline-block" : "block";
    target.replaceWith(button);
    button.append(target);
  };

  const images = [...content.querySelectorAll<HTMLImageElement>("img")];
  const targets: HTMLElement[] = [];
  const seen = new Set<HTMLElement>();
  for (const img of images) {
    const target =
      img.closest<HTMLElement>(THEMED) ??
      (img.parentElement instanceof HTMLPictureElement ? img.parentElement : img);
    if (!seen.has(target)) {
      seen.add(target);
      targets.push(target);
    }
  }

  // All measuring first, then all DOM changes, so layout runs once.
  const sync = () => {
    const plan = targets.map((target) => {
      const trigger = target.closest<HTMLElement>(TRIGGER);
      const zoom = worthZooming(target);
      return { target, trigger, zoom, display: zoom && !trigger ? getComputedStyle(target).display : "" };
    });
    for (const { target, trigger, zoom, display } of plan) {
      if (zoom && !trigger) wrap(target, display);
      else if (!zoom && trigger) trigger.replaceWith(...trigger.childNodes);
    }
  };

  const open = (trigger: HTMLElement) => {
    const source =
      trigger.querySelector<HTMLElement>(THEMED) ??
      trigger.querySelector<HTMLElement>("picture") ??
      trigger.querySelector<HTMLElement>("img");
    if (!source) return;
    // A clone of the image, <picture>, or paired themed wrapper, sized for the
    // viewport so the browser picks the largest source that fits and CSS swaps
    // light/dark variants automatically if <html data-mode> changes while open.
    const clone = source.cloneNode(true) as HTMLElement;
    const isThemed = clone.matches(THEMED);
    for (const el of [clone, ...clone.querySelectorAll("source, img")]) {
      if (el.hasAttribute("srcset")) el.setAttribute("sizes", "100vw");
    }
    const views =
      clone instanceof HTMLImageElement
        ? [clone]
        : [...clone.querySelectorAll<HTMLImageElement>("img")];
    for (const view of views) {
      for (const name of ["loading", "width", "height", "style"]) view.removeAttribute(name);
      if (isThemed) view.classList.add("nb-zoom-img");
      else view.className = "nb-zoom-img";
    }
    media.replaceWith(clone);
    media = clone;
    opener = trigger;
    dialog.showModal();
    lockScroll();
  };

  const onContentClick = (event: MouseEvent) => {
    const trigger = (event.target as Element).closest<HTMLElement>(TRIGGER);
    if (trigger && content.contains(trigger)) open(trigger);
  };
  // Esc, the close button, or a click anywhere closes it.
  const onDialogClick = () => dialog.close();
  const onClose = () => {
    unlockScroll();
    opener?.focus();
    opener = null;
  };
  // An image's box changes when it loads, when a hidden tab or disclosure
  // shows it, when the theme swaps, and when the viewport does.
  let frame = 0;
  const schedule = () => {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(sync);
  };
  const observer = new ResizeObserver(schedule);
  for (const img of images) observer.observe(img);
  const themeObserver = new MutationObserver(schedule);
  themeObserver.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["data-mode"],
  });

  content.addEventListener("click", onContentClick);
  dialog.addEventListener("click", onDialogClick);
  dialog.addEventListener("close", onClose);
  addEventListener("resize", schedule);

  return () => {
    content.removeEventListener("click", onContentClick);
    dialog.removeEventListener("click", onDialogClick);
    dialog.removeEventListener("close", onClose);
    removeEventListener("resize", schedule);
    observer.disconnect();
    themeObserver.disconnect();
    cancelAnimationFrame(frame);
    // `close` fires later, after the page has gone; release the lock now.
    if (dialog.open) {
      dialog.close();
      unlockScroll();
    }
  };
});
