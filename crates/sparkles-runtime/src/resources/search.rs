//! Filters over an already authorized catalog. Only fields visible to every
//! reader of a record participate, never its graph locations or linked pins.
use super::{CatalogFile, Resource};

#[derive(Debug, Default, Clone)]
pub struct Search {
    pub q: Option<String>,
    pub registry: Option<String>,
    pub license: Option<String>,
    pub limit: Option<usize>,
    pub offset: usize,
}

pub(super) fn page<T>(items: &mut Vec<T>, offset: usize, limit: Option<usize>) {
    items.drain(..offset.min(items.len()));
    if let Some(n) = limit {
        items.truncate(n);
    }
}

pub(super) fn matches<'a>(query: &str, fields: impl IntoIterator<Item = &'a str>) -> bool {
    let mut pending: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
    for field in fields {
        if pending.is_empty() {
            break;
        }
        let lower = field.to_lowercase();
        pending.retain(|word| !lower.contains(word));
    }
    pending.is_empty()
}

impl Search {
    fn accepts(&self, r: &Resource) -> bool {
        let input = &r.input;
        let urls = r
            .versions
            .iter()
            .flat_map(|v| &v.input.distributions)
            .map(|d| d.url.as_str())
            .chain(input.homepage.as_deref());
        let licenses = input
            .license
            .iter()
            .chain(r.versions.iter().filter_map(|v| v.input.license.as_ref()))
            .map(String::as_str);
        // Registered resources have no separate registry member. Use the
        // conventional registry prefix and the recorded locations.
        if let Some(registry) = &self.registry {
            let prefix = r.id.split(['.', '-', '_']).next().unwrap_or_default();
            if !prefix.eq_ignore_ascii_case(registry) && !matches(registry, urls.clone()) {
                return false;
            }
        }
        if let Some(license) = &self.license
            && !matches(license, licenses.clone())
        {
            return false;
        }
        self.q.as_deref().is_none_or(|q| {
            matches(
                q,
                [r.id.as_str(), input.title.as_str(), input.kind.as_str()]
                    .into_iter()
                    .chain(input.description.as_deref())
                    .chain(
                        input
                            .namespaces
                            .iter()
                            .flat_map(|n| [n.prefix.as_str(), n.iri.as_str()]),
                    )
                    .chain(licenses)
                    .chain(urls),
            )
        })
    }

    /// Preserve catalog order. Apply grants before calling this method so
    /// hidden rows cannot affect a page boundary.
    pub fn filter(&self, catalog: &mut CatalogFile) {
        catalog.resources.retain(|r| self.accepts(r));
        page(&mut catalog.resources, self.offset, self.limit);
    }
}

#[test]
fn candidate_search_pages_sorted_metadata_matches() {
    use super::harvest::{Kind, Request, preview};
    let mut found = preview(Request { kind: Kind::OboFoundry, document: serde_json::json!({
        "ontologies":[{"id":"b","tags":["Gene"],"license":{"label":"CC-BY"}},{"id":"a","title":"Gene CC-BY"}]
    }).to_string() }).unwrap();
    found.filter("gene cc-by", 1, Some(1));
    assert_eq!(found.candidates.len(), 1);
    assert_eq!(found.candidates[0].id, "b");
    found.filter("", usize::MAX, None);
    assert!(found.candidates.is_empty());
}

#[test]
fn dcat_descriptions_and_licences_are_searchable() {
    use super::harvest::{Kind, Request, preview};
    let mut found = preview(Request {
        kind: Kind::Dcat,
        document: r#"
            @prefix dcat: <http://www.w3.org/ns/dcat#> .
            @prefix dct: <http://purl.org/dc/terms/> .
            <urn:a> dct:description "École" ; dct:license <urn:cc0> ;
                dcat:distribution [ dcat:downloadURL <https://example.org/a.nt> ] .
        "#
        .into(),
    })
    .unwrap();
    found.filter("cc0 école", 0, None);
    assert_eq!(found.candidates.len(), 1);
}
