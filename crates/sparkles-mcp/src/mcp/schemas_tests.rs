use super::McpConfig;
use super::schemas::{self, ToolDef};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

fn canonical_tool_json(def: &ToolDef) -> Value {
    json!({
        "name": def.name,
        "title": def.title,
        "description": def.description,
        "input": def.input,
        "output": def.output,
        "read_only": def.read_only,
        "open_world": def.open_world,
        "destructive": def.destructive,
    })
}

fn sha256_hex(v: &Value) -> String {
    let bytes = serde_json::to_vec(v).expect("canonical json");
    let digest = Sha256::digest(&bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

const WHY_EMPTY_OUTPUT_SHA256: &str =
    "87ae1cae59f8aa87534b907c1ab10f5f69d5c1b9017af0dcc30e5dc947ec264e";

/// Canonical SHA-256 digests of every tool definition under `allow_update: true, allow_service: true`.
const READ_WRITE_TOOL_DIGESTS: &[(&str, &str)] = &[
    (
        "list_datasets",
        "fd64112cfd3e0568b7d4534d4fc2316f74f832a797503a6066faa72352e66f9d",
    ),
    (
        "describe_schema",
        "92cb87001f8c82680673be13f7bcaaf9f0416e7b559ae49dce878eb05602c744",
    ),
    (
        "draft_shapes",
        "9cffb46f7f8cb8b4c7f60e677f6822edce52c026ee47ba2e032ab1f10b618e58",
    ),
    (
        "diff_schema",
        "9d741ec348cda0e12a21a45cb003727d1186376ca3160289ce08ac7921df42bd",
    ),
    (
        "sparql_query",
        "6ef1bc35e1b8fbb569ec9b96744677603c3997880a23f5469d99f75a65623c91",
    ),
    (
        "explain_query",
        "49866a5f055baae5a905754f071d3bc749fde0efe78f3f1c5e2a165fdb1bcb14",
    ),
    (
        "describe_resource",
        "12e0b36384c154d79b46377f9f386d24a00ebb36a321c1c22fda5f0a7a41f8a9",
    ),
    (
        "find_paths",
        "0210eaa4fd4adaf8bea251ce17da09aacf1c81f5c043de7f46c9fe87e44b3827",
    ),
    (
        "graph_algorithm",
        "5cb8ca02ca8140b7e0819d75bb02e57b985c5b06607dfa7bdeb30cb9ef770257",
    ),
    (
        "list_commits",
        "1fa4641e016ea77e89499f69b30d4cb523216c3edae13f55c8db93f21101c52c",
    ),
    (
        "list_changes",
        "fc7fba6d19a3903816d62a0c95ea1eeefe10060df3dfacc82ab20796ec50d645",
    ),
    (
        "search_text",
        "9f7be5e9f2643f30ddd41eb91d1ecdfafcaac96427762b9e86cfab789867df19",
    ),
    (
        "similar_entities",
        "c6bd322387c54a89111e9e978153b3c3937fcf34c4f496c9d06ddae60d384cd6",
    ),
    (
        "search_semantic",
        "19088e7baeafbea50d4d8a5edea925ac814244b040b151c95bd550af1e0f337f",
    ),
    (
        "check_query",
        "cad134a6a1030b6911c13a32bfbaf71d793c9b45f2a7e3962c5d8a479a830336",
    ),
    (
        "similar_queries",
        "a63aeda6bd1bd243868a72b425ce6b90fb526a0f298bf19926781c46708bd38b",
    ),
    (
        "link_entities",
        "2551c62b4e4d96d1219b1b5aea00f3951ece58dc2712029027497c8774a39752",
    ),
    (
        "recall",
        "f109f7f24c52af5e1c860d3ebf12a16ba00a107b42bf787c710545136c05d025",
    ),
    (
        "community_reports",
        "b5c1ac5677b2df0c467a9dc85b6b544c91ab8471451b19381ac5b32b52a3697e",
    ),
    (
        "why_empty",
        "46594b55995fad0ef77be344c0e126c52771b1e157a03855b63bed8e1a43ba3b",
    ),
    (
        "ask",
        "d0c07242401bed68bc78aafb3bf4fc5b9bda363cb77422f36886c8b9016eb14b",
    ),
    (
        "explain_inference",
        "50ea01d8ab71a3cb59a66bcf3774ccc70344b87953ca228133db27e386deac80",
    ),
    (
        "entailment_diff",
        "652685079d6ba809e5e7b864878e63d0ad228bdf07e4b55bd2eb6ef11319c684",
    ),
    (
        "share_query",
        "9b63a25bc967ea4bdcc63a909fdf750e8c173198f94020c704cfdd89f2bd13a6",
    ),
    (
        "validate_shacl",
        "9d206342f6eac125f14d638c0528f898d716422c6b0e77134dd5fc9027d13432",
    ),
    (
        "validate_shex",
        "49f2a8ad8321a592e70eca40df6e2e700e2015bfd4f7719aeb5b8b1857068539",
    ),
    (
        "format",
        "85a89f679f8e0c4caaafb22ba7f02522cd531bef92317f6019536c6bdc410de7",
    ),
    (
        "lint",
        "461c7577bcebae69528178d6557ee6875c326a934a01d7b15ef9c69e271ce887",
    ),
    (
        "graphql_query",
        "4b3afe71ea2b11ca9d0833fc9b265304aa09620b0bb33ae2dfac7a9c6d64ba99",
    ),
    (
        "sparql_update",
        "fde5813263f6562481f680936d1d2ab64a7e088739a529c47d50fee76b37ade1",
    ),
    (
        "impact_analysis",
        "31bb2aa4ee2fd643721228ab9fc89f3a89de604f7aada0065fddd94423677b03",
    ),
    (
        "recommend",
        "c87cc4a16c079258fae28d729763672a6665d5ccf55a2c891eadf8b9d7f0f860",
    ),
    (
        "explain_path",
        "03f9030c0a809e26e235d263a832ead423d2bc09307fcf2274438221dda4e65d",
    ),
    (
        "shape_template",
        "2b10c44203b875556ba17dd42294c65ffa437ea38d0160326e6479362ee15c9a",
    ),
    (
        "propose_claims",
        "76c1a01995890f34effd8aeb851e2fc79370ee0a42af4f3cea91f6059a094cdd",
    ),
    (
        "review_claims",
        "4072867ce2c2af23c62f62da38df99b1e229913502724097c85473aa9fd5a94d",
    ),
    (
        "withdraw_claims",
        "b2ff419b20091098b677aa62ea7bb69ddde5e8a793a210cd44a744dc6e931653",
    ),
    (
        "resolve_evidence",
        "bcb2f82167b27e4c586b951b63e18615469dc69390f8f06f7aad10778fad6365",
    ),
    (
        "resolve_identities",
        "69bc8a919a65016748d713bf97ab16eb102c44dd84e073387715725170d8a463",
    ),
    (
        "find_evidence_dependents",
        "1c04a91f7094a0a62bf9b07d40f003073cdc34c8b9c408cc4ec2d831ba24bb5a",
    ),
    (
        "ontology_axioms",
        "8e58cfba821ab11f1325b2e83d590c37fe9d206d7dd57b99968d20b91a649b18",
    ),
    (
        "ontology_entities",
        "2535089e2e5f28ba0be49ba4067337977dbe38f50ce4b290a278f698752046ab",
    ),
    (
        "ontology_entity",
        "ca83703fe866dce066f5c4d5d04e38db93f6298db36f6581b023001fbadb15d7",
    ),
    (
        "ontology_classify",
        "aab92f715d0954e1666eb025a72c0fb8da0c4628b5559bf82e6bde3ad65907b7",
    ),
    (
        "ontology_dl_query",
        "944ae73dde273ea26c25e3f3f72da61f4f9147bc4be5fbb8ce1a86aa0b91d801",
    ),
    (
        "ontology_parse",
        "81dae31e583c56e0c1fa669bd80038d1189bbce4e761ab22ba893a91ec090a63",
    ),
    (
        "assert_facts",
        "11a485672584d585996f6b4cb6bea7f371c2fd65614f211035535262387269a0",
    ),
    (
        "register_source",
        "ebe820b4c96007bc2d29a6e01b10ba50c9ec665b52265f707166ddcf0dc389c1",
    ),
    (
        "read_chunks",
        "d6d33de726f8c3bee929d2e8f39b317ab1c5978197df35385055274a76b02645",
    ),
    (
        "list_sources",
        "b50415dcea4c84aae2e4d848467c308f301900c5521945d2704d78088c293e79",
    ),
    (
        "ingest_profile",
        "cab1927b1a3575faa20915bf3151dc7f44f5fc6da11775ad8d85833873269281",
    ),
    (
        "list_branches",
        "671534aabaccbf772c98175b99c28309066f52dc1f7e1218fd6ed8fb62a5f5c0",
    ),
    (
        "create_branch",
        "f0ed8c2ca0bce6cdb7be63772d8c716ccc9ea2c772367edeb36dcebb952b74e2",
    ),
    (
        "handoff_branch",
        "a981e1d4f8c88e294afbc0e6c41963001603ee98ae3ceff22d1f547e94e25256",
    ),
    (
        "merge_branch",
        "8504cacd128061eb5c67a7f5032df130396e753366c53a421850f8473fbbae25",
    ),
    (
        "delete_branch",
        "ee00355a092b1eb2d6b6a08c829e01d634752fbe2609e73cbd621ba5867340bb",
    ),
    (
        "catalog_sources",
        "7f7d5513e81b8d3b744ea55ff286f4e912a04ecf8ca47c1611b633dfa20ec7e9",
    ),
    (
        "catalog_plan",
        "8229dcfc48c295dcae57ae7c82006b9da1d8f8a1461e0d4a3b1466a1a8771fca",
    ),
    (
        "catalog_harvest",
        "218cdd8e2931d3bf5d8efeaf459284bb34a0576f508f3f05266cdbe307f2b2de",
    ),
    (
        "catalog_import_lock",
        "5a40dfa1ddf4ff946faedea2e4dced451641ab77aab325468bb04fa23537d349",
    ),
    (
        "catalog_manifest",
        "93f2533cd8a89b81103c9adb2ca1ce004e764323bfe98c60520f591bb9f62b0b",
    ),
    (
        "catalog_load",
        "d49952641536c49c88a2a19d3f09e7c8b856a53dbe9ba44c701c2ed74f432544",
    ),
    (
        "catalog_reload",
        "7ed498090ce87aee8dee50ac4e94a93df77f7fbd823e6fce85946ea5ce3d4bbd",
    ),
    (
        "catalog_install_bundle",
        "d86f3281dc86d3694a73b85e1fc0376544b6e7a37eaadefac80a9d688a61736d",
    ),
    (
        "catalog_mint_iri",
        "127ed54c2153e16a10f4e8c6ca9ad1316a46c368caa8f795af570b75ab5f4f29",
    ),
    (
        "list_views",
        "6182a15b16a5840c876bfd3686b29e11df664aab06544295aceaa27ae92218fb",
    ),
    (
        "read_view",
        "47321f6ef4bbc71acd55f7bd6e5aeb87891fdcce8dfb39223d63694d192f249d",
    ),
    (
        "watch_query",
        "d95033280322fe31aefc3f0b309faedd64f0f1ff602adc857ac875d9a32a5055",
    ),
    (
        "put_view",
        "c4c9a0b10cd6d0ece7ba06126bc24cae2a830b3f413e28604ca81d19feb4f6ee",
    ),
    (
        "rebuild_view",
        "c8d5e7f02838cf93e901339eb5452f5f303d89c659668909004fa072e2d2dff6",
    ),
    (
        "delete_view",
        "42f78c5b2e97295a1a625416859b4a261db3c9c205b0a3dcd9824f5a35d06541",
    ),
    (
        "list_jobs",
        "b8e4815638f1641e9cb84dd698127eae7e7433d1e5f34a780f00268915972d44",
    ),
    (
        "get_job",
        "a6812cb44d343dcd5773a1bc73bf500d97ad89b3bb783528a9f07703a86ad8dd",
    ),
    (
        "submit_job",
        "1297d877389a3e0c89aa0247eb43721f7ab506feff4fa13c5d1b6b8b97be559a",
    ),
    (
        "cancel_job",
        "b8bf6f840e87791c65489a774a2e0283a108f60a05015c103d71f6cb76f0e29b",
    ),
    (
        "list_deliveries",
        "3ff35b0de02b1207b626a69c022f24afd394cc3ec0d195edb0c0ddc074bcc2af",
    ),
    (
        "list_recurring_jobs",
        "e71011fdca132fdb4c2f035ce9af5a543658e4f9c6e1d79f16aadbc8fea811b8",
    ),
    (
        "put_recurring_job",
        "5463083eeb4030080c2018e367bc160e1d5edea5a743561812831db7a812c395",
    ),
    (
        "pause_recurring_job",
        "1d3d1b3da85c132f218671114500f0d45ec8833bf7430cc4e77c49e44ab3dc7d",
    ),
    (
        "delete_recurring_job",
        "32b2e9b1ceec85542875c099cdb470679a505bc139c60c555fc86da3013310b2",
    ),
    (
        "get_query_reasoning",
        "631962c10f4661f8a8f194c50de461a1310ca215c996cd3dcb8d76e9ad418eb3",
    ),
    (
        "set_query_reasoning",
        "fb7dd3814a0b0463f0b3a3d6a657602fde2c893ba886d20bbc15f2b969be9575",
    ),
    (
        "get_gate",
        "d19de93ce03fdff18c77ec407121f957f68a8ef1b7d4923db3038413c9a085c8",
    ),
    (
        "set_gate",
        "a639bc962c4dd67779206379760268809d441c1ebbfc871dd6a68d3e977e7766",
    ),
    (
        "gate_runs",
        "e02f2fb23c5900066e6315767028f1c859df0132a2c81d6b2879249d9a80a2d8",
    ),
];

/// Pinned set of write tools excluded when `allow_update` is false.
const EXPECTED_WRITE_TOOLS: &[&str] = &[
    "sparql_update",
    "propose_claims",
    "review_claims",
    "withdraw_claims",
    "assert_facts",
    "register_source",
    "create_branch",
    "handoff_branch",
    "merge_branch",
    "delete_branch",
    "catalog_load",
    "catalog_reload",
    "catalog_install_bundle",
    "catalog_mint_iri",
    "put_view",
    "rebuild_view",
    "delete_view",
    "submit_job",
    "cancel_job",
    "put_recurring_job",
    "pause_recurring_job",
    "delete_recurring_job",
    "set_query_reasoning",
    "set_gate",
];

/// `sparql_query` canonical digest when `allow_service` is false (`open_world: false`).
const SPARQL_QUERY_NO_SERVICE_SHA256: &str =
    "6a2c9dd2bfe08b9a0fbf7714b5da77324eb152f9946bf6dfa708ccc75a17027e";

/// Tools whose schema switches to a read-only variant when `allow_update` is false.
const NO_UPDATE_OVERRIDES: &[(&str, &str)] = &[
    (
        "ontology_axioms",
        "17470787a380656b53ff6a46ad8a406281eb989e4d0c85d9e31ece3966689d61",
    ),
    (
        "ontology_classify",
        "3d127c533828a3c75903d51e985250871ef85762fce72be69d2df3e1a4ebd061",
    ),
];

fn feature_enabled(name: &str) -> bool {
    const GATED: &[(&str, bool)] = &[
        ("search_text", cfg!(feature = "text")),
        ("explain_inference", cfg!(feature = "reasoning")),
        ("entailment_diff", cfg!(feature = "reasoning")),
        ("shape_template", cfg!(feature = "shacl")),
        ("validate_shacl", cfg!(feature = "shacl")),
        ("validate_shex", cfg!(feature = "shex")),
        ("format", cfg!(feature = "fmt")),
        ("lint", cfg!(feature = "fmt")),
        ("graphql_query", cfg!(feature = "graphql")),
        ("ontology_axioms", cfg!(feature = "ontology")),
        ("ontology_entities", cfg!(feature = "ontology")),
        ("ontology_entity", cfg!(feature = "ontology")),
        ("ontology_classify", cfg!(feature = "ontology")),
        ("ontology_dl_query", cfg!(feature = "ontology")),
        ("ontology_parse", cfg!(feature = "ontology")),
    ];
    GATED
        .iter()
        .find(|(n, _)| *n == name)
        .is_none_or(|(_, on)| *on)
}

fn expected_tools(allow_update: bool, allow_service: bool) -> Vec<(&'static str, &'static str)> {
    READ_WRITE_TOOL_DIGESTS
        .iter()
        .copied()
        .filter(|(name, _)| feature_enabled(name))
        .filter(|(name, _)| allow_update || !EXPECTED_WRITE_TOOLS.contains(name))
        .map(|(name, digest)| {
            let digest = if !allow_service && name == "sparql_query" {
                SPARQL_QUERY_NO_SERVICE_SHA256
            } else if !allow_update
                && let Some((_, d)) = NO_UPDATE_OVERRIDES.iter().find(|(n, _)| *n == name)
            {
                *d
            } else {
                digest
            };
            (name, digest)
        })
        .collect()
}

#[test]
fn all_tool_schemas_match_canonical_baseline() {
    assert_eq!(READ_WRITE_TOOL_DIGESTS.len(), 85);
    let unique_baseline: BTreeSet<&str> = READ_WRITE_TOOL_DIGESTS.iter().map(|(n, _)| *n).collect();
    assert_eq!(unique_baseline.len(), READ_WRITE_TOOL_DIGESTS.len());

    assert_eq!(
        sha256_hex(&schemas::why_empty_output()),
        WHY_EMPTY_OUTPUT_SHA256,
        "why_empty_output() changed"
    );

    #[cfg(all(
        feature = "text",
        feature = "reasoning",
        feature = "shacl",
        feature = "shex",
        feature = "fmt",
        feature = "graphql",
        feature = "ontology"
    ))]
    {
        assert_eq!(expected_tools(false, false).len(), 61);
        assert_eq!(expected_tools(false, true).len(), 61);
        assert_eq!(expected_tools(true, false).len(), 85);
        assert_eq!(expected_tools(true, true).len(), 85);
    }

    for (allow_update, allow_service) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let label = format!("allow_update={allow_update}, allow_service={allow_service}");
        let cfg = McpConfig {
            allow_update,
            allow_service,
            ..McpConfig::default()
        };
        let defs = schemas::tools(&cfg);
        let expected = expected_tools(allow_update, allow_service);
        let actual_names: Vec<&str> = defs.iter().map(|d| d.name).collect();
        let expected_names: Vec<&str> = expected.iter().map(|(n, _)| *n).collect();
        assert_eq!(
            actual_names, expected_names,
            "{label}: tool count, order, or membership changed"
        );
        for (def, (name, digest)) in defs.iter().zip(expected) {
            assert_eq!(def.name, name);
            let actual = sha256_hex(&canonical_tool_json(def));
            assert_eq!(
                actual, digest,
                "{label}: schema changed for tool `{}`",
                def.name
            );
        }
    }
}
