import type { Extension } from '@codemirror/state';
import { EditorView } from '@codemirror/view';

// Browsers match :focus-visible on an editable element however it was focused, so the
// ring needs its own record of whether the last input was a key or a pointer. The capture
// phase sees events that a page or dialog handler stops.
let lastInputWasKey = false;
if (typeof window !== 'undefined') {
  window.addEventListener('keydown', () => (lastInputWasKey = true), true);
  window.addEventListener('pointerdown', () => (lastInputWasKey = false), true);
}

// The attribute is present while the editor is the page's active element, and its value
// says whether the keyboard put the focus there. CodeMirror rewrites the editor's class
// list, but leaves attributes that it did not set alone.
const KEYBOARD_FOCUS = 'data-keyboard-focus';
const trackKeyboardFocus = EditorView.domEventObservers({
  focus(_, view) {
    // the attribute is still there when the window, not the editor, regains the focus
    if (!view.dom.hasAttribute(KEYBOARD_FOCUS))
      view.dom.setAttribute(KEYBOARD_FOCUS, String(lastInputWasKey));
  },
  blur(_, view) {
    if (view.root.activeElement !== view.contentDOM) view.dom.removeAttribute(KEYBOARD_FOCUS);
  },
  pointerdown(_, view) {
    if (view.dom.hasAttribute(KEYBOARD_FOCUS)) view.dom.setAttribute(KEYBOARD_FOCUS, 'false');
  },
});

// A single theme reads the live CSS palette for every editor. A pointer focus shows only
// the caret and any active line. A keyboard focus also shows a ring, inside the editor so
// its container's overflow cannot clip it. The gutters and the scroller would paint over
// the editor's own outline, so an overlay draws the ring above them (z-index 200) and
// below CodeMirror's panels (300) and tooltips (500).
const theme = EditorView.theme({
  '&': {
    fontSize: 'var(--fs-sm)',
    backgroundColor: 'var(--surface)',
    color: 'var(--text)',
  },
  '&.cm-focused': { outline: 'none' },
  [`&.cm-focused[${KEYBOARD_FOCUS}="true"]::after`]: {
    content: '""',
    position: 'absolute',
    inset: '0',
    zIndex: '201',
    outline: '2px solid var(--focus-ring)',
    outlineOffset: '-2px',
    borderRadius: 'inherit',
    pointerEvents: 'none',
  },
  '.cm-scroller': { fontFamily: 'var(--font-mono)', lineHeight: '1.5' },
  '.cm-content': { caretColor: 'var(--focus-ring)', padding: 'var(--sp-1-5) 0' },
  '.cm-cursor': { borderLeftColor: 'var(--focus-ring)', borderLeftWidth: '2px' },
  '.cm-gutters': {
    backgroundColor: 'var(--surface)',
    color: 'var(--text-3)',
    border: 'none',
  },
  '.cm-activeLineGutter': { backgroundColor: 'transparent', color: 'var(--text)' },
  '.cm-activeLine': { backgroundColor: 'var(--hover)' },
  '.cm-selectionBackground, &.cm-focused .cm-selectionBackground, ::selection': {
    backgroundColor: 'var(--selection) !important',
  },
  '.cm-matchingBracket': {
    backgroundColor: 'var(--spark-soft)',
    outline: '1px solid var(--spark-ink)',
  },
  '.cm-selectionMatch': { backgroundColor: 'color-mix(in srgb, var(--iri) 12%, transparent)' },
  '.cm-error-line': {
    backgroundColor: 'var(--danger-soft)',
    boxShadow: 'inset 3px 0 0 var(--danger)',
  },
  '.cm-error-mark': {
    textDecoration: 'underline wavy var(--danger)',
    textUnderlineOffset: '3px',
  },
  '.cm-placeholder': { color: 'var(--text-3)' },
  '.cm-tooltip': {
    backgroundColor: 'var(--surface)',
    color: 'var(--text)',
    border: '1px solid var(--border)',
    borderRadius: 'var(--r)',
    boxShadow: 'var(--shadow-pop)',
    overflow: 'hidden',
  },
  '.cm-tooltip-autocomplete > ul': {
    fontFamily: 'var(--font-mono)',
    fontSize: 'var(--fs-sm)',
    maxHeight: '260px',
  },
  '.cm-tooltip-autocomplete > ul > li': {
    padding: 'var(--sp-half) var(--sp-2) !important',
    minHeight: 'var(--target-size)',
    lineHeight: '1.6',
  },
  '.cm-tooltip-autocomplete > ul > li[aria-selected]': {
    backgroundColor: 'color-mix(in srgb, var(--iri) 18%, transparent)',
    color: 'var(--text)',
  },
  '.cm-completionDetail': {
    color: 'var(--text-3)',
    fontStyle: 'normal',
    marginLeft: 'var(--sp-3)',
    fontSize: 'var(--fs-xs)',
  },
  '.cm-completionIcon': { opacity: '0.55', width: '1em' },
  '.cm-panels': {
    backgroundColor: 'var(--surface-2)',
    color: 'var(--text)',
    borderColor: 'var(--border)',
  },
  '.cm-panel input, .cm-panel button': { fontFamily: 'var(--font-ui)' },
  '.cm-textfield, .cm-button': {
    backgroundImage: 'none',
    backgroundColor: 'var(--surface)',
    border: '1px solid var(--control-edge)',
    borderRadius: 'var(--r-sm)',
    color: 'var(--text)',
    minHeight: 'var(--target-size)',
  },
});

export const editorTheme: Extension = [theme, trackKeyboardFocus];
