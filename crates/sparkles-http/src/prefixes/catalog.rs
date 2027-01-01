//! Curated offline namespace sets. Each entry is a prefix and an RDF IRI
//! stem, never a URL template or a registry lookup. Order breaks ties when
//! several registries give a namespace different preferred names.
use std::collections::{BTreeMap, BTreeSet};

pub type Bindings = BTreeMap<String, String>;

pub const PACKS: [&str; 4] = ["bioregistry", "lov", "prefix.cc", "obo"];

const BIOREGISTRY: &[(&str, &str)] = &[
    ("uniprot", "http://purl.uniprot.org/uniprot/"),
    ("uniprotkb", "https://identifiers.org/uniprot:"),
    ("up", "http://purl.uniprot.org/core/"),
    ("taxonomy", "http://purl.uniprot.org/taxonomy/"),
    ("ensembl", "http://rdf.ebi.ac.uk/resource/ensembl/"),
    ("ncbigene", "https://identifiers.org/ncbigene:"),
    ("hgnc", "https://identifiers.org/hgnc:"),
    ("mesh", "http://id.nlm.nih.gov/mesh/"),
    ("pubmed", "https://pubmed.ncbi.nlm.nih.gov/"),
    ("doi", "https://doi.org/"),
    ("orcid", "https://orcid.org/"),
    ("chembl", "http://rdf.ebi.ac.uk/resource/chembl/molecule/"),
    ("pubchem", "http://rdf.ncbi.nlm.nih.gov/pubchem/compound/"),
    ("reactome", "https://identifiers.org/reactome:"),
    ("pdb", "https://identifiers.org/pdb:"),
    ("sio", "http://semanticscience.org/resource/SIO_"),
    ("biolink", "https://w3id.org/biolink/vocab/"),
];

const LOV: &[(&str, &str)] = &[
    ("dcat", "http://www.w3.org/ns/dcat#"),
    ("vann", "http://purl.org/vocab/vann/"),
    ("void", "http://rdfs.org/ns/void#"),
    ("vcard", "http://www.w3.org/2006/vcard/ns#"),
    ("org", "http://www.w3.org/ns/org#"),
    ("time", "http://www.w3.org/2006/time#"),
    ("sosa", "http://www.w3.org/ns/sosa/"),
    ("ssn", "http://www.w3.org/ns/ssn/"),
    ("odrl", "http://www.w3.org/ns/odrl/2/"),
    ("dqv", "http://www.w3.org/ns/dqv#"),
    ("qb", "http://purl.org/linked-data/cube#"),
    ("qudt", "http://qudt.org/schema/qudt/"),
    ("unit", "http://qudt.org/vocab/unit/"),
    ("geo", "http://www.opengis.net/ont/geosparql#"),
    ("ogc", "http://www.opengis.net/def/"),
    ("skosxl", "http://www.w3.org/2008/05/skos-xl#"),
    ("bibo", "http://purl.org/ontology/bibo/"),
    ("gr", "http://purl.org/goodrelations/v1#"),
    ("sioc", "http://rdfs.org/sioc/ns#"),
    ("cc", "http://creativecommons.org/ns#"),
    ("pav", "http://purl.org/pav/"),
    ("oa", "http://www.w3.org/ns/oa#"),
];

const PREFIX_CC: &[(&str, &str)] = &[
    ("dbo", "http://dbpedia.org/ontology/"),
    ("dbp", "http://dbpedia.org/property/"),
    ("dbr", "http://dbpedia.org/resource/"),
    ("wd", "http://www.wikidata.org/entity/"),
    ("wdt", "http://www.wikidata.org/prop/direct/"),
    ("wikibase", "http://wikiba.se/ontology#"),
    ("gn", "http://www.geonames.org/ontology#"),
    ("wgs", "http://www.w3.org/2003/01/geo/wgs84_pos#"),
    ("rss", "http://purl.org/rss/1.0/"),
    ("sdo", "https://schema.org/"),
    ("sd", "http://www.w3.org/ns/sparql-service-description#"),
    ("fn", "http://www.w3.org/2005/xpath-functions#"),
    ("exif", "http://www.w3.org/2003/12/exif/ns#"),
    ("vocab", "http://rdf.data-vocabulary.org/#"),
    ("ma", "http://www.w3.org/ns/ma-ont#"),
    ("doap", "http://usefulinc.com/ns/doap#"),
    ("mo", "http://purl.org/ontology/mo/"),
    ("bio", "http://purl.org/vocab/bio/0.1/"),
];

// OBO Foundry PURLs have the form .../obo/ID_local. Keep the underscore
// in the stem so that GO never matches a different ontology such as GOCHE.
const OBO: &[&str] = &[
    "BFO",
    "BTO",
    "CARO",
    "CHEBI",
    "CL",
    "CLO",
    "COB",
    "DOID",
    "ECO",
    "ENVO",
    "FMA",
    "FOODON",
    "GO",
    "HANCESTRO",
    "HP",
    "IAO",
    "MA",
    "MAXO",
    "MF",
    "MONDO",
    "MP",
    "MPATH",
    "MPO",
    "NCBITaxon",
    "NCIT",
    "OBI",
    "OGMS",
    "OIO",
    "PATO",
    "PO",
    "PR",
    "RO",
    "SO",
    "UBERON",
    "UO",
    "VO",
    "ZFA",
];

pub fn pack(name: &str) -> Option<Bindings> {
    let entries = match name {
        "bioregistry" => BIOREGISTRY,
        "lov" => LOV,
        "prefix.cc" => PREFIX_CC,
        "obo" => {
            return Some(
                OBO.iter()
                    .map(|&id| {
                        (
                            id.to_owned(),
                            format!("http://purl.obolibrary.org/obo/{id}_"),
                        )
                    })
                    .collect(),
            );
        }
        _ => return None,
    };
    Some(
        entries
            .iter()
            .map(|&(p, ns)| (p.to_owned(), ns.to_owned()))
            .collect(),
    )
}

static BY_NAMESPACE: std::sync::LazyLock<Bindings> = std::sync::LazyLock::new(|| {
    let mut candidates = Bindings::new();
    for entries in PACKS.into_iter().filter_map(pack) {
        for (name, ns) in entries {
            candidates.entry(ns).or_insert(name);
        }
    }
    candidates
});

/// At most one match per IRI. Both memory and the number of distinct
/// matches are bounded by the catalog, independent of the dataset size.
#[derive(Default)]
pub(super) struct Discovery {
    used: BTreeSet<(&'static str, &'static str)>,
}

impl Discovery {
    pub fn observe(&mut self, iri: &str) {
        for (i, _) in iri.rmatch_indices(['/', '#', '_', ':']) {
            let stem = &iri[..=i];
            if stem.len() < iri.len()
                && let Some((ns, name)) = BY_NAMESPACE.get_key_value(stem)
            {
                self.used.insert((name, ns));
                break;
            }
        }
    }

    pub fn finish(self, effective: &Bindings, blocked: impl Fn(&str) -> bool) -> Bindings {
        self.used
            .into_iter()
            .filter(|&(name, ns)| {
                !blocked(name)
                    && !effective.contains_key(name)
                    && !effective.values().any(|existing| existing == ns)
            })
            .map(|(name, ns)| (name.to_owned(), ns.to_owned()))
            .collect()
    }
}

/// Prefer the longest namespace, then the first name in lexical order.
pub fn shorten(prefixes: &Bindings, iri: &str) -> Option<String> {
    prefixes
        .iter()
        .filter_map(|(name, ns)| {
            let local = iri.strip_prefix(ns)?;
            (!local.is_empty()).then_some((name, local))
        })
        .min_by_key(|(_, local)| local.len())
        .map(|(name, local)| format!("{name}:{local}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_packs_round_trip_without_collisions() {
        let mut all = Bindings::new();
        let mut discovery = Discovery::default();
        for name in PACKS {
            let set = pack(name).unwrap();
            assert!(!set.is_empty());
            for (p, ns) in set {
                sparkles::store::check_prefix(&p, &ns).unwrap();
                discovery.observe(&format!("{ns}123"));
                assert!(all.insert(p, ns).is_none());
            }
        }
        assert_eq!(
            discovery.finish(&sparkles::io::well_known_prefixes(), |_| false),
            all
        );
        assert!(pack("unknown").is_none());
    }

    #[test]
    fn shortening_prefers_specific_then_lexical() {
        let mut names = pack("obo").unwrap();
        names.insert("obo".into(), "http://purl.obolibrary.org/obo/".into());
        names.insert("gene".into(), names["GO"].clone());
        assert_eq!(
            shorten(&names, "http://purl.obolibrary.org/obo/GO_123").as_deref(),
            Some("GO:123")
        );
        assert_eq!(shorten(&names, "urn:other"), None);
    }
}
