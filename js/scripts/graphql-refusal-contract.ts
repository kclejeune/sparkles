import type { paths } from '../client/src/openapi.js';

type Runs = paths['/api/v1/datasets/{ds}/stored-queries/{name}/run'];
type Refusal<M extends 'get' | 'post'> = Runs[M]['responses'][409]['content'];

// The server's answer to a stored GraphQL query after its schema was removed.
const refusal = {
  errors: [
    {
      message: 'dataset org has no GraphQL schema installed',
      locations: [{ line: 1, column: 3 }],
      path: ['allPerson', 0],
      extensions: { code: 'STORED_QUERY_INVALID', storedQuery: 'PeopleNamed' },
    },
  ],
};
export const plain: Refusal<'get'>['application/json'] = refusal;
export const graphql: Refusal<'post'>['application/graphql-response+json'] = refusal;

// The error of the other stored queries stays assignable, and the two can be told apart.
export const conflict: Refusal<'post'>['application/json'] = { error: 'the head moved' };

export function reason(body: Refusal<'post'>['application/json']): string | undefined {
  return 'errors' in body && Array.isArray(body.errors)
    ? body.errors[0]?.extensions.code
    : undefined;
}

// @ts-expect-error every error has a message and a code
export const incomplete: Refusal<'get'>['application/graphql-response+json'] = { errors: [{}] };

export const data: Runs['get']['responses'][200]['content']['application/graphql-response+json'] = {
  data: { allPerson: { totalCount: 2 } },
  extensions: { sparkles: { commit: 7 } },
};
