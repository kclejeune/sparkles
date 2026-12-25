// The GraphQL mode's tokens, and completion as CodeMirror asks for it.
import { CompletionContext } from '@codemirror/autocomplete';
import { StringStream } from '@codemirror/language';
import { EditorState } from '@codemirror/state';
import { describe, expect, it } from 'vitest';
import { apiSdl, WORLD_SDL } from '../../mock/graphql.mjs';
import { parseSchema } from './graphql';
import { graphqlCompletions, graphqlParser } from './graphql-lang';

function paint(text: string) {
  const state = graphqlParser.startState!(2);
  return text.split('\n').flatMap((line) => {
    const s = new StringStream(line, 2, 2);
    const out: [string, string | null][] = [];
    while (!s.eol()) {
      s.start = s.pos;
      const style = graphqlParser.token(s, state);
      if (s.pos === s.start) throw new Error(`no progress at ${line.slice(s.pos)}`);
      if (s.current().trim()) out.push([s.current(), style]);
    }
    return out;
  });
}

describe('the GraphQL mode', () => {
  it('tells keywords from fields of the same name', () => {
    expect(paint('query A($n: Int = 3) { type(on: $n) @skip(if: true) }')).toEqual([
      ['query', 'keyword'],
      ['A', 'namespace'],
      ['(', 'bracket'],
      ['$n', 'variableName'],
      [':', 'punctuation'],
      ['Int', 'namespace'],
      ['=', 'punctuation'],
      ['3', 'number'],
      [')', 'bracket'],
      ['{', 'bracket'],
      ['type', null],
      ['(', 'bracket'],
      ['on', null],
      [':', 'punctuation'],
      ['$n', 'variableName'],
      [')', 'bracket'],
      ['@skip', 'annotation'],
      ['(', 'bracket'],
      ['if', null],
      [':', 'punctuation'],
      ['true', 'bool'],
      [')', 'bracket'],
      ['}', 'bracket'],
    ]);
  });

  it('follows a block string over lines', () => {
    const styles = paint('"""a\n# b\nc""" type');
    expect(styles.slice(0, -1).every(([, s]) => s === 'string')).toBe(true);
    expect(styles.at(-1)).toEqual(['type', 'keyword']);
    expect(paint('"open # string')).toEqual([['"open # string', 'string']]);
  });
});

describe('completion in the editor', () => {
  const schema = parseSchema(apiSdl(WORLD_SDL, true));
  const complete = (text: string, explicit = false, api: typeof schema | null = schema) =>
    graphqlCompletions(() => api)(
      new CompletionContext(EditorState.create({ doc: text }), text.length, explicit),
    );

  it('replaces the word and waits for a letter', () => {
    const found = complete('{ allPerson { nodes { la');
    expect(found?.from).toBe(22);
    expect(found?.options.find((o) => o.label === 'label')).toMatchObject({
      detail: 'String',
      type: 'property',
    });
    expect(complete('{ ')).toBeNull();
    expect(complete('{ ', true)?.options.length).toBeGreaterThan(0);
    expect(complete('{ a', true, null)).toBeNull();
  });
});
