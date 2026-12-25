//! Node map generation, flattening and merged node maps (JSON-LD 1.1 API §7).

use super::error::{ErrorCode, JsonLdError, Result};
use super::options::Processor;
use super::value::{Map, hash_value, into_items, is_blank, is_keyword, items, single};
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use serde_json::Value;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};

pub(super) const DEFAULT_GRAPH: &str = "@default";
const MERGED: &str = "@merged";

/// The nodes of a graph by their identifier.
pub(super) type Nodes = BTreeMap<String, Map>;

/// The blank node identifier generator. It relabels the identifiers of the input, so that
/// new ones cannot collide with them.
#[derive(Default)]
pub(super) struct Issuer {
    issued: FxHashMap<String, String>,
    count: u64,
}

impl Issuer {
    pub(super) fn fresh(&mut self) -> String {
        let id = format!("_:b{}", self.count);
        self.count += 1;
        id
    }

    fn relabel(&mut self, id: String) -> String {
        if !is_blank(&id) {
            return id;
        }
        if let Some(issued) = self.issued.get(&id) {
            return issued.clone();
        }
        let new = self.fresh();
        self.issued.insert(id, new.clone());
        new
    }
}

/// The node that an element is a value of.
#[derive(Clone, Copy)]
enum Subject<'a> {
    None,
    Id(&'a str),
    /// The element refers to this node, through a reverse property.
    Reverse(&'a str),
}

/// Where an element stands.
#[derive(Clone, Copy)]
struct Place<'a> {
    graph: &'a str,
    subject: Subject<'a>,
    property: Option<&'a str>,
}

/// The nodes of a document by graph name.
#[derive(Default)]
pub(super) struct NodeMap {
    pub(super) graphs: BTreeMap<String, Nodes>,
    pub(super) issuer: Issuer,
    /// Hashes of the values so far with their place. Only a value whose hash is here has
    /// to be compared with the others of its property.
    seen: FxHashSet<u64>,
}

impl NodeMap {
    /// The node map of an expanded document.
    pub(super) fn new(p: &Processor<'_>, expanded: Vec<Value>) -> Result<NodeMap> {
        let mut map = NodeMap::default();
        map.graphs.insert(DEFAULT_GRAPH.to_string(), Nodes::new());
        let place = Place {
            graph: DEFAULT_GRAPH,
            subject: Subject::None,
            property: None,
        };
        map.collect(p, Value::Array(expanded), place, None)?;
        Ok(map)
    }

    fn collect(
        &mut self,
        p: &Processor<'_>,
        element: Value,
        place: Place<'_>,
        mut list: Option<&mut Vec<Value>>,
    ) -> Result<()> {
        p.nested(|| match element {
            Value::Array(a) => {
                for item in a {
                    self.collect(p, item, place, list.as_deref_mut())?;
                }
                Ok(())
            }
            Value::Object(m) => self.collect_map(p, m, place, list),
            _ => Ok(()),
        })
    }

    fn collect_map(
        &mut self,
        p: &Processor<'_>,
        mut element: Map,
        place: Place<'_>,
        list: Option<&mut Vec<Value>>,
    ) -> Result<()> {
        match element.get_mut("@type") {
            Some(Value::String(ty)) => *ty = self.issuer.relabel(std::mem::take(ty)),
            Some(Value::Array(types)) => {
                for ty in types {
                    if let Value::String(ty) = ty {
                        *ty = self.issuer.relabel(std::mem::take(ty));
                    }
                }
            }
            _ => {}
        }
        if element.contains_key("@value") {
            let value = Value::Object(element);
            return match (list, place.subject, place.property) {
                (Some(list), ..) => {
                    p.charge(&value)?;
                    list.push(value);
                    Ok(())
                }
                (None, Subject::Id(s), Some(property)) => {
                    self.add(p, place.graph, s, property, value)
                }
                _ => Ok(()),
            };
        }
        if let Some(inner) = element.remove("@list") {
            let mut result = Vec::new();
            self.collect(p, inner, place, Some(&mut result))?;
            let value = Value::Object(single("@list", Value::Array(result)));
            p.charge(&value)?;
            match (list, place.subject, place.property) {
                (Some(list), ..) => list.push(value),
                (None, Subject::Id(s), Some(property)) => {
                    self.values(place.graph, s, property).push(value);
                }
                _ => {}
            }
            return Ok(());
        }
        self.collect_node(p, element, place, list)
    }

    fn collect_node(
        &mut self,
        p: &Processor<'_>,
        mut element: Map,
        place: Place<'_>,
        list: Option<&mut Vec<Value>>,
    ) -> Result<()> {
        let graph = place.graph;
        let id = match element.remove("@id") {
            Some(Value::String(id)) => self.issuer.relabel(id),
            // an identifier that expanded to null refers to nothing
            Some(_) if element.is_empty() => return Ok(()),
            _ => self.issuer.fresh(),
        };
        p.charge_bytes(id.len() as u64 * 2)?;
        self.node(graph, &id);
        let reference = |id: &str| Value::Object(single("@id", id.into()));
        match (place.subject, place.property) {
            (Subject::Reverse(s), Some(property)) => {
                p.charge_bytes(s.len() as u64)?;
                self.add(p, graph, &id, property, reference(s))?;
            }
            (Subject::Id(s), Some(property)) => match list {
                Some(list) => list.push(reference(&id)),
                None => self.add(p, graph, s, property, reference(&id))?,
            },
            _ => {}
        }
        for ty in element.remove("@type").map(into_items).unwrap_or_default() {
            self.add(p, graph, &id, "@type", ty)?;
        }
        if let Some(index) = element.remove("@index") {
            let node = self.node(graph, &id);
            if node.get("@index").is_some_and(|i| *i != index) {
                return Err(JsonLdError::new(
                    ErrorCode::ConflictingIndexes,
                    format!("the node <{id}> has two values of @index"),
                ));
            }
            node.insert("@index".into(), index);
        }
        if let Some(Value::Object(reverse)) = element.remove("@reverse") {
            for (property, values) in reverse {
                let place = Place {
                    graph,
                    subject: Subject::Reverse(&id),
                    property: Some(&property),
                };
                self.collect(p, values, place, None)?;
            }
        }
        if let Some(nodes) = element.remove("@graph") {
            self.graphs.entry(id.clone()).or_default();
            let place = Place {
                graph: &id,
                subject: Subject::None,
                property: None,
            };
            self.collect(p, nodes, place, None)?;
        }
        if let Some(nodes) = element.remove("@included") {
            let place = Place {
                graph,
                subject: Subject::None,
                property: None,
            };
            self.collect(p, nodes, place, None)?;
        }
        let mut properties: Vec<(String, Value)> = element.into_iter().collect();
        properties.sort_by(|a, b| a.0.cmp(&b.0));
        for (property, value) in properties {
            let property = self.issuer.relabel(property);
            p.charge_bytes(property.len() as u64)?;
            self.values(graph, &id, &property);
            let place = Place {
                graph,
                subject: Subject::Id(&id),
                property: Some(&property),
            };
            self.collect(p, value, place, None)?;
        }
        Ok(())
    }

    fn node(&mut self, graph: &str, id: &str) -> &mut Map {
        node_entry(&mut self.graphs, graph, id)
    }

    fn values(&mut self, graph: &str, id: &str, property: &str) -> &mut Vec<Value> {
        values_entry(self.node(graph, id), property)
    }

    /// Append a value to a property that does not have it.
    fn add(
        &mut self,
        p: &Processor<'_>,
        graph: &str,
        id: &str,
        property: &str,
        value: Value,
    ) -> Result<()> {
        let mut hasher = FxHasher::default();
        (graph, id, property).hash(&mut hasher);
        hash_value(&value, &mut hasher);
        let new = self.seen.insert(hasher.finish());
        let values = self.values(graph, id, property);
        if !new {
            p.step(values.len() as u64)?;
            if values.contains(&value) {
                return Ok(());
            }
        }
        p.charge(&value)?;
        values.push(value);
        Ok(())
    }

    /// The flattened document: the nodes of the default graph, where a node that names a
    /// graph has the nodes of that graph in `@graph`.
    pub(super) fn flatten(mut self) -> Vec<Value> {
        let mut default = self.graphs.remove(DEFAULT_GRAPH).unwrap_or_default();
        for (name, nodes) in self.graphs {
            let entry = default
                .entry(name)
                .or_insert_with_key(|name| single("@id", name.as_str().into()));
            entry.insert("@graph".into(), Value::Array(full_nodes(nodes)));
        }
        full_nodes(default)
    }

    /// The nodes of all graphs together.
    pub(super) fn merged(&self, p: &Processor<'_>) -> Result<Nodes> {
        let mut merged = NodeMap::default();
        for nodes in self.graphs.values() {
            for (id, node) in nodes {
                p.charge_bytes(id.len() as u64 * 2)?;
                merged.node(MERGED, id);
                for (property, values) in node {
                    p.charge_deep(values)?;
                    if is_keyword(property) && property != "@type" {
                        merged
                            .node(MERGED, id)
                            .insert(property.clone(), values.clone());
                        continue;
                    }
                    merged.values(MERGED, id, property);
                    for value in items(values) {
                        merged.add(p, MERGED, id, property, value.clone())?;
                    }
                }
            }
        }
        Ok(merged.graphs.remove(MERGED).unwrap_or_default())
    }
}

/// The node of a graph, made when it is new. The names are copied only then.
pub(super) fn node_entry<'a>(
    graphs: &'a mut BTreeMap<String, Nodes>,
    graph: &str,
    id: &str,
) -> &'a mut Map {
    if !graphs.contains_key(graph) {
        graphs.insert(graph.to_string(), Nodes::new());
    }
    let Some(nodes) = graphs.get_mut(graph) else {
        unreachable!("the graph was just made")
    };
    if !nodes.contains_key(id) {
        nodes.insert(id.to_string(), single("@id", id.into()));
    }
    let Some(node) = nodes.get_mut(id) else {
        unreachable!("the node was just made")
    };
    node
}

/// The values of a property of a node map's node.
pub(super) fn values_entry<'a>(node: &'a mut Map, property: &str) -> &'a mut Vec<Value> {
    if !node.contains_key(property) {
        node.insert(property.to_string(), Value::Array(Vec::new()));
    }
    match node.get_mut(property) {
        Some(Value::Array(values)) => values,
        _ => unreachable!("a node map holds the values of a property in an array"),
    }
}

/// The nodes that have more than an `@id`.
fn full_nodes(nodes: Nodes) -> Vec<Value> {
    nodes
        .into_values()
        .filter(|n| n.len() > 1 || !n.contains_key("@id"))
        .map(Value::Object)
        .collect()
}
