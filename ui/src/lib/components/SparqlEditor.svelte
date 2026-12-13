<script lang="ts">
  import { closeBrackets, closeBracketsKeymap, completionKeymap } from '@codemirror/autocomplete';
  import {
    defaultKeymap,
    history,
    historyKeymap,
    indentWithTab,
    isolateHistory,
    redo as cmRedo,
    toggleComment,
    undo as cmUndo,
  } from '@codemirror/commands';
  import { bracketMatching, indentOnInput } from '@codemirror/language';
  import { highlightSelectionMatches, searchKeymap } from '@codemirror/search';
  import { EditorState, Prec, type Extension } from '@codemirror/state';
  import {
    drawSelection,
    EditorView,
    highlightActiveLine,
    highlightActiveLineGutter,
    keymap,
    lineNumbers,
    placeholder as cmPlaceholder,
  } from '@codemirror/view';
  import { onDestroy, onMount } from 'svelte';
  import type { LintDiagnostic } from '$lib/api';
  import { minimalChange } from '$lib/fmt-edit';
  import { lintView, setLintDiagnostics } from '$lib/lint-view';
  import { highlightError, sparql, type CompletionData } from '$lib/sparql-lang';

  let {
    docId,
    value,
    onchange,
    onrun,
    onformat,
    onpattern,
    completion,
    placeholder = 'SELECT * WHERE { ?s ?p ?o } LIMIT 100',
  }: {
    /** Open or close the Pattern pane, or move focus to it (Alt+P). */
    onpattern?: () => void;
    /** Identity of the document; switching it swaps editor state (keeps per-tab undo history). */
    docId: string;
    value: string;
    onchange: (value: string) => void;
    onrun: (event: KeyboardEvent) => void;
    /** Format the document (Shift+Alt+F). */
    onformat?: () => void;
    completion: CompletionData;
    placeholder?: string;
  } = $props();

  let host: HTMLDivElement;
  let view: EditorView | undefined;
  const states = new Map<string, EditorState>();
  let currentId = '';

  const theme = EditorView.theme({
    '&': {
      height: '100%',
      fontSize: '13px',
      backgroundColor: 'var(--surface)',
      color: 'var(--text)',
    },
    '.cm-scroller': { fontFamily: 'var(--font-mono)', lineHeight: '1.6' },
    '.cm-content': { caretColor: 'var(--spark)', padding: '8px 0' },
    '.cm-cursor': { borderLeftColor: 'var(--spark)', borderLeftWidth: '2px' },
    '.cm-gutters': {
      backgroundColor: 'var(--surface)',
      color: 'var(--text-3)',
      border: 'none',
      paddingLeft: '4px',
    },
    '.cm-activeLineGutter': { backgroundColor: 'transparent', color: 'var(--text)' },
    '.cm-activeLine': { backgroundColor: 'var(--hover)' },
    '&.cm-focused': { outline: 'none' },
    '.cm-selectionBackground, &.cm-focused .cm-selectionBackground, ::selection': {
      backgroundColor: 'color-mix(in srgb, var(--iri) 22%, transparent) !important',
    },
    '.cm-matchingBracket': {
      backgroundColor: 'var(--spark-soft)',
      outline: '1px solid var(--spark)',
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
      border: '1px solid var(--border)',
      borderRadius: '6px',
      boxShadow: 'var(--shadow-pop)',
      overflow: 'hidden',
    },
    '.cm-tooltip-autocomplete > ul': {
      fontFamily: 'var(--font-mono)',
      fontSize: '12px',
      maxHeight: '260px',
    },
    '.cm-tooltip-autocomplete > ul > li': { padding: '2px 8px !important', lineHeight: '1.6' },
    '.cm-tooltip-autocomplete > ul > li[aria-selected]': {
      backgroundColor: 'color-mix(in srgb, var(--iri) 18%, transparent)',
      color: 'var(--text)',
    },
    '.cm-completionDetail': {
      color: 'var(--text-3)',
      fontStyle: 'normal',
      marginLeft: '12px',
      fontSize: '11px',
    },
    '.cm-completionIcon': { opacity: '0.55', width: '1em' },
    '.cm-panels': {
      backgroundColor: 'var(--surface-2)',
      color: 'var(--text)',
      borderColor: 'var(--border)',
    },
    '.cm-panel input, .cm-panel button': { fontFamily: 'var(--font-ui)' },
    '.cm-textfield': {
      backgroundColor: 'var(--surface)',
      border: '1px solid var(--border)',
      borderRadius: '4px',
      color: 'var(--text)',
    },
    '.cm-button': {
      backgroundImage: 'none',
      backgroundColor: 'var(--surface)',
      border: '1px solid var(--border)',
      borderRadius: '4px',
      color: 'var(--text)',
    },
  });

  function extensions(): Extension {
    return [
      // A keymap command loses the event, including its repeat and IME flags.
      // Handle the chord before CodeMirror's default Mod-Enter inserts a blank line.
      Prec.highest(
        EditorView.domEventHandlers({
          keydown(e, view) {
            if (e.key !== 'Enter' || !(e.metaKey || e.ctrlKey) || e.altKey || e.shiftKey)
              return false;
            if (view.hasFocus && !view.composing && e.target === view.contentDOM) onrun(e);
            return true;
          },
        }),
      ),
      Prec.highest(
        keymap.of([
          // VS Code's binding (Mod-Shift-f is left alone: Firefox and some IMEs use it)
          {
            key: 'Shift-Alt-f',
            run: () => (onformat ? (onformat(), true) : false),
            preventDefault: true,
          },
          { key: 'Mod-/', run: toggleComment },
          {
            key: 'Alt-p',
            run: () => (onpattern ? (onpattern(), true) : false),
            preventDefault: true,
          },
        ]),
      ),
      lineNumbers(),
      highlightActiveLineGutter(),
      highlightActiveLine(),
      history(),
      drawSelection(),
      indentOnInput(),
      bracketMatching(),
      closeBrackets(),
      highlightSelectionMatches(),
      cmPlaceholder(placeholder),
      keymap.of([
        ...closeBracketsKeymap,
        ...defaultKeymap,
        ...searchKeymap,
        ...historyKeymap,
        ...completionKeymap,
        indentWithTab,
      ]),
      sparql(completion),
      lintView(),
      theme,
      EditorView.updateListener.of((u) => {
        if (u.docChanged) onchange(u.state.doc.toString());
      }),
    ];
  }

  function stateFor(id: string, doc: string): EditorState {
    return states.get(id) ?? EditorState.create({ doc, extensions: extensions() });
  }

  onMount(() => {
    currentId = docId;
    view = new EditorView({ state: stateFor(docId, value), parent: host });
  });

  onDestroy(() => view?.destroy());

  // Swap documents when the active tab changes; sync external value edits.
  $effect(() => {
    const id = docId;
    const v = value;
    if (!view) return;
    if (id !== currentId) {
      states.set(currentId, view.state);
      currentId = id;
      const st = stateFor(id, v);
      view.setState(
        st.doc.toString() === v ? st : EditorState.create({ doc: v, extensions: extensions() }),
      );
    } else if (view.state.doc.toString() !== v) {
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: v } });
    }
  });

  export function showError(line?: number, column?: number) {
    if (view) highlightError(view, line, column);
  }

  export function focus() {
    view?.focus();
  }

  /** Show lint findings (an empty list clears them). */
  export function setLint(diagnostics: LintDiagnostic[]) {
    view?.dispatch({ effects: setLintDiagnostics.of(diagnostics) });
  }

  /** The document and the cursor (UTF-16 code units, CodeMirror's unit), to format. */
  export function snapshot(): { text: string; cursorOffset: number } {
    return {
      text: view?.state.doc.toString() ?? value,
      cursorOffset: view?.state.selection.main.head ?? 0,
    };
  }

  /**
   * Replace the document with its formatted text: only the changed middle (common prefix
   * and suffix trimmed), in one transaction that undo reverts on its own, the cursor at
   * `cursorOffset` (or mapped through the change without one). The scroll position stays.
   */
  export function replaceFormatted(text: string, cursorOffset: number | null) {
    if (!view) return;
    const change = minimalChange(view.state.doc.toString(), text);
    if (!change) return;
    view.dispatch({
      changes: change,
      selection: cursorOffset == null ? undefined : { anchor: cursorOffset },
      userEvent: 'input.format',
      annotations: isolateHistory.of('full'),
    });
  }

  /**
   * Apply a canvas edit of the Pattern pane (spec U08 §4.3): the changes, in the current
   * text's coordinates, as one transaction with the user event `input.pattern`, kept apart
   * from neighbouring typing so that one undo reverts exactly this edit.
   */
  export function applyPattern(changes: { from: number; to: number; insert: string }[]) {
    if (!view) return;
    view.dispatch({
      changes: [...changes].sort((a, b) => a.from - b.from || a.to - b.to),
      userEvent: 'input.pattern',
      annotations: isolateHistory.of('full'),
      scrollIntoView: false,
    });
  }

  /** Undo and redo in the editor's history, which the Pattern pane shares. */
  export function undo() {
    if (view) cmUndo(view);
  }

  export function redo() {
    if (view) cmRedo(view);
  }

  export function forget(id: string) {
    states.delete(id);
  }
</script>

<div class="editor" bind:this={host}></div>

<style>
  .editor {
    height: 100%;
    min-height: 0;
    overflow: hidden;
  }
  .editor :global(.cm-editor) {
    height: 100%;
  }
</style>
