<script lang="ts">
  import { matches, editorKey } from '$lib/keymap';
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
  import { editorTheme } from '$lib/editor-theme';
  import { lintView, setLintDiagnostics } from '$lib/lint-view';
  import type { Range } from '$lib/pattern';
  import { planMarkField, planMarks, setPlanMarks } from '$lib/plan-pattern-marks';
  import { highlightError, sparql, type CompletionData } from '$lib/sparql-lang';

  let {
    docId,
    value,
    onchange,
    onrun,
    onformat,
    onpattern,
    marks = [],
    onplace,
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
    /** The ranges of `value` that the operator chosen in the plan evaluates. */
    marks?: Range[];
    /** The caret was moved by the pointer or the keyboard, without a selection. */
    onplace?: (offset: number) => void;
    completion: CompletionData;
    placeholder?: string;
  } = $props();

  let host: HTMLDivElement;
  let view: EditorView | undefined;
  const states = new Map<string, EditorState>();
  let currentId = '';

  function extensions(): Extension {
    return [
      // A keymap command loses the event, including its repeat and IME flags.
      // Handle the chord before CodeMirror's default Mod-Enter inserts a blank line.
      Prec.highest(
        EditorView.domEventHandlers({
          keydown(e, view) {
            if (!matches(e, 'query.run')) return false;
            if (view.hasFocus && !view.composing && e.target === view.contentDOM) onrun(e);
            return true;
          },
        }),
      ),
      Prec.highest(
        keymap.of([
          // VS Code's binding (Mod-Shift-f is left alone: Firefox and some IMEs use it)
          {
            key: editorKey('query.format'),
            run: () => (onformat ? (onformat(), true) : false),
            preventDefault: true,
          },
          { key: 'Mod-/', run: toggleComment },
          {
            key: editorKey('query.pattern'),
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
      planMarks(),
      EditorView.contentAttributes.of({ 'aria-label': 'SPARQL query', spellcheck: 'false' }),
      EditorView.theme({
        '&': { fontSize: 'var(--fs)' },
        '.cm-scroller': { lineHeight: '1.6' },
        '.cm-content': { padding: 'var(--sp-2) 0' },
        '.cm-gutters': { paddingLeft: 'var(--sp-1)' },
      }),
      editorTheme,
      EditorView.updateListener.of((u) => {
        if (u.docChanged) onchange(u.state.doc.toString());
        else if (
          u.selectionSet &&
          u.state.selection.main.empty &&
          u.transactions.some((t) => t.isUserEvent('select'))
        )
          onplace?.(u.state.selection.main.head);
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

  // after the swap above, so the marks go to the document they are of
  $effect(() => {
    void docId;
    void value;
    if (!view || (!marks.length && !view.state.field(planMarkField).size)) return;
    view.dispatch({ effects: setPlanMarks.of(marks) });
  });

  /** Scroll the line of a range into view in the editor alone: CodeMirror's own effect
   * scrolls the page too, away from the plan the range was chosen in. */
  export function reveal(r: Range) {
    if (!view || r.to > view.state.doc.length) return;
    const line = view.lineBlockAt(r.from);
    const el = view.scrollDOM;
    const top = line.top + view.documentPadding.top;
    const bottom = line.bottom + view.documentPadding.top;
    if (top < el.scrollTop) el.scrollTop = top;
    else if (bottom > el.scrollTop + el.clientHeight) el.scrollTop = bottom - el.clientHeight;
  }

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
    border: 1px solid var(--control-edge);
    overflow: hidden;
  }
  .editor :global(.cm-editor) {
    height: 100%;
  }
</style>
