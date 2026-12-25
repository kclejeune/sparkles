// The GraphQL and JSON modes of the GraphQL page's editors: a tokenizer for each, with the
// SPARQL editor's highlight classes so both themes read the same palette, and completion from
// the dataset's API schema.
import { autocompletion, type CompletionContext } from '@codemirror/autocomplete';
import { StreamLanguage, syntaxHighlighting, type StreamParser } from '@codemirror/language';
import type { Extension } from '@codemirror/state';
import { tags as t } from '@lezer/highlight';
import { suggest, type ApiSchema, type Suggestion } from './graphql';
import { sparqlHighlight } from './sparql-lang';

const tokenTable = {
  function: t.function(t.variableName),
  namespace: t.namespace,
  annotation: t.annotation,
};

const KEYWORDS = new Set([
  'query',
  'mutation',
  'subscription',
  'fragment',
  'on',
  'type',
  'interface',
  'union',
  'enum',
  'input',
  'scalar',
  'schema',
  'extend',
  'implements',
  'directive',
]);

type GraphqlState = { block: boolean };
/** Exported for its tests. */
export const graphqlParser: StreamParser<GraphqlState> = {
  name: 'graphql',
  startState: () => ({ block: false }),
  token(s, state) {
    if (state.block) {
      if (s.skipTo('"""')) {
        s.match('"""');
        state.block = false;
      } else s.skipToEnd();
      return 'string';
    }
    if (s.eatSpace()) return null;
    if (s.match('"""')) {
      state.block = true;
      return 'string';
    }
    if (s.match(/^#.*/)) return 'comment';
    if (s.match(/^"(?:\\.|[^"\\])*"?/)) return 'string';
    if (s.match(/^-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?/)) return 'number';
    if (s.match(/^\$\w*/)) return 'variableName';
    if (s.match(/^@\w*/)) return 'annotation';
    if (s.match(/^\.\.\./)) return 'punctuation';
    const word = s.match(/^[A-Za-z_]\w*/) as RegExpMatchArray | null;
    if (word) {
      const w = word[0];
      if (w === 'true' || w === 'false' || w === 'null') return 'bool';
      // a field may be called `type` or `on`, and then an argument list or a colon follows
      if (KEYWORDS.has(w) && !s.match(/^\s*[:(]/, false)) return 'keyword';
      return /^[A-Z]/.test(w) ? 'namespace' : null;
    }
    if (s.match(/^[{}()[\]]/)) return 'bracket';
    s.next();
    return 'punctuation';
  },
  languageData: {
    commentTokens: { line: '#' },
    closeBrackets: { brackets: ['(', '[', '{', '"'] },
  },
  tokenTable,
};

const jsonParser: StreamParser<unknown> = {
  name: 'json',
  token(s) {
    if (s.eatSpace()) return null;
    if (s.match(/^"(?:\\.|[^"\\])*"?/)) return s.match(/^\s*:/, false) ? 'namespace' : 'string';
    if (s.match(/^-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?/)) return 'number';
    if (s.match(/^(?:true|false|null)\b/)) return 'bool';
    if (s.match(/^[{}[\]]/)) return 'bracket';
    s.next();
    return 'punctuation';
  },
  languageData: { closeBrackets: { brackets: ['[', '{', '"'] } },
  tokenTable,
};

const graphqlLanguage = StreamLanguage.define(graphqlParser);
const jsonLanguage = StreamLanguage.define(jsonParser);

/** CodeMirror's icon names of the suggestions. */
const ICONS: Record<Suggestion['kind'], string> = {
  field: 'property',
  argument: 'variable',
  enum: 'enum',
  type: 'type',
  keyword: 'keyword',
  variable: 'variable',
};

export function graphqlCompletions(schema: () => ApiSchema | null) {
  return (ctx: CompletionContext) => {
    const api = schema();
    if (!api) return null;
    const word = ctx.matchBefore(/\w+$/);
    // a new line or a space asks for nothing until a letter or the shortcut comes
    if (!word && !ctx.explicit) return null;
    const found = suggest(api, ctx.state.doc.toString(), ctx.pos);
    if (!found) return null;
    return {
      from: found.from,
      options: found.options.map((o) => ({
        label: o.label,
        detail: o.detail,
        info: o.info,
        type: ICONS[o.kind],
      })),
      validFor: /^\w*$/,
    };
  };
}

export const graphqlMode = (schema: () => ApiSchema | null): Extension => [
  graphqlLanguage,
  syntaxHighlighting(sparqlHighlight),
  autocompletion({ override: [graphqlCompletions(schema)], maxRenderedOptions: 80 }),
];

export const jsonMode = (): Extension => [jsonLanguage, syntaxHighlighting(sparqlHighlight)];
