import { EditorView } from '@codemirror/view';

// A single theme reads the live CSS palette for all three editors. Keep the focus
// outline inside the editor so its container's overflow cannot clip it. The gutters and
// the scroller paint over the editor's own outline, so an overlay repeats it above them
// (z-index 200) and below CodeMirror's panels (300) and tooltips (500).
export const editorTheme = EditorView.theme({
  '&': {
    fontSize: 'var(--fs-sm)',
    backgroundColor: 'var(--surface)',
    color: 'var(--text)',
  },
  '&.cm-focused, &.cm-focused::after': {
    outline: '2px solid var(--focus-ring)',
    outlineOffset: '-2px',
  },
  '&.cm-focused::after': {
    content: '""',
    position: 'absolute',
    inset: '0',
    zIndex: '201',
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
