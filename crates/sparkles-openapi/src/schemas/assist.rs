//! The bodies of spec C18 and C19: model providers, asking, explaining, ingestion,
//! agent memory, review inbox, layered settings and GraphRAG.

use super::*;

pub(super) fn put_all(put: &mut dyn FnMut(&str, J)) {
    models(put);
    tools(put);
    temporal(put);
    memory(put);
    asking(put);
    explaining(put);
    ingestion(put);
    maintenance(put);
    graphrag(put);
    super::evidence::put_all(put);
    super::jobs::put_all(put);
}

fn temporal(put: &mut dyn FnMut(&str, J)) {
    let anchor = "temporal-select";
    put_closed! { put, "TemporalCandidate", "The installed SELECT and its exact version digest.", anchor => {
        *"name": string(), *"version": int1(), *"digest": string(),
    }};
    put(
        "TemporalVerdictPolicy",
        one_of([
            string_enum(&["definiteOnly", "definiteOrPossible", "includeUnknown"]),
            closed_schema! { *"outsideOnly": closed_schema! { *"include_unknown": boolean() } },
        ]),
    );
    let request = closed_schema! {
        *"datasetId": uuid(), *"branchId": uuid(),
        *"at": string() => "The recorded state, such as head, commit:42, time:T or snapshot:name.",
        *"profile": int1(), *"candidate": sref("TemporalCandidate"),
        "parameters": map_of(any()),
        "validAt": or_null(date_time()),
        "validBetween": or_null(array(date_time()).min_items(2).max_items(2)),
        "verdictPolicy": or_null(sref("TemporalVerdictPolicy")),
    };
    put(
        "TemporalSelectRequest",
        request
            .extra(
                "oneOf",
                json!([
                    obj_schema! { *"validAt": date_time() },
                    obj_schema! { *"validBetween": array(date_time()).min_items(2).max_items(2) },
                ]),
            )
            .doc("Exactly one valid-time selector must be non-null.", anchor),
    );
    put_closed! { put, "TemporalHeader", "The first frame pins the read and the normalized selection in Unix milliseconds.", anchor => {
        *"datasetId": uuid(), *"branchId": uuid(), *"commit": int0(),
        *"profile": int1(), *"profileDigest": string(),
        *"candidate": sref("TemporalCandidate"), *"candidateDigest": string(),
        *"validTime": one_of([
            closed_schema! { *"kind": str_const("at"), *"instant_ms": int() },
            closed_schema! { *"kind": str_const("between"), *"start_ms": int(), *"end_ms": int() },
        ]),
        *"verdictPolicy": or_null(sref("TemporalVerdictPolicy")),
    }};
    put_closed! { put, "TemporalRow", "A candidate solution with the visible temporal verdict.", anchor => {
        *"bindings": map_of(or_null(string())) => "RDF terms in text form by variable name, with null for unbound variables.",
        *"temporalVerdict": string_enum(&["definite", "possible", "unknown", "outside"]),
        *"sourceRevision": or_null(uri()), *"interval": or_null(uri()),
        *"reason": or_null(string_enum(&["claim-not-iri", "conflicting-metadata"])),
    }};
    put_closed! { put, "TemporalError", "A final error frame means the preceding rows are incomplete.", anchor => {
        *"status": int_range(400, 599), *"error": sref("Error"),
    }};
    put(
        "TemporalFrame",
        one_of([
            sref("TemporalHeader"),
            sref("TemporalRow"),
            sref("TemporalError"),
        ]),
    );
}

fn role_map(pair: J) -> J {
    let mut roles = Map::new();
    for (r, _, _) in super::model_settings::MODEL_ROLES {
        roles.insert(r.into(), array(pair.clone()));
    }
    type_schema("object").extra("properties", J::Object(roles))
}

fn explaining(put: &mut dyn FnMut(&str, J)) {
    let a = "explaining-a-query";
    put_closed! { put, "ExplainRequest", "A query to explain.", a => {
        *"query": string() => "Any query form. An update is refused with `not-a-query`.",
        "profile": string_enum(&["estimate", "run", "given"]) => "`estimate`, the default, plans without running. `run` runs the query read-only as the caller and counts its rows without returning them. `given` explains `plan`.",
        "plan": one_of([sref("PlanNode"), sref("CursorPlan")]) => "With `profile: \"given\"`, the plan the client received, at most 10,000 nodes and 2 MiB.",
        "commit": int() => "With `profile: \"given\"`, the commit of that plan.",
        "error": any_object("With `profile: \"given\"`, the error body of the run that stopped, which names the budget."),
        "describe": boolean() => "Whether to call the `explain` role. `true` by default when the dataset enables `explain`.",
        "timeoutSeconds": num() => "The deadline of a run, 30 by default.",
        "at": any() => "A commit or time to read, as for `/{ds}/sparql`.",
        "branch": string(),
        "reasoning": boolean(),
    }};
    let note = obj_schema! {
        *"node": or_null(string()),
        *"code": string(),
        *"severity": string_enum(&["high", "warning", "info"]),
        *"text": string(),
        *"source": string_enum(&["explain", "planner", "lint", "schema", "model"]),
        "range": any_object("The editor range of a lint finding that names no node."),
    };
    let sentence = obj_schema! { *"text": string(), *"nodes": strings() };
    put_obj! { put, "ExplainResult", "The explanation in the JSON form: the members of the `plan` and `notes` events, and the `explanation` and `usage` events as members.", a => {
        *"dataset": string(),
        "commit": or_null(int()),
        "branch": string(),
        *"queryType": string(),
        *"profile": string_enum(&["estimate", "run", "given"]),
        *"executed": boolean() => "Whether the plan has actual counts.",
        *"plan": one_of([sref("PlanNode"), sref("CursorPlan")]),
        "estimatedRows": or_null(num()),
        "rows": int() => "After a run that finished, its rows.",
        "elapsedMs": num(),
        "stop": any_object("The budget that stopped the query: `budget`, `limit` and `elapsedMs`."),
        "error": any_object("The error body of a run that a budget stopped."),
        "warnings": array(obj_schema! { *"code": string(), *"message": string() }),
        *"nodes": array(any_object("One operator: `id`, `operator`, `description`, `columns`, `estimatedRows` (null when hidden), `estimatedCost`, `actualRows`, `timeMs`, `selfMs`, `complete`, `partial`, `skipped`, `stoppedEarly`, `cached`, `runs` and `pushedFilters`.")),
        *"notes": array(note.clone()),
        "shownNotes": int() => "How many notes to show before **More**.",
        "hiddenEstimates": boolean(),
        *"explanation": obj_schema! {
            *"source": string_enum(&["template", "model"]),
            *"asks": array(sentence.clone()),
            *"notes": array(note),
            "provider": string(),
            "model": string(),
            "dropped": int(),
            "replaced": int(),
            "template": obj_schema! { *"asks": array(sentence) },
            "fallback": any() => "Why the template text is shown although a model was asked.",
        },
        "usage": any_object("The model calls: tokens, `modelCalls`, `failedCalls` and `steps`. A provider that used its prompt cache adds `cacheWriteInputTokens`, `cacheWrite1hInputTokens`, `cacheReadInputTokens` and `budgetTokens`."),
    }};
}

/// `POST /api/v1/datasets/{ds}/ai/ingestions` and its tasks (C18 Phase 4).
fn ingestion(put: &mut dyn FnMut(&str, J)) {
    let a = "ingestion";
    let options = props! {
        "format": string() => "The media type of `text` or of the file, such as `text/html` or `application/pdf`.",
        "name": string() => "The file name, which may say the format.",
        "url": string() => "Where the document comes from; fetched through the outbound policy when there is no text or file, and the source's IRI by default.",
        "title": string(),
        "iri": string() => "The source's IRI.",
        "graph": string() => "The named graph of the source and its facts.",
        "profile": string() => "The ingest profile (default `default`).",
        "mode": string_enum(&["branch", "preview", "auto", "memory", "claims"]) => "`memory` extracts a registered `source` of agent memory and writes its facts on main into the source's graph, which `agentGraphs` must match. `claims` registers the source and proposes its facts as claims of one evidence batch in the same commit, for a review policy to project; it needs enabled evidence settings, `write` on the update endpoint, update grants on the evidence graphs and `keepText`.",
        "branch": string() => "The review branch (default `ingest.<slug>-<n>`). In `claims` mode, an existing branch for the commit, `main` by default.",
        "sourceGraph": string() => "In `claims` mode, the evidence source-record graph when the settings name several.",
        "proposalGraph": string() => "In `claims` mode, the evidence proposal graph when the settings name several.",
        "allowPartial": boolean() => "Register what can be read of a PDF that needs OCR, and record the other pages.",
        "extract": boolean() => "Extract facts with the `extract` role (default: when the dataset lets ingestion use a provider).",
        "confirm": boolean() => "Confirm the estimate in advance.",
        "base": string() => "The namespace of a table's rows in its mapping draft.",
        "message": string() => "The commit message of the registration.",
        "deadlineSeconds": num() => "The task's deadline, 1 to 86400 seconds (3600 by default).",
    };
    put_closed! { put, "IngestRequest", "An ingestion from text or a URL. A multipart request sends the document as its `file` part and these options as fields.", a => {
        ..options.clone(),
        "text": string() => "The document's text.",
        "source": string() => "The graph IRI of a registered source to extract from instead of a document: its current rendition goes through the estimate, the `extract` role and linking. Leave out text, url and the file.",
    }};
    put_closed! { put, "IngestForm", "An ingestion of an uploaded file, with the options of `IngestRequest` as fields.", a => {
        ..options,
        *"file": string().extra("contentMediaType", "application/octet-stream"),
    }};
    put_obj! { put, "IngestTask", "An ingestion task with its progress, estimate, usage and result.", a => {
        *"id": string(),
        *"dataset": string(),
        *"status": string_enum(&["queued", "scanning", "converting", "registering", "awaiting-confirmation", "extracting", "linking", "writing", "awaiting-approval", "done", "failed", "cancelled"]),
        *"progress": num() => "From 0 to 1.",
        "message": string(),
        *"createdAt": string(),
        *"updatedAt": string(),
        "finishedAt": string(),
        *"input": any_object("The request mode, format and size when supplied. A maintenance task has `kind` `consolidation` or `retention`, and `scheduled`."),
        "estimate": any_object("The estimate of the extraction: chunks, tokens, the first pair, its estimated cost, the threshold and whether it needs a confirmation."),
        *"usage": any_object("Model calls, tokens, estimated cost, escalations and the pair that answered each chunk. A provider that used its prompt cache adds `cacheWriteInputTokens`, `cacheWrite1hInputTokens`, `cacheReadInputTokens` and `budgetTokens`."),
        "result": any_object("The outcome (`registered`, `proposed`, `no-facts`, `preview`, `merged`, `approved`, `already-registered`, `already-proposed`, `mapping-draft` or `mapping-drafts`), with the source, rendition, branch, pages, proposals, `redactions` counts by detector when text was redacted, a table's mapping draft and preview, or a workbook's drafts and redaction counts for each sheet. A `claims` ingestion reports the evidence operation, commit, first availability, revision, records and their counts by kind, the claims, failed facts, flagged entities, `factGuard` `not-run`, and `previousRevision` (the linked prior evidence `SourceRevision` IRI, distinct from the C18 `previousRendition`, omitted when no predecessor evidence revision is linked, when the recorded link is hidden from the caller or on `already-proposed`). A consolidation's outcome is `proposed`, `merged`, `dry-run`, `nothing-to-consolidate`, `no-facts` or `pending-review`, with the branch, the repeated facts, the duplicates and the conflicts. A retention's is `deleted`, `dry-run` or `nothing-to-delete`, with each session graph and why it is kept or deleted."),
        "error": any_object("The code and message of a failed task, such as `needs-ocr` with the pages that need OCR and their reasons."),
    }};
    put_obj! { put, "IngestTaskList", "The caller's ingestion tasks, newest first, and whether this server converts PDFs and Office documents and reads scanned pages.", a => {
        *"dataset": string(),
        *"tasks": sref_array("IngestTask"),
        *"capabilities": obj_schema! { *"pdf": boolean(), *"ocr": boolean(), *"office": boolean() },
    }};
}

fn asking(put: &mut dyn FnMut(&str, J)) {
    let pair = obj_schema! { *"provider": string(), *"model": string() };
    let send = || string_enum(&["schema", "rows", "documents"]);
    let about = closed_schema! {
        *"iri": string() => "An absolute IRI of at most 2000 characters.",
        "kind": string() => "What the resource is, such as `class`, `property` or `concept`, at most 32 characters.",
        "label": string() => "Its label, at most 200 characters.",
    };
    put_closed! { put, "AskRequest", "A question for the dataset.", "asking-in-the-server" => {
        *"question": string() => "At most 2000 characters.",
        "context": array(closed_schema! { *"question": string(), *"query": string() }) => "Earlier turns of the conversation, at most 5.",
        "clarification": one_of([closed_schema! { "id": string(), *"value": string() }, string()]) => "The chosen value of a `clarify` event, as `{id, value}` or as the value alone.",
        "at": any() => "A commit or time to read, as for `/{ds}/sparql`.",
        "branch": string(),
        "reasoning": query_mode(),
        "reasoningProfile": string(),
        "run": boolean() => "Whether to run the checked query. `true` by default.",
        "summary": boolean() => "Whether to summarize the rows. `true` by default when the dataset sends rows.",
        "maxRows": int() => "The rows returned in `result`, 1000 by default.",
        "tryHarder": string() => "The id of an earlier ask of the caller. Drafting starts at the pair after the one that drafted it.",
        "reviewedOnly": boolean() => "Hide the agent memory graphs of the dataset from the query, and use only reviewed community reports.",
        "query": string() => "A query to check, run and summarize without drafting, for **Summarize again** after an edit.",
        "mode": string_enum(&["auto", "local", "global"]) => "Answer from the data (`local`), from the community reports (`global`), or as the draft classifies the question (`auto`, the default).",
        "explore": boolean() => "Explore the data once after a draft without a query or with an empty result. Over the dataset's `repairs.explore`.",
        "shapeCheck": boolean() => "Repair once when the result does not fit the question's form. Over the dataset's `repairs.shapeCheck`.",
        "drafts": int() => "First drafts whose results vote on the query, 1 to 5. Over the dataset's `repairs.drafts`.",
        "typeHints": boolean() => "Link mentions with the classes the words around them name. Over the dataset's `repairs.typeHints`.",
        "thread": string() => "The thread a follow-up continues: the `threadId` of an earlier ask, 1 to 64 letters, digits, `_` or `-`. The first ask of a thread names none and its own id becomes the thread's.",
        "groundAbout": boolean() => "In auto and local modes, link about.iri with its classes and predicates instead of appending it to the question. Global mode keeps the suffix. The default is false.",
        "about": about.clone() => "The resource on the page the question was asked from. By default the pipeline reads the question with `(about <iri>)` after it, and the history keeps the question as written with `about` beside it.",
        "reviewPolicy": string() => "A review policy of the dataset's evidence settings. In local answers, the summary reads the claim occurrences about the linked entities with their state under the policy and may cite them in `claimCitations`. In global answers, only community reports built under that policy are selected.",
        "matchingPolicy": string() => "A matching policy of the dataset's evidence settings. In local answers, it resolves the linked entities for the claims the summary reads. In global answers, it resolves the entity identities referenced by the selected community reports.",
    }};
    put_obj! { put, "AskResult", "The whole answer of an ask in the JSON form.", "asking-in-the-server" => {
        *"dataset": string(),
        *"question": string(),
        *"outcome": string_enum(&["answered", "empty", "checked", "not-run", "clarify", "unanswerable", "failed", "error"]),
        "result": any_object("The checked query with `explanation`, `assumptions`, `terms`, `graph`, `commit`, `attempt`, `verdict` and `results` in the `application/x-sparkles+json` form. An answer from a governed metric has `metric`, a `MetricResult` without its rows."),
        "mode": string_enum(&["local", "global"]) => "Whether the answer came from the data or from community reports.",
        "summary": obj_schema! {
            *"text": string(),
            *"citations": array(int()),
            "claimCitations": strings() => "With `reviewPolicy`, the claim occurrences the text cites, such as `c1`.",
            "rowsSent": int(),
            "provider": string(),
            "model": string(),
            "uncited": boolean(),
            "uncitedSentences": strings(),
        },
        "claims": any_object("With `reviewPolicy` in a local answer, the claim occurrences the summary read, in the `claims` form of `recall`: `version` 1, `policy`, `occurrences` and `truncated`."),
        "resolution": any_object("With `matchingPolicy`, the map revision read (`policy`, `version`, `revision` and `number`), plus `entities` for mapped identities referenced by the returned reports in a global answer."),
        "points": array(obj_schema! { *"n": int(), *"text": string(), *"score": int(), *"reports": strings(), *"findings": strings() }) => "In a global answer, the points the reduce step read. The summary's citations number them.",
        "reports": array(any_object("A report with `iri`, `title`, `level`, `status`, `rating`, the `sourceCommit` it was built from, its `textRank` and `vectorRank` when a search found it, and the `findings` the answer uses, each with its `cites` (and `claims`, `decisions`, `about` and report `reviewPolicy` or `identities` when present).")) => "In a global answer, the reports it used.",
        "global": any_object("In a global answer, the `level`, `ranking`, the `search` lists that ran as `{text, vector}`, `reportsGraph`, the `selected` reports, the map `batches` and, with `reviewPolicy`, the requested `reviewPolicy`."),
        "clarify": any_object("`{id, question, choices: [{label, value}]}`."),
        "error": obj_schema! { *"code": string(), *"message": string() },
        "attempts": array(any_object("One draft with its check and run.")),
        "notes": strings(),
        *"usage": any_object("`askId`, `threadId`, the tokens (with the prompt cache's `cacheWriteInputTokens`, `cacheWrite1hInputTokens`, `cacheReadInputTokens` and `budgetTokens` when the provider used it) and estimated cost, `complexity`, the `steps` with their pairs and signals, `escalations`, `draftPair`, `answeredBy` and `tryHarder`."),
        "threadId": string() => "The ask's thread: the request's `thread`, or the ask's own id.",
        "coverage": array(obj_schema! {
            *"text": string() => "The mention.",
            *"verdict": string_enum(&["exact", "ambiguous", "candidates"]),
            *"candidates": array(obj_schema! {
                *"iri": string(), "label": string(),
                *"facts": int() => "The facts of the caller's view with the entity as subject, at most 100.",
                *"graphs": int() => "The graphs that assert them.",
                "capped": boolean() => "Whether the counts are lower bounds.",
                "review": string_enum(&["none", "reviewed", "unreviewed", "proposed", "mixed"]) => "When the dataset names agent memory graphs, the review status of those facts.",
                "reviewed": int(), "unreviewed": int(), "proposed": int(),
            }),
        }) => "When the question names entities, what the caller's view records about each candidate the linker found.",
    }};
    put_obj! { put, "AssistantSettings", "The assistant settings of a dataset.", "assistant-settings" => {
        "enabled": boolean() => "Whether the dataset has an assistant. `false` by default.",
        "roles": role_map(pair.clone()) => "Role lists that replace the server's for this dataset.",
        "ask": boolean() => "Whether `POST /{ds}/ask` is enabled. `true` by default.",
        "explain": boolean(),
        "optimize": boolean(),
        "ingest": boolean(),
        "send": send() => "What may leave the server. `schema` by default.",
        "sendByProvider": map_of(send()) => "A lower `send` level for some providers.",
        "rowsForSummary": int() => "The rows sent to the summary, 50 by default.",
        "budget": closed_schema! { "perRequest": int(), "perPrincipalPerDay": int(), "perDatasetPerDay": int() },
        "deadlineSecs": num() => "The time an ask may take, 120 seconds by default.",
        "historyDays": int() => "The days an asked question is kept. 0 keeps nothing.",
        "routing": any_object("`complexityThreshold` and `exampleScore` of the escalation rules."),
        "repairs": closed_schema! {
            "explore": boolean() => "Explore the data once after a draft without a query or with an empty result. `true` by default.",
            "shapeCheck": boolean() => "Repair once when the result does not fit the question's form. `false` by default.",
            "drafts": int() => "First drafts whose results vote on the query, 1 to 5. 1 by default.",
            "typeHints": boolean() => "Link mentions with the classes the words around them name. `false` by default.",
        } => "The repair turns of the dataset's asks, which a request may override.",
        "status": obj_schema! {
            *"models": boolean(),
            "modelRevision": string() => "Opaque revision of the installed model configuration for ingestion enable confirmation.",
            *"historyDays": int(),
            *"ask": boolean(),
            "reason": string(),
            "draft": array(pair.clone()),
            "summary": boolean() => "Whether an answer can carry a summary.",
            "ingest": boolean() => "Whether server-side document ingestion can extract facts with an `extract` provider.",
            "extract": array(pair) => "The effective `extract` role list for this dataset (dataset override or server list).",
        } => "Answered by the server and ignored in a `PUT`.",
    }};
    let stored = obj_schema! {
        "explanation": string(),
        "assumptions": strings(),
        "summary": obj_schema! { *"text": string(), *"citations": array(int()), "rowsSent": int(), "provider": string(), "model": string(), "uncited": boolean() },
        "global": obj_schema! {
            *"points": array(obj_schema! { *"n": int(), *"text": string(), "reports": strings() }),
            "reports": array(obj_schema! { *"iri": string(), "title": string() }),
            "uncitedSentences": strings(),
        },
        "graph": obj_schema! { "subject": string(), "predicate": string(), "object": string() },
        "verdict": string_enum(&["query", "data", "unknown"]),
        "diagnosis": string() => "Why the result was empty.",
        "notes": strings(),
        "clarify": obj_schema! { *"question": string(), *"choices": array(obj_schema! { *"label": string(), *"value": string() }) },
        "error": obj_schema! { "code": string(), "message": string() },
        "entities": strings() => "The entities the question linked exactly.",
        "communities": strings() => "The community reports the ask read for context.",
    };
    put_obj! { put, "AskHistory", "The caller's asked questions, newest first, or one thread's oldest first.", "ask-history" => {
        *"dataset": string(),
        *"historyDays": int(),
        *"asks": array(obj_schema! {
            *"id": string(),
            *"principal": string(),
            *"at": date_time(),
            *"question": string(),
            "query": string(),
            "commit": int(),
            *"result": string() => "The pipeline's outcome.",
            *"outcome": string_enum(&["none", "accepted", "edited", "rejected"]),
            "note": string(),
            *"routing": any_object("The complexity, steps, escalations, answering pair and tokens."),
            "mode": string_enum(&["local", "global"]),
            "reports": strings() => "The reports a global answer used, listed only while their graph is proven for the caller.",
            "reportsGraph": string(),
            "thread": string() => "The ask's thread. A record kept before threads has its own id.",
            "about": about,
            "answer": stored => "The answer as it was given, from format 2 of the history: never its rows. Present only while the caller's view covers every graph the ask read under the same protections.",
            "answerWithheld": boolean() => "The answer is kept, but the caller's view no longer covers what it read.",
            "branch": string() => "The branch the ask read, when it was not `main`.",
        }),
    }};
    put_closed! { put, "AskFeedback", "Feedback on an answer.", "ask-history" => {
        *"outcome": string_enum(&["accepted", "edited", "rejected"]),
        "note": string() => "At most 1000 characters.",
    }};
    put_obj! { put, "ModelUsage", "The routing counters by dataset.", "asking-in-the-server" => {
        *"days": int(),
        *"datasets": array(obj_schema! {
            *"dataset": string(),
            *"asks": int(),
            "answers": array(any_object("`{role, provider, model, outcome, count}`.")),
            "escalations": array(any_object("`{role, signal, count}`.")),
            "outcomes": array(any_object("`{bucket, outcome, count}`.")),
            "tokens": array(any_object("`{provider, model, inputTokens, outputTokens, estimatedCost}`.")),
        }),
    }};
}

/// The members every tool body may hold to pick a state.
fn read_args() -> J {
    props! {
        "reasoning": boolean() => "Include materialized inferences (default: true when the dataset has them).",
        "timeoutSeconds": num() => "At most the server's query timeout. 30 by default.",
        "atCommit": int() => "Read the snapshot of this commit.",
        "at": types_of(&["integer", "string"]) => "A commit number, `commit:N`, `time:<RFC 3339>`, `snapshot:<name>` or `head`.",
    }
}

fn query_mode() -> J {
    one_of([
        boolean(),
        string_enum(&["true", "false", "materialized", "demand", "auto"]),
    ])
}

fn query_read_args() -> J {
    let mut args = read_args();
    args["reasoning"] = query_mode();
    args["reasoningProfile"] = string();
    args["maxDerived"] = int();
    args
}

fn tools(put: &mut dyn FnMut(&str, J)) {
    let a = "checking-and-explaining-queries";
    let issue = obj_schema! {
        *"code": string(),
        *"severity": string_enum(&["error", "warning"]),
        *"message": string(),
        "term": string(),
        "line": int(),
        "column": int(),
        "suggestions": array(obj_schema! { *"term": string(), "label": string(), *"count": int(), *"why": string() }),
    };
    put_closed! { put, "CheckRequest", "The arguments of `check_query` without `dataset`.", a => {
        ..query_read_args(),
        *"query": string() => "A SPARQL query. The dataset's prefixes are predeclared.",
        "explain": boolean() => "Add the plan's estimated rows and its warnings.",
        "maxSuggestions": int() => "Suggestions per issue, 0 to 10. 3 by default.",
        "terms": boolean() => "List every constant IRI of the query.",
    }};
    put_obj! { put, "CheckResult", "The issues of a query, and with `terms` the terms it uses.", a => {
        *"dataset": string(),
        *"commit": int(),
        *"ok": boolean() => "False when an issue is an error.",
        *"issues": array(issue.clone()),
        "estimatedRows": num(),
        "terms": array(obj_schema! {
            *"term": string() => "The IRI, compacted with `prefixes`.",
            *"iri": string(),
            *"kind": string_enum(&["class", "property", "entity"]),
            "label": string(),
            "count": int() => "Instances of a class, or triples of a property, in the caller's view.",
            "types": strings(),
            *"occurs": nullable("boolean") => "Whether the term occurs in the caller's view. Null when the check did not look it up.",
        }),
        *"prefixes": any_object("The prefixes the compact terms use."),
    }};
    put_closed! { put, "DiagnoseRequest", "The arguments of `why_empty` without `dataset`.", a => {
        ..query_read_args(),
        *"query": string() => "The query that returned no rows.",
    }};
    let step = obj_schema! {
        *"kind": string_enum(&["pattern", "join", "filter"]),
        *"text": string(),
        *"solutions": nullable("boolean") => "Null when the check ran out of time.",
    };
    put_obj! { put, "Diagnosis", "Why a query has no solutions: the first pattern, join or filter without any.", a => {
        *"dataset": string(),
        *"commit": int(),
        *"empty": nullable("boolean") => "Whether the query has no solutions. Null when the check ran out of time.",
        "first": obj_schema! {
            *"kind": string_enum(&["pattern", "join", "filter"]),
            *"text": string(),
            "line": int(),
            "column": int(),
            *"constants": array(obj_schema! { *"term": string(), *"occurs": boolean() }),
            *"issues": array(issue),
        },
        *"steps": array(step),
        "verdict": string_enum(&["query", "data", "unknown"]) => "For an empty result: `query` when a check issue explains the first element without solutions, `data` when the query is well formed for the data and the data holds no match, `unknown` otherwise.",
        "unchecked": strings() => "Parts of the query the diagnosis does not cut, such as MINUS.",
        *"complete": boolean() => "Whether every check finished and every part was checked.",
        *"message": string(),
        *"prefixes": any_object("The prefixes the compact terms use."),
    }};
    put_closed! { put, "LinkEntitiesRequest", "Arguments of link_entities on this dataset.", a => {
        ..read_args(),
        "branch": string(),
        *"mentions": array(closed_schema! {
            *"text": str_len(1, 200), "types": strings().max_items(5), "context": string().max_len(500)
        }).min_items(1).max_items(20),
        "graphs": strings().min_items(1).max_items(20),
        "labelPredicates": strings().min_items(1).max_items(20),
        "vectors": boolean(),
        "evidence": boolean(),
        "popularity": boolean(),
        "coverage": boolean() => "Say how many facts and graphs of the caller's view describe each candidate, and their review status. `true` by default.",
        "k": int().min(1).max(20),
    }};
    put_obj! { put, "LinkEntitiesResult", "Ranked visible candidates for each mention.", a => {
        *"dataset": string(), *"commit": int(), "branch": string(),
        *"mentions": array(obj_schema! {
            *"text": string(), *"verdict": string_enum(&["exact","ambiguous","candidates","none"]),
            *"candidates": array(any_object("A ranked entity, its IRI, types, score, matching methods and, unless `coverage` is false, its `coverage`: `facts`, `graphs`, `capped` and, when the dataset names agent memory graphs, `review` with its counts.")),
            "evidence": any_object("Versioned search completeness evidence."),
        }),
        *"search": obj_schema! { *"text": boolean(), *"vector": boolean() },
        *"prefixes": any_object("Prefixes of compact terms."),
    }};
    put_closed! { put, "ShapeTemplateRequest", "Omit class for the catalog. Supply subject, graph and values for a draft.", a => {
        "branch": string(), "timeoutSeconds": num(), "shapesGraph": string(), "class": string(),
        "subject": string(), "graph": string(),
        "values": map_of(strings().max_items(500)).desc("Predicate IRIs mapped to arrays of RDF term strings."),
    }};
    put_obj! { put, "ShapeTemplateResult", "A visible class catalog or an assertion template.", a => {
        *"dataset": string(), *"commit": int(), "branch": string(), "classes": strings(),
        "class": string(), "constraints": any_object("SHACL class constraints."),
        "schema": any_object("JSON Schema for assert_facts."),
        "example": sref("AssertFactsRequest"), "assertion": sref("AssertFactsRequest"),
    }};
    let boundary = || {
        obj_schema! {
            *"kind": string_enum(&["known", "unknown", "unbounded"]),
            "earliest": string(), "latest": string(), "sourceValue": string(),
        }
    };
    put_closed! { put, "EntityTimelineRequest", "The arguments of `entity_timeline` without `dataset`.", a => {
        "branch": string(),
        *"entity": string() => "The entity's IRI.",
        "predicates": strings().max_items(20),
        "graphs": strings().min_items(1).max_items(20) => "Graph IRIs to read, or `default`.",
        "atCommit": int() => "Read the timeline as it stood at this commit.",
        "at": types_of(&["integer", "string"]) => "A commit number, `commit:N`, `time:<RFC 3339>`, `snapshot:<name>` or `head`.",
        "validAt": date_time() => "Compare each record's validity with this instant.",
        "validBetween": array(date_time()).min_items(2).max_items(2) => "Compare each record's validity with this interval, whose end is exclusive.",
        "verdicts": array(string_enum(&["definite", "possible", "unknown", "outside"])).min_items(1).max_items(4) => "The verdicts to keep with `validAt` or `validBetween`. All but `outside` by default.",
        "includeSuperseded": boolean() => "`false` leaves out replaced, retracted and withdrawn records.",
        "order": string_enum(&["recorded", "valid"]),
        "limit": int().min(1).max(500) => "The entries at most, 100 by default. The newest are kept.",
        "timeoutSeconds": num(),
    }};
    put_obj! { put, "EntityTimelineResult", "What was recorded about an entity.", a => {
        *"dataset": string(), *"commit": int(), "branch": string(), *"entity": string(),
        *"claims": boolean() => "Whether proposal graphs were read.",
        *"truncated": boolean(),
        *"entries": array(obj_schema! {
            *"kind": string_enum(&["fact", "claim"]),
            *"s": string(), *"p": string(), *"o": string(), *"graph": string(),
            *"record": string() => "The reifier of the fact, or the claim.",
            *"state": string_enum(&["asserted", "superseded", "retracted", "unasserted", "claimed", "withdrawn"]),
            "recordedAt": string(), "endedAt": string(), "publishedAt": string(),
            "source": string(), "by": string(),
            "claimKind": string_enum(&["reported", "observation", "hypothesis", "preference"]),
            "polarity": string_enum(&["positive", "negative", "uncertain"]),
            "review": string_enum(&["reviewed", "unreviewed", "proposed"]),
            "replacedBy": strings(),
            "valid": obj_schema! { *"from": boundary(), *"until": boundary(), *"status": string() } => "The validity the claim's source states.",
            "verdict": string_enum(&["definite", "possible", "unknown", "outside"]),
        }),
        *"prefixes": any_object("Prefixes of compact terms."),
    }};
    put_closed! { put, "IngestEpisodeRequest", "The arguments of `ingest_episode` without `dataset`.", a => {
        "branch": string(),
        *"source": string() => "The IRI of the conversation, document or feed.",
        "key": str_len(1, 256) => "The episode's stable key within its importer. The source IRI by default.",
        *"text": string().min_len(1) => "The episode's text, at most 2 MiB, retained verbatim.",
        "occurredAt": date_time() => "When the episode was published or said.",
        "language": string(),
        "author": string() => "The IRI of who states the facts. The source by default.",
        "facts": array(closed_schema! {
            *"s": string(), *"p": string(), *"o": string() => "An IRI or a literal in SPARQL syntax.",
            "quote": str_len(1, 1000) => "The passage of `text` that states the fact, occurring once.",
            "kind": string_enum(&["reported", "observation", "hypothesis", "preference"]),
            "polarity": string_enum(&["positive", "negative", "uncertain"]),
            "confidence": num().min(0).max(1) => "Confidence in the extraction.",
            "validFrom": str_len(1, 200) => "An RFC 3339 instant with an offset, or `unbounded`. Any other expression is kept as written and stays unresolved.",
            "validUntil": str_len(1, 200) => "The exclusive end, in the same forms.",
        }).max_items(500),
        "sourceGraph": string(),
        "proposalGraph": string(),
        "message": string(),
        "idempotencyKey": str_len(1, 128) => "Derived from the episode by default.",
        "ifHead": int(),
        "dryRun": boolean(),
        "timeoutSeconds": num(),
    }};
    put_obj! { put, "IngestEpisodeResult", "The receipt of an episode.", a => {
        *"dataset": string(), "branch": string(), *"operation": string(),
        *"committed": boolean(), *"replayed": boolean(), *"commit": int(),
        "firstAvailableAt": string(),
        *"revision": obj_schema! { *"iri": string(), *"recordDigest": string() },
        *"claims": array(obj_schema! {
            *"iri": string(), *"recordDigest": string(), *"proposition": string(), *"quoted": boolean(),
            *"validity": string_enum(&["resolved", "unresolved", "unknown"]),
        }) => "In the order of `facts`.",
        "dryRun": any_object("`wouldCommit`, `inserted`, `deleted` and `error` of a dry run."),
    }};
    put_closed! { put, "RecallRequest", "The arguments of `recall` without `dataset`.", a => {
        ..read_args(),
        "branch": string() => "The branch to read, `main` by default. The request's own branch, when it chose one, must agree.",
        "query": string() => "The question or the words to search for. Give query, seeds or both.",
        "seeds": strings() => "Entity IRIs to start from.",
        "types": strings() => "Class IRIs that seeds found by search must have.",
        "graphs": strings() => "Graph IRIs to read, or `default`.",
        "hops": int(),
        "seedLimit": int(),
        "maxTriples": int(),
        "maxBytes": int(),
        "includeSuperseded": boolean(),
        "statuses": array(string_enum(&["reviewed", "unreviewed", "proposed"])),
        "unreviewedWeight": num(),
        "recency": string() => "A half-life such as `90d` (units s, m, h, d, w, y). Found seeds rank by the age of their newest fact and by how many graphs assert their facts.",
        "communities": boolean() => "Add the GraphRAG community report of each seed's community.",
        "communityLevel": int() => "The level of those communities, 0 being the coarsest. The finest by default.",
        "reviewPolicy": string() => "A review policy of the dataset's evidence settings. Accepted facts cite the claim occurrences of their supports, and `claims` lists the occurrences about the entities returned with their state under the policy.",
        "matchingPolicy": string() => "A matching policy of the dataset's evidence settings. Entities name their representative under its resolution map, and the other members of each seed's cluster are read too.",
        "maxClaims": int() => "The claim occurrences listed at most, 1 to 200, 50 by default. Needs `reviewPolicy`.",
        "format": string_enum(&["json"]) => "Always `json` here.",
    }};
    let status = || string_enum(&["reviewed", "unreviewed"]);
    let fact_status = || string_enum(&["reviewed", "unreviewed", "proposed"]);
    put_obj! { put, "RecallResult", "The facts around the seeds, with a citation for each.", a => {
        *"dataset": string(),
        *"commit": int(),
        "search": obj_schema! { *"text": boolean(), *"vector": boolean() } => "With `query`, the searches that ran.",
        *"entities": array(obj_schema! {
            *"iri": string(),
            "label": string(),
            *"types": strings(),
            "seed": int(),
            "textRank": int() => "The entity's place in the full-text search, from 1, when that search found it.",
            "vectorRank": int() => "The entity's place in the vector search, from 1, when that search found it.",
            *"hop": int(),
            "resolution": obj_schema! { *"representative": string(), *"members": strings(), *"membersComplete": boolean() }
                => "With `matchingPolicy`, the entity's cluster when the map names it.",
            *"facts": array(obj_schema! { *"s": string(), *"p": string(), *"o": string(), *"citation": int(), "status": fact_status() }),
        }),
        *"citations": array(obj_schema! {
            *"id": int(), *"graph": string(), "reifier": string(), "source": string(),
            "at": string(), "by": string(), "confidence": string(), "quote": string(),
            "status": status(),
            "claims": strings() => "With `reviewPolicy`, the identifiers of the claim occurrences of the facts' live supports.",
        }),
        "claims": obj_schema! {
            *"version": int() => "1. A client must recognize the version before it reads the member.",
            *"policy": obj_schema! { *"name": string(), *"version": int() },
            *"occurrences": array(obj_schema! {
                *"id": string(), *"claim": string(),
                *"state": string_enum(&["accepted", "rejected", "needs-evidence", "unreviewed", "withdrawn"]),
                "decision": string(), "decisionVersion": int(),
                *"kind": string_enum(&["reported", "observation", "hypothesis", "preference"]),
                *"polarity": string_enum(&["positive", "negative", "uncertain"]),
                "source": string(), "by": string(),
                *"origin": string_enum(&["instructions", "source"]) => "`instructions` when the source is an instruction document. Every claim is source data either way.",
                *"proposition": obj_schema! { *"s": string(), *"p": string(), *"o": string() },
            }),
            *"truncated": boolean(),
        } => "With `reviewPolicy`, the claim occurrences the result cites or that are about its entities.",
        "resolution": obj_schema! { *"policy": string(), *"version": int(), *"revision": nullable("string"), *"number": int() }
            => "With `matchingPolicy`, the map revision read.",
        "superseded": array(obj_schema! {
            *"s": string(), *"p": string(), *"o": string(), *"graph": string(), *"reifier": string(),
            "at": string(), "invalidatedAt": string(), "replacedBy": strings(),
        }),
        *"conflicts": array(obj_schema! {
            *"s": string(), *"p": string(),
            *"values": array(obj_schema! { *"o": string(), *"citation": int() }),
        }),
        *"truncated": boolean(),
        *"prefixes": any_object("The prefixes the compact terms use."),
        "communities": obj_schema! {
            "level": int(),
            "unavailable": string_enum(&["off", "access"]) => "Why no report is listed.",
            *"reports": array(obj_schema! {
                *"iri": string(), *"community": string(), *"title": string(), *"summary": string(),
                *"status": string(), *"memberCount": int(), *"seeds": array(int()),
            }),
        } => "With `communities`, the report of each seed's community.",
    }};
}

/// The maintenance tasks of agent memory (C18 Phase 5).
fn maintenance(put: &mut dyn FnMut(&str, J)) {
    let a = "memory-maintenance";
    put_closed! { put, "ConsolidateRequest", "A consolidation pass. An empty body uses the dataset's settings.", a => {
        "mode": string_enum(&["branch", "auto"]) => "`branch` (the default, or the dataset's `consolidation.mode`) leaves the proposals on a review branch. `auto` merges them when every fact passes and needs `admin`.",
        "minSources": int() => "The distinct sources that must assert a fact, 2 to 100 (default: the dataset's, else 2).",
        "dryRun": boolean() => "Report the repeated facts, duplicates and conflicts, and write nothing.",
        "message": string() => "The commit message of the proposals.",
        "deadlineSeconds": num() => "The task's deadline, 1 to 86400 seconds (3600 by default).",
    }};
    put_closed! { put, "RetentionRequest", "A retention pass. An empty body applies the dataset's `retention`.", a => {
        "after": string() => "The age after which a session graph is deleted, such as `365d` (default: the dataset's `retention.after`).",
        "graphs": strings() => "IRI patterns of the session graphs (default: the dataset's).",
        "requireConsolidated": boolean() => "Delete only graphs whose facts a reviewed graph asserts too (default: the dataset's, else true).",
        "dryRun": boolean() => "List what would be deleted, and delete nothing.",
        "deadlineSeconds": num() => "The task's deadline, 1 to 86400 seconds (3600 by default).",
    }};
    let entry = obj_schema! {
        *"settings": any_object("The dataset's `consolidation` or `retention` member, or null."),
        "lastRun": string() => "When the last scheduled task started.",
        "lastTask": string() => "Its id, readable at `/$/ingest/{ds}/{task}`.",
        "nextRun": string() => "When the next scheduled task starts, or `due`. Absent without a schedule.",
    };
    let kind = obj_schema! {
        *"open": int(),
        "oldest": string() => "When the oldest open item of the kind arrived.",
    };
    put_obj! { put, "ReviewCounts", "The open items of a dataset's memory review inbox, as the server last counted them.", a => {
        *"open": int() => "Open items: unreviewed facts, and open review branches counted once each.",
        "oldest": string() => "When the oldest open item arrived. Absent when nothing is open.",
        *"kinds": map_of(kind) => "The kinds with open items: `session`, `import`, `consolidation`, `ingest`, `review`, `inbox` or `proposal`.",
        *"branches": array(obj_schema! {
            *"name": string(),
            *"kind": string(),
            *"created": string(),
            "facts": int() => "The facts the branch proposes, for the 10 newest branches.",
        }),
        *"truncated": boolean() => "A limit on the graphs, facts or reifiers read stopped the count, so more unreviewed facts may wait.",
        *"updated": string() => "When the server last counted.",
    }};
    put_obj! { put, "MaintenanceStatus", "The schedules of consolidation and retention, and for a caller with `write` on a dataset with memory settings, the open items of its review inbox.", a => {
        *"dataset": string(),
        *"consolidation": entry.clone(),
        *"retention": entry,
        "review": sref("ReviewCounts"),
    }};
}

fn memory(put: &mut dyn FnMut(&str, J)) {
    settings(put);
    server_settings(put);
    put_closed! { put, "MemorySettings", "The memory settings of a dataset.", "memory-settings" => {
        "agentGraphs": strings() => "Graph IRIs or `*` patterns of agent memory. Facts asserted only there are unreviewed.",
        "consolidatedGraph": string() => "The graph that promoted facts are written to.",
        "agents": map_of(closed_schema! {
            "conversationFacts": string_enum(&["immediate", "review"]),
            "sparqlUpdates": string_enum(&["immediate", "review"]) => "When `review`, MCP `sparql_update` calls on `main` are redirected to review branch `proposals.{agent}.updates` instead of committing to `main`. Written as `format` 5 of `memory.json`.",
        }) => "Per-agent policies by agent name.",
        "imports": closed_schema! {
            *"base": string() => "The prefix of every import graph, an IRI that ends in `/` or `#`. `agentGraphs` must cover it.",
            "secretPatterns": array(closed_schema! { *"name": string(), *"regex": string() }),
            "transcripts": boolean() => "Whether transcripts may be imported (Phase 3m-b).",
            "extract": string_enum(&["agent", "server", "none"]) => "Who extracts facts from imported prose.",
        } => "The imports of coding agents' memory files.",
        "consolidation": closed_schema! {
            "every": string() => "How often the server runs a pass, such as `1d` (at least `1h`). Without it a pass runs only on request.",
            "mode": string_enum(&["branch", "auto"]),
            "minSources": int() => "The distinct sources that must assert a fact, 2 to 100, 2 by default.",
        } => "The consolidation pass. Needs `agentGraphs` and `consolidatedGraph`.",
        "retention": closed_schema! {
            *"after": string() => "The age of a session graph's newest fact after which the graph is deleted, such as `365d` (at least `1d`).",
            "graphs": strings() => "IRI patterns with `*` of the session graphs. By default, the agent graphs whose IRI holds `/sessions/`.",
            "requireConsolidated": boolean() => "Delete only graphs whose facts a reviewed graph asserts too (true by default).",
            "every": string() => "How often the server applies it, `1d` by default.",
        } => "The retention of session graphs, off without it.",
        "scratchBranches": closed_schema! {
            "ttl": string() => "How long a scratch branch may sit idle before the server deletes it, from `1m` to `3650d`, such as `24h`. `off` keeps the dataset's scratch branches even when the server's `--mcp-scratch-branch-ttl` sets a duration. Without it, the server flag decides. A dataset with this member needs a release that reads `memory.json` format 2.",
            "maxPerPrincipal": int() => "The most scratch branches one principal may have in the dataset, from 1 to 65535. Kept branches count. `create_branch` past it is refused with `409 scratch-branch-limit`. Without it, only the dataset's branch limit applies.",
            "notifyBefore": string() => "How long before a scratch branch expires the brief, the `sparkles://{ds}/branches` resource and `list_branches` name it, from `1m` to `3650d`, such as `6h`. `memory.review.pending` names those of them with commits of their own. Without it, nothing warns.",
        } => "Limits, warnings and expiry of the scratch branches that MCP agents create. Written as `format` 2 of `memory.json` with `ttl` only, and as `format` 3 with `maxPerPrincipal` or `notifyBefore`.",
        "redaction": closed_schema! {
            "patterns": array(closed_schema! { *"name": string(), *"regex": string() }) => "Extra regular-expression redaction patterns, merged with `imports.secretPatterns`.",
            "entropy": closed_schema! {
                "minLength": int_range(8, 1024) => "Minimum token length in characters, 8 to 1024, 20 by default.",
                "minBitsPerChar": num().min(0.0).max(8.0) => "Minimum Shannon entropy in bits per character, 0.0 to 8.0, 4.0 by default.",
            } => "High-entropy token detector for assignments, headers, query parameters and quoted values. Off when omitted.",
            "personal": array(string_enum(&["email", "phone", "payment-card", "iban", "ip"])) => "Opt-in personal data detectors.",
            "allow": strings() => "Regular expressions whose matched spans are never redacted.",
            "knownValues": boolean() => "Enable exact matching against the server secret inventory for server administrators and the local operator, or against sensitive environment variables in the CLI. `true` by default.",
            "everywhere": boolean() => "Apply the `secret-detected` check of `register_source` to every graph of the dataset, not only `imports.base`. `false` by default.",
            "serverIngest": string_enum(&["redact", "refuse", "off"]) => "How server-side document ingestion handles detected secrets: `redact` replaces them before storage and model calls (default), `refuse` fails the task with `secret-detected`, and `off` leaves text untouched. A stored rendition requiring redaction must be replaced before extraction.",
        } => "Redaction policy for agent memory imports, `register_source` and server-side document ingestion. Written as `format` 4 of `memory.json`.",
    }};
    let suggestion = obj_schema! {
        *"id": string(),
        *"question": string(),
        *"query": string(),
        "explanation": string(),
        *"by": string() => "The principal who suggested it.",
        *"at": date_time(),
    };
    put(
        "Suggestion",
        suggestion
            .clone()
            .doc("A suggested example.", "suggested-examples"),
    );
    put_obj! { put, "SuggestionList", "The suggested examples, newest first.", "suggested-examples" => {
        *"dataset": string(),
        *"suggestions": array(suggestion),
    }};
    put_closed! { put, "SuggestRequest", "A question and the query that answers it.", "suggested-examples" => {
        *"question": string() => "At most 2000 characters.",
        *"query": string() => "A SPARQL query of at most 65,536 characters.",
        "explanation": string() => "At most 400 characters.",
    }};
    imports(put);
    review(put);
}

/// The review inbox, branch review, reviewer actions and ingest profiles (C18 Phase 3).
fn review(put: &mut dyn FnMut(&str, J)) {
    let a = "review-inbox";
    let fact_ref = closed_schema! {
        *"s": string(),
        *"p": string(),
        *"o": string() => "The object in N-Triples form, as the inbox lists it.",
        *"graph": string(),
    };
    let signal = || string_enum(&["pass", "fail", "none", "unchecked"]);
    let candidate = || obj_schema! { *"iri": string(), "shown": string(), "label": string() };
    let fact = obj_schema! {
        *"s": string(), *"p": string(), *"o": string(), *"graph": string(),
        "shown": any_object("The terms in compact form."),
        "sLabel": string(), "oLabel": string(),
        *"status": string_enum(&["unreviewed", "proposed", "reviewed"]),
        *"reifiers": strings(),
        "time": string(), "confidence": string(), "quote": string(),
        "by": string(), "agent": string(),
        "span": obj_schema! { *"rendition": string(), *"start": int(), *"end": int() },
        "signals": obj_schema! { *"span": signal(), *"link": signal(), *"guard": signal(), *"corroboration": signal() },
        "passes": boolean() => "Whether the span, link and guard signals pass.",
        "candidates": array(candidate()),
        "notes": strings(),
    };
    let branch = obj_schema! {
        *"name": string(),
        *"kind": string_enum(&["ingest", "review", "inbox", "consolidation", "proposal"]),
        *"ahead": int(), *"behind": int(),
        "created": string(), "modified": string(), "note": string(), "creator": string(),
        "facts": int() => "The facts the branch proposes.",
        "retracts": int() => "The facts of main the branch retracts.",
    };
    put_obj! { put, "MemoryInbox", "Everything that waits for a person: unreviewed session facts with their signals, by session, and the open review branches.", a => {
        *"dataset": string(), *"commit": int(),
        "agentGraphs": strings(),
        "target": string() => "The consolidated graph that promotions write to by default.",
        *"sessions": array(obj_schema! {
            *"graph": string(), "shown": string(), "by": strings(),
            "first": string(), "last": string(),
            *"facts": array(fact.clone()),
        }),
        *"branches": array(branch),
        *"open": int() => "Unreviewed facts plus open review branches.",
        *"truncated": boolean(),
        "prefixes": any_object("The prefixes the compact terms use."),
        "communities": sref("GraphragInbox"),
    }};
    put_obj! { put, "BranchReview", "What a review branch proposes and retracts, its new entities and the text of the sources it cites.", a => {
        *"dataset": string(), *"branch": string(), "kind": string(),
        "base": int(), "head": int(), "ahead": int(), "behind": int(),
        "note": string(), "creator": string(),
        *"facts": array(fact.clone()),
        *"retracts": array(fact),
        "rejected": int() => "Facts made and retracted on the branch.",
        "truncated": boolean() => "A read limit stopped the scan of the branch, so the review may leave out changes.",
        *"entities": array(obj_schema! { *"iri": string(), "shown": string(), "label": string(), *"types": strings(), *"candidates": array(candidate()) }),
        *"sources": array(obj_schema! {
            *"rendition": string(), "source": string(), "title": string(), "format": string(),
            *"length": int(), "text": string(), "textOmitted": boolean(),
            "pages": array(obj_schema! { *"page": int(), *"start": int() }),
            "ocrPages": array(int()),
            "omittedPages": array(int()),
        }),
        "prefixes": any_object("The prefixes the compact terms use."),
    }};
    put_closed! { put, "PromoteRequest", "The facts to promote, at most 500.", a => {
        *"facts": array(fact_ref.clone()),
        "target": string() => "The graph to promote into (default: `consolidatedGraph`).",
        "branch": string() => "An open review branch to add the facts to (default: a new `review.{person}.{date}-{n}`).",
        "message": string(),
        "timeoutSeconds": num(),
    }};
    put_obj! { put, "PromoteResult", "The review branch that holds the promoted facts, for the merge page.", a => {
        *"dataset": string(), *"branch": string(), *"target": string(),
        *"promoted": int(), "commit": int(), *"committed": boolean(),
    }};
    put_closed! { put, "RejectRequest", "The facts to retract, at most 500.", a => {
        *"facts": array(fact_ref.clone()),
        "branch": string() => "The review branch the facts are on (default: main).",
        "reason": string() => "Added to the commit message, at most 500 characters.",
        "timeoutSeconds": num(),
    }};
    put_obj! { put, "RejectResult", "The retractions, one commit per graph.", a => {
        *"dataset": string(), *"branch": string(), *"rejected": int(),
        *"commits": array(any_object("The result of `assert_facts` for one graph.")),
    }};
    put_closed! { put, "RelinkRequest", "**Use existing**: name an existing entity instead of a new one on a review branch.", a => {
        *"branch": string(),
        *"from": string() => "The new entity's IRI.",
        *"to": string() => "The existing entity's IRI.",
        "timeoutSeconds": num(),
    }};
    put_closed! { put, "EditFactRequest", "**Edit value**: replace a fact's object, with the new reifier derived from the old one.", a => {
        *"fact": fact_ref,
        *"o": string() => "The new object, as `assert_facts` takes it.",
        "branch": string() => "The review branch the fact is on (default: main).",
        "timeoutSeconds": num(),
    }};
    put_obj! { put, "MemoryWriteResult", "The commit of a reviewer's change.", a => {
        *"dataset": string(), "branch": string(), "committed": boolean(),
        "commit": int(), "inserted": int(), "deleted": int(),
    }};
    let profile = closed_schema! {
        "classes": strings() => "The classes new entities may have (default: the classes with instances or a declaration).",
        "predicates": strings() => "The predicates facts may use (default: those with triples or a declaration).",
        "shapes": string() => "Extra SHACL shapes in Turtle.",
        "labelPredicate": string(),
        "language": string() => "A BCP 47 language tag for new labels.",
        "vocabulary": string() => "A graph whose classes and properties are offered.",
    };
    put(
        "IngestProfile",
        profile.clone().doc("An ingest profile.", "ingest-profiles"),
    );
    put_obj! { put, "IngestProfiles", "The ingest settings of a dataset.", "ingest-profiles" => {
        *"dataset": string(),
        *"keepText": boolean() => "Whether sources keep their text as chunks.",
        *"profiles": map_of(profile),
    }};
    put_closed! { put, "IngestSettingsRequest", "Whether sources keep their text, and the thresholds of ingestion. Members left out keep their value, and `null` restores a default.", "ingest-profiles" => {
        "keepText": boolean(),
        "confirmTokens": or_null(int()) => "The estimate in tokens above which an ingestion waits for a confirmation (200000 by default).",
        "autoConfidence": or_null(num()) => "The confidence that `auto` mode needs of every fact (0.8 by default).",
    }};
}

/// `POST /api/v1/datasets/{ds}/memory/facts` and `POST /api/v1/datasets/{ds}/memory/brief` (C18 Phase 3m-a).
fn imports(put: &mut dyn FnMut(&str, J)) {
    let a = "importing-agent-memory";
    let fact = closed_schema! {
        *"s": string(), *"p": string(),
        *"o": string() => "An IRI, a key of `entities`, or a literal in SPARQL syntax.",
        "mode": string_enum(&["add", "replace"]),
        "confidence": num(),
        "quote": string() => "At most 1000 characters.",
        "span": closed_schema! { *"rendition": string(), *"start": int(), *"end": int() }
            => "The passage of a registered source that supports the fact, in code points of its rendition.",
        "derivedFrom": strings() => "Reifiers of existing facts this fact rests on, at most 20.",
    };
    let retract = one_of([
        string().desc("A reifier IRI."),
        closed_schema! { *"s": string(), *"p": string(), *"o": string(), *"graph": string() },
    ]);
    put_closed! { put, "AssertFactsRequest", "The arguments of `assert_facts` without `dataset`.", a => {
        "graph": string() => "The named graph to write (default: `source.iri`).",
        "source": closed_schema! { *"iri": string(), "title": string() },
        "entities": array(closed_schema! { *"key": string(), *"label": string(), *"types": strings(), "altLabels": strings(), "distinctFrom": strings() }),
        "facts": array(fact),
        "retract": array(retract),
        "replaceScope": string_enum(&["graph", "writable"]),
        "message": string(),
        "idempotencyKey": string() => "At most 128 characters. A retry with the same key writes nothing and answers `alreadyApplied`.",
        "agent": closed_schema! { *"name": string(), "model": string() },
        "iriBase": string(),
        "allowUnknownIris": boolean(),
        "dryRun": boolean(),
        "changes": int(),
        "ifHead": int(),
        "timeoutSeconds": num(),
        "branch": string() => "Write on this branch instead of main.",
        "retractStale": string() => "A rendition of `register_source`. The facts of the graph that cite only earlier renditions of its source, and that this call does not assert again, are retracted.",
    }};
    let change = obj_schema! { *"triple": string(), *"graph": string(), "reason": string() };
    put_obj! { put, "AssertFactsResult", "What `assert_facts` wrote, or would write in a dry run.", a => {
        *"dataset": string(), "branch": string(), *"graph": string(),
        *"committed": boolean(), "wouldCommit": boolean(),
        "commit": int(), *"head": int(), "alreadyApplied": boolean(),
        "activity": string(),
        "minted": map_of(string()),
        "inserted": int(), "deleted": int(),
        "superseded": array(change.clone()), "retracted": array(change.clone()),
        "conflicts": array(change),
        "warnings": array(any_object("A problem the write did not refuse.")),
        "validation": any_object("The guard's report."),
        "dryRun": any_object("A dry run's preview."),
        "elapsedMs": num(),
        "notice": string() => "Set when the review policy wrote the facts to the agent's inbox branch.",
        "prefixes": any_object("The prefixes the compact terms use."),
    }};
    put_closed! { put, "RegisterSourceRequest", "The arguments of `register_source` without `dataset`.", a => {
        "graph": string() => "The named graph of the source and its facts (default: the source's IRI).",
        "iri": string() => "The source's IRI (default: a `urn:uuid` minted from the text).",
        "title": string(),
        "format": string() => "The media type of the original document (default `text/plain`).",
        *"text": string() => "The document as text or Markdown, at most 2 MiB.",
        "profile": string(),
        "message": string(),
        "dryRun": boolean(),
        "original": string() => "The file's bytes in base64 when the text is their normalized form. They are kept so an export can write the file back unchanged, and their SHA-256 becomes the digest.",
        "reanchor": boolean() => "Give each fact that cites the previous rendition a span in the new text where its quote occurs once, and retract the others.",
        "reanchorFrom": string() => "An earlier source whose facts are copied into this source's graph where their quotes occur in this text.",
        "reanchorSelection": closed_schema! { *"graphDigest": string(), *"approved": array(string()), *"excluded": array(string()) } => "Select individual facts from an import graph by fingerprint. Registration refuses a matching citation missing from both lists.",
        "timeoutSeconds": num(),
    }};
    put_obj! { put, "RegisterSourceResult", "What `register_source` stored.", a => {
        *"dataset": string(), "branch": string(), *"graph": string(),
        *"source": string(), *"rendition": string(), *"digest": string(),
        *"length": int(), *"alreadyRegistered": boolean(), *"committed": boolean(),
        "commit": int(), "head": int(), "textKept": boolean(), "profile": string(),
        "previousRendition": string(), "staleFacts": int(), "originalKept": boolean(),
        "reanchored": int(), "retracted": int(), "copied": int(),
        *"chunks": array(obj_schema! { *"iri": string(), *"index": int(), *"start": int(), *"end": int(), "text": string() }),
        "elapsedMs": num(),
        "prefixes": any_object("The prefixes the compact terms use."),
    }};
    put_obj! { put, "SourceList", "The sources `list_sources` found.", a => {
        *"dataset": string(), "branch": string(), *"commit": int(),
        *"sources": array(obj_schema! {
            *"source": string(), *"graph": string(), "title": string(),
            "format": string(), "digest": string(), *"rendition": string(),
            "length": int(), *"chunks": int(), *"facts": int(),
            "lastIngestion": string(), "needsExtraction": boolean(),
            "invalidatedAt": string(),
        }),
        *"truncated": boolean(),
        "prefixes": any_object("The prefixes the compact terms use."),
    }};
    put_closed! { put, "BriefRequest", "What to brief.", a => {
        "scope": string_enum(&["project", "entity", "session"]),
        "projectKey": string() => "The project's key, such as `github.com/acme/shop`, with scope project.",
        "includeProjectAliases": boolean() => "Include readable imports under both the project key and its redacted alias in a project brief.",
        "entity": string() => "An IRI, or a label that must link exactly, with scope entity.",
        "query": string() => "The words to recall, with scope session.",
        "includeUnreviewed": boolean(),
        "maxChars": int() => "500 to 100,000, 8000 by default.",
        "maxFacts": int() => "1 to 500, 60 by default.",
        "halfLifeDays": num() => "The age at which a fact's weight halves, 90 by default.",
        "unreviewedWeight": num() => "0 to 1, 0.7 by default.",
        "timeoutSeconds": num(),
    }};
    put_obj! { put, "BriefResult", "The brief of a project, an entity or a session. For a caller with `write` on the dataset, `review` and the `# review:` lines of `text` say what waits for review.", a => {
        *"dataset": string(), *"commit": int(), *"scope": string(),
        *"reviewedOnly": boolean(),
        "imports": boolean() => "Whether the dataset has an import base.",
        *"matched": int(), *"shown": int(),
        "truncated": boolean() => "Set when the project has more graphs or facts than a brief reads, so that `matched` is a lower bound.",
        *"text": string() => "The brief as plain text. Its first line says that the lines are recalled data.",
        "facts": array(any_object("One fact with its citations.")),
        "citations": array(any_object("One source of the facts.")),
        "prefixes": any_object("The prefixes the compact terms use."),
        "review": sref("ReviewCounts"),
        "expiringBranches": array(any_object("A scratch branch with `name`, `head`, `created`, `lastChange`, `ahead`, `expires` and `expiresSoon`."))
            => "The caller's scratch branches that expire within the dataset's `memory.scratchBranches.notifyBefore`. The `# scratch:` lines of `text` name as many of them as `maxChars` leaves room for, at most five.",
        "communities": array(any_object("A report with `iri`, `community`, `title`, `summary`, `status` and `memberCount`."))
            => "In a project brief, the best rated reports of the coarsest level that the caller may read.",
    }};
}

fn models(put: &mut dyn FnMut(&str, J)) {
    let a = "model-providers";
    let level = || string_enum(&["auto", "json-schema", "json-object", "tool", "text"]);
    let pair = closed_schema! {
        *"provider": string(),
        *"model": string(),
        "maxOutputTokens": int(),
        "requestTimeoutSecs": num(),
    };
    let model = obj_schema! {
        *"name": string(),
        *"contextTokens": int(),
        *"maxOutputTokens": int(),
        *"structuredOutput": level() => "The configured level. `auto` detects it.",
        *"requestTimeoutSecs": num(),
        "detected": or_null(level().desc("The level detected or configured for the pair, once known.")),
        "pricing": obj_schema! { *"inputPerMTok": num(), *"outputPerMTok": num(), "cacheWritePerMTok": num(), "cacheWrite1hPerMTok": num(), "cacheReadPerMTok": num() },
        *"status": obj_schema! { *"state": string_enum(&["untested", "ok", "failing"]), "at": date_time(), "message": string() },
    };
    let local_model = obj_schema! {
        *"provider": string(), *"model": string(),
        "repo": string(), "revision": string(), "path": string(),
        *"dtype": string_enum(&["f32", "bf16"]),
        *"threads": int(), *"idleUnloadSecs": int(),
        *"runtime": boolean() => "Whether the build has the local runtime (cargo feature `embed-local`).",
        *"state": string_enum(&["absent", "downloading", "present", "loading", "loaded", "unloaded"]),
        "arch": string(), "dimension": int(), "maxTokens": int(),
        "weightBytes": or_null(int()),
        "loads": int(), "unloads": int(), "texts": int(), "queued": int(),
        "lastError": string(), "downloadError": string(),
    };
    let provider = obj_schema! {
        *"name": string(),
        *"kind": string_enum(&["ollama", "openai", "anthropic", "local"]),
        *"endpoint": string() => "Empty for the local kind.",
        "catalogProvider": string() => "The provider of `catalog` whose kind and official endpoint this provider has. Any other endpoint, such as a gateway's, has none.",
        *"status": string_enum(&["ok", "secret-missing"]) => "`secret-missing` when the named key cannot be read.",
        *"concurrency": int(),
        *"models": array(model),
        "apiKey": obj_schema! {
            *"secret": string(),
            *"source": string_enum(&["declared", "runtime", "missing"]) => "Where the key comes from: `--model-secret`, a value stored through `PUT /api/v1/server/secrets/{name}`, or nowhere.",
        } => "The name of the secret that holds the key and its source. The key itself is never returned.",
        "allowedModels": strings(),
        "requestsPerMinute": int(),
        "budget": obj_schema! { *"tokensPerDay": int(), *"usedToday": int() }
            => "`usedToday` counts input written to the prompt cache at 1.25 tokens, or 2 tokens with the 1-hour TTL, and input read from it at 0.1 token.",
        "promptCaching": obj_schema! { *"enabled": boolean(), "ttl": string_enum(&["5m", "1h"]) }
            => "For the anthropic kind: whether stable prompt prefixes are marked for the provider's cache, and their TTL. For the openai kind, enabled true sends an Ask repair as the first draft's user message followed by a second user message.",
        "unverified": boolean() => "True when `tls.insecureSkipVerify` turns certificate verification off for the provider.",
        "tls": obj_schema! {
            *"verification": string_enum(&["system", "custom-ca", "off"]) => "How the provider's certificate is checked: against the system roots, against them and `tls.caCert`, or not at all.",
            "caCert": obj_schema! {
                "file": string(),
                "secret": string(),
                "source": string_enum(&["declared", "runtime", "missing"]) => "For a secret, where its value comes from.",
                *"status": string_enum(&["ok", "unreadable"]) => "`unreadable` when the file or secret cannot be read or holds no PEM certificate.",
                "message": string(),
            } => "The CA certificate reference of `tls.caCert`. The certificate itself is not returned.",
        } => "The provider's TLS options, present when its configuration has `tls`.",
    };
    put_obj! { put, "ModelProviders", "The model providers, their models and the role lists.", a => {
        *"configured": boolean() => "Whether the server runs with `--model-config`.",
        *"enabled": boolean() => "Whether the server calls models. `false` with `--disable-ai` or `enabled: false` in the `models` settings.",
        *"providers": array(provider),
        *"roles": role_map(pair),
        "routing": any_object("The routing settings of the configuration."),
        "modelsDir": string() => "The model store of local models (spec F12).",
        "local": array(local_model),
        *"catalog": sref("ModelCatalog"),
    }};
    let rates = || {
        props! {
            "inputPerMTok": num(), "outputPerMTok": num(),
            "cacheReadPerMTok": num(),
            "cacheWritePerMTok": num() => "The rate of writes with the provider's shorter TTL.",
        }
    };
    put_obj! { put, "ModelCatalogEntry", "The catalog's record of one model. A member the source does not state is absent.", a => {
        *"name": string(),
        *"mode": string_enum(&["chat", "embedding"]) => "Role lists take `chat` models only.",
        "releaseDate": string(),
        "status": string_enum(&["beta", "deprecated"]),
        "contextTokens": int() => "The limit of the prompt and answer combined.",
        "maxInputTokens": int() => "The limit of the prompt alone.",
        "maxOutputTokens": int(),
        "capabilities": strings(),
        "pricing": obj_schema! {
            req: ["inputPerMTok", "outputPerMTok"],
            ..rates(),
            "tiers": array(obj_schema! {
                req: ["inputPerMTok", "outputPerMTok"],
                *"contextTokens": int() => "The prompt size where the tier starts.",
                ..rates(),
            }) => "The rates of larger prompts.",
        } => "Reference prices per million tokens. They do not enter the server's cost estimates.",
        *"pricingStatus": string_enum(&["complete", "incomplete", "unsupported", "unknown"]) => "Whether `pricing` can fill a provider's `pricing` block. A missing cache rate makes it `incomplete`, and tiers make it `unsupported`.",
    }};
    put_obj! { put, "ModelCatalog", "The model catalog bundled with the server. It is advice for the settings form and changes no setting.", a => {
        *"formatVersion": int(),
        *"source": string() => "The origin of the records, such as `models.dev-bundled`.",
        *"snapshotRevision": string(),
        *"retrievedAt": date_time() => "When the source was read.",
        *"endpoints": array(obj_schema! {
            *"kind": string_enum(&["ollama", "openai", "anthropic", "local"]),
            *"endpoint": string(),
            *"provider": string() => "The name of the provider in `providers`.",
        }) => "The official endpoints that match a catalog provider.",
        *"providers": map_of(obj_schema! {
            *"name": string(),
            *"models": map_of(sref("ModelCatalogEntry")) => "The models by their exact, case-sensitive ID.",
        }) => "The providers by catalog name.",
    }};
    put_closed! { put, "ModelTestRequest", "A test call to one provider and model.", a => {
        "model": string() => "The model to test. By default the first one the role lists name.",
        "timeoutSeconds": num() => "At most 600. 60 by default.",
    }};
    put_obj! { put, "ModelTestResult", "The outcome of a test call.", a => {
        *"provider": string(),
        *"model": string(),
        *"ok": boolean(),
        "level": or_null(level()),
        *"structuredOutput": boolean() => "Whether the answer came at a structured level.",
        *"latencyMs": int(),
        *"inputTokens": int() => "Input tokens read without the provider's cache.",
        *"outputTokens": int(),
        "cacheWriteInputTokens": int() => "Input tokens written to the provider's prompt cache, present when the provider used its cache.",
        "cacheWrite1hInputTokens": int() => "Of those, the tokens written with the 1-hour TTL.",
        "cacheReadInputTokens": int() => "Input tokens read from the provider's prompt cache.",
        "budgetTokens": int() => "The tokens the call counts against a token budget: output, uncached input, cache writes at 1.25 tokens (2 with the 1-hour TTL) and cache reads at 0.1 token.",
        *"requests": int(),
        "error": obj_schema! { *"code": string(), *"message": string() },
    }};
}

/// The layered settings of spec C19.
fn settings(put: &mut dyn FnMut(&str, J)) {
    let source = string_enum(&["default", "declared", "runtime", "locked"]);
    put_obj! { put, "SettingsKind", "One settings kind of a dataset with its layers and sources.", "settings" => {
        *"dataset": string(),
        *"kind": string_enum(&["assistant", "memory", "ingest", "prefixes", "graphrag", "temporal", "paths", "forms", "evidence", "index", "gate", "backup"]),
        *"effective": any_object("The effective object: the built-in defaults, the declared values and the runtime layer merged, with the locked fields from the settings file."),
        "base": sref("IndexSettings") => "The index settings inherited from the selected generation, server invocation and declared settings before runtime overrides.",
        *"declared": any_object("The settings file's `defaults` and dataset entry for this kind, merged."),
        *"runtime": any_object("The runtime layer: the fields changed through the API. `null` removes a declared member."),
        *"sources": map_of(source) => "The source of each field of `effective`, by dotted path such as `budget.perRequest`.",
        *"locked": strings() => "The fields the settings file locks.",
        *"overridden": strings() => "Locked fields whose runtime value is kept in the file but ignored.",
        *"overrides": sref_array("SettingsOverride") => "The runtime values used in place of a different value of the settings file, one entry per field. Locked fields are left out, since their runtime value is ignored.",
        *"status": closed_schema! { *"valid": boolean(), "error": string() },
        *"etag": string() => "The entity tag of the runtime layer, as in the `ETag` header.",
        "warnings": sref_array("PrefixWarning") => "The `prefixes` kind only: the prefixes that shadow a well-known prefix with another IRI.",
        "configurations": sref_array("GraphragConfiguration") => "The `graphrag` kind only: the named report configurations with their identities.",
        "recorded": sref("EvidenceRecordedStatus") => "The `evidence` kind only: the recorded evidence settings, protection state and whether they differ from the effective settings.",
    }};
    put_closed! { put, "GateSettings", "Positive limits for previews and merges. The server query limits also apply.", "required-gate-suites" => {
        "timeoutMs": int().min(1).default_val(300000),
        "checkTimeoutMs": int().min(1).default_val(60000),
        "queryMemoryBytes": int().min(1).default_val(2147483648_u64),
        "maxRows": int().min(1).default_val(1000000000),
        "maxRowsProduced": int().min(1).default_val(1000000000),
        "maxResults": int().min(1).default_val(100000),
        "maxReportBytes": int().min(1).default_val(16777216),
        "gateReportBytes": int_range(1,67108864).default_val(67108864),
    }};
    put_closed! { put, "BackupSettings", "When a failing backup repository is reported for the dataset.", "notifications" => {
        "refresh": closed_schema! {
            "notifyAfterFailures": int_range(1, 1000) => "The consecutive failed background refreshes of a repository that an enabled policy backs the dataset up into after which `repository.refresh.failed` is sent. Without it none is sent.",
        } => "The background refresh of backup repositories.",
    }};
    put_closed! { put, "IndexSettings", "Vocabulary and predicate pattern settings for future generation builds. Null clears the runtime override in a write.", "index-settings" => {
        "vocabCodec": or_null(string_enum(&["front", "fsst"])),
        "patterns": or_null(boolean()),
    }};
    put_closed! { put, "EvidenceRecordedStatus", "Recorded evidence settings, protection state and drift status.", "evidence-settings" => {
        *"settings": sref("EvidenceSettings"),
        *"digest": or_null(string()) => "The SHA-256 digest of `evidence.json`, `null` before the first configuration.",
        *"revision": int() => "The revision of the managed-graph registry, 0 when there is none.",
        *"managed": strings() => "Role graphs that ordinary writes cannot change.",
        *"detached": strings() => "Role graphs that an administrator detached.",
        *"drift": boolean() => "Whether the effective settings differ from the recorded ones, refusing typed evidence operations until reconciled.",
    }};
    put_closed! { put, "PrefixWarning", "A prefix whose name is well-known but whose IRI differs (spec C20).", "settings" => {
        *"prefix": string() => "The prefix name.",
        *"iri": string() => "The IRI the dataset binds it to.",
        *"wellKnown": string() => "The well-known IRI of the name.",
        *"message": string(),
    }};
    put_closed! { put, "SettingsOverride", "A runtime value that is used in place of a different declared value. A reset of `path` brings the declared value back.", "settings" => {
        *"path": string() => "The field, as a dotted path. It is the runtime leaf, or the field above it that the declared layers set to something other than an object.",
        *"declared": any() => "The value of the declared layers that the runtime value replaces.",
        *"runtime": any() => "The runtime value in use, or `null` for a declared provider removed at runtime.",
    }};
    put_obj! { put, "DatasetSettings", "Every settings kind of a dataset.", "settings" => {
        *"dataset": string(),
        *"kinds": map_of(sref("SettingsKind")),
    }};
    put_obj! { put, "SettingsHistory", "The recorded changes of a dataset's runtime settings, newest first.", "settings" => {
        *"dataset": string(),
        *"entries": array(obj_schema! {
            *"time": string() => "RFC 3339.",
            *"author": string() => "The caller that made the change.",
            *"layer": string_enum(&["runtime"]),
            *"kind": string(),
            *"changes": array(obj_schema! {
                *"key": string() => "The field, as `DELETE` takes it in `field`.",
                "old": any() => "The value before the change, absent when the layer did not set the field.",
                "new": any() => "The value after the change, absent when the layer no longer sets the field.",
                "omitted": boolean() => "A value was left out for its size.",
            }),
            "moreChanges": int() => "The fields changed beyond the 256 that one entry lists.",
        }),
        *"truncated": boolean() => "Older changes are left out by `limit`.",
        *"damaged": int() => "The lines of the log that could not be read.",
    }};
    let file_props = props! {
        "path": or_null(string()),
        "readAt": or_null(string()),
        "error": or_null(string()) => "Why the last reload failed, while the previous file stays in use.",
        "errorAt": or_null(string()),
    };
    let file = obj(&["path", "readAt", "error", "errorAt"], file_props.clone());
    put_obj! { put, "SettingsStatus", "The settings file of `serve --settings` and its reads.", "settings" => {
        req: ["path", "readAt", "error", "errorAt"],
        ..file_props,
        *"declared": strings() => "The dataset names of the settings file.",
        *"unmatched": strings() => "Declared names that match no dataset. Their entries apply when such a dataset is created.",
        *"kinds": strings(),
        *"serverKinds": strings() => "The server-wide kinds of `/api/v1/server/settings/{kind}`.",
        *"models": file => "The model configuration of `--model-config`, which SIGHUP reads again too.",
    }};
}

/// The server-wide settings and runtime secrets of spec C19 §11.
fn server_settings(put: &mut dyn FnMut(&str, J)) {
    let source = string_enum(&["default", "declared", "runtime", "locked"]);
    put_obj! { put, "ServerSettingsKind", "A server-wide settings kind with its layers and sources.", "server-settings" => {
        *"scope": string_enum(&["server"]),
        *"kind": string_enum(&["models", "notifications", "connections", "outbound", "registries"]),
        *"effective": any_object("The effective object. For `models` it is a `ModelsSettings`: `providers`, `roles` and `routing`, from the built-in defaults, `--model-config` and the runtime layer, with the locked fields from the declared configuration. For `notifications` it is a `NotificationsSettings`, for `connections` the database connections that mappings read, for `outbound` whether the server refuses outbound requests (`disabled`), and for `registries` the source registries by name."),
        *"declared": any_object("The model configuration of `--model-config`."),
        *"runtime": any_object("The runtime layer kept in `<dataDir>/models.json`. `null` for a provider removes a declared provider."),
        *"sources": map_of(source) => "The source of each field of `effective`, by dotted path such as `providers.claude.endpoint`.",
        *"locked": strings() => "The fields that `server.locked` of the settings file locks, without the `models.` prefix.",
        *"overridden": strings() => "Locked fields whose runtime value is kept but ignored.",
        *"overrides": sref_array("SettingsOverride") => "The runtime values used in place of a different value of `--model-config`, one entry per field, such as a changed budget or a removed provider. Locked fields are left out.",
        *"status": closed_schema! { *"valid": boolean(), "error": string() },
        *"etag": string() => "The entity tag of the runtime layer, as in the `ETag` header.",
    }};
    put_obj! { put, "SecretRotation", "The number of runtime values re-sealed and the result of primary verification.", "model-secrets" => {
        *"rotated": int(),
        *"staleKeyCount": int(),
    }};
    put_obj! { put, "SecretList", "The model secrets. A value is never returned.", "model-secrets" => {
        *"storage": string_enum(&["sealed", "plaintext"]) => "How runtime values are kept in the data directory: `sealed` by default in builds with the `backup` feature, or `plaintext` in files with mode 0600 when the server runs with `--secrets-key none` or was built without that feature.",
        *"keySource": or_null(string_enum(&["configured", "generated"])) => "Where the key that seals the values comes from: `configured` for `serve --secrets-key` or the systemd credential `sparkles-secrets-key`, `generated` for the key the server keeps in `<dataDir>/secrets.key`, which it writes when it first stores a value with sealing enabled. `null` for plaintext values.",
        "keyExists": boolean(),
        "keySourceType": string() => "The provider kind without its arguments.",
        "activeKeyId": or_null(string()),
        "ringKeyIds": strings() => "Sealing key fingerprints in primary-first order.",
        "staleKeyCount": or_null(int()) => "Live values requiring a retired key. Null for plaintext storage or if verification failed.",
        "keyReloadRejected": boolean(),
        "recoveryKit": obj_schema! {
            *"recommended": boolean(),
            "ready": boolean() => "The active key has a published recovery inventory. After a write failure retry with SIGHUP or rotateSecrets.",
            *"command": string(),
            *"acknowledgementFingerprint": or_null(string()),
        },
        *"keyMemory": or_null(string_enum(&["locked", "heap"])) => "Where the server keeps the key: `locked` in a locked page that core dumps leave out, or `heap` in a buffer that is zeroed on release when a protected page is unavailable. `null` until there is a key.",
        *"secrets": array(obj_schema! {
            *"name": string(),
            *"source": string_enum(&["declared", "runtime", "missing"]) => "The source in force: a stored value, `--model-secret`, or none.",
            *"declared": boolean() => "Whether `--model-secret` names the secret.",
            *"locked": boolean() => "Whether `server.locked` names `secrets.NAME`, so that only the declared source applies.",
            *"setAt": or_null(string()) => "When the runtime value was stored.",
            *"overridden": boolean() => "A runtime value is stored but the lock ignores it.",
            *"providers": strings() => "The providers whose `apiKey` or `tls.caCert` names the secret.",
            "channels": strings() => "The notification channels that name the secret (spec C21).",
        }),
    }};
    let delivery = || {
        or_null(obj_schema! {
            *"at": string(),
            *"event": string(),
            "id": string(),
            "status": int() => "The HTTP status of a webhook or ntfy delivery, or the SMTP reply code of an email delivery.",
            "error": string() => "Why a delivery failed. It never holds a secret.",
        })
    };
    put_obj! { put, "NotificationStatus", "Whether notifications are on, each channel's last success and failure, the conditions notified and the recent deliveries.", "notifications" => {
        *"enabled": boolean(),
        *"channels": array(obj_schema! {
            *"name": string(),
            *"type": string_enum(&["webhook", "ntfy", "email"]),
            *"target": string() => "Where the channel delivers, without credentials.",
            *"secrets": strings() => "The secrets the channel names.",
            *"lastSuccess": delivery(),
            *"lastFailure": delivery(),
            *"sent": int() => "Deliveries that succeeded since the start.",
            *"failed": int() => "Deliveries that failed, were refused or were dropped since the start.",
            *"queued": int() => "Deliveries waiting in the channel's queue.",
            *"inFlight": boolean() => "Whether the channel's thread is sending a delivery.",
            *"queueCapacity": int() => "The deliveries the channel's queue holds, the one in flight included.",
        }),
        *"routes": any_object("The routes from event types to channels."),
        *"queued": int() => "Deliveries waiting in every channel's queue.",
        *"active": array(obj_schema! { *"key": string(), *"event": string(), "dataset": or_null(string()), *"first": string(), *"last": string(), *"count": int() }),
        *"recent": array(any_object("A delivery: `at`, `id`, `event`, `channel`, `result` (`ok`, `failed`, `refused` or `dropped`), `attempts`, and `status` or `error`.")),
    }};
    put_obj! { put, "NotificationTest", "A test notification that the channel accepted.", "notifications" => {
        *"channel": string(),
        *"type": string_enum(&["webhook", "ntfy", "email"]),
        *"result": string_enum(&["ok"]),
        *"status": int() => "The HTTP status the channel answered, or the SMTP reply code of an email channel.",
        *"id": string() => "The envelope's id.",
        *"latencyMs": int(),
    }};
    put_obj! { put, "SecretValue", "The value of a model secret.", "model-secrets" => {
        *"value": string() => "The key. It is stored and never returned.",
    }};
}

fn graphrag(put: &mut dyn FnMut(&str, J)) {
    let a = "graphrag";
    let statuses = || string_enum(&["unreviewed", "reviewed", "rejected", "stale", "failed"]);
    put_closed! { put, "GraphragBuildRequest", "A build or a refresh of a dataset's community reports.", a => {
        "confirm": boolean() => "Start without waiting for a confirmation of the estimate. The default is `false`, and the task then waits for `POST /$/graphrag/{ds}/confirm`.",
    }};
    put_closed! { put, "GraphragConfirmRequest", "The answer to a build's estimate.", a => {
        *"task": string() => "The id of the waiting task.",
        "confirm": boolean() => "`true` (the default) starts the run, and `false` ends it without sending anything.",
    }};
    put_obj! { put, "GraphragConfiguration", "A named report configuration.", a => {
        *"name": string(),
        *"id": string() => "The identity, a UUID that a rename keeps.",
        *"revision": string() => "The digest of the configuration's content, which every material change replaces.",
        *"default": boolean() => "Whether requests that name no configuration read this one.",
        "enabled": boolean(),
        "available": boolean() => "Whether the caller may read its reports graph.",
    }};
    put_obj! { put, "GraphragMigration", "The report configurations after a migration.", a => {
        *"dataset": string(),
        *"migrated": boolean() => "`false` when the configurations were named already.",
        *"configurations": sref_array("GraphragConfiguration"),
    }};
    put_obj! { put, "GraphragStatus", "The state of a dataset's community reports.", a => {
        *"dataset": string(),
        *"enabled": boolean() => "`false` as well when a configuration is hidden from the caller or does not exist.",
        *"reportsGraph": string() => "Empty when a configuration is hidden from the caller or does not exist.",
        "configuration": sref("GraphragConfiguration") => "The configuration the answer is about, in a dataset with named configurations or when the request names one.",
        "configurations": sref_array("GraphragConfiguration") => "In a dataset with named configurations, those whose reports the caller may read, and every one for a dataset admin.",
        "refresh": string_enum(&["manual", "auto"]),
        *"available": boolean() => "Whether the caller may read the reports graph. When it is `false`, the answer holds nothing derived from the reports.",
        "reason": string(),
        "reports": map_of(int()) => "The current reports by status.",
        "levels": array(obj_schema! { *"level": int(), *"communities": int() }),
        "lastBuild": obj_schema! {
            "sourceCommit": int(),
            "branch": string(),
            "finishedAt": date_time(),
            "tokens": int(),
            "pending": int() => "The communities the last run left for a later one.",
        },
        "budget": obj_schema! {
            "tokensPerBuild": int(),
            "tokensPerDay": int() => "The dataset's cap, which every configuration shares.",
            "usedToday": int() => "Absent when the token ledger cannot be read.",
            "configuration": obj_schema! {
                "tokensPerDay": int(),
                "usedToday": int() => "Absent when the token ledger cannot be read.",
            } => "The named configuration's own cap and use within the dataset's.",
        } => "For a dataset admin only.",
        "anomalies": array(any_object("An accounting anomaly with the pair, the counting source and both figures.")) => "For a dataset admin only.",
        "errors": strings() => "The parts of the answer that could not be read and are left out. Absent when every part was read.",
    }};
    let report_ref =
        obj_schema! { *"iri": string(), "title": string(), "status": statuses(), "rating": int() };
    put_obj! { put, "GraphragCommunities", "The communities of the reports graph, by level and then by rating.", a => {
        *"available": boolean(),
        "reportsGraph": string(),
        *"communities": array(obj_schema! {
            *"iri": string(),
            "level": int(),
            "parent": or_null(string()),
            "memberCount": int(),
            "report": or_null(report_ref),
        }),
        "configuration": sref("GraphragConfiguration"),
    }};
    put_closed! { put, "GraphragMembershipsRequest", "The nodes whose communities to read, at one level or at every level.", a => {
        *"nodes": strings().max_items(20000),
        "level": int(),
    }};
    put_obj! { put, "GraphragMemberships", "The communities that hold the listed nodes, with each community's member count and report title.", a => {
        *"available": boolean(),
        "reason": string(),
        "reportsGraph": string(),
        *"memberships": array(obj_schema! { *"node": string(), *"community": string(), "level": int() }),
        *"communities": array(obj_schema! { *"iri": string(), "level": int(), "memberCount": int(), "title": or_null(string()) }),
        "configuration": sref("GraphragConfiguration"),
    }};
    put_obj! { put, "GraphragCommunity", "A community with its members, children and report.", a => {
        *"iri": string(),
        "level": int(),
        "parent": or_null(string()),
        "memberCount": int(),
        "factCount": int(),
        "members": array(obj_schema! { *"iri": string(), "label": or_null(string()) }) => "Up to 500 members.",
        "children": array(obj_schema! { *"iri": string(), "title": or_null(string()) }),
        "report": obj_schema! {
            *"iri": string(),
            "title": or_null(string()),
            "summary": or_null(string()),
            "status": statuses(),
            "rating": or_null(int()),
            "failure": or_null(string()),
            "revisionOf": or_null(string()),
            "droppedCitations": or_null(int()),
            "droppedUnsupported": or_null(int()),
            "sourceCommit": or_null(int()),
            "activity": obj_schema! { "model": string(), "inputTokens": int(), "outputTokens": int(), "startedAt": string() },
            "reviewPolicy": obj_schema! {
                *"iri": string(),
                "version": or_null(int()),
                "configuration": or_null(string()) => "The configuration history's lineage UUID and the SHA-256 of the selected generation, joined with a slash.",
            } => "The review policy the report was read under. A report without one has no such member.",
            "findings": array(obj_schema! {
                *"text": string(),
                "about": strings(),
                "cites": strings() => "Cited facts as N-Triples triple terms, reifiers, and cited child findings.",
                "unmatchedNames": strings(),
                "claims": strings() => "Under a review policy, the IRIs of the accepted claims behind the cited facts.",
                "decisions": strings() => "Under a review policy, the IRIs of those claims' current decisions.",
            }),
        },
        "configuration": sref("GraphragConfiguration"),
    }};
    put_closed! { put, "GraphragReviewRequest", "A review of a community report.", a => {
        *"report": string() => "The report's IRI.",
        "status": string_enum(&["reviewed", "rejected"]),
        "title": string() => "A new title. With `title` or `summary` the edit is a new report with status `reviewed` that supersedes this one.",
        "summary": string(),
    }};
    put_obj! { put, "GraphragInbox", "The community reports that wait for review, present when GraphRAG is enabled for the dataset.", a => {
        *"reportsGraph": string() => "Empty when a named configuration is hidden from the caller.",
        "configuration": sref("GraphragConfiguration") => "The default configuration, in a dataset with named configurations.",
        *"available": boolean() => "Whether the caller may read the reports graph. When it is `false`, nothing else derived from the reports is listed.",
        "unreviewed": int(),
        "reports": array(obj_schema! {
            *"community": string(),
            *"report": string(),
            "title": or_null(string()),
            "rating": or_null(int()),
            "level": or_null(int()),
        }) => "Up to 50 unreviewed reports, highest rating first.",
        "truncated": boolean(),
        "anomalies": array(any_object("An accounting anomaly.")) => "For a dataset admin only.",
        "errors": strings() => "The parts of the answer that could not be read and are left out. Absent when every part was read.",
    }};
    put_obj! { put, "GraphragReviewResult" => {
        *"report": string(),
        *"status": statuses(),
        "commit": or_null(int()),
        "configuration": sref("GraphragConfiguration"),
    }};
}
