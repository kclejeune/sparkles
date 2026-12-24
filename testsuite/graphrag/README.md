# GraphRAG evaluation

`scripts/eval-graphrag` runs the acceptance examples of
[C22](../../docs/specs/C22-graph-rag-community-summaries.md) that need a real model, and the
evaluation of its §9 with Anthropic, OpenAI and Gemini models. Each provider has its own
loopback proxy and append-only ledger from `scripts/eval-ask-anthropic`, which
[the Ask evaluation](../ask/README.md#the-cost-cap) describes, so only the proxy reads the
key and every request is reserved against the cap before it leaves.

## Phases

The `acceptance` phase builds reports for two clusters of ten people joined by one edge and
checks A1, A3, A4 and A8 on them. A1 checks that every cited fact lies inside its
community. A community's facts are its members' facts, so a fact lies inside when its
subject is a member, and the result counts apart the cited edges that lead to the other
cluster. A3 adds one fact and checks that a refresh keeps both communities and writes
nothing. A4 adds seven more and checks that the refresh rewrites exactly one report, which
revises the old one. A manual refresh compares digests when it runs, so the result records
whether `status` showed the report stale beforehand rather than requiring it. A8 sets `tokensPerBuild` just above one report's reservation and checks
that the build stops with a community pending. On the demo graph it checks A6, a global
question classified `global` whose answer carries point markers, each resolving to a point
whose findings cite facts or child findings, and A7, which answers in local mode without
reviewed reports, a clarification asked by the draft counting as local, and from reviewed reports alone once three are marked reviewed.

The `generate` phase describes the selected graph from its classes, properties and labels and
asks the generator model for five users, three tasks for each and two global questions for
each task, as Edge et al. do. The questions are checked and kept in `questions.json`.

The `evaluate` phase answers every question of `questions.json` four ways by default. Ask answers in
local mode. A text baseline retrieves the eight best paragraphs of the documents of
`testsuite/ingest/sample.json` with BM25 and has the answering model answer from them.
Global answering runs on a build with `levels` 0, which keeps only the coarsest level, and
on a build with `levels` 3, where Ask reads the finest level with at most 100 reports. The
report lists the levels each mode answered from. The judge model
compares every pair of answers in both orders on comprehensiveness, diversity, empowerment
and directness, without citation markers, and the report gives each pair's win rate with a
95% bootstrap interval over questions and the share of judgements that agree when the order
is swapped. The phase also measures the classification of §7.1 on the global questions and
a fixed sample of answerable local questions in `auto` mode, where an Ask that never chose a
scope, because it stopped at a mention clarification before the draft or at an error, counts as
unclassified. A clarification that the draft asks keeps the scope the draft chose.

The harness checks the citations of every global answer. A sentence takes the
markers that follow it. Each marker must name one point in
`summary.citations`. Ask accepts `[ 1 ] [ 2 ]` and ignores comma lists such as `[1, 2]`.
The harness resolves each point through child findings to its facts and checks each
fact against the projection. The judge rates the claim against that evidence, with
missing facts marked as absent. A claim is valid when the judge finds it supported
and every fact behind it exists. A reply that does not give exactly one verdict per
claim is asked once more and otherwise counted as incomplete. The phase
also records latency and build tokens, and it refuses a questions file without a global
question before any paid request. The demo graph is
`testsuite/ask/org.ttl` with the gold facts of the labelled sample folded in, as if the
documents had been ingested without error.

The summary also measures the byte bound of §3.5. For every community request it compares
the input tokens the provider reported with the request's serialized size plus the default
allowances.

## Running

```
python3 -I -B -m unittest discover -s testsuite/graphrag -p 'test_*.py'
SPARKLES_BINARY=/ABSOLUTE/sparkles python3 -I -B -m unittest discover -s testsuite/graphrag
scripts/eval-graphrag --run RUN.json --dry-run
fnox exec -- scripts/eval-graphrag --run RUN.json --phase acceptance
```

The run file holds the binary and its SHA256, the ledger, the output directory, the cap and
the carryover, the answering, judge and generator models, the effort, the output limit, the
context window, the Ask deadline, the questions file, the number of local questions, the
phases, and prior costs for a local Ask, a global Ask, a direct model call and a build
request. The judge must be a different model from the answering one. Before each block the
harness projects its cost from the priors and the request counts of the builds' own
estimates, times `projectionMargin`, and stops when that passes what the cap leaves. The
evaluation admits both of its builds together with its answers and judgements. `--dry-run` answers
every request with an instance of its JSON schema from a local fake and reads no key.

## Models and spending limits

Each run selects one combination of models. A sweep uses a fresh `out` directory for
each combination and reuses the same ledger for each provider across runs.
`buildModel` writes the community reports and defaults to `answerModel`.
`answerModel` handles drafts, repairs, local and global answers and the document baseline.
`generatorModel` proposes questions. `judgeModel` compares answers and checks claims.
The judge can use another provider. The proxy infers the provider from the
[model lists](../ask/eval_support/proxy.py).

A single provider can use the original top-level `ledger`, `localCapNanodollars` and
`carryover` fields. A run with several providers replaces those fields with
`providers`. The following fragment illustrates the model and wallet fields.
Each ledger lives in a separate directory. One billion nanodollars equals one US dollar.

```json
{
  "buildModel": "gemini-4-hydrogen",
  "answerModel": "gpt-6-luna",
  "judgeModel": "claude-opus-5-6",
  "generatorModel": "claude-sonnet-5-6",
  "providers": {
    "gemini": {
      "ledger": "/absolute/gemini/ledger.jsonl",
      "localCapNanodollars": 1000000000,
      "carryover": {"name": "fresh", "nanodollars": 0}
    },
    "openai": {
      "ledger": "/absolute/openai/ledger.jsonl",
      "localCapNanodollars": 1000000000,
      "carryover": {"name": "fresh", "nanodollars": 0}
    },
    "anthropic": {
      "ledger": "/absolute/anthropic/ledger.jsonl",
      "localCapNanodollars": 1000000000,
      "carryover": {"name": "fresh", "nanodollars": 0}
    }
  }
}
```

Runs that include OpenAI or Gemini require a non-null `effort`, such as `"medium"`.
The harness checks this before preflight. Only providers used by selected phases
run preflight. The harness reads
`ANTHROPIC_API_KEY`, `OPENAI_API_KEY` or `GEMINI_API_KEY` for those providers.
Child processes receive only short-lived loopback tokens. The harness sums the
projected costs of roles sharing a provider before checking its remaining balance.
Each proxy reserves each request independently. The summary records `ledgers` by
provider and retains `ledger` for single-provider runs.

## Other datasets

Without `dataset`, the harness uses the organisation graph and sample documents.
The acceptance examples always use their original fixtures. For generation and
evaluation, `dataset.files` accepts one path or a list of Turtle, TriG, N-Triples
or N-Quads paths. Paths are absolute or relative to the repository root.
For example, the following fragment combines Ask packs.

```json
{
  "dataset": {
    "files": [
      "testsuite/memory/agent-memory/ontology/v1/ops-memory.ttl",
      "testsuite/memory/agent-memory/data/entities.ttl",
      "testsuite/memory/agent-memory/data/claims-dataset.trig",
      "testsuite/ask/packs/agent-context.trig",
      "testsuite/ask/packs/software-sbom.ttl",
      "testsuite/ask/packs/bio-kg.ttl",
      "testsuite/ask/packs/cyber-cti.trig",
      "testsuite/ask/packs/ecommerce-stress.ttl",
      "testsuite/ask/packs/multi-domain-bridges.trig"
    ],
    "localQuestionsFile": "testsuite/ask/packs/multi-domain-combined.json"
  },
  "phases": ["generate", "evaluate"]
}
```

The harness keeps the input graphs and copies their union into `urn:g:org` for report
building and fact checks. Custom datasets use a minimum community size of two.
Omitting `questions` runs evaluation on the preceding generation phase's global
questions. A separate run can reuse its saved questions file.
`localQuestionsFile` supplies up to `localQuestions` cases of kind `answerable` or
`local`. The sample size defaults to 20 for custom datasets. Without the file, the run has no local controls. The optional `documentsFile`
uses the `documents` list in the ingest sample format. Without it the run skips
BM25 and judges the three remaining pairs in both orders.

## Reading the summary

`classification.byScope` reports precision and recall separately for local and global
routing. Unclassified cases count against recall. A zero denominator produces
`null`. For each global mode, `crossCommunityCoverage` counts the share of global
answers with verified facts from at least two distinct communities, following child
findings to the communities that cite those facts. `claimSupportRate` divides fully
supported claims by all sentences, including those with missing evidence or an
incomplete judgement. `promptCache` counts requests with reported usage, requests
with a cache read, input tokens and read tokens per model, including preflight.
A dry run exercises the protocols and accounting with synthetic usage.
