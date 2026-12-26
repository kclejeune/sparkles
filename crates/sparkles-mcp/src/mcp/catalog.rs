//! MCP access to the source manager using the same catalog and dataset operations as HTTP.

use super::Outcome;
use super::errors::ToolError;
use super::schemas::{SchemaExt, ToolDef, const_v, input_obj, int};
use super::tools::{Tools, parse};
use crate::resources::{Pin, load, manager, mint, recipe};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sparkles::guard::WriteOptions;

pub(super) const READ: &[&str] = &[
    "catalog_sources",
    "catalog_plan",
    "catalog_harvest",
    "catalog_import_lock",
    "catalog_manifest",
];
pub(super) const WRITE: &[&str] = &[
    "catalog_load",
    "catalog_reload",
    "catalog_install_bundle",
    "catalog_mint_iri",
];

pub(super) fn tool_defs() -> Vec<ToolDef> {
    let seq = || int().min(0);
    let pin = || input_obj("resource version").strs("resource version");
    let recipe = || {
        input_obj("kind format inputs")
            .p("kind", const_v("recipe"))
            .p("format", const_v(1))
            .a(
                "inputs",
                input_obj("source graph")
                    .p("source", pin())
                    .strs("graph")
                    .nullables("string", "files rdfFormat"),
            )
            .objs("prefixes recommendedIndexes")
    };
    let defs = [
        (
            "catalog_sources",
            "List catalog sources",
            "List the catalog sources that the caller's catalog grants show, with their versions and the caller's actions.",
            input_obj("").emit_empty_required(),
            false,
            false,
        ),
        (
            "catalog_plan",
            "Plan a catalog load",
            "Resolve a recipe's pinned files and graph targets. Requires a catalog grant for each source.",
            input_obj("recipe").p("recipe", recipe()),
            false,
            false,
        ),
        (
            "catalog_harvest",
            "Preview resource metadata",
            "Parse an uploaded public catalog document. Requires a read-write catalog grant.",
            input_obj("kind document")
                .e(
                    "kind",
                    "obo-foundry bioregistry lov ckan databus dcat qleverfile",
                )
                .strs("document"),
            false,
            false,
        ),
        (
            "catalog_import_lock",
            "Read an import lock",
            "Get the transitive import pins and their digests. Requires a catalog grant for each version.",
            pin(),
            false,
            false,
        ),
        (
            "catalog_manifest",
            "Read a source manifest",
            "Read the provenance for a load commit. Requires full Query access. The URL and size of a source also need a catalog grant.",
            input_obj("dataset commit")
                .with_dataset()
                .p("commit", seq()),
            false,
            false,
        ),
        (
            "catalog_load",
            "Load pinned sources",
            "Verify pinned source files and replace every target graph in one commit. Requires a read-write catalog grant for each source and Query and Upload grants on the target graphs.",
            input_obj("dataset recipe")
                .with_dataset()
                .p("recipe", recipe()),
            true,
            true,
        ),
        (
            "catalog_reload",
            "Reload pinned sources",
            "Replace the graphs of a source manifest using the same checksum-pinned files. Requires a read-write catalog grant for each source, full Query access and Upload grants on the target graphs.",
            input_obj("dataset commit")
                .with_dataset()
                .p("commit", seq()),
            true,
            true,
        ),
        (
            "catalog_install_bundle",
            "Install a vocabulary bundle",
            "Replace each pinned vocabulary graph and install its prefixes on main. Requires a read-write catalog grant for each source and Query and Upload grants on the target graphs.",
            input_obj("dataset resource version")
                .with_dataset()
                .strs("resource version"),
            true,
            true,
        ),
        (
            "catalog_mint_iri",
            "Mint a vocabulary IRI",
            "Reserve an IRI according to the vocabulary policy on main. Requires full Query access and Update access to the reservation graph.",
            input_obj("dataset resource")
                .with_dataset()
                .strs("resource label"),
            true,
            false,
        ),
    ];
    defs.into_iter()
        .map(
            |(name, title, description, input, write, destructive)| ToolDef {
                name,
                title,
                description,
                input: input.into(),
                output: None,
                read_only: !write,
                open_world: destructive,
                destructive,
            },
        )
        .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeArgs {
    recipe: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoadArgs {
    dataset: String,
    recipe: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestArgs {
    dataset: String,
    commit: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BundleArgs {
    dataset: String,
    resource: String,
    version: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MintArgs {
    dataset: String,
    resource: String,
    label: Option<String>,
}

fn result(value: impl Serialize) -> Result<Outcome, ToolError> {
    serde_json::to_value(value)
        .map(Outcome::Structured)
        .map_err(|e| ToolError::new("internal", 500, e.to_string()))
}

fn decode(value: &Value) -> Result<recipe::Recipe, ToolError> {
    recipe::decode(value.to_string().as_bytes()).map_err(catalog_error)
}

fn catalog_error(e: crate::resources::Error) -> ToolError {
    super::errors::from_api(e.into())
}

/// Whether a principal's grants alone, without the bound of its OAuth scopes, admit the
/// tool. The catalog itself decides each call.
pub(super) fn listed(server: &super::McpServer, p: &crate::auth::Principal, name: &str) -> bool {
    use crate::resources::grants::Tier;
    if !server.offers(name) {
        return false;
    }
    let full = p.without_oauth_scopes();
    let tier = manager::view(&server.state, &full).highest();
    match name {
        // minting follows the dataset's grants
        "catalog_mint_iri" => server.may_write_somewhere(&full),
        "catalog_harvest" => tier == Some(Tier::ReadWrite),
        _ if READ.contains(&name) => tier.is_some(),
        _ => tier == Some(Tier::ReadWrite) && server.may_write_somewhere(&full),
    }
}

/// Whether a wider OAuth scope would show the caller a catalog that its grants hold.
pub(super) fn scoped_out(server: &super::McpServer, p: &crate::auth::Principal) -> bool {
    let highest = |p| manager::view(&server.state, p).highest();
    highest(p) < highest(&p.without_oauth_scopes())
}

pub(super) fn run(t: &Tools, name: &str, args: Map<String, Value>) -> Result<Outcome, ToolError> {
    let p = &t.call.principal;
    let st = &t.server.state;
    let view = manager::view(st, p);
    let options = || -> Result<WriteOptions, ToolError> {
        crate::resources::http::writable(st).map_err(super::errors::from_api)?;
        if !t.cfg().allow_update {
            return Err(ToolError::new("forbidden", 403, "MCP writes are disabled"));
        }
        let timeout = st
            .limits
            .update_timeout
            .map_or(t.cfg().max_timeout, |cap| cap.min(t.cfg().max_timeout));
        Ok(WriteOptions {
            author: crate::http::author(p),
            deadline: Some(t.deadline(timeout)),
            cancel: Some(t.call.cancel.clone()),
            ..Default::default()
        })
    };
    let api = super::errors::from_api;
    let out = match name {
        "catalog_sources" => {
            if !args.is_empty() {
                return Err(ToolError::bad_argument(
                    "catalog_sources takes no arguments",
                ));
            }
            Outcome::Structured(manager::source_list(st, &view).map_err(api)?)
        }
        "catalog_plan" => {
            let a: RecipeArgs = parse(args)?;
            result(manager::load_plan(st, &view, &decode(&a.recipe)?).map_err(api)?)?
        }
        "catalog_harvest" => result(manager::harvest_preview(&view, parse(args)?).map_err(api)?)?,
        "catalog_import_lock" => {
            let pin: Pin = parse(args)?;
            result(manager::import_lock(st, &view, &pin).map_err(api)?)?
        }
        "catalog_manifest" | "catalog_reload" => {
            let a: ManifestArgs = parse(args)?;
            let ds = t.dataset(Some(&a.dataset))?;
            manager::require_manifest_reader(p, &ds).map_err(api)?;
            let manifest = load::read(st, &ds, a.commit).map_err(api)?;
            if name == "catalog_manifest" {
                result(manifest.shown(&view))?
            } else {
                let loaded = load::execute(
                    st,
                    &ds,
                    p,
                    manifest.recipe,
                    Some((a.commit, manifest.plan)),
                    options()?,
                )
                .map_err(api)?;
                return result(loaded.receipt);
            }
        }
        "catalog_load" => {
            let a: LoadArgs = parse(args)?;
            let ds = t.dataset(Some(&a.dataset))?;
            let loaded =
                load::execute(st, &ds, p, decode(&a.recipe)?, None, options()?).map_err(api)?;
            return result(loaded.receipt);
        }
        "catalog_install_bundle" => {
            let a: BundleArgs = parse(args)?;
            let ds = t.dataset(Some(&a.dataset))?;
            let pin = Pin {
                resource: a.resource,
                version: a.version,
            };
            let bundle = manager::bundle_recipe(st, &view, &pin).map_err(api)?;
            let loaded = load::execute(st, &ds, p, bundle, None, options()?).map_err(api)?;
            return result(loaded.receipt);
        }
        "catalog_mint_iri" => {
            let a: MintArgs = parse(args)?;
            let ds = t.dataset(Some(&a.dataset))?;
            let reservation = mint::reserve(
                st,
                &ds,
                p,
                &a.resource,
                mint::Request { label: a.label },
                options()?,
            )
            .map_err(api)?;
            return result(reservation);
        }
        _ => unreachable!("catalog tool not registered"),
    };
    if let Outcome::Structured(value) = &out {
        super::tools::evidence_bytes(value, t.cfg().max_bytes, &t.ctx(&[], 0.0))?;
    }
    Ok(out)
}
