/**
 * Renders `pre.mermaid` elements, which src/lib/mermaid-fence.ts makes from
 * ```mermaid fences, as SVG diagrams in the site's light or dark palette. From
 * the Nimbus `mermaid` registry feature. The ~2.5 MB Mermaid bundle loads only
 * on pages with a diagram.
 */
let diagrams: HTMLPreElement[] = [];
const captured = new WeakSet<HTMLPreElement>();
const diagramPadding = 8;

// Full-screen expand dialog (lazy — only created when needed)
let dialog: HTMLDialogElement | null = null;

function uniqueMermaidId(): string {
	const random =
		globalThis.crypto?.randomUUID?.() ??
		`${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
	return `mermaid-${random}`;
}

function captureDiagramSource(diagram: HTMLPreElement): void {
	if (captured.has(diagram)) return;
	diagram.setAttribute("data-diagram", diagram.textContent as string);
	captured.add(diagram);
}

function showRenderError(diagram: HTMLPreElement): void {
	captureDiagramSource(diagram);
	diagram.textContent = `Diagram unavailable. Mermaid source follows.\n\n${diagram.dataset.diagram}`;
	diagram.setAttribute("data-error", "true");
	diagram.setAttribute("data-processed", "true");
}

function getDialog(): HTMLDialogElement {
	if (dialog) return dialog;

	dialog = document.createElement("dialog");
	dialog.className = "mermaid-dialog";
	dialog.setAttribute("aria-label", "Expanded diagram");
	dialog.innerHTML = `
		<div class="mermaid-dialog-body"></div>
		<button class="mermaid-dialog-close" aria-label="Close">
			<svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
				<line x1="18" y1="6" x2="6" y2="18"></line>
				<line x1="6" y1="6" x2="18" y2="18"></line>
			</svg>
		</button>
	`;
	document.body.appendChild(dialog);

	function closeWithAnimation() {
		if (!dialog || !dialog.open) return;
		dialog.classList.add("closing");
		dialog.addEventListener(
			"animationend",
			() => {
				dialog!.classList.remove("closing");
				dialog!.close();
				document.documentElement.style.overflow = "";
			},
			{ once: true },
		);
	}

	dialog.addEventListener("click", (e) => {
		if (e.target === dialog) closeWithAnimation();
	});
	dialog
		.querySelector(".mermaid-dialog-close")
		?.addEventListener("click", () => {
			closeWithAnimation();
		});
	// Handle Escape key — native dialog closes immediately,
	// so we intercept cancel to animate first
	dialog.addEventListener("cancel", (e) => {
		e.preventDefault();
		closeWithAnimation();
	});

	return dialog;
}

function openDiagram(container: HTMLElement) {
	const d = getDialog();
	const clone = container.cloneNode(true) as HTMLElement;

	// Remove the expand button from the clone
	clone.querySelector(".mermaid-expand")?.remove();

	// Let the SVG scale freely in the expanded view while preserving its
	// intrinsic viewBox width as a floor for mobile pan/scroll enlargement.
	const svg = clone.querySelector("svg");
	if (svg) {
		const viewBox = svg
			.getAttribute("viewBox")
			?.trim()
			.split(/[\s,]+/)
			.map(Number);
		const intrinsicWidth =
			viewBox?.length === 4 && Number.isFinite(viewBox[2]) && viewBox[2] > 0
				? Math.ceil(viewBox[2])
				: Math.ceil(container.querySelector("svg")?.getBoundingClientRect().width ?? 0);
		svg.removeAttribute("style");
		if (intrinsicWidth > 0) {
			svg.style.setProperty("--mermaid-intrinsic-width", `${intrinsicWidth}px`);
		}
		svg.setAttribute("width", "100%");
		svg.setAttribute("height", "auto");
	}

	const body = d.querySelector(".mermaid-dialog-body");
	if (!body) return;
	body.replaceChildren(clone);

	// Close dialog when clicking Mermaid `click` links inside the expanded view.
	clone.addEventListener("click", (e) => {
		const target = e.target as Element;
		const anchor = target.closest("a");
		const clickable = target.closest(".clickable");
		if (anchor || clickable) {
			// Skip animation for link clicks — navigate immediately
			d.close();
			document.documentElement.style.overflow = "";
		}
	});

	document.documentElement.style.overflow = "hidden";
	d.showModal();
}

// Get computed font family from CSS variable
function getFontFamily(): string {
	const computedStyle = getComputedStyle(document.documentElement);
	const font = computedStyle.getPropertyValue("--nb-font-sans").trim();
	return font || "system-ui, -apple-system, sans-serif";
}

// Mermaid parses only hex, rgb(a) and hsl(a) colors, and this site's tokens
// are oklch() and color-mix() values. Painting the token on a 1x1 canvas and
// reading the pixel back gives its sRGB value in every browser.
let probe: CanvasRenderingContext2D | null | undefined;
function getThemeColor(name: string, fallback: string): string {
	const value = getComputedStyle(document.documentElement)
		.getPropertyValue(name)
		.trim();
	if (!value) return fallback;
	if (probe === undefined) {
		const canvas = document.createElement("canvas");
		canvas.width = 1;
		canvas.height = 1;
		probe = canvas.getContext("2d", { willReadFrequently: true });
	}
	if (!probe) return fallback;
	probe.clearRect(0, 0, 1, 1);
	probe.fillStyle = fallback;
	probe.fillStyle = value;
	probe.fillRect(0, 0, 1, 1);
	const [r, g, b, a] = probe.getImageData(0, 0, 1, 1).data;
	if (a === 0) return fallback;
	return `#${[r, g, b].map((c) => c.toString(16).padStart(2, "0")).join("")}`;
}

// Create wrapper container with expand affordance
function wrapDiagram(diagram: HTMLPreElement) {
	// Skip if already wrapped
	if (diagram.parentElement?.classList.contains("mermaid-container")) {
		return;
	}

	// Create container
	const container = document.createElement("div");
	container.className = "mermaid-container";

	// Wrap the diagram
	diagram.parentNode?.insertBefore(container, diagram);
	container.appendChild(diagram);

	// Add expand button
	const expandBtn = document.createElement("button");
	expandBtn.className = "mermaid-expand";
	expandBtn.setAttribute("aria-label", "Expand diagram");
	expandBtn.setAttribute("title", "Expand diagram");
	expandBtn.innerHTML = `<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
		<polyline points="15 3 21 3 21 9"></polyline>
		<polyline points="9 21 3 21 3 15"></polyline>
		<line x1="21" y1="3" x2="14" y2="10"></line>
		<line x1="3" y1="21" x2="10" y2="14"></line>
	</svg>`;
	expandBtn.addEventListener("click", () => openDiagram(container));
	container.appendChild(expandBtn);
}

// On some browser/OS combinations Mermaid retains the oversized (~2000×2000)
// foreignObject it uses to measure HTML labels, leaving a view box far larger
// than the drawing so the diagram renders tiny. Refit only a view box that is
// disproportionately large versus the actual rendered bounds; leave sane ones
// (including their intentional padding) untouched.
function fitSvgToContents(svg: SVGSVGElement): void {
	let bounds: DOMRect;
	try {
		bounds = svg.getBBox();
	} catch {
		return;
	}

	if (
		![bounds.x, bounds.y, bounds.width, bounds.height].every(Number.isFinite) ||
		bounds.width <= 0 ||
		bounds.height <= 0
	) {
		return;
	}

	const width = bounds.width + diagramPadding * 2;
	const height = bounds.height + diagramPadding * 2;
	const viewBox = svg
		.getAttribute("viewBox")
		?.trim()
		.split(/[\s,]+/)
		.map(Number);
	if (
		viewBox?.length === 4 &&
		viewBox.every(Number.isFinite) &&
		viewBox[2] <= width * 2 &&
		viewBox[3] <= height * 2
	) {
		return;
	}

	svg.setAttribute(
		"viewBox",
		`${bounds.x - diagramPadding} ${bounds.y - diagramPadding} ${width} ${height}`,
	);
	svg.style.maxWidth = `${width}px`;
}

let generation = 0;

async function render() {
	const current = ++generation;
	diagrams.forEach(captureDiagramSource);

	let mermaid: typeof import("mermaid").default;
	try {
		// Dynamically import mermaid — the ~2.5 MB bundle is only fetched
		// on the pages that actually contain diagrams.
		({ default: mermaid } = await import("mermaid"));
	} catch (e) {
		diagrams.forEach(showRenderError);
		console.error("Mermaid load failed:", e);
		return;
	}

	const isLight =
		document.documentElement.getAttribute("data-mode") !== "dark";
	const fontFamily = getFontFamily();
	const pageBg = getThemeColor("--nb-background", isLight ? "#fcfcfc" : "#0a0a0a");
	const card = getThemeColor("--nb-card", isLight ? "#ffffff" : "#0f0f0f");
	const muted = getThemeColor("--nb-accent", isLight ? "#f4f4f4" : "#262626");
	const border = getThemeColor("--nb-border-strong", isLight ? "#d4d4d4" : "#404040");
	const text = getThemeColor("--nb-foreground", isLight ? "#1d1d1d" : "#f2f2f2");
	const accent = getThemeColor("--nb-brand", isLight ? "#a86f1f" : "#f2c35c");

	// One palette from the resolved tokens serves both modes: node fills are
	// the card color, clusters the accent wash, and edges and node borders the
	// brand color, so a theme switch re-renders with the other mode's tokens.
	const themeVariables = {
		fontFamily,
		darkMode: !isLight,
		background: pageBg,
		primaryColor: card,
		primaryBorderColor: accent,
		primaryTextColor: text,
		secondaryColor: muted,
		secondaryBorderColor: border,
		secondaryTextColor: text,
		tertiaryColor: muted,
		tertiaryBorderColor: border,
		tertiaryTextColor: text,
		clusterBkg: muted,
		clusterBorder: border,
		lineColor: accent,
		textColor: text,
		mainBkg: card,
		nodeBorder: accent,
		titleColor: text,
		actorBkg: card,
		actorBorder: accent,
		actorTextColor: text,
		actorLineColor: border,
		signalColor: text,
		signalTextColor: text,
		labelBoxBkgColor: card,
		labelBoxBorderColor: border,
		labelTextColor: text,
		loopTextColor: text,
		noteBkgColor: muted,
		noteBorderColor: border,
		noteTextColor: text,
		activationBkgColor: muted,
		activationBorderColor: border,
		sequenceNumberColor: card,
		errorBkgColor: isLight ? "#fef2f2" : "#3c0501",
		errorTextColor: isLight ? "#7f1d1d" : "#ffefee",
		edgeLabelBackground: pageBg,
		labelBackground: pageBg,
	};

	try {
		// Initialize once before the loop — config is identical for all diagrams
		mermaid.initialize({
			startOnLoad: false,
			suppressErrorRendering: true,
			theme: "base",
			themeVariables,
			flowchart: {
				htmlLabels: true,
				useMaxWidth: true,
				curve: "linear",
			},
		});
	} catch (e) {
		diagrams.forEach(showRenderError);
		console.error("Mermaid initialize failed:", e);
		return;
	}

	for (const diagram of diagrams) {
		try {
			const def = diagram.getAttribute("data-diagram") as string;

			const { svg } = await mermaid.render(uniqueMermaidId(), def);
			// A theme switch or a navigation started a newer render.
			if (current !== generation) return;
			diagram.innerHTML = svg;
			diagram.removeAttribute("data-error");

			wrapDiagram(diagram);
			const svgElement = diagram.querySelector("svg");
			if (svgElement) fitSvgToContents(svgElement);
			diagram.setAttribute("data-processed", "true");
		} catch (e) {
			if (current !== generation) return;
			showRenderError(diagram);
			console.error("Mermaid render failed:", e);
		}
	}

}

const obs = new MutationObserver(() => {
	if (diagrams.length > 0) render();
});

obs.observe(document.documentElement, {
	attributes: true,
	attributeFilter: ["data-mode"],
});

function setup() {
	diagrams = Array.from(
		document.querySelectorAll<HTMLPreElement>("pre.mermaid"),
	);
	// Body was swapped by the router — any previous dialog is gone.
	dialog = null;
	if (diagrams.length > 0) render();
}

// Fires on initial load and after every client-side navigation.
document.addEventListener("astro:page-load", setup);
