// The GraphQL page's readers: the API schema as the server prints it (mock/graphql.mjs
// follows its printer), the operations of a document, completion, the errors and tables of
// a response, and the configuration form.
import { describe, expect, it } from 'vitest';
import { apiSdl, WORLD_SDL } from '../../mock/graphql.mjs';
import {
  cellText,
  chosenOperation,
  configForm,
  dataTables,
  firstDocument,
  formConfig,
  operations,
  parseSchema,
  parseVariables,
  responseErrors,
  sameForm,
  starter,
  stringValue,
  suggest,
  tokens,
  typeGroups,
} from './graphql';

const schema = parseSchema(apiSdl(WORLD_SDL, true));
/** The labels offered at `|`. */
const at = (text: string) => {
  const pos = text.indexOf('|');
  return suggest(schema, text.replace('|', ''), pos)?.options.map((o) => o.label) ?? null;
};

describe('the API schema', () => {
  it('reads types, fields, arguments and descriptions', () => {
    const person = schema.types.get('Person')!;
    expect(person).toMatchObject({
      kind: 'object',
      description: 'Someone who works for a company',
      links: ['Node'],
    });
    expect(person.fields.find((f) => f.name === 'knows')).toMatchObject({
      type: '[Person!]!',
      args: [
        { name: 'first', type: 'Int' },
        { name: 'offset', type: 'Int' },
      ],
    });
    expect(person.fields.find((f) => f.name === 'label')?.description).toBe('The name to show');
    expect(schema.types.get('PersonOrderBy')?.values.map((v) => v.name)).toEqual([
      'ID_ASC',
      'ID_DESC',
    ]);
    expect(schema.query).toBe('Query');
    expect(schema.mutation).toBe('Mutation');
    expect(parseSchema(apiSdl(WORLD_SDL, false)).mutation).toBeNull();
  });

  it('reads hand-written definitions', () => {
    const s = parseSchema(`
      "The roots" schema @x(a: [1, {b: "}"}]) { query: Root mutation: Change }
      """
        Several
          lines
      """
      type Root implements A & B @key(fields: "id") {
        # a comment { with a brace
        find(
          "What to \\"find\\""
          text: String! = "a, b", in: [Kind!] = [ONE], page: Page = {size: 2} @old
        ): [Hit!]! @deprecated(reason: "no")
      }
      type Change { go: Int }
      union Hit @u = | One | Two
      enum Kind { "first" ONE @x TWO }
      directive @key(fields: String!) repeatable on OBJECT | INTERFACE
      scalar Date @specifiedBy(url: "http://x/#date")
      extend type Root { more: Int }
      type toString { constructor: Int }
    `);
    expect(s.query).toBe('Root');
    expect(s.mutation).toBe('Change');
    const root = s.types.get('Root')!;
    expect(root.links).toEqual(['A', 'B']);
    expect(root.description).toBe('Several\n  lines');
    expect(root.fields.map((f) => f.name)).toEqual(['find', 'more']);
    expect(root.fields[0]).toEqual({
      name: 'find',
      type: '[Hit!]!',
      args: [
        { name: 'text', type: 'String!', description: 'What to "find"', default: '"a, b"' },
        { name: 'in', type: '[Kind!]', default: '[ONE]' },
        { name: 'page', type: 'Page', default: '{size: 2}' },
      ],
    });
    expect(s.types.get('Hit')?.links).toEqual(['One', 'Two']);
    expect(s.types.get('Kind')?.values).toEqual([
      { name: 'ONE', description: 'first' },
      { name: 'TWO' },
    ]);
    expect(s.types.get('Date')?.kind).toBe('scalar');
    expect(s.types.get('toString')?.fields[0].name).toBe('constructor');
  });

  it('ends on text that is cut off or not a schema', () => {
    const sdl = apiSdl(WORLD_SDL, true);
    for (let n = 0; n < sdl.length; n += 37) parseSchema(sdl.slice(0, n));
    expect(parseSchema('} ) constructor { type').types.size).toBe(0);
  });

  it('groups the types and filters them by a field', () => {
    expect(typeGroups(schema)[0].types.map((t) => t.name)).toEqual(['Query', 'Mutation']);
    const found = typeGroups(schema, 'livesin').flatMap((g) => g.types.map((t) => t.name));
    expect(found).toEqual(['Person', 'PersonCreateInput', 'PersonUpdateInput']);
  });

  it('unescapes strings and drops the indent of a block', () => {
    expect(stringValue('"a \\"b\\" \\u00e9"')).toBe('a "b" é');
    expect(stringValue('"""a\n    b\n      c"""')).toBe('a\nb\n  c');
    expect(tokens('"a # b" # c').map((t) => t.kind)).toEqual(['string']);
  });
});

describe('a document', () => {
  it('lists its operations and not its fragments or fields', () => {
    const ops = operations(`
      # mutation Not { x }
      query A($q: String = "mutation B {") { mutation: x(o: {query: 1}) { query } }
      fragment F on Person { id }
      mutation C { createPerson(input: {}) { id } }
    `);
    expect(ops.map((o) => [o.kind, o.name])).toEqual([
      ['query', 'A'],
      ['mutation', 'C'],
    ]);
    expect(operations('{ a } ').map((o) => o.kind)).toEqual(['query']);
    expect(operations('')).toEqual([]);
  });

  it('needs a choice among several operations', () => {
    const ops = operations('query A { a } mutation B { b }');
    expect(chosenOperation(ops, null)).toBeNull();
    expect(chosenOperation(ops, 'gone')).toBeNull();
    expect(chosenOperation(ops, 'B')?.kind).toBe('mutation');
    expect(chosenOperation(operations('mutation B { b }'), 'A')?.name).toBe('B');
  });

  it('takes variables only as an object', () => {
    expect(parseVariables(' ')).toEqual({ value: undefined, error: null });
    expect(parseVariables('{"a": 1}')).toEqual({ value: { a: 1 }, error: null });
    expect(parseVariables('[1]').error).toMatch(/JSON object/);
    expect(parseVariables('null').error).toMatch(/JSON object/);
    expect(parseVariables('{').error).toMatch(/not valid JSON/);
  });
});

describe('a starting document', () => {
  it('pages the first list', () => {
    expect(firstDocument(schema)).toEqual({
      query:
        'query AllPerson {\n  allPerson(first: 10) {\n    nodes {\n      id\n      label\n      age\n    }\n  }\n}\n',
      variables: '',
    });
    expect(firstDocument(parseSchema(''))).toBeNull();
  });

  it('declares the required arguments as variables', () => {
    const fields = schema.types.get('Mutation')!.fields;
    const update = starter(
      schema,
      'mutation',
      fields.find((f) => f.name === 'updatePerson')!,
    );
    expect(update.query).toContain(
      'mutation UpdatePerson($id: ID!, $input: PersonUpdateInput!) {\n  updatePerson(id: $id, input: $input) {',
    );
    expect(JSON.parse(update.variables)).toEqual({ id: '', input: { label: '' } });
    // a field that answers with a value takes no selection
    const remove = starter(
      schema,
      'mutation',
      fields.find((f) => f.name === 'deletePerson')!,
    );
    expect(remove.query).toBe('mutation DeletePerson($id: ID!) {\n  deletePerson(id: $id)\n}\n');
  });
});

describe('completion', () => {
  it('offers the fields of the enclosing selection', () => {
    expect(at('{ | }')).toContain('allPerson');
    expect(at('mutation { cre| }')).toContain('createPerson');
    expect(at('{ allPerson { nodes { | } } }')).toEqual(
      expect.arrayContaining(['id', 'label', 'livesIn', '__typename']),
    );
    expect(at('{ allPerson { nodes { livesIn { label } | } } }')).toContain('worksFor');
    expect(at('{ allPerson(filter: {id: {eq: "x"}}) { | } }')).toContain('totalCount');
    expect(at('{ p: person(id: "x") { | } }')).toContain('age');
  });

  it('offers arguments, input fields, enum values and variables', () => {
    expect(at('{ allPerson(| }')).toContain('orderBy');
    expect(at('{ allPerson(orderBy: |) }')).toContain('ID_DESC');
    expect(at('{ allPerson(orderBy: [|]) }')).toContain('ID_ASC');
    expect(at('{ allPerson(filter: {|}) }')).toEqual(['and', 'id', 'label']);
    expect(at('{ allPerson(filter: {label: {|}}) }')).toContain('contains');
    expect(at('{ allPerson(filter: {label: {eq: "x"}, |}) }')).toContain('and');
    expect(at('query A($n: Int) { allPerson(first: |) }')).toEqual(['$n']);
    expect(at('query A($n: |) { a }')).toContain('PersonFilter');
    expect(at('{ person(id: "x") { age @include(|) } }')).toEqual(['if']);
  });

  it('offers types after `on`, and their fields inside', () => {
    expect(at('{ node(id: "x") { ... on | } }')).toContain('Person');
    expect(at('{ node(id: "x") { ... on City { | } } }')).toEqual(['id', 'label', '__typename']);
    expect(at('fragment F on Company { | }')).toContain('label');
  });

  it('is quiet in strings and comments and where it lost track', () => {
    expect(at('{ person(id: "a|") }')).toBeNull();
    expect(at('{ # a|\n }')).toBeNull();
    expect(at('{ nothing { | } }')).toBeNull();
    const text =
      'query A($n: Int) { allPerson(first: $n, filter: {and: [{id: {eq: "x"}}]}) { nodes { id } } }';
    for (let i = 0; i <= text.length; i++) suggest(schema, text, i);
  });
});

describe('a response', () => {
  it('lists every error with its place', () => {
    expect(
      responseErrors({
        errors: [
          {
            message: 'first',
            locations: [{ line: 2, column: 5 }],
            path: ['allPerson', 'nodes', 2, 'name'],
            extensions: { code: 'MISSING_VALUE', more: [{ message: 'second' }] },
          },
          null,
          { message: 3 },
        ],
      }),
    ).toEqual([
      {
        message: 'first',
        code: 'MISSING_VALUE',
        line: 2,
        column: 5,
        path: 'allPerson.nodes[2].name',
      },
      expect.objectContaining({ message: 'second' }),
      expect.objectContaining({ message: 'Unknown error' }),
    ]);
    expect(responseErrors(null)).toEqual([]);
    expect(responseErrors({ data: {} })).toEqual([]);
  });

  it('makes a table of each list of objects', () => {
    const tables = dataTables({
      all: {
        totalCount: 2,
        nodes: [
          { id: 'a', n: 1 },
          { id: 'b', tags: ['x', 'y'] },
        ],
      },
      edges: { edges: [{ cursor: 'c', node: { id: 'a' } }] },
      one: { id: 'a' },
      none: { nodes: [] },
      gone: null,
      values: ['a'],
      count: 3,
    });
    expect(tables.map((t) => [t.name, t.columns, t.rows.length])).toEqual([
      ['all', ['id', 'n', 'tags'], 2],
      ['edges', ['id', 'cursor'], 1],
      ['one', ['id'], 1],
      ['none', [], 0],
    ]);
    expect(dataTables(null)).toEqual([]);
    expect(cellText(['x', 'y'])).toBe('x, y');
    expect(cellText({ a: 1 })).toBe('{"a":1}');
    expect(cellText(false)).toBe('false');
  });
});

describe('the configuration form', () => {
  it('round-trips a configuration, with the defaults the server leaves out', () => {
    const c = { sdl: 'type A { b: String }' };
    expect(formConfig(configForm(c)).config).toEqual({
      ...c,
      dataGraph: 'default',
      reasoning: null,
      introspection: true,
      persistedOnly: false,
      limits: {},
      mutations: null,
    });
    const full = {
      ...c,
      dataGraph: ['urn:a', 'urn:b'],
      reasoning: false,
      introspection: false,
      persistedOnly: true,
      limits: { maxDepth: 4 },
      mutations: { graph: 'urn:a' },
    };
    expect(formConfig(configForm(full)).config).toEqual(full);
    expect(sameForm(configForm(full), configForm(structuredClone(full)))).toBe(true);
    expect(sameForm(configForm(full), configForm(c))).toBe(false);
  });

  it('refuses what cannot be a configuration', () => {
    const f = configForm({ sdl: 'type A { b: String }' });
    expect(formConfig({ ...f, sdl: ' ' }).error).toMatch(/empty/);
    expect(formConfig({ ...f, data: 'graphs' }).error).toMatch(/at least one graph/);
    expect(formConfig({ ...f, limits: { ...f.limits, maxNodes: '1.5' } }).error).toMatch(
      /Nodes must be a whole number/,
    );
  });
});
