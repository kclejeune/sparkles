// Highlighting of the YAML and JSON mapping kinds in the Mappings page's editor. JSON is a
// subset of YAML, so one line tokenizer serves both.

import { StreamLanguage, type StringStream } from '@codemirror/language';

type State = { afterKey: boolean };

/** The style of the next token, moving `stream` past it. */
export function yamlToken(stream: StringStream, state: State): string | null {
  if (stream.sol()) state.afterKey = false;
  if (stream.eatSpace()) return null;
  // a comment needs a space before it, so an IRI's fragment is not one
  if (stream.peek() === '#' && (stream.pos === 0 || /\s/.test(stream.string[stream.pos - 1]))) {
    stream.skipToEnd();
    return 'comment';
  }
  if (stream.match(/^(?:---|\.\.\.)\s*$/)) return 'punctuation';
  if (stream.match(/^"(?:[^"\\]|\\.)*"(?=\s*:)/) || stream.match(/^'(?:[^']|'')*'(?=\s*:)/))
    return 'keyword';
  if (stream.match(/^"(?:[^"\\]|\\.)*"?/) || stream.match(/^'(?:[^']|'')*'?/)) return 'string';
  if (!state.afterKey && stream.match(/^[^\s#:,[\]{}"'][^#:,[\]{}"']*(?=\s*:(?:\s|$))/)) {
    state.afterKey = true;
    return 'keyword';
  }
  if (stream.match(/^\$\([^)]*\)/)) return 'variableName';
  if (stream.match(/^(?:true|false|null)(?=[\s,\]}]|$)/)) return 'bool';
  if (stream.match(/^-?\d+(?:\.\d+)?(?=[\s,\]}]|$)/)) return 'number';
  if (stream.match(/^[[\]{}]/)) return 'bracket';
  if (stream.match(/^(?:-(?=\s|$)|[:,])/)) return 'punctuation';
  if (stream.match(/^[^\s,[\]{}"'$]+/)) return null;
  stream.next();
  return null;
}

export const yamlLanguage = StreamLanguage.define<State>({
  name: 'yaml',
  startState: () => ({ afterKey: false }),
  token: yamlToken,
  languageData: { commentTokens: { line: '#' } },
});
