// The state of the GraphQL page (docs/specs/C03-graphql/SPEC.md, section 14.2) for one
// dataset and branch: its API schema, the document with its variables, and the last answer.
// Each caller has a draft of its own per target, and a reply that comes back after the
// caller or the target changed is dropped.
import { ApiError, errorMessage } from './api';
import {
  chosenOperation,
  firstDocument,
  operations,
  parseSchema,
  parseVariables,
  type ApiSchema,
  type Operation,
} from './graphql';
import {
  graphqlConfig,
  graphqlSchema,
  isGatewayStatus,
  runGraphql,
  type GraphqlAnswer,
  type GraphqlRequest,
  type StoredConfig,
} from './graphql-api';
import { reasoningPref } from './reasoning-pref.svelte';
import type { Revision } from './reviewed-revision';
import { load, save } from './storage';
import { isAbort, LatestRun } from './supersede';

/** The choices the endpoint has. It does not derive while it reads. */
export type GraphqlReasoning = '' | 'false' | 'materialized';

export type SchemaState =
  | { status: 'loading' }
  | { status: 'ready'; sdl: string; api: ApiSchema }
  | { status: 'missing' }
  | { status: 'error'; error: string };

type Draft = { query?: string; variables?: string; operation?: string | null };
export type Shown = GraphqlAnswer & { operation: Operation; target: string };

const draftKey = (caller: string, target: string) =>
  `sparkles.graphql:${JSON.stringify([caller, target])}`;

/**
 * Whether a mutation that failed so may have committed: no reply came, a success could not
 * be read, or a gateway gave up on the server. A refusal by the server itself is certain.
 */
const uncertain = (e: unknown) =>
  !(e instanceof ApiError) ||
  e.status === 0 ||
  (e.status >= 200 && e.status < 300) ||
  isGatewayStatus(e.status);

export class GraphqlPageState {
  target = $state('');
  schema = $state.raw<SchemaState>({ status: 'loading' });
  config = $state.raw<StoredConfig | null>(null);
  query = $state('');
  variables = $state('');
  /** The operation chosen in a document with several. */
  operationName = $state<string | null>(null);
  explain = $state(false);
  running = $state(false);
  answer = $state.raw<Shown | null>(null);
  /** Why a request did not run or got no GraphQL answer. */
  failure = $state<string | null>(null);

  readonly operations = $derived(operations(this.query));
  readonly operation = $derived(chosenOperation(this.operations, this.operationName));
  readonly parsedVariables = $derived(parseVariables(this.variables));
  readonly api = $derived(this.schema.status === 'ready' ? this.schema.api : null);
  /**
   * The mode that queries, Ask and facets share. The modes that derive while they read stay
   * chosen for those, and a request here leaves them out, which reads the dataset's default.
   */
  readonly reasoning = $derived<GraphqlReasoning>(
    reasoningPref.queryTime ? '' : (reasoningPref.mode as GraphqlReasoning),
  );
  /** What the configuration fixes for every request, or null when a request may choose. */
  readonly fixedReasoning = $derived(this.config?.config.reasoning ?? null);

  /** Why the document cannot be sent, or null. */
  readonly problem = $derived.by(() => {
    if (!this.query.trim()) return 'The document is empty.';
    if (this.operations.length > 1 && !this.operation) return 'Choose the operation to run.';
    if (!this.operation) return 'The document has no operation.';
    return this.parsedVariables.error;
  });

  /** The `reasoning` a request carries. A fixed configuration decides, whatever it asks. */
  readonly reads = $derived(
    this.fixedReasoning !== null || this.reasoning === ''
      ? undefined
      : this.reasoning === 'materialized',
  );
  /** A key of everything a preview reviewed, which its commit sends again. */
  readonly input = $derived(
    JSON.stringify([this.query, this.variables, this.operationName, this.reads ?? null]),
  );

  #runs = new LatestRun();
  /** Whose draft this is (`principalKey`). An unknown caller's is not kept. */
  #caller: string | null = null;
  /** What is running, which the document can stop describing while it does. */
  #kind: Operation['kind'] = 'query';

  /** The request the editors describe now. */
  get request(): GraphqlRequest {
    const { value } = this.parsedVariables;
    const name = this.operation?.name;
    return {
      query: this.query,
      ...(name ? { operationName: name } : {}),
      ...(value ? { variables: value } : {}),
    };
  }

  /** Show another dataset or branch, or the page of another caller, with its own draft. */
  setTarget(target: string, caller: string | null) {
    if (target === this.target && caller === this.#caller) return;
    this.#caller = caller;
    this.#runs.abortAll();
    this.running = false;
    this.target = target;
    this.answer = null;
    this.failure = null;
    this.config = null;
    const draft = (caller && load<Draft | null>(draftKey(caller, target), null)) || {};
    this.query = typeof draft.query === 'string' ? draft.query : '';
    this.variables = typeof draft.variables === 'string' ? draft.variables : '';
    this.operationName = typeof draft.operation === 'string' ? draft.operation : null;
    void this.loadSchema();
  }

  /** Read the API schema and the configuration again, as after a new version. */
  async loadSchema() {
    const target = this.target;
    this.schema = { status: 'loading' };
    if (!target) return;
    const owns = this.#runs.claim('schema');
    const signal = this.#runs.signal('schema');
    // the configuration only labels the page, so the schema shows without it
    void graphqlConfig(target, undefined, signal)
      .then((c) => {
        if (owns()) this.config = c;
      })
      .catch(() => {});
    try {
      const sdl = await graphqlSchema(target, signal);
      if (!owns()) return;
      if (sdl === null) {
        this.schema = { status: 'missing' };
        return;
      }
      const api = parseSchema(sdl);
      this.schema = { status: 'ready', sdl, api };
      if (!this.query.trim()) {
        const first = firstDocument(api);
        if (first) this.use(first);
      }
    } catch (e) {
      if (owns() && !isAbort(e)) this.schema = { status: 'error', error: errorMessage(e) };
    }
  }

  /** Put a document in the editors. */
  use(d: { query: string; variables: string }) {
    this.query = d.query;
    this.variables = d.variables;
    this.operationName = null;
    this.persist();
  }

  persist() {
    if (this.target && this.#caller)
      save(draftKey(this.#caller, this.target), {
        query: this.query,
        variables: this.variables,
        operation: this.operationName,
      } satisfies Draft);
  }

  /** Run the chosen operation, a mutation on the condition that the head is `revision`. */
  async run(revision?: Revision): Promise<Shown | null> {
    const operation = this.operation;
    if (this.running || !this.target) return null;
    if (this.problem || !operation) {
      this.failure = this.problem;
      return null;
    }
    const target = this.target;
    const req = this.request;
    const owns = this.#runs.claim('run');
    const signal = this.#runs.signal('run');
    this.running = true;
    this.#kind = operation.kind;
    this.failure = null;
    try {
      const a = await runGraphql(target, req, {
        reasoning: this.reads,
        explain: this.explain,
        revision,
        signal,
      });
      if (!owns()) return null;
      return (this.answer = { ...a, operation, target });
    } catch (e) {
      if (!owns()) return null;
      this.answer = null;
      const lost = operation.kind === 'mutation' && uncertain(e);
      this.failure = `${errorMessage(e)}${lost ? '. The mutation may have been committed. Check the history before running it again.' : ''}`;
      return null;
    } finally {
      if (owns()) this.running = false;
    }
  }

  /** Stop waiting. The server cancels a read, and a mutation that has not committed. */
  stop() {
    if (!this.running) return;
    const mutation = this.#kind === 'mutation';
    // the new claim retires the request, whose reply is then dropped
    this.#runs.claim('run');
    this.running = false;
    this.failure = mutation
      ? 'Stopped. The mutation may have been committed before it stopped. Check the history before running it again.'
      : 'Stopped.';
  }

  destroy() {
    this.#runs.abortAll();
  }
}
