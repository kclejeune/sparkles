<script lang="ts">
  // A CodeMirror editor for a GraphQL document, a GraphQL schema or a JSON object, with the
  // page's palette, undo history, the line of an error, and completion from an API schema.
  import { closeBrackets, closeBracketsKeymap, completionKeymap } from '@codemirror/autocomplete';
  import {
    defaultKeymap,
    history,
    historyKeymap,
    indentWithTab,
    toggleComment,
  } from '@codemirror/commands';
  import { bracketMatching } from '@codemirror/language';
  import { searchKeymap } from '@codemirror/search';
  import { EditorState, Prec, type Extension } from '@codemirror/state';
  import { drawSelection, EditorView, keymap, lineNumbers, placeholder } from '@codemirror/view';
  import { onDestroy, onMount } from 'svelte';
  import { editorTheme } from '$lib/editor-theme';
  import type { ApiSchema } from '$lib/graphql';
  import { graphqlMode, jsonMode } from '$lib/graphql-lang';
  import { matches } from '$lib/keymap';
  import { errorField, highlightError } from '$lib/sparql-lang';

  let {
    value,
    onchange,
    label,
    language = 'graphql',
    schema = null,
    onrun,
    readonly = false,
    height = 240,
    hint = '',
  }: {
    value: string;
    onchange?: (value: string) => void;
    /** The accessible name of the text box. */
    label: string;
    language?: 'graphql' | 'json';
    /** The schema whose fields complete. */
    schema?: ApiSchema | null;
    /** Run the document (Mod+Enter). */
    onrun?: () => void;
    readonly?: boolean;
    height?: number;
    hint?: string;
  } = $props();

  let host: HTMLDivElement;
  let view: EditorView | undefined;

  function extensions(): Extension {
    return [
      Prec.highest(
        EditorView.domEventHandlers({
          keydown(e, v) {
            if (!onrun || !matches(e, 'query.run')) return false;
            e.preventDefault();
            if (!e.repeat && !v.composing) onrun();
            return true;
          },
        }),
      ),
      lineNumbers(),
      history(),
      drawSelection(),
      bracketMatching(),
      closeBrackets(),
      placeholder(hint),
      keymap.of([
        { key: 'Mod-/', run: toggleComment },
        ...closeBracketsKeymap,
        ...defaultKeymap,
        ...searchKeymap,
        ...historyKeymap,
        ...completionKeymap,
        ...(readonly ? [] : [indentWithTab]),
      ]),
      language === 'json' ? jsonMode() : graphqlMode(() => schema),
      errorField,
      EditorState.tabSize.of(2),
      EditorState.readOnly.of(readonly),
      EditorView.contentAttributes.of({ 'aria-label': label, spellcheck: 'false' }),
      editorTheme,
      EditorView.updateListener.of((u) => {
        if (u.docChanged) onchange?.(u.state.doc.toString());
      }),
    ];
  }

  const fresh = (doc: string) => EditorState.create({ doc, extensions: extensions() });

  onMount(() => {
    view = new EditorView({ state: fresh(value), parent: host });
  });
  onDestroy(() => view?.destroy());

  // a value set from outside, such as another dataset's draft, starts a history of its own
  $effect(() => {
    const v = value;
    void readonly;
    if (view && (view.state.doc.toString() !== v || view.state.readOnly !== readonly))
      view.setState(fresh(v));
  });

  /** Highlight the line and column of an error; no line clears it. */
  export function showError(line?: number, column?: number) {
    if (view) highlightError(view, line, column);
  }
  export function focus() {
    view?.focus();
  }
</script>

<div class="editor" style:height="{height}px" bind:this={host}></div>

<style>
  .editor {
    min-height: 80px;
    resize: vertical;
    overflow: hidden;
    border: 1px solid var(--control-edge);
    border-radius: var(--r);
    background: var(--surface);
  }
  .editor :global(.cm-editor) {
    height: 100%;
  }
</style>
