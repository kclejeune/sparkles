//! The resource catalog of spec C30: resources, versions, licence reports, vocabulary
//! headers and prefix installs.

use super::*;

const CLASSES: &[&str] = &[
    "open",
    "attribution",
    "share-alike",
    "restricted",
    "unknown",
];
const GIVEN_CLASSES: &[&str] = &["open", "attribution", "share-alike", "restricted"];

/// The actions of a record's `access`.
const ACTIONS: &[&str] = &[
    "edit",
    "delete",
    "add-version",
    "remove-version",
    "accept-terms",
    "withdraw-terms",
    "load",
    "check",
    "fetch",
    "schedule",
    "mirror",
    "retire",
];

fn stamp() -> J {
    closed_schema! { *"by": string(), *"at": string() => "An RFC 3339 time." }
}

fn pin() -> J {
    closed_schema! { *"resource": string(), *"version": string() }
}

fn tier() -> J {
    string_enum(&["read-only", "read-write"])
}

/// The members of a resource that its writer gives.
fn resource_members() -> J {
    props! {
        "kind": string_enum(&["source", "vocabulary", "dataset"]),
        "title": string(),
        "description": string(),
        "homepage": string() => "An absolute IRI.",
        "ownership": string_enum(&["owned", "mirrored", "synced"]) => "`owned`; this build refuses `mirrored` and `synced`.",
        "license": string() => "An SPDX licence expression. Absent means no licence is known, which forbids redistribution.",
        "licenseClass": string_enum(GIVEN_CLASSES) => "The licence's class, needed for identifiers outside the built-in table and for `LicenseRef-`.",
        "licenseUrl": string() => "The licence's page, for a licence outside the SPDX list.",
        "attribution": string() => "The attribution text that the NOTICE carries.",
        "namespaces": array(closed_schema! { *"prefix": string(), *"iri": string() }) => "The namespaces a vocabulary owns. A prefix and a namespace belong to one vocabulary of the server.",
        "graphs": array(closed_schema! { *"dataset": string(), *"graph": string() }) => "The dataset graphs that hold a vocabulary.",
        "dataset": string() => "The server dataset a dataset resource describes.",
        "iriPolicy": sref("VocabularyIriPolicy"),
    }
}

fn version_members() -> J {
    props! {
        "version": string() => "1 to 64 letters, digits, `.`, `_`, `+` and `-`.",
        "versionIri": string() => "Optional absolute IRI identifying this version, unique across the catalog.",
        "snapshot": string() => "Optional point-in-time selector (`snapshot:NAME`, `commit:N`, `N`, `time:<RFC 3339>` or `head`) pinning reads of this version.",
        "issued": string() => "A date (`YYYY-MM-DD`) or an RFC 3339 time.",
        "notes": string(),
        "license": string() => "The version's SPDX licence expression, which overrides the resource's.",
        "licenseClass": string_enum(GIVEN_CLASSES),
        "licenseUrl": string(),
        "distributions": array(closed_schema! {
            *"url": string(),
            "mediaType": string(),
            "byteSize": int(),
            "sha256": string() => "The SHA-256 digest in hexadecimal.",
        }),
        "imports": array(pin()) => "Pinned versions this version imports.",
        "graphs": array(closed_schema! {
            *"graph": string(),
            "sources": array(pin()) => "The pinned source versions the graph was built from.",
        }) => "A dataset version's graphs.",
    }
}

pub(super) fn put_all(put: &mut dyn FnMut(&str, J)) {
    manager_schemas(put);
    put_closed! { put, "ResourceVersionInput", "A version to add. It never changes once it is added.", "resource-catalog" => {
        req: ["version"],
        ..version_members(),
    }};
    put_obj! { put, "ResourceVersion", "A version, with who added it and when.", "resource-catalog" => {
        req: ["version"],
        ..version_members(),
        *"added": stamp(),
        "retired": stamp() => "Since when new loads cannot use the version.",
    }};
    put_closed! { put, "ResourceUpdate", "The descriptive members of a resource.", "resource-catalog" => {
        req: ["kind", "title"],
        ..resource_members(),
        "id": string() => "The route's id, when given.",
    }};
    put_closed! { put, "ResourceCreate", "A resource to add, with any initial versions.", "resource-catalog" => {
        req: ["id", "kind", "title"],
        ..resource_members(),
        "id": string() => "1 to 64 letters, digits, `.`, `_` and `-`, starting with a letter or digit.",
        "versions": sref_array("ResourceVersionInput"),
    }};
    put_obj! { put, "Resource", "A resource of the catalog.", "resource-catalog" => {
        req: ["id", "kind", "title", "ownership"],
        ..resource_members(),
        "id": string(),
        "acceptance": closed_schema! {
            *"by": string(),
            *"at": string(),
            *"licenses": strings() => "The licences of the resource and its versions that were accepted.",
        } => "An administrator's acceptance of restricted terms.",
        *"versions": sref_array("ResourceVersion"),
        *"created": stamp(),
        *"modified": stamp(),
        *"access": closed_schema! {
            *"tier": tier(),
            *"actions": array(string_enum(ACTIONS)) => "The actions the caller may take now. A read-only server and unaccepted terms remove actions.",
        } => "What the caller may do with the resource.",
    }};
    put_obj! { put, "ResourceList", "The resources of the catalog.", "resource-catalog" => {
        *"resources": sref_array("Resource"),
        "registries": strings() => "Configured registry names when requested on the sources route.",
        *"access": closed_schema! {
            *"admin": boolean() => "Whether the caller administers the catalog.",
            *"create": strings() => "The id scopes in which the caller may create resources. A scope is an id, a prefix followed by `*`, or `*`.",
        } => "The caller's place in the catalog.",
    }};
    let obligation = obj_schema! {
        *"resource": string(),
        *"title": string(),
        *"version": string() => "Empty for a resource without versions.",
        "license": string(),
        *"class": string_enum(CLASSES),
        "url": string(),
        "attribution": string(),
        "sha256": strings() => "The pinned SHA-256 digests of the version's files.",
        "accepted": boolean() => "For restricted terms, whether an administrator accepted them.",
    };
    put_obj! { put, "LicenseReport", "The licence obligations of a version and the gate's verdict.", "resource-licences" => {
        *"resource": string(),
        "version": or_null(string()),
        *"class": string_enum(CLASSES) => "The most restrictive class of the obligations.",
        *"redistributable": boolean(),
        *"policy": string_enum(&["warn", "enforce"]),
        *"verdict": string_enum(&["allow", "warn", "refuse"]) => "`refuse` only under `--license-policy enforce`.",
        *"obligations": array(obligation),
        "graphs": array(obj_schema! {
            *"graph": string(),
            *"class": string_enum(CLASSES),
            *"redistributable": boolean(),
            *"obligations": strings() => "`resource version` keys of the obligations.",
        }),
        "unaccepted": strings() => "Resources with restricted terms that no administrator accepted.",
        *"warnings": strings(),
    }};
    put_obj! { put, "VocabularyHeader", "The header of each graph that holds a vocabulary.", "vocabulary-resources" => {
        *"resource": string(),
        *"version": or_null(string()),
        *"graphs": array(obj_schema! {
            *"dataset": string(),
            *"graph": string(),
            "found": boolean(),
            "error": string(),
            "header": string(),
            "versionIRI": string(),
            "versionInfo": string(),
            "license": string(),
            "title": string(),
            "prefix": string(),
            "namespace": string(),
            "disagreements": strings(),
        }),
    }};
    let binding = obj_schema! { *"prefix": string(), *"iri": string() };
    put_obj! { put, "PrefixInstall", "The prefixes an install bound.", "vocabulary-resources" => {
        *"dataset": string(),
        *"installed": array(binding.clone()),
        *"replaced": array(obj_schema! {
            *"prefix": string(),
            *"iri": string(),
            *"bound": string() => "The IRI the dataset bound before.",
            *"resource": string(),
        }),
        *"unchanged": array(binding),
    }};
    put_obj! { put, "RecipeExport", "Redirection recipes for a hosted vocabulary's namespaces and version IRIs.", "linked-data-publishing" => {
        *"resource": string(),
        *"kind": string_enum(&["w3id", "htaccess", "purl"]),
        *"baseUrl": string(),
        "mount": string() => "Relative `.htaccess` directory mount stripped from `RewriteRule` patterns, when set.",
        *"namespaces": array(obj_schema! {
            *"prefix": string(),
            *"iri": string(),
            *"style": string_enum(&["slash", "hash"]),
            *"targetUrl": string(),
        }),
        *"versions": array(obj_schema! {
            *"version": string(),
            *"versionIri": string(),
            "snapshot": string(),
            *"targetUrl": string(),
        }),
        *"content": string() => "The generated `.htaccess` or PURL redirection rules.",
    }};
}

fn manager_schemas(put: &mut dyn FnMut(&str, J)) {
    let map = || map_of(string());
    let digest = || string().pattern("^[0-9a-f]{64}$");
    let fmt1 = || int().extra("const", 1);
    let pin_digest = closed_schema! { *"pin": pin(), *"sha256": digest() };
    put_closed! { put, "SourceRecipe" => {
        *"kind": const_val("recipe"),
        *"format": fmt1(),
        *"inputs": array(closed_schema! {
            *"source": pin(),
            *"graph": string(),
            "files": or_null(string()),
            "rdfFormat": or_null(string()),
        }),
        "prefixes": map(),
        "recommendedIndexes": map(),
    }};
    put_closed! { put, "SourceGrants", "Who sees and changes the resource catalog.", "catalog-grants" => {
        *"grants": array(closed_schema! {
            *"subject": string() => "`user:`, `oidc:`, `proxy:`, `cert:`, `token:`, `role:` or `group:` with a name, or `anonymous`.",
            *"scope": string() => "A resource id, an id prefix followed by `*`, or `*` for every resource.",
            *"tier": tier(),
        }) => "At most 10,000 grants. The highest tier among the matching ones applies.",
    }};
    put_closed! { put, "ResourceUsage", "What uses a resource and what its files cost.", "storage-accounting" => {
        *"resource": string(),
        *"versions": array(closed_schema! {
            *"version": string(),
            *"files": array(closed_schema! {
                *"url": string(),
                "sha256": digest(),
                *"logicalBytes": or_null(int()) => "The raw size, when the catalog or the store knows it.",
                *"storedBytes": or_null(int()) => "The stored sizes of the file's chunks, counted in full whatever other files share. Null when the store holds no copy for this distribution.",
                *"pinned": boolean() => "Whether the store keeps the file from eviction.",
            }),
        }),
        *"bindings": array(closed_schema! {
            *"dataset": string(),
            *"graph": string(),
            *"commit": int() => "The commit whose source manifest names the file.",
            *"version": string(),
            *"sha256": digest(),
            *"logicalBytes": or_null(int()),
            *"mirror": boolean() => "Whether only a promotion writes the graph.",
        }) => "The files that each readable graph was last loaded from.",
        *"logicalBytes": int() => "The raw bytes of every binding whose size is known.",
        *"storedBytes": int() => "The stored bytes of each distinct file of the versions.",
        *"complete": boolean() => "False when the provenance of a readable dataset is partly unknown or could not be read.",
    }};
    put_closed! { put, "SourceStorage", "The figures of the whole source store.", "storage-accounting" => {
        *"store": closed_schema! {
            *"objects": int(),
            *"logicalBytes": int() => "The raw size of every stored file.",
            *"chunks": int(),
            *"chunkBytes": int(),
            *"manifestBytes": int(),
            *"storedBytes": int() => "The chunks and the object manifests, which the quota counts.",
            *"savedBytes": int() => "The bytes that sharing chunks saves.",
            *"pinnedObjects": int(),
            *"pinnedBytes": int() => "The manifests and the unique chunks of pinned files.",
            *"reclaimableBytes": int() => "The bytes that evicting every other file would free.",
        },
        *"storeLimitBytes": int(),
        *"partials": closed_schema! {
            *"files": int(),
            *"bytes": int(),
            *"active": int() => "The transfers that run now.",
        } => "The saved prefixes of transfers.",
        *"partialsLimitBytes": int(),
    }};
    // Clients match on the kinds of `SourceTask`, so a new kind of task gets a schema of its
    // own instead of another value there.
    let source_task = |kind: J, result: J| {
        obj_schema! {
            *"id": string(),
            *"kind": kind,
            *"dataset": string() => "Empty for an operation without a target dataset.",
            *"state": string_enum(&["queued", "running", "done", "failed", "cancelled"]),
            *"startedAt": date_time(),
            "finishedAt": date_time(),
            "message": string(),
            "progress": num() => "The fraction done, from 0 to 1.",
            "phase": string_enum(&["connecting", "transferring", "verifying", "installing", "publishing"]) => "What a running task does now.",
            *"cancellable": boolean(),
            "detail": obj_schema! {
                *"progress": closed_schema! {
                    *"phase": string(),
                    *"resource": string(),
                    *"version": string(),
                    *"source": int() => "The position of the file among `sources`, from 1.",
                    *"sources": int(),
                    *"receivedBytes": int() => "The verified prefix and the bytes received since.",
                    *"totalBytes": or_null(int()) => "Null while the size is unknown.",
                    *"resumedFrom": or_null(int()) => "The length of the saved prefix that the transfer continues.",
                    *"reused": boolean() => "Whether the source store already held the file.",
                },
                "result": result => "The body that the request without `async` answers.",
                "error": open_schema! {} => "The error body of a failed operation, with its HTTP `status`.",
            },
        }
    };
    let kinds = string_enum(&[
        "source-load",
        "source-check",
        "source-fetch",
        "source-mirror",
    ]);
    put(
        "SourceTask",
        source_task(kinds, open_schema! {})
            .doc("A source operation that runs as a task.", "source-tasks"),
    );
    put(
        "SourcePinTask",
        source_task(string_enum(&["source-pin"]), sref("SourcePin")).doc(
            "A fetch that pins the files of a version and runs as a task.",
            "source-tasks",
        ),
    );
    let watch = || {
        closed_schema! {
            *"url": string() => "The file, or the registry document that names it.",
            "kind": string_enum(&["obo-foundry", "bioregistry", "lov", "ckan", "databus", "dcat"]) => "The registry format of the document. Absent when `url` is the file.",
            "entry": string() => "The entry of the registry document, as a harvest preview shows its `id`. The greatest version counts when several entries match.",
        }
    };
    let verdict = || {
        string_enum(&[
            "unchanged",
            "known",
            "proposed",
            "promoted",
            "failed",
            "skipped",
        ])
    };
    put_closed! { put, "SourceProposal", "A version that upstream serves and the catalog does not have.", "source-checks" => {
        *"at": string() => "An RFC 3339 time.",
        *"version": sref("ResourceVersionInput") => "The body that `POST /$/resources/{id}/versions` takes.",
        *"hops": map_of(array(string())) => "Each distribution's URL with the redirects that led to the file, without query strings.",
        "blocked": string() => "Why a schedule did not add the version itself.",
    }};
    put_closed! { put, "SourceCheck", "The result of a check of upstream.", "source-checks" => {
        *"resource": string(),
        *"at": string() => "An RFC 3339 time.",
        *"result": verdict(),
        "message": string(),
        *"receivedBytes": int() => "The bytes of the files that this check fetched.",
        "version": string() => "The version that a schedule added.",
        *"proposal": or_null(sref("SourceProposal")),
    }};
    put_closed! { put, "SourceScheduleInput", "When and what to check. Every member is optional, and an absent one returns to its default.", "source-checks" => {
        "intervalSeconds": or_null(int()) => "The pause between two checks, from 15 minutes to 366 days. Without one only requests check the source.",
        "watch": or_null(watch()) => "What to look at instead of the URLs of the current version.",
        "promote": boolean() => "Whether a scheduled check adds what it finds to the catalog.",
    }};
    put_closed! { put, "SourceSchedule", "The schedule of a resource and what its last check learned.", "source-checks" => {
        *"resource": string(),
        *"intervalSeconds": or_null(int()),
        *"watch": or_null(watch()),
        *"promote": boolean(),
        *"creator": or_null(string()) => "The account whose grants a scheduled check needs, such as `user:bob`.",
        *"nextCheck": or_null(string()) => "An RFC 3339 time.",
        *"lastCheck": or_null(closed_schema! {
            *"at": string(),
            *"result": verdict(),
            "message": string(),
        }),
        *"failures": int() => "The failed checks since the last one that worked.",
        *"retryAt": or_null(string()) => "When the origin accepts requests again.",
        *"proposal": or_null(sref("SourceProposal")),
        *"fetchedToday": int() => "The bytes that checks fetched on this UTC day.",
        *"dailyLimit": int(),
    }};
    put_closed! { put, "SourceFetch", "The files that a fetch put into the source store.", "source-checks" => {
        *"resource": string(),
        *"version": string(),
        *"files": array(closed_schema! {
            *"url": string(),
            *"sha256": digest(),
            *"byteSize": int(),
        }),
    }};
    put_closed! { put, "SourcePin", "The files that a request fetched and pinned.", "trust-on-first-use" => {
        *"resource": string(),
        *"version": string(),
        *"files": array(closed_schema! {
            *"url": string(),
            "mediaType": string() => "The media type that the version declares.",
            *"byteSize": int(),
            *"sha256": digest() => "The digest that the server computed.",
        }),
    }};
    put_closed! { put, "SourceMirrorInput", "Where a mirror goes.", "source-mirrors" => {
        *"dataset": string(),
        *"graph": string() => "The absolute IRI of the graph.",
    }};
    put_closed! { put, "SourceMirror", "A mirror after a promotion.", "source-mirrors" => {
        *"resource": string(),
        *"version": string(),
        *"dataset": string(),
        *"graph": string(),
        *"commit": int() => "The commit that holds the version.",
        *"changed": boolean() => "Whether this request wrote it.",
    }};
    put_closed! { put, "SourceLoadPlan" => {
        *"kind": const_val("load-plan"),
        *"format": fmt1(),
        *"files": array(closed_schema! {
            *"graph": string(),
            *"source": pin(),
            *"url": string(),
            *"rdfFormat": string(),
            *"sha256": digest(),
            *"byteSize": or_null(int()),
        }),
        *"prefixes": map(),
        *"recommendedIndexes": map(),
    }};
    put_closed! { put, "SourceImportLock" => {
        *"kind": const_val("import-lock"),
        *"format": fmt1(),
        *"root": pin_digest.clone(),
        *"imports": array(pin_digest.clone()),
    }};
    put_closed! { put, "VocabularyLockProposalResult" => {
        *"branch": string(),
        *"id": string(),
        *"graph": string(),
        *"receipt": sref("Receipt"),
        *"proposal": closed_schema! {
            *"format": fmt1(),
            *"kind": const_val("vocabulary-lock-proposal"),
            *"base": sref("SourceImportLock"),
            *"proposed": sref("SourceImportLock"),
            *"added": array(pin_digest.clone()),
            *"removed": array(pin_digest),
            *"gates": closed_schema! {
                *"lockVerified": boolean(),
                *"termsAccepted": boolean(),
                *"redistribution": string_enum(&["allow", "warn", "refuse"]),
            },
        },
    }};
    put_closed! { put, "SourceLoadManifest" => {
        *"kind": const_val("load-manifest"),
        *"format": fmt1(),
        *"id": string(),
        *"datasetId": string(),
        *"recipe": sref("SourceRecipe"),
        *"plan": sref("SourceLoadPlan"),
        *"reloadedFrom": or_null(int()),
        *"by": string(),
    }};
    put_closed! { put, "SourceProvenance", "A load manifest as the caller may read it.", "source-manager" => {
        *"kind": const_val("load-manifest"),
        *"format": fmt1(),
        *"id": string(),
        *"datasetId": string(),
        *"recipe": sref("SourceRecipe"),
        *"plan": closed_schema! {
            *"kind": const_val("load-plan"),
            *"format": fmt1(),
            *"files": array(closed_schema! {
                *"graph": string(),
                *"source": pin(),
                "url": string() => "Absent when the caller has no catalog grant for the source.",
                *"rdfFormat": string(),
                *"sha256": digest(),
                "byteSize": or_null(int()) => "Absent when the caller has no catalog grant for the source.",
            }),
            *"prefixes": map(),
            *"recommendedIndexes": map(),
        },
        *"reloadedFrom": or_null(int()),
        "by": string() => "Who loaded it. Absent when the caller has no catalog grant for one of the sources.",
    }};
    put_closed! { put, "SourceLoadResult" => {
        *"receipt": sref("Receipt"),
        *"manifest": sref("SourceLoadManifest"),
    }};
    put(
        "SourceHarvestRequest",
        one_of([
            closed_schema! {
                *"registry": string() => "The name of a registry, as `GET /api/v1/server/catalog/registries` lists it.",
                "query": string() => "Match every word as a case-insensitive substring of the candidate metadata.",
                "offset": int0() => "Skip this many matching candidates.",
                "limit": int0() => "Return at most this many candidates.",
            },
            closed_schema! {
                *"kind": string_enum(&["obo-foundry", "bioregistry", "lov", "ckan", "databus", "dcat", "qleverfile"]),
                *"document": string(),
                "query": string() => "Match every word as a case-insensitive substring of the candidate metadata.",
                "offset": int0() => "Skip this many matching candidates.",
                "limit": int0() => "Return at most this many candidates.",
            },
        ]),
    );
    put_closed! { put, "SourceHarvestPreview" => {
        *"candidates": array(closed_schema! {
            *"id": string(),
            *"title": string(),
            *"version": or_null(string()),
            *"namespace": or_null(string()),
            "description": string(),
            "homepage": string(),
            "license": string() => "The licence as the registry names it.",
            *"distributions": array(closed_schema! {
                *"url": string(),
                "mediaType": string(),
                "byteSize": int(),
                "sha256": digest(),
            }),
            "omittedFiles": int() => "How many files the entry has when they are more than the 256 that one version takes. `distributions` is empty then, so that a part of the entry is not taken for all of it.",
            "checksums": array(closed_schema! {
                *"url": string(),
                *"algorithm": string(),
                *"value": string(),
            }) => "Checksums other than SHA-256 that the registry records. They do not pin a file.",
        }),
        *"inputs": array(closed_schema! {
            *"files": strings(),
            *"rdfFormat": string(),
            *"graph": or_null(string()),
        }),
    }};
    put_closed! { put, "SourceRegistry", "A registry whose entries the catalog can preview.", "source-registries" => {
        *"name": string(),
        *"title": string(),
        *"kind": string_enum(&[
            "bundled", "obo-foundry", "bioregistry", "lov", "databus", "qleverfiles", "zenodo",
            "dataverse", "ols4", "ontoportal", "hugging-face",
        ]),
        *"enabled": boolean(),
        *"builtin": boolean() => "Whether the registry is part of the server.",
        *"offline": boolean() => "Whether its entries are part of the server, so that browsing them needs no network.",
        "endpoint": string() => "The address in use. Only administrators see it.",
        "defaultEndpoint": string() => "The public address that a built-in registry has without an override. Only administrators see it.",
    }};
    put_closed! { put, "SourceRegistries", "The source registries.", "source-registries" => {
        *"registries": sref_array("SourceRegistry"),
        *"offline": boolean() => "Whether the server refuses outbound requests, which leaves the bundled registry.",
    }};
    put_closed! { put, "SourceProbeRequest", "The files whose sizes to ask for.", "trust-on-first-use" => {
        *"urls": array(string()).extra("minItems", json!(1)).extra("maxItems", json!(64)),
    }};
    put_closed! { put, "SourceProbe", "What the origins state about the files.", "trust-on-first-use" => {
        *"files": array(closed_schema! {
            *"url": string(),
            "byteSize": int() => "Absent when the origin does not state it.",
            "error": string() => "Why the origin could not be asked.",
        }),
    }};
    put_closed! { put, "VocabularyIriPolicy" => {
        *"namespace": string(),
        *"rule": one_of([
            closed_schema! { *"kind": const_val("slug"), *"template": string() },
            closed_schema! { *"kind": const_val("uuid") },
            closed_schema! { *"kind": const_val("ulid") },
            closed_schema! { *"kind": const_val("sequence"), *"stem": string(), *"width": int(), *"start": int(), *"end": int() },
            closed_schema! {
                *"kind": const_val("obo"),
                *"stem": string(),
                *"width": int(),
                *"ranges": map_of(closed_schema! { *"start": int(), *"end": int() }),
            },
        ]),
    }};
    put_closed! { put, "VocabularyIriMintRequest" => {
        "label": or_null(string()),
    }};
    put_closed! { put, "VocabularyIriReservation" => {
        *"iri": string(),
        *"receipt": sref("Receipt"),
    }};
}

#[test]
fn harvest_requires_exactly_one_source_and_nonnegative_pagination() {
    let mut schema = J::Null;
    manager_schemas(&mut |name, value| {
        if name == "SourceHarvestRequest" {
            schema = value;
        }
    });
    let forms = schema["oneOf"].as_array().unwrap();
    assert_eq!(forms.len(), 2);
    assert_eq!(forms[0]["required"], json!(["registry"]));
    assert_eq!(forms[1]["required"], json!(["kind", "document"]));
    for field in ["kind", "document"] {
        assert!(forms[0]["properties"].get(field).is_none());
    }
    assert!(forms[1]["properties"].get("registry").is_none());
    for form in forms {
        assert_eq!(form["additionalProperties"], false);
        for key in ["limit", "offset"] {
            assert_eq!(form["properties"][key]["minimum"], 0);
        }
    }
}
