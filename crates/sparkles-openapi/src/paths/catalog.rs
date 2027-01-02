//! Resource catalog, source manager, linked data publishing, and OLS4 routes (C30).

use super::{DELETE, GET, POST, PUT, RDF, license_warning, media};
use crate::builders::*;
use crate::{Op, Paths, op, sref};

/// An operation that `async=true` runs as a task.
fn background(o: Op) -> Op {
    background_as(o, "SourceTask")
}

fn background_as(o: Op, task: &str) -> Op {
    o.q_bool("async", "Run as a task that reports its progress and accepts cancellation. The timeout starts with the task.")
        .accepted("The task, for async=true. Follow it at `/api/v1/server/tasks/{id}`.", task)
}

/// Source load and vocabulary management from spec C30.
fn source_manager(p: &mut Paths) {
    let write = |o: Op| {
        o.param("ifMatch")
            .errors(&[400, 403, 404, 408, 409, 412, 413, 502, 503, 507])
    };
    let manifest_commit = |o: Op| o.param("commit");

    routes! { p, tag = "Catalog", see = "source-manager" => {
        GET "/$/sources" => "listCatalogSources", "List catalog sources"
            .doc("Lists the source resources that the caller's catalog grants show, with their versions and the actions the caller may take. A caller without a catalog grant gets `404 no-such-resource`, which a client reads as a server without a catalog.")
            .q_bool("registries", "Include the names of the enabled registries.")
            .ok("Catalog sources.", "ResourceList")
            .errors(&[404, 503]);

        GET "/$/sources/storage" => "getSourceStorage", "Read the source store's figures"
            .doc("The bytes that the source store holds, saves by sharing chunks, pins and could free, and the saved prefixes of transfers. The figures count every resource. Needs server admin.")
            .see("storage-accounting")
            .ok("The figures.", "SourceStorage")
            .errors(&[408, 502, 503]);

        POST "/$/sources/plan" => "planCatalogLoad", "Plan a source load"
            .doc("Resolves pinned single-graph distributions without downloading. A retired version is refused (`409 version-retired`). Needs a catalog grant for each source, and a hidden source answers as one that does not exist.")
            .json_req("SourceRecipe")
            .ok("Resolved plan.", "SourceLoadPlan")
            .errors(&[400, 403, 404, 409, 503]);

        GET "/api/v1/server/catalog/registries" => "listCatalogRegistries", "List the source registries"
            .doc("The built-in and configured registries with their titles and whether each is enabled. Only a server administrator sees the endpoints, since a mirror can be an internal address. The `registries` kind of `/api/v1/server/settings/{kind}` changes them. Needs a catalog grant.")
            .see("source-registries")
            .ok("The registries.", "SourceRegistries")
            .errors(&[404, 503]);

        POST "/$/sources/harvest" => "harvestCatalogSources", "Preview harvested catalog entries"
            .doc("Supply kind and document, or the name of a registry. The preview filters sorted candidates before paging and leaves Qleverfile inputs unchanged. A registry with a search service of its own orders and pages its answers itself. A disabled registry is `409 registry-disabled`, and an offline server answers only for the bundled registry `core`, which needs no network, and refuses the others with `409 outbound-disabled`. Files that an entry names twice count once. An entry of a registry with more than the 256 files that one version takes has empty `distributions` and states their number in `omittedFiles`, while a supplied document with such an entry is refused with `400 catalog-limit`. Needs a read-write catalog grant.")
            .see("source-registries")
            .json_req("SourceHarvestRequest")
            .ok("Harvest preview.", "SourceHarvestPreview")
            .errors(&[400, 403, 404, 408, 409, 413, 502, 503]);

        POST "/api/v1/server/catalog/sources/probe" => "probeCatalogSources", "Ask origins for file sizes"
            .doc("Asks the origin of each HTTP or HTTPS URL for the size of the file with a `HEAD` request under the outbound policy. The requests carry no operator credential, and nothing is stored. A size that the origin does not state is left out. An offline server refuses the request with `409 outbound-disabled`. Needs a read-write catalog grant.")
            .see("trust-on-first-use")
            .json_req("SourceProbeRequest")
            .ok("The sizes, in the order of the URLs.", "SourceProbe")
            .errors(&[400, 403, 404, 408, 409, 503]);

        POST "/$/sources/{ds}/load" => "loadCatalogSources", "Replace graphs from pinned sources"
            .doc("Verifies downloads and atomically replaces the recipe's named graphs on main. Needs a read-write catalog grant for each source, Query access and Upload access to every target graph.")
            .json_req("SourceRecipe")
            .ok("Commit and manifest.", "SourceLoadResult")
            .pipe(background)
            .pipe(write);

        GET "/$/sources/{ds}/manifests/{commit}" => "getSourceLoadManifest", "Read a source load manifest"
            .doc("Checks the manifest against its retained commit digest or source checkpoint. Needs full Query access on main. The URL and size of a source also need a catalog grant for it.")
            .ok("Recorded provenance.", "SourceProvenance")
            .errors(&[400, 403, 404, 503])
            .pipe(manifest_commit);

        POST "/$/sources/{ds}/manifests/{commit}/reload" => "reloadCatalogSources", "Reload graphs from a source manifest"
            .doc("Uses the same pins, checksums and graph targets to make a new replacement commit on main. Needs a read-write catalog grant for each source, full Query access and Upload access to every target graph.")
            .ok("Commit and manifest.", "SourceLoadResult")
            .pipe(background)
            .pipe(manifest_commit)
            .pipe(write);

        GET "/$/resources/{id}/versions/{version}/recipe" => "getCatalogRecipe", "Get a dataset version's recipe"
            .doc("Builds a recipe from the version's graph sources. Needs a catalog grant for the resource and its sources (`409 hidden-dependency` otherwise).")
            .ok("Dataset recipe.", "SourceRecipe")
            .errors(&[400, 403, 404, 409, 503]);

        GET "/$/resources/{id}/versions/{version}/lock" => "getSourceImportLock", "Export a pinned import lock"
            .doc("Returns transitive imports in stable order with version record digests. Needs a catalog grant for the resource and its imports (`409 hidden-dependency` otherwise).")
            .ok("Import lock.", "SourceImportLock")
            .errors(&[400, 403, 404, 409, 503]);

        POST "/$/resources/{id}/versions/{version}/lock" => "checkSourceImportLock", "Verify a pinned import lock"
            .doc("Checks the document version, pins and digests against the current catalog. Needs a catalog grant for the resource and its imports.")
            .json_req("SourceImportLock")
            .ok("Verified import lock.", "SourceImportLock")
            .errors(&[400, 403, 404, 409, 503]);

        POST "/$/resources/{id}/versions/{version}/lock/propose/{ds}" => "proposeVocabularyLock", "Propose a vocabulary lock change on a review branch"
            .doc("Verifies a baseline lock and records the proposed closure, pin diff and licence gate results as RDF JSON on an existing non-main branch. Needs a catalog grant for the resource and its imports, and Update access to the proposal graph.")
            .q_req_str("branch", "An existing review branch other than main.")
            .json_req("SourceImportLock")
            .ok("Branch proposal and commit.", "VocabularyLockProposalResult")
            .pipe(write);

        POST "/$/resources/{id}/versions/{version}/bundle/{ds}" => "installVocabularyBundle", "Install pinned vocabulary graphs and prefixes"
            .doc("Replaces the named graph of each pinned vocabulary in the bundle and installs its prefixes on main. Needs a read-write catalog grant for each source, Query access and Upload access to every target graph.")
            .ok("Commit and manifest.", "SourceLoadResult")
            .pipe(background)
            .pipe(write);

        POST "/$/resources/{id}/mint/{ds}" => "mintVocabularyIri", "Mint a vocabulary IRI"
            .doc("Uses the vocabulary's policy and records the reservation in a dedicated graph on main. Needs Query access to the whole dataset and Update access to the reservation graph.")
            .json_req("VocabularyIriMintRequest")
            .ok("Reserved IRI and commit.", "VocabularyIriReservation")
            .pipe(write);

        GET "/$/source-grants" => "getSourceGrants", "Read the catalog grants"
            .doc("Who sees and changes the resource catalog. A caller without a matching grant sees no resource. A file that cannot be read is `503 source-grants-unreadable`, and until it is replaced only server administrators see the catalog. Needs server admin.")
            .see("catalog-grants")
            .json_h("200", "The grants.", "SourceGrants", headers! { "ETag" => "The grants' entity tag." })
            .errors(&[503]);

        PUT "/$/source-grants" => "replaceSourceGrants", "Replace the catalog grants"
            .doc("Replaces every grant, also when the stored file cannot be read. The change ends loads that were authorized before it. Needs server admin.")
            .see("catalog-grants")
            .param("ifMatch")
            .json_req("SourceGrants")
            .json_h("200", "The grants.", "SourceGrants", headers! { "ETag" => "The grants' entity tag." })
            .errors(&[400, 412]);
    }}
}

/// The resource catalog of spec C30.
pub(super) fn resources(p: &mut Paths) {
    source_manager(p);
    let rdf_or_json = |schema: &str| {
        let mut m = Map::new();
        m.insert("application/json".into(), props! { "schema": sref(schema) });
        media(RDF, &mut m);
        J::Object(m)
    };
    let format = string_enum(&[
        "json", "turtle", "ntriples", "nquads", "trig", "rdfxml", "jsonld",
    ]);
    let etag = headers! { "ETag" => "The resource's entity tag." };

    routes! { p, tag = "Catalog", see = "resource-catalog" => {
        GET "/$/resources" => "listResources", "List the resource catalog"
            .doc("Every source, vocabulary and dataset resource that the caller's catalog grants show, with its versions and the actions the caller may take, as JSON, or the catalog in DCAT 3 with PROV-O, SPDX, VANN and VoID on `Accept` or `format=`. A caller without a catalog grant gets `404 no-such-resource`.")
            .query("format", format.clone(), "`json`, or the RDF syntax of the description. `Accept` decides when it is left out.")
            .q_str("q", "Match all whitespace-separated words as case-insensitive substrings across id, title, kind, description, namespaces, licences and source URLs.")
            .q_str("registry", "Match the id prefix before a dot, dash or underscore, or text in a homepage or distribution URL.")
            .q_str("license", "Match text in the resource or version licence expressions.")
            .query("limit", int0(), "Return at most this many matches. Zero returns none.")
            .query("offset", int0(), "Skip this many visible matches in catalog order.")
            .resp("200", "The catalog.", Some(rdf_or_json("ResourceList")))
            .errors(&[400, 404, 503]);

        POST "/$/resources" => "createResource", "Add a resource"
            .doc("Adds a resource with any initial versions, which may reference earlier ones in the list. A `mirrored` or `synced` ownership policy is refused, since this build keeps owned resources. Needs a read-write catalog grant for the id. The `403` without one does not tell whether the id is taken. A distribution other than public HTTP or HTTPS needs server `admin`, and naming a dataset needs `write` on it.")
            .json_req("ResourceCreate")
            .json_h("201", "The resource, with `Location`.", "Resource", headers! {
                "ETag" => "The resource's entity tag.",
                "Location" => "The resource's route.",
            })
            .errors(&[400, 403, 404, 409, 503]);

        GET "/$/resources/{id}" => "getResource", "Get a resource"
            .doc("The resource with its `ETag`, or its description in DCAT on `Accept` or `format=`. References to resources and datasets that the caller may not see are left out. Needs a catalog grant for the resource. A hidden resource answers as one that does not exist.")
            .query("format", format, "`json`, or the RDF syntax of the description.")
            .resp_h("200", "The resource.", Some(rdf_or_json("Resource")), etag.clone())
            .errors(&[400, 404, 503]);

        PUT "/$/resources/{id}" => "replaceResource", "Replace a resource's description"
            .doc("Replaces the descriptive members. The kind stays, and `versions` is refused, since versions are added and removed on their own routes. A change of the licences withdraws the acceptance of restricted terms. Needs a read-write catalog grant for the resource.")
            .param("ifMatch")
            .json_req("ResourceUpdate")
            .json_h("200", "The resource.", "Resource", etag.clone())
            .errors(&[400, 403, 404, 409, 412, 503]);

        DELETE "/$/resources/{id}" => "deleteResource", "Remove a resource"
            .doc("Removes a resource that no version of another resource references (`409 resource-in-use` otherwise). Needs a read-write catalog grant for the resource.")
            .param("ifMatch")
            .no_content("Removed.")
            .errors(&[403, 404, 409, 412, 503]);

        POST "/$/resources/{id}/versions" => "addResourceVersion", "Add a version"
            .doc("Adds a version, which never changes afterwards. Its imports and graph sources pin versions that exist. Needs a read-write catalog grant for the resource. A distribution other than public HTTP or HTTPS needs server `admin`.")
            .json_req("ResourceVersionInput")
            .json_h("201", "The resource with the new version.", "Resource", etag.clone())
            .errors(&[400, 403, 404, 409, 503]);

        DELETE "/$/resources/{id}/versions/{version}" => "deleteResourceVersion", "Remove a version"
            .doc("Removes a version that nothing references (`409 resource-in-use` otherwise). Needs a read-write catalog grant for the resource.")
            .no_content("Removed.")
            .errors(&[403, 404, 409, 503]);

        POST "/$/resources/{id}/acceptance" => "acceptResourceTerms", "Accept restricted terms"
            .doc("Records the caller's acceptance of the resource's restricted terms, with the licences it accepts. A resource without restricted terms is `409 not-restricted`. Needs server `admin`.")
            .see("resource-licences")
            .json_h("200", "The resource.", "Resource", etag.clone())
            .errors(&[403, 404, 409, 503]);

        DELETE "/$/resources/{id}/acceptance" => "withdrawResourceTerms", "Withdraw an acceptance"
            .doc("Withdraws the acceptance of the resource's terms. Needs server `admin`.")
            .see("resource-licences")
            .json_h("200", "The resource.", "Resource", etag)
            .errors(&[403, 404, 503]);

        GET "/$/resources/{id}/license" => "getResourceLicense", "Get a version's licence obligations"
            .doc("The licences that apply to a version, propagated through its imports and its graphs' sources, the class of each graph, whether the data may be redistributed and the verdict of the licence gate under `serve --license-policy`. Needs a catalog grant for the resource. A reader of the dataset that a dataset resource describes gets the obligations of the graphs it may read whole, with the id, version, licence and digests of a hidden source.")
            .see("resource-licences")
            .q_str("version", "The version; the current version by default.")
            .ok("The report.", "LicenseReport")
            .errors(&[404, 503]);

        GET "/$/resources/{id}/notice" => "getResourceNotice", "Get a version's NOTICE"
            .doc("The NOTICE of a version as plain text, with each licence, its attribution, its page, the digests of its files and the graphs it covers. Access follows the licence report.")
            .see("resource-licences")
            .q_str("version", "The version; the current version by default.")
            .resp("200", "The NOTICE.", Some(media_content([("text/plain", string())])))
            .errors(&[404, 503]);

        GET "/$/resources/{id}/header" => "getVocabularyHeader", "Read a vocabulary's header"
            .doc("Reads the `owl:Ontology` or `skos:ConceptScheme` header of each graph that holds the vocabulary, under the caller's grants and the server's query timeout and budgets, and lists where it disagrees with the current version's record. Changes nothing. Needs a catalog grant for the resource.")
            .see("vocabulary-resources")
            .ok("The headers.", "VocabularyHeader")
            .errors(&[404, 409, 503]);

        GET "/$/resources/{id}/usage" => "getResourceUsage", "Read what uses a resource"
            .doc("The graphs that were last loaded from a version of the resource, over the datasets that the caller may query, with the raw and stored bytes of its files. A graph appears only when the caller may read all of it. Needs a catalog grant for the resource.")
            .see("storage-accounting")
            .ok("The usage.", "ResourceUsage")
            .errors(&[404, 408, 503]);

        POST "/$/resources/{id}/check" => "checkResource", "Check upstream for a new version"
            .doc("Asks the origin whether the watched files changed, with a conditional request where the origin gives validators, and reads a changed file into the source store. A digest that no version has becomes a proposal, which the check never adds itself. A source has one check at a time (`409 source-check-running`), and an origin's `Retry-After` is kept (`429 source-retry-later`). When the schedule or the resource changes during the check, it records nothing but the bytes it fetched (`409 source-check-superseded`). Needs a read-write catalog grant for the resource and accepted terms.")
            .see("source-checks")
            .ok("What the check found.", "SourceCheck")
            .errors(&[400, 403, 404, 408, 409, 429, 502, 503, 507])
            .pipe(background);

        GET "/$/resources/{id}/schedule" => "getResourceSchedule", "Read a resource's check schedule"
            .doc("The schedule, the last check, the proposed version and the bytes that checks fetched today. Needs a catalog grant for the resource.")
            .see("source-checks")
            .ok("The schedule.", "SourceSchedule")
            .errors(&[404, 503]);

        PUT "/$/resources/{id}/schedule" => "replaceResourceSchedule", "Replace a resource's check schedule"
            .doc("The caller becomes the creator, and each scheduled check needs the grants that the creator has then. A new schedule is due at once. Needs a read-write catalog grant for the resource, and an account of a user for an interval.")
            .see("source-checks")
            .json_req("SourceScheduleInput")
            .ok("The schedule.", "SourceSchedule")
            .errors(&[400, 403, 404, 503]);

        POST "/$/resources/{id}/versions/{version}/fetch" => "fetchResourceVersion", "Fetch a version's files into the source store"
            .doc("Reads and verifies every distribution of a pinned version without a load, so that a later load needs no request to the origin. An offline server verifies files that the store holds and refuses to fetch others with `409 outbound-disabled`. Needs a read-write catalog grant for the resource and accepted terms.")
            .see("source-checks")
            .ok("The verified files.", "SourceFetch")
            .errors(&[400, 403, 404, 408, 409, 502, 503, 507])
            .pipe(background);

        POST "/api/v1/server/catalog/resources/{id}/versions/{version}/pin" => "pinResourceVersion", "Fetch a version's unpinned files and pin their checksums"
            .doc("Reads each distribution that has no SHA-256 digest into the source store and records the digest and size that the server computed on the version. Later loads verify the files against these pins. A digest that exists is never replaced, and a version whose files are all pinned answers with an empty list. Every hop must use HTTPS (`502 source-insecure`), except for a loopback address and a resource of `serve --source-insecure-promotion`. Loads and schedules never pin a file themselves. An offline server refuses the request with `409 outbound-disabled`. Needs a read-write catalog grant for the resource and accepted terms.")
            .see("trust-on-first-use")
            .ok("The files that the request pinned.", "SourcePin")
            .errors(&[400, 403, 404, 408, 409, 502, 503, 507])
            .pipe(|o| background_as(o, "SourcePinTask"));

        POST "/$/resources/{id}/versions/{version}/mirror" => "mirrorResourceVersion", "Promote a version to a mirror"
            .doc("Replaces the graph of a mirror dataset with the version in one commit, as a durable job of the dataset. The first promotion makes an empty graph the mirror, and only promotions write it afterwards. A dataset mirrors one resource in one graph (`409 mirror-exists`, `409 mirror-graph-in-use`). Promoting the files that the mirror holds commits nothing. A newer request ends an unfinished one (`409 mirror-superseded`). Needs a read-write catalog grant for the resource, accepted terms and `admin` on the whole dataset, for a caller that the server can resolve after the request.")
            .see("source-mirrors")
            .json_req("SourceMirrorInput")
            .ok("The mirror.", "SourceMirror")
            .errors(&[400, 403, 404, 408, 409, 502, 503, 507])
            .pipe(background);

        POST "/$/resources/{id}/versions/{version}/retire" => "retireResourceVersion", "Retire a version"
            .doc("Keeps the version with its provenance and refuses new loads, fetches and mirrors of it (`409 version-retired`). A load that used it can be repeated from its manifest. The source store keeps its files while a graph, a mirror or a schedule depends on them. Retiring it again changes nothing. Needs a read-write catalog grant for the resource.")
            .see("source-mirrors")
            .ok("The resource.", "Resource")
            .errors(&[403, 404, 503]);

        GET "/$/resources/{id}/recipes" => "getVocabularyRecipes", "Export PURL or w3id redirection recipes"
            .doc("Generates Apache `.htaccess` rules (for `w3id.org` or a self-hosted domain) or PURL redirection recipes for a vocabulary resource's hosted namespaces and version IRIs. Representation negotiation is delegated to Sparkles. Returns `text/plain` by default or JSON on `Accept: application/json` or `format=json`. Needs a catalog grant for the resource.")
            .see("linked-data-publishing")
            .q_enum("kind", &["w3id", "htaccess", "purl"], "Recipe target (`w3id` by default).")
            .q_str("base", "Public `http(s)` base URL of this Sparkles server.")
            .q_str("mount", "Optional `.htaccess` directory mount to strip from `RewriteRule` patterns (defaults to the shared first path segment for `w3id`, or site root for `htaccess`).")
            .q_enum("format", &["text", "json"], "Response format (`text` by default).")
            .resp_h("200", "The generated recipe.", Some(media_content([
                ("text/plain", string()),
                ("application/json", sref("RecipeExport")),
            ])), headers! { "Vary" => "`Accept`." })
            .errors(&[400, 404, 409, 503]);

        POST "/$/resources/{id}/install/{ds}" => "installVocabularyPrefixes", "Install a vocabulary's prefixes"
            .doc("Binds the namespaces of the vocabulary and of the vocabularies its current version imports as prefixes of the dataset in one settings write, which honours the operator's locks and the prefix limit. A prefix the dataset binds to another IRI is `409 prefix-conflict` unless `replace=true`. Needs `admin` on the dataset and a catalog grant for the resource.")
            .see("vocabulary-resources")
            .q_bool("replace", "Rebind prefixes that the dataset binds to other IRIs.")
            .ok("What the write bound.", "PrefixInstall")
            .errors(&[400, 403, 404, 409, 503]);
    }}

    let ld_content = || {
        media_content([
            ("text/html", string()),
            ("text/turtle", string()),
            ("application/ld+json", string()),
            ("application/rdf+xml", string()),
            ("application/n-triples", string()),
        ])
    };
    let ld_headers = headers! {
        "Vary" => "`Accept`.",
        "Link" => "Alternate representation links (and `rel=\"original\"` for historical snapshots of live IRIs).",
        "Sparkles-Describe-Truncated" => "`true` when the bounded DESCRIBE reached its triple or term limit.",
        "Sparkles-At" => "Resolved point-in-time selector when reading a single dataset's pinned snapshot or historical state.",
        "Sparkles-Head" => "Current head commit sequence of the resolved dataset when reading a historical state.",
        "Memento-Datetime" => "HTTP-date timestamp of the resolved historical commit (RFC 7089).",
        "Content-Security-Policy" => "Script-free Content Security Policy sent on `text/html` responses.",
        "Sparkles-License-Warning": license_warning(),
    };
    let ld_redirect_headers = headers! {
        "Location" => "The document URL for the negotiated representation.",
        "Vary" => "`Accept`.",
        "Sparkles-License-Warning": license_warning(),
    };
    let ld_vary_header = headers! { "Vary" => "`Accept`." };
    let ld_common = |o: Op| {
        o.see("linked-data-publishing")
            .q_enum("format", &["html", "turtle", "jsonld", "rdfxml", "ntriples"], "Override `Accept` negotiation (`html`, `turtle`, `jsonld`, `rdfxml` or `ntriples`).")
            .q_str("version", "Catalog version name to resolve against its pinned snapshot.")
            .params(&[
                "at",
                "describe",
                "describeLabels",
                "describeReifiers",
                "describeMaxTriples",
                "describeMaxDepth",
                "jsonld",
                "jsonldContext",
                "jsonldFrame",
            ])
            .resp_h("200", "The negotiated HTML or bounded DESCRIBE RDF representation.", Some(ld_content()), ld_headers.clone())
            .json_h("406", "No supported representation matches `Accept`.", "Error", ld_vary_header.clone())
            .errors(&[400, 403, 404, 408, 410, 503, 507])
    };

    routes! { p, tag = "Catalog" => {
        GET "/ld" => "resolveLinkedData", "Resolve a hosted IRI with content negotiation"
            .doc("Resolves an IRI under a hosted vocabulary namespace or configured version IRI. Slash IRIs answer `303 See Other` with `Vary: Accept` to `/ld/doc`; hash IRIs answer `200 OK` directly. Shows only data the caller is permitted to read.")
            .q_req_str("iri", "The absolute IRI to resolve.")
            .resp_h("303", "Redirect from a slash IRI to its negotiated document representation.", None, ld_redirect_headers.clone())
            .pipe(ld_common);

        GET "/ld/doc" => "getLinkedDataDocument", "Get the document representation of a hosted IRI"
            .doc("Returns the negotiated HTML or bounded `DESCRIBE` RDF representation of a hosted IRI directly with `200 OK` and `Vary: Accept`. Shows only data the caller is permitted to read.")
            .q_req_str("iri", "The absolute IRI to describe.")
            .pipe(ld_common);

        GET "/ld/ns/{prefix}" => "resolveHostedNamespace", "Resolve a hosted namespace root by prefix"
            .doc("Resolves the namespace IRI owned by `prefix`. Hash namespaces answer `200 OK` directly; slash namespaces answer `303 See Other` with `Vary: Accept`.")
            .resp_h("303", "Redirect from a slash namespace IRI to its negotiated document representation.", None, ld_redirect_headers.clone())
            .pipe(ld_common);

        GET "/ld/ns/{prefix}/" => "resolveHostedNamespaceSlash", "Resolve a hosted namespace root by prefix with a trailing slash"
            .doc("Resolves the namespace IRI owned by `prefix`, matching PURL partial redirects with an empty suffix. Hash namespaces answer `200 OK` directly; slash namespaces answer `303 See Other` with `Vary: Accept`.")
            .resp_h("303", "Redirect from a slash namespace IRI to its negotiated document representation.", None, ld_redirect_headers.clone())
            .pipe(ld_common);

        GET "/ld/ns/{prefix}/{*local}" => "resolveHostedTerm", "Resolve a term under a hosted namespace prefix"
            .doc("Resolves `<namespace_iri><local>` for the hosted namespace owned by `prefix`. Slash IRIs answer `303 See Other` with `Vary: Accept`; hash IRIs answer `200 OK` directly.")
            .resp_h("303", "Redirect from a slash IRI to its negotiated document representation.", None, ld_redirect_headers)
            .pipe(ld_common);
    }}

    publication(p);
}

fn publication(p: &mut Paths) {
    let begin = |route, id, title| {
        op(GET, route, id, "Catalog", title)
            .see("linked-data-publishing")
            .errors(&[400, 404, 408, 429, 503, 507])
    };
    let cache = headers! {
        "Cache-Control" => "Private, with storage prohibited.",
        "Sparkles-License-Warning": license_warning(),
    };
    let doc_headers = headers! {
        "Cache-Control" => "Private, with storage prohibited.",
        "Content-Disposition" => "Attachment for a static HTML export when download is true.",
        "Content-Security-Policy" => "Script-free Content Security Policy.",
        "Sparkles-License-Warning": license_warning(),
    };
    for (route, id, title) in [
        (
            "/$/ontology/{ds}/doc",
            "getOntologyDocumentation",
            "Get dataset ontology documentation",
        ),
        (
            "/ld/resources/{id}/doc",
            "getCatalogDocumentation",
            "Get catalog resource documentation",
        ),
    ] {
        p.add(
            begin(route, id, title)
                .doc("Generates self-contained HTML from the asserted RDF the caller can query. The licence policy can refuse publication with `403 license-policy-refused`.")
                .q_str("iri", "Render one term's documentation instead of the whole scope.")
                .q_bool("download", "Download a standalone HTML file.")
                .resp_h("200", "The generated documentation.", Some(media_content([("text/html", string())])), doc_headers.clone())
                .errors(&[403]),
        );
    }

    let search_schema = obj_schema! {
        *"total": int(),
        *"hits": array(obj_schema! {
            *"iri": string(),
            *"ontology": string(),
            *"label": string(),
            *"kind": string_enum(&["class", "property", "individual", "ontology"]),
            *"documentation": string(),
        }),
        *"facets": map_of(int()),
    };
    p.add(
        begin("/ld/search", "searchCatalogTerms", "Search published terms")
            .doc("Searches the caller's readable catalog terms. Facets count every match in each ontology before paging.")
            .q_req_str("q", "The search text, at most 1000 bytes.")
            .q_enum("mode", &["hybrid", "lexical", "vector", "prefix"], "Ranking or autocomplete mode. The default is hybrid.")
            .q_str("ontology", "Repeat or pass comma-separated catalog resource ids.")
            .q_str("lang", "Preferred label language.")
            .q_int("limit", "The page size, 1 to 100. The default is 20.")
            .q_int("offset", "The number of matches to skip. Offset plus limit must be at most 10000.")
            .errors(&[403])
            .json_inline_h("200", "Visible matches and ontology facets.", search_schema, cache.clone()),
    );

    let ols_reply = |op: Op, description, required: &[&str]| {
        let schema = any_obj().open_obj().extra(
            "required",
            J::Array(required.iter().map(|r| J::String((*r).into())).collect()),
        );
        op.errors(&[403])
            .json_inline_h("200", description, schema, cache.clone())
    };
    let ols_page = |op: Op| {
        op.q_int("page", "The zero-based page number.")
            .q_int("size", "The page size, 1 to 100. The default is 20.")
            .q_str("lang", "Preferred label language.")
    };

    p.add(
        begin("/ols4/api", "getOlsIndex", "Discover OLS resources").json_inline_h(
            "200",
            "Links to the OLS4-compatible endpoints.",
            any_obj()
                .open_obj()
                .extra("required", J::Array(vec![J::String("_links".into())])),
            headers! { "Cache-Control" => "Private, with storage prohibited." },
        ),
    );
    for (route, id, title) in [
        ("/ols4/api/search", "searchOlsTerms", "Search OLS terms"),
        ("/ols4/api/select", "selectOlsTerms", "Select OLS terms"),
        (
            "/ols4/api/suggest",
            "suggestOlsTerms",
            "Autocomplete OLS labels and synonyms",
        ),
    ] {
        let search = begin(route, id, title)
            .q_req_str("q", "The search text, at most 1000 bytes.")
            .q_int("rows", "The page size, 1 to 100. The default is 10.")
            .q_int(
                "start",
                "The number of matches to skip. Start plus rows must be at most 10000.",
            )
            .q_str(
                "ontology",
                "Repeat or pass comma-separated catalog resource ids.",
            )
            .q_str("type", "Repeat or pass comma-separated entity types.")
            .q_str("lang", "Preferred label language.")
            .q_str(
                "queryFields",
                "Comma-separated label, synonym, description or identifier fields.",
            )
            .q_bool("obsoletes", "Include obsolete terms.");
        let search = if route.ends_with("/suggest") {
            search
        } else {
            search.q_bool("exact", "Match complete normalized values only.")
        };
        p.add(ols_reply(
            search,
            "An OLS4 search response.",
            &["response", "responseHeader"],
        ));
    }

    let hal = &["_embedded", "_links", "page"];
    p.add(ols_reply(
        ols_page(begin(
            "/ols4/api/ontologies",
            "listOlsOntologies",
            "List OLS ontologies",
        )),
        "A page of visible catalog ontologies.",
        hal,
    ));
    p.add(ols_reply(
        begin(
            "/ols4/api/ontologies/{id}",
            "getOlsOntology",
            "Get an OLS ontology",
        )
        .q_str("lang", "Preferred label language."),
        "Visible ontology metadata.",
        &["ontologyId", "config", "_links"],
    ));
    p.add(ols_reply(
        ols_page(begin(
            "/ols4/api/ontologies/{id}/terms",
            "listOlsTerms",
            "List OLS terms",
        ))
        .q_str("iri", "Filter by an absolute term IRI.")
        .q_str("short_form", "Filter by the short form.")
        .q_str("obo_id", "Filter by the OBO identifier."),
        "A page of visible ontology terms.",
        hal,
    ));
    p.add(ols_reply(
        begin(
            "/ols4/api/ontologies/{id}/terms/{iri}",
            "getOlsTerm",
            "Get an OLS term",
        )
        .q_str("lang", "Preferred label language."),
        "The visible term document.",
        &["iri", "label", "ontology_name", "_links"],
    ));
    p.add(ols_reply(
        ols_page(begin(
            "/ols4/api/ontologies/{id}/terms/{iri}/{relation}",
            "getOlsTermRelations",
            "Browse the asserted OLS hierarchy",
        )),
        "A page of visible parents, children, ancestors or descendants.",
        hal,
    ));
}
