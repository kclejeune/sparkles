# spargebra 0.4.8, patched

This is [spargebra](https://crates.io/crates/spargebra) 0.4.8 from the Oxigraph project
(<https://github.com/oxigraph/oxigraph>, `lib/spargebra`), copyright the Oxigraph
developers, dual-licensed under MIT or Apache-2.0 (as stated in its `Cargo.toml`). It is
used through `[patch.crates-io]` in the workspace `Cargo.toml`.

The vendored release is 0.4.8. Its arithmetic associativity and OPTIONAL filter
translation include the upstream fixes described below. The remaining changes are
Sparkles patches, all in `src/parser.rs` unless noted. Upstream 0.4.8
requires `oxrdf = "=0.3.5"`, which fixes numeric token slicing in nested triple terms.
The copy requires `oxrdf = "=0.3.6"` instead, whose sources are identical to those of
0.3.5, since the patched `oxrdfxml` 0.2.6 and `oxrdfio` 0.2.8 require that release.
The workspace pins this package exactly so a later registry release cannot bypass
these patches.

- **Left-associative arithmetic, supplied by upstream 0.4.8.** `AdditiveExpression`
  and `MultiplicativeExpression`
  parse left-associatively, as SPARQL 1.1 §17.3 and the grammar's `( '+' … | '-' … )*`
  require. 0.4.7 parsed them right-associatively, so `1 - 2 - 3` evaluated to `2` instead
  of `-4`, `10 - 2 + 3` to `5` instead of `11` and `12 / 2 * 3` to `2` instead of `18`.
  The multiplicative operands are also `UnaryExpression`s, as in the grammar.

- **Case-insensitive boolean keywords.** `BooleanLiteral` matches `true` / `false`
  case-insensitively, like every other keyword except `a` (SPARQL 1.1 §19.8, grammar
  notes). 0.4.7 rejected `TRUE` and `False`. A prefixed name such as `TRUE:x` is still a
  prefixed name.

- **Longest match for `<`.** In `RelationalExpression`, `<` and `<=` are operators only
  where the input from the `<` on does not form an `IRIREF` token (SPARQL 1.1 §19.8: "When
  tokenizing the input and choosing grammar rules, the longest match is chosen"; `IRIREF`
  is rule [139]). 0.4.7 accepted `FILTER(?x<?a&&?b>?y)` as `?x < ?a && ?b > ?y`; it is
  `?x <?a&&?b> ?y`, a syntax error. With whitespace (`?x < ?a && ?b > ?y`), or without a
  closing `>`, nothing changes. The lookahead uses the grammar's `IRIREF` character class
  (plus `\u` / `\U` escapes, §19.2) rather than the parser's more lenient `IRIREF` rule.

- **FILTER scope in OPTIONAL, supplied by upstream 0.4.8.** Only the FILTERs written
  directly in an `OPTIONAL` group
  become the `LeftJoin` expression (SPARQL 1.1 §18.2.2.6, with §18.2.2.7 "Filters of
  Group"; SPARQL 1.2 §18.3.2.7–8). A group now yields its pattern and its own filter
  conjunction separately (`GroupGraphPatternWithFilters`). 0.4.7 looked at the already
  simplified pattern, so `OPTIONAL { { P FILTER(e) } }` (a group whose single element is a
  group with a filter) became `LeftJoin(G, P, e)`, letting `e` see the left-hand side's
  bindings. The simplification of `Join(Z, A)` to `A` (§18.2.2.8) happens after the
  translation, so this must be `LeftJoin(G, Filter(e, P), true)`: the filter only sees
  `P`'s bindings (the W3C test `dawg-optional-filter-005-not-simplified`). In
  `src/algebra.rs`, the SPARQL serialization of such a `LeftJoin` writes the right-hand
  side in its own group, so it parses back to the same algebra.

- **SELECT expressions see earlier aliases.** In `build_select`, a variable bound by
  `(expr AS ?v)` is in scope for the SELECT expressions after it (SPARQL 1.2 §16.1.2: "The
  scoping for (expr AS v) applies immediately"; §18.3.4.4 builds the chain of `Extend`s in
  order). 0.4.7 checked every expression of an aggregating query against the variables
  of the grouped pattern only, so `SELECT (COUNT(?v) AS ?c) (?c + 1 AS ?d)` was rejected
  as using an unbound variable. Using an alias before it is defined, or assigning it
  twice, is still an error.

- **No nested aggregates.** An aggregate whose argument contains an aggregate is a syntax
  error (SPARQL 1.2 §19.7, grammar notes: "The expression argument of an aggregate
  function cannot contain an aggregate function"). 0.4.7 accepted
  `COUNT(COUNT(*))`. The check is in `ParserState::new_aggregation`: an aggregate parsed
  inside the argument has already been replaced by the fresh variable registered for it
  at the current query level, so the argument mentions one of those variables. EXISTS
  patterns inside the argument are not searched, and subqueries have their own level.

- **Triple term subjects.** In expressions, the subject of `<<( … )>>` is an IRI or a
  variable (SPARQL 1.2 §19.7, rule [138] `ExprTripleTermSubject ::= iri | Var`), and in
  VALUES data an IRI (rule [123] `TripleTermDataSubject ::= iri`). 0.4.7 accepted a
  literal or a nested triple term as the subject in an expression
  (`BIND(<<( "l" :q :z )>> AS ?x)`), and enforced the VALUES restriction in a semantic
  action instead of the grammar. Triple terms in graph patterns (rule [120]) are
  unchanged.

- **Custom aggregates with DISTINCT.** In `iriOrFunction`, an IRI is a plain IRI only
  when no `(` follows it. 0.4.7 read the IRI of `ex:agg(DISTINCT ?x)` as a complete
  primary expression once `(DISTINCT ?x)` failed to parse as an argument list, so the
  `Aggregate` rule's custom `DISTINCT` form (registered with
  `with_custom_aggregate_function`) could never match and the query was a syntax error.

- **Jena ARQ's aggregate keywords.** The `Aggregate` rule accepts the keywords of ARQ's
  syntax extension, `MEDIAN`, `MODE`, `STDEV`, `STDEV_SAMP`, `STDEV_POP`, `VARIANCE`,
  `VAR_SAMP` and `VAR_POP`, case-insensitively and with an optional `DISTINCT`, as in
  ARQ's grammar (`jena-arq/Grammar/main.jj`). Each parses to
  `AggregateFunction::Custom` with an IRI in ARQ's aggregate namespace,
  `http://jena.apache.org/ARQ/function/aggregate#` (`ARQ_AGGREGATE_NAMESPACE` and
  `ARQ_AGGREGATE_KEYWORDS` in `src/algebra.rs`), so `MEDIAN(?x)` is
  `Custom(<…aggregate#median>)` whether or not that IRI is registered. ARQ's explicit form
  `AGG iri(DISTINCT? expr, …)` is a custom aggregate call with any IRI. `AGG` must be followed
  by whitespace, a comment or `<`, so that a prefixed name such as `agg:f` is still a
  prefixed name. As in ARQ's `ArgList`, zero or several arguments may follow `AGG iri`.
  Such a call is the new `AggregateExpression::Call { name, args, distinct }`, and a call
  with one argument stays a `FunctionCall`. `DISTINCT` needs at least one argument. In `src/algebra.rs`, the SPARQL serialization of
  such a custom aggregate writes the keyword (`MEDIAN(?x)`) rather than the IRI, because
  ARQ reads `MEDIAN` and `MODE` only as keywords. ARQ's `GROUP_CONCAT(… ; ORDER BY …)` is
  not added, because ARQ parses it only to fail with "not implemented" and SPARQL 1.2 does
  not have it.

- **A switch for ARQ's syntax.** `SparqlParser::with_arq_syntax(bool)` accepts Jena
  ARQ's syntax extensions (the default, as Fuseki parses with ARQ's syntax) or rejects
  them. Every ARQ-only rule has the guard rule `arq()`, which fails when they are off,
  so that the text is a syntax error. The aggregate keywords and `AGG` above are
  behind it, and so are the forms below. Spec
  [G06](../../docs/specs/G06-arq-query-extensions.md) has the design.

- **`LATERAL`.** The workspace turns on spargebra's own `sep-0006` feature, whose
  `LATERAL { … }` element, `GraphPattern::Lateral` and check that the right side does
  not assign a variable in scope on the left are 0.4.7's. `LateralGraphPattern` gains
  the `arq()` guard.

- **Path ranges.** `PathElt_op` accepts ARQ's `PathMod` braces, `p{n}`, `p{n,m}`,
  `p{n,}`, `p{,m}`, `p{*}` and `p{+}`, as the new path expression
  `PropertyPathExpression::Range { path, min, max }` (`{,m}` is `min` 0, `{*}` is
  `{0,}` and `{+}` is `{1,}`). `p{n,m}` with `n > m` is a syntax error. In
  `src/algebra.rs` the SPARQL form writes `{0,}` as `{*}`, because Jena evaluates
  `{0,}` as `{+}`, and the SSE form is Jena's `(pathN n p)`, `(pathN* p)` and
  `(mod min max p)`, with `_` for no maximum.

- **CONSTRUCT templates with `GRAPH`.** `ConstructTemplate` and the body of
  `CONSTRUCT WHERE` read ARQ's TriG-like `ConstructQuads`: triples, `GRAPH g { … }`
  blocks (`g` an IRI, a variable or a blank node) and bare `{ … }` blocks, whose triples
  join the default graph's. `Query::Construct` gains `graph_templates`, a list of
  `GraphTemplate { name, triples }` (in `src/query.rs`, with its SPARQL and SSE forms).
  The pattern of `CONSTRUCT WHERE` joins a `GRAPH` group per block, and a blank-node
  name is an error there.

- **`LET`, `UNFOLD` and `FOLD`.** ARQ's `Assignment` element, `LET (?v := expr)`, is
  the new pattern `GraphPattern::Assign { inner, variable, expression }`. Unlike `BIND`
  it may assign a variable that is in scope, as ARQ's `SyntaxVarScope` allows. ARQ's
  `Unfold` element, `UNFOLD(expr AS ?v)` and `UNFOLD(expr AS ?v, ?w)`, is
  `GraphPattern::Unfold { inner, expression, variable, second }`, and neither variable
  may be in scope (ARQ's `checkUNFOLD`). The aggregate `FOLD(DISTINCT? expr (, expr)?
  (ORDER BY OrderCondition+)?)` is `AggregateExpression::Fold { expr, value, distinct,
  order }`, and the check against nested aggregates covers all its expressions. The
  three are behind the `arq()` guard. In `src/algebra.rs` their SPARQL forms are
  `LET(?v := e)`, `UNFOLD(e AS ?v, ?w)` and `FOLD(e, f ORDER BY …)`, and their SSE forms
  are Jena's `(assign ((?v e)) …)`, `(unfold (e ?v ?w) …)` and `(fold e f (order …))`.

- **`SEMIJOIN`, `ANTIJOIN` and the path forms.** ARQ's `SemiJoinGraphPattern` and
  `AntiJoinGraphPattern` elements are `GraphPattern::SemiJoin { left, right }` and
  `GraphPattern::AntiJoin { left, right }`, whose in-scope variables are those of
  `left`. ARQ's path primaries `distinct(path)`, `multi(path)` and `shortest(path)` are
  `PropertyPathExpression::Distinct`, `Multi` and `Shortest`, and ARQ's `^` between two
  path elements (`:p^:q`) is the sequence with the second one inverted (`:p/^:q`). All
  are behind the `arq()` guard, and the SSE forms are Jena's `(semijoin …)`,
  `(antijoin …)`, `(distinct …)`, `(multi …)` and `(shortest …)`.

- **`EXISTS { … }` and `NOT EXISTS { … }` as group elements.** ARQ's `ExistsElt` and
  `NotExistsElt` are parsed behind the `arq()` guard into a `GraphPattern::Filter` whose
  expression is the `EXISTS` test and whose inner pattern is the group's elements before
  it, so the test does not see variables that later elements bind. Neighbouring elements
  share one filter. Those that end the group join the group's FILTER expression, which
  in an OPTIONAL is the condition of the `LeftJoin`, as in ARQ.

- **Braces around a filter before other elements** (`src/algebra.rs`). A FILTER written
  directly in a group tests the whole group, so `Display` for `GraphPattern` now writes a
  filter that comes before another element as `{ P FILTER(e) } Q`. Upstream writes
  `P FILTER(e) Q`, which parses back as a filter over both patterns. A filter before
  `BIND`, `LET` or `UNFOLD` gets the braces only when it reads the variable that the
  element assigns, and a filter in the left spine of an OPTIONAL's pattern gets them so
  that it does not become the condition of the OPTIONAL. The text sent to a `SERVICE`
  endpoint is written this way.

- **A nesting limit.** `SparqlParser::parse_query` and `parse_update` first scan the text
  once, without recursion (`src/nesting.rs`, called from `too_deep`). They refuse a text
  whose brackets nest deeper than `nesting::MAX_NESTING` (256) or whose algebra could
  nest deeper than `nesting::MAX_DEPTH` (1024), with an error written like peg's,
  `error at LINE:COLUMN: nested deeper than 256 levels`. The parser recurses once per
  bracket and overflows a 2 MiB thread stack at a few hundred to a few thousand levels.
  The chains it builds in loops (`a || b || …`, the OPTIONALs of a group, the steps of a
  path, the IRIs after `DESCRIBE`) nest in the algebra, and walking or dropping a chain
  tens of thousands long overflows the stack too. The scan counts the `^` steps of a path
  inside parentheses as well, because the parser nests `a^b^c` once per step. It follows
  the position in a triple, so that each further object of a property path
  (`?s <p>* 1, 2, 3`) counts once per step of the path, as `build_bgp` joins one path
  pattern for each, and the objects of a plain predicate count nothing. A stack
  overflow aborts the process, and every caller in Sparkles, the formatter included,
  parses untrusted text. This is not a fix for upstream but a guard Sparkles needs: when
  this copy is dropped, the check must move to the callers. `nesting::scan` runs the same
  bounded scan for a caller that needs the depth before it parses. It also counts the
  tokens that the parser copies for object lists, predicate lists and reifiers, so that a
  caller can charge a path or a triple term that is repeated whole.

- **Parentheses around arithmetic operands** (`src/algebra.rs`). `Display` for `Expression`
  puts an operand of `+`, `-`, `*`, `/`, a unary sign or `!` in parentheses when its
  operator binds less tightly than its place in the grammar needs. 0.4.8 writes
  `(?v + 1) * 2` as `?v + 1 * 2`, `?a - (?b - ?c)` as `?a - ?b - ?c` and `-(-?a)` as
  `--?a`. `SERVICE` sends this text, so the remote endpoint computed another value or
  refused the query. Chains that associate to the left stay without parentheses, which
  keeps them below the bracket limit of an endpoint.

- **A set for the selected variables.** `build_select` tests whether a variable is
  already selected through `add_var`, which scans the list of selected variables while it
  holds fewer than 32 and keeps a hash set of them from then on. 0.4.7 scanned the whole
  list for each variable, so a `SELECT` of thousands of variables, or a `SELECT *` over a
  pattern with thousands of variables, took time with the square of their number. The
  duplicate error, its text and the order of the variables are unchanged. The change is
  for speed only, for basic graph patterns at the plan limit.

The 0.4.8 port uses upstream's arithmetic rules and retains the equivalent
OPTIONAL group-filter translation under upstream's `GroupGraphPatternWithFilters`
name. `src/algebra.rs` still preserves nested FILTER scope when serializing a
LeftJoin. All other local grammar extensions, query and algebra variants, nesting
checks and selected-variable tracking are retained.

The shared custom aggregate registry is also local. `SparqlParser` stores registered
IRIs in an `Arc<HashSet<NamedNode>>` and `with_custom_aggregate_functions` accepts a
shared registry, avoiding a copy on each parser construction. Registration through
`with_custom_aggregate_function` keeps copy-on-write behavior.

Four further local helpers support bounded query parsing and standalone fragment
validation:

- **`SparqlSyntaxError::is_too_deep`.** Reports whether an error came from the nesting
  and depth pre-scan (`SparqlSyntaxErrorKind::TooDeep`), so callers such as SPIN
  dual-form translation can propagate limit refusals instead of treating them as
  ordinary syntax errors.

- **`SparqlParser::with_max_resolved_iri_bytes` and `SparqlSyntaxError::is_resolved_iri_limit_exceeded`.**
  Enforces a cumulative byte budget on resolved IRIs directly inside `ParserState` across
  `BASE` / `PREFIX` declarations, `IRIREF`s, and `PrefixedName` expansions (`PNAME_LN` and
  bare `PNAME_NS`) before allocating each resolved IRI string or calling
  `base_iri.resolve_into`. Escaped `IRIREF`s measure decoded length, scheme presence, and
  leading delimiter bytes without allocation before admission (an admitted escaped relative
  `IRIREF` allocates only its bounded decoded scratch buffer before `resolve_into`), and
  relative IRI bounds are computed in O(1) from `oxiri`'s cached component slices only when
  a budget is configured. Once exceeded, the limit latches on `ParserState` so PEG
  backtracking cannot mask or allocate past it, and `parse_query` / `parse_update` return
  `SparqlSyntaxErrorKind::ResolvedIriLimitExceeded`. Because enforcement runs inside the
  actual parser rules, compact zero-whitespace forms (`PREFIXp:<ns/>`, `FILTERp:f(?x)`,
  `?this ap:C`, `VALUES ?x { truetruetruetruep:a0 UNDEFp:a1 }`) and short-prefix shadowing
  cannot diverge from parser resolution.

- **`SparqlParser::with_placeholder_prefix`.** Registers synthetic placeholder prefixes
  for standalone fragment validation when real prefix declarations are not yet known.
  Single-argument calls written with a synthetic prefixed name are admitted as potential
  custom aggregates in grouped `SELECT` projections, with or without `DISTINCT`, while
  zero- and multi-argument scalar calls keep argument-based variable binding checks and
  explicit `<IRI>` calls and prefixes redeclared in the query prologue keep strict
  validation. A synthetic prefixed call using `DISTINCT` also fixes that synthetic
  prefixed name as an aggregate across the parse so nested calls to the same prefixed
  name (including across sibling and nested subselects in either order) are rejected across
  `SELECT` projections, `HAVING`, `ORDER BY`, and bare `FunctionCall` constraints without
  affecting explicit `<IRI>` calls, and parser context stacks unwind across failed PEG
  alternatives. When a synthetic placeholder prefix starting with `a` (such as `ap` or `a`)
  is registered alongside its stripped suffix (`p` or `""`), verb+object rules fall back to
  the compact `a` (`rdf:type`) verb only when that prefix remains synthetic and the two-term
  `Verb ObjectList` parse fails, so both `?s ap:C .` and `?s ap:p ?o .` validate in
  standalone mode without changing behavior for declared prefixes.

- **Bounded `BASE` IRI resolution.** `ParserState::parse_iriref` parses absolute IRI
  references directly with `Iri::parse` instead of routing them through
  `base_iri.resolve`, and resolves relative references through `base_iri.resolve_into`
  into a fresh `String`. This avoids retaining `base_iri.len()` excess capacity in every
  parsed `NamedNode` when a query declares a long `BASE`.

- **`SparqlParser::with_leading_values`.** Seeds the outermost WHERE group of a query,
  and the WHERE group of each `DELETE`/`INSERT` operation of an update, with `VALUES`
  blocks before its first triples, which is where a `VALUES` block written first in the
  group goes. Sparkles binds a stored query's list parameters this way. The seed is a
  rule argument (`WhereClause(seed)`, `GroupGraphPattern_seeded`,
  `GroupGraphPatternSub(seed)`) that only the top-level query rules and `Modify` set, so
  subqueries, nested groups and `EXISTS` patterns never get it, and a failed PEG
  alternative cannot misplace it. A WHERE group that is one subquery, `CONSTRUCT WHERE`,
  `DELETE WHERE` and `DESCRIBE` without WHERE join the blocks with their whole pattern.
  The algebra cannot place the blocks after parsing, because a nested group is lowered
  into the same `Join`, `LeftJoin`, `Minus` and `Extend` operators as its enclosing
  group, and a `SELECT *` projection is fixed before then.

- **Update serialization that parses back.** In `src/update.rs`, the SPARQL form of
  `GraphUpdateOperation::DeleteInsert` writes `DELETE { }` when both templates are empty,
  because an update operation needs one of the two clauses. It writes the dataset of
  `WITH <g>` (one default graph and `named: None`) as `WITH <g>`. 0.4.8 wrote
  `USING <g>`, which parses back with no named graphs, so a `GRAPH ?x` in the WHERE clause
  matched nothing.

Five smaller changes complete the list:

- **Hexadecimal digits in escapes.** `read_hex_char` requires a hexadecimal digit in every
  position of `\uXXXX` and `\UXXXXXXXX`. Upstream passes the text to `from_str_radix`, which
  also accepts a leading `+`. The error for an IRI that ends with a backslash now shows the
  backslash.

- **One parse of the shared arguments.** `REGEX`, `SUBSTR`, `REPLACE` and `GROUP_CONCAT`
  read their optional last argument after the shared ones. Upstream has one alternative per
  number of arguments, so a call without the optional argument parses the others twice, and
  nested calls double the work at each level.

- **Custom aggregates in SPARQL text** (`src/algebra.rs`). `Display` writes a custom
  aggregate that has no ARQ keyword as `AGG <iri>(…)`, which parses back without a
  registration. The IRIs in `BUILT_IN_AGGREGATE_IRIS` keep the form `<iri>(…)`.

- **SSE of ASK** (`src/query.rs`). `fmt_sse_without_ask_projection` leaves out the
  projection that the parser adds to an `ASK` query.

- **Links in `README.md`.** The two license links point to the Oxigraph repository, since
  the relative paths do not exist here.

## Review of the patches

The copy was compared with the `spargebra-0.4.8.crate` archive from crates.io on 2026-12-25.
The archive's SHA-256 digest is
`43d5fd4ba16eea5586aa54227ca2c0a394794a0f82e39c6c98a57cc6877f0230`.

- The differences are in `README.md`, `src/algebra.rs`, `src/lib.rs`, `src/parser.rs` and
  `src/query.rs`, and `src/nesting.rs` is new. `Cargo.toml` differs only in the required
  release of `oxrdf`, so the patches add no dependency, feature or build script. The archive's `Cargo.lock`, `Cargo.toml.orig` and
  `.cargo_vcs_info.json` are left out.
- Each difference has an entry in this file. The review added the entries for the five
  smaller changes above.
- The patches contain no `unsafe` code and no file, network, process or environment access.
- The nesting scan reads the text once without recursion, and it runs before the parser. The
  recursive helpers that the patches add walk expressions whose depth that scan has bounded.
- The RustSec database has no advisory for `spargebra`. The later release 0.4.9 changes only
  its dependency versions, so the copy misses no upstream fix.

Drop this copy once a spargebra release supplies the remaining fixes and extensions,
with the nesting check retained in Sparkles callers if upstream does not provide it.

The query SSE formatter accepts a caller-supplied formatter in `src/query.rs`. The QL
rewriter uses it to size and admit its working copy before allocating it.
