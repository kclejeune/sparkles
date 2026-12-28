/** Wraps each content image that would get meaningfully bigger in a button
 *  that opens it in the zoom dialog, and keeps that right as images load,
 *  appear (a tab or disclosure opening) or the viewport changes. */

import { lockScroll, mount, unlockScroll } from "@cloudflare/nimbus-docs/client";
import {
  THEMED_SHOT_SELECTOR,
  activeThemedImage,
  themedImageAlt,
} from "../../../lib/themed-shot-client";
import {
  computeSvgZoomDimensions,
  isSvgSource,
  shouldZoomImage,
} from "../../../lib/image-zoom";

const TRIGGER = "[data-nb-zoom-trigger]";

mount("[data-nb-image-zoom]", (root) => {
  const dialog = root as HTMLDialogElement;
  const content = document.querySelector<HTMLElement>("article.docs-content");
  const initial = dialog.querySelector<HTMLElement>(".nb-zoom-img");
  if (!content || !initial) return () => {};
  let media: HTMLElement = initial;
  let opener: HTMLElement | null = null;

  const imageDimensions = (img: HTMLImageElement, isSvg: boolean) => {
    const rect = img.getBoundingClientRect();
    let width = Math.max(Number(img.getAttribute("width")) || 0, img.naturalWidth);
    let height = Math.max(Number(img.getAttribute("height")) || 0, img.naturalHeight);
    if (isSvg && (!width || !height)) {
      width = rect.width;
      height = rect.height;
    }
    return { width, height, shown: rect.width };
  };

  const worthZooming = (target: HTMLElement): boolean => {
    const img = activeThemedImage(target);
    if (!img) return false;
    if (img.closest(`a, button:not(${TRIGGER}), [data-nb-zoom="off"]`)) return false;
    const isSvg = isSvgSource(img.currentSrc || img.getAttribute("src"));
    const { width, height, shown } = imageDimensions(img, isSvg);
    return shouldZoomImage({
      isSvg,
      intrinsicWidth: width,
      intrinsicHeight: height,
      renderedWidth: shown,
      viewportWidth: innerWidth,
      viewportHeight: innerHeight,
    });
  };

  const wrap = (target: HTMLElement, display: string) => {
    const alt = themedImageAlt(target);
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
      img.closest<HTMLElement>(THEMED_SHOT_SELECTOR) ??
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
      trigger.querySelector<HTMLElement>(THEMED_SHOT_SELECTOR) ??
      trigger.querySelector<HTMLElement>("picture") ??
      trigger.querySelector<HTMLElement>("img");
    if (!source) return;
    // A clone of the image, <picture>, or paired themed wrapper, sized for the
    // viewport so the browser picks the largest source that fits and CSS swaps
    // light/dark variants automatically if <html data-mode> changes while open.
    const clone = source.cloneNode(true) as HTMLElement;
    const isThemed = clone.matches(THEMED_SHOT_SELECTOR);
    for (const el of [clone, ...clone.querySelectorAll("source, img")]) {
      if (el.hasAttribute("srcset")) el.setAttribute("sizes", "100vw");
    }
    const sourceImg = activeThemedImage(source);
    const isSvg = Boolean(sourceImg && isSvgSource(sourceImg.currentSrc || sourceImg.getAttribute("src")));
    const svgSizing =
      isSvg && sourceImg
        ? (() => {
            const { width, height, shown } = imageDimensions(sourceImg, true);
            return computeSvgZoomDimensions({
              intrinsicWidth: width,
              intrinsicHeight: height,
              renderedWidth: shown,
              viewportWidth: innerWidth,
              viewportHeight: innerHeight,
            });
          })()
        : null;
    const views =
      clone instanceof HTMLImageElement
        ? [clone]
        : [...clone.querySelectorAll<HTMLImageElement>("img")];
    for (const view of views) {
      for (const name of ["loading", "width", "height", "style"]) view.removeAttribute(name);
      if (isThemed) {
        view.classList.add("nb-zoom-img");
        if (isSvg) view.classList.add("nb-zoom-svg");
      } else {
        view.className = isSvg ? "nb-zoom-img nb-zoom-svg" : "nb-zoom-img";
      }
      if (isSvg && svgSizing) {
        view.style.setProperty("--nb-zoom-ratio", String(svgSizing.aspectRatio));
        view.style.setProperty("--nb-zoom-min-width", `${svgSizing.minWidth}px`);
      }
    }
    if (isSvg) dialog.setAttribute("data-nb-zoom-svg", "");
    else dialog.removeAttribute("data-nb-zoom-svg");
    media.replaceWith(clone);
    media = clone;
    opener = trigger;
    dialog.showModal();
    dialog.scrollTop = 0;
    dialog.scrollLeft = 0;
    lockScroll();
  };

  const onContentClick = (event: MouseEvent) => {
    const trigger = (event.target as Element).closest<HTMLElement>(TRIGGER);
    if (trigger && content.contains(trigger)) open(trigger);
  };
  // Esc, the close button, or a click anywhere inside the viewport (not on a
  // scrollbar track) closes it.
  const onDialogClick = (event: MouseEvent) => {
    if (event.target === dialog) {
      const rect = dialog.getBoundingClientRect();
      const onScrollbar =
        event.clientX < rect.left + dialog.clientLeft ||
        event.clientX >= rect.left + dialog.clientLeft + dialog.clientWidth ||
        event.clientY < rect.top + dialog.clientTop ||
        event.clientY >= rect.top + dialog.clientTop + dialog.clientHeight;
      if (onScrollbar) return;
    }
    dialog.close();
  };
  const onClose = () => {
    dialog.removeAttribute("data-nb-zoom-svg");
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
