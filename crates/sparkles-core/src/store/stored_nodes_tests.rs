//! Sources that name blank nodes the store holds ([`Source::stored_nodes`]): each load and
//! replace path keeps their identity, scopes every other label to its own file and refuses
//! a node that the store has not handed out.

use super::*;
use crate::io::RdfFormat;
use oxrdf::Triple;

const CDT_LIST: &str = "http://w3id.org/awslabs/neptune/SPARQL-CDTs/List";

/// `keep-b1` names the stored node `b1`. Any other label is the file's own.
fn resolve(b: &BlankNode) -> Option<Id> {
    parse_bnode_label(b.as_str().strip_prefix("keep-")?)
}

fn source(text: &str, linked: bool) -> Source {
    // pad the source past the size estimate of one quad
    let text = format!("# {}\n{text}", "-".repeat(400));
    let mut s = Source::from_bytes(text.into_bytes(), RdfFormat::NTriples, None);
    s.stored_nodes = linked.then_some(resolve as crate::io::StoredNodes);
    s
}

fn quads(store: &Store) -> Vec<Quad> {
    let snap = store.snapshot();
    snap.scan_keys(Perm::Spo, &[])
        .unwrap()
        .iter()
        .map(|k| snap.quad_to_terms(&Perm::Spo.to_quad(k)).unwrap())
        .collect()
}

/// The objects of `predicate`, in N-Triples.
fn objects(store: &Store, predicate: &str) -> Vec<String> {
    quads(store)
        .iter()
        .filter(|q| q.predicate.as_str() == predicate)
        .map(|q| q.object.to_string())
        .collect()
}

/// A store with one blank node, and the node's label.
fn seeded(bulk_threshold: u64) -> (Store, String) {
    let store = Store::in_memory(StoreOptions {
        bulk_threshold,
        ..Default::default()
    });
    store
        .load(&[source("_:a <urn:code> \"A\" .", false)])
        .unwrap();
    let subject = quads(&store)[0].subject.to_string();
    let label = subject.strip_prefix("_:").unwrap().to_owned();
    (store, label)
}

#[test]
fn linked_labels_keep_stored_nodes_on_every_path() {
    // a threshold of 1 takes the bulk builder, and the large one a transaction
    for (threshold, bulk) in [(1, true), (1_000_000, false)] {
        for replace in [false, true] {
            let (store, label) = seeded(threshold);
            let node = format!("_:{label}");
            let linked = format!(
                "<urn:x> <urn:link> _:keep-{label} .\n\
                 _:keep-{label} <urn:back> _:new .\n\
                 <urn:r> <urn:nested> <<( _:keep-{label} <urn:p> _:keep-{label} )>> .\n\
                 <urn:x> <urn:list> \"[_:keep-{label}]\"^^<{CDT_LIST}> .\n"
            );
            // the same labels in a file from a client name new nodes
            let client = format!("<urn:y> <urn:client> _:keep-{label} .\n_:new <urn:own> _:new .");
            let sources = [source(&linked, true), source(&client, false)];
            assert_eq!(
                store.load_rebuilds(&sources, &Default::default()).unwrap(),
                bulk
            );
            if replace {
                store.replace(ReplaceTarget::Default, &sources).unwrap();
            } else {
                store.load(&sources).unwrap();
            }
            let case = format!("bulk {bulk}, replace {replace}");
            assert_eq!(
                objects(&store, "urn:link"),
                std::slice::from_ref(&node),
                "{case}"
            );
            let stored = BlankNode::new(&label).unwrap();
            let nested = Term::Triple(Box::new(Triple::new(
                stored.clone(),
                NamedNode::new_unchecked("urn:p"),
                stored,
            )));
            assert_eq!(
                objects(&store, "urn:nested"),
                [nested.to_string()],
                "{case}"
            );
            // a label inside a composite literal comes from the data
            let list = &objects(&store, "urn:list")[0];
            assert!(!list.contains(&format!("{node}]")), "{case}: {list}");
            // neither a client's label nor another file's fresh one is the same node
            let client = objects(&store, "urn:client");
            assert_ne!(client, std::slice::from_ref(&node), "{case}");
            assert_ne!(
                objects(&store, "urn:back"),
                objects(&store, "urn:own"),
                "{case}"
            );
            assert_eq!(quads(&store).len(), if replace { 6 } else { 7 }, "{case}");
        }
    }
}

#[test]
fn a_node_the_store_never_issued_is_refused() {
    for threshold in [1, 1_000_000] {
        for replace in [false, true] {
            let (store, _) = seeded(threshold);
            let before = quads(&store);
            let next = store.write().new_bnode();
            let label = bnode_for(Id::bnode(next.payload() + 1000));
            let text = format!(
                "_:n <urn:q> \"fresh\" .\n<urn:x> <urn:link> _:keep-{} .",
                label.as_str()
            );
            let sources = [source(&text, true)];
            let e = if replace {
                store.replace(ReplaceTarget::Default, &sources).unwrap_err()
            } else {
                store.load(&sources).unwrap_err()
            };
            assert!(e.to_string().contains("no longer allocated"), "{e}");
            assert_eq!(quads(&store), before);
            // the refusal leaves the store writable
            store
                .load(&[source("<urn:a> <urn:b> <urn:c> .", false)])
                .unwrap();
        }
    }
}

#[test]
fn a_resolver_that_returns_another_kind_of_id_is_refused_on_every_path() {
    // the payload is one the store has handed out to a blank node, under a wrong tag or
    // with the bit of a query's own nodes
    fn vocab(b: &BlankNode) -> Option<Id> {
        resolve(b).map(|id| Id::new(Tag::Vocab, id.payload()))
    }
    fn local(b: &BlankNode) -> Option<Id> {
        resolve(b).map(|id| Id::bnode(id.payload() | Id::LOCAL_BNODE_BIT))
    }
    for threshold in [1, 1_000_000] {
        for replace in [false, true] {
            for wrong in [vocab as crate::io::StoredNodes, local] {
                let (store, label) = seeded(threshold);
                let before = quads(&store);
                let text = format!("<urn:x> <urn:link> _:keep-{label} .");
                let mut linked = source(&text, true);
                linked.stored_nodes = Some(wrong);
                let sources = [linked];
                let e = if replace {
                    store.replace(ReplaceTarget::Default, &sources).unwrap_err()
                } else {
                    store.load(&sources).unwrap_err()
                };
                assert!(e.to_string().contains("no longer allocated"), "{e}");
                assert_eq!(quads(&store), before);
            }
        }
    }
}

#[test]
fn a_nul_label_is_only_a_link_for_a_linked_source() {
    let mut q = Quad::new(
        BlankNode::new_unchecked("keep-b5"),
        NamedNode::new_unchecked("urn:p"),
        BlankNode::new_unchecked("own"),
        GraphName::DefaultGraph,
    );
    source("", false).link_stored(&mut q, |_, _| panic!("no resolver"));
    let mut found = Vec::new();
    source("", true).link_stored(&mut q, |label, id| found.push((label.to_owned(), id)));
    assert_eq!(found.len(), 1);
    assert_eq!(crate::io::stored_id(&found[0].0), Some(Id::bnode(5)));
    assert_eq!(found[0].1, Id::bnode(5));
    assert_eq!(q.object.to_string(), "_:own");
    assert!(BlankNode::new(found[0].0.as_str()).is_err());
}
