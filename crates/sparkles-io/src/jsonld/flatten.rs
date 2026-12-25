//! Node map generation, flattening and merged node maps (JSON-LD 1.1 API §7).

use super::context::NAME_ENTRY;
use super::error::{ErrorCode, JsonLdError, Result};
use super::options::Processor;
use super::value::{MAP_ENTRY, Map, hash_value, into_items, is_blank, is_keyword, items, single};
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
                    p.charge_array(1)?;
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
            p.charge_map(1, "@list".len())?;
            let value = Value::Object(single("@list", Value::Array(result)));
            match (list, place.subject, place.property) {
                (Some(list), ..) => list.push(value),
                (None, Subject::Id(s), Some(property)) => {
                    self.values(p, place.graph, s, property)?.push(value);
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
        // the identifier, and the copy that relabels it
        p.charge_bytes(id.len() as u64 * 2)?;
        self.node(p, graph, &id)?;
        let reference = |id: &str| -> Result<Value> {
            p.charge_map(1, id.len())?;
            Ok(Value::Object(single("@id", id.into())))
        };
        match (place.subject, place.property) {
            (Subject::Reverse(s), Some(property)) => {
                self.add(p, graph, &id, property, reference(s)?)?;
            }
            (Subject::Id(s), Some(property)) => match list {
                Some(list) => list.push(reference(&id)?),
                None => self.add(p, graph, s, property, reference(&id)?)?,
            },
            _ => {}
        }
        for ty in element.remove("@type").map(into_items).unwrap_or_default() {
            self.add(p, graph, &id, "@type", ty)?;
        }
        if let Some(index) = element.remove("@index") {
            let node = self.node(p, graph, &id)?;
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
            p.charge_bytes((NAME_ENTRY + id.len()) as u64)?;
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
        p.charge_bytes((element.len() * size_of::<(String, Value)>()) as u64)?;
        let mut properties: Vec<(String, Value)> = element.into_iter().collect();
        properties.sort_by(|a, b| a.0.cmp(&b.0));
        for (property, value) in properties {
            let property = self.issuer.relabel(property);
            p.charge_bytes(property.len() as u64)?;
            self.values(p, graph, &id, &property)?;
            let place = Place {
                graph,
                subject: Subject::Id(&id),
                property: Some(&property),
            };
            self.collect(p, value, place, None)?;
        }
        Ok(())
    }

    fn node(&mut self, p: &Processor<'_>, graph: &str, id: &str) -> Result<&mut Map> {
        node_entry(p, &mut self.graphs, graph, id)
    }

    fn values(
        &mut self,
        p: &Processor<'_>,
        graph: &str,
        id: &str,
        property: &str,
    ) -> Result<&mut Vec<Value>> {
        values_entry(p, self.node(p, graph, id)?, property)
    }

    /// Append a value to a property that does not have it. The value was counted where it
    /// was made.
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
        p.charge_array(1)?;
        let new = self.seen.insert(hasher.finish());
        let values = self.values(p, graph, id, property)?;
        if !new {
            p.step(values.len() as u64)?;
            if values.contains(&value) {
                return Ok(());
            }
        }
        values.push(value);
        Ok(())
    }

    /// The flattened document: the nodes of the default graph, where a node that names a
    /// graph has the nodes of that graph in `@graph`.
    pub(super) fn flatten(mut self, p: &Processor<'_>) -> Result<Vec<Value>> {
        let mut default = self.graphs.remove(DEFAULT_GRAPH).unwrap_or_default();
        for (name, nodes) in self.graphs {
            p.charge_map(1, 2 * name.len())?;
            let entry = default
                .entry(name)
                .or_insert_with_key(|name| single("@id", name.as_str().into()));
            entry.insert("@graph".into(), Value::Array(full_nodes(p, nodes)?));
        }
        full_nodes(p, default)
    }

    /// The nodes of all graphs together.
    pub(super) fn merged(&self, p: &Processor<'_>) -> Result<Nodes> {
        let mut merged = NodeMap::default();
        for nodes in self.graphs.values() {
            for (id, node) in nodes {
                merged.node(p, MERGED, id)?;
                for (property, values) in node {
                    p.charge_deep(values)?;
                    if is_keyword(property) && property != "@type" {
                        merged
                            .node(p, MERGED, id)?
                            .insert(property.clone(), values.clone());
                        continue;
                    }
                    merged.values(p, MERGED, id, property)?;
                    for value in items(values) {
                        merged.add(p, MERGED, id, property, value.clone())?;
                    }
                }
            }
        }
        Ok(merged.graphs.remove(MERGED).unwrap_or_default())
    }
}

/// The node of a graph, counted and made when it is new. The names are copied only then.
pub(super) fn node_entry<'a>(
    p: &Processor<'_>,
    graphs: &'a mut BTreeMap<String, Nodes>,
    graph: &str,
    id: &str,
) -> Result<&'a mut Map> {
    if !graphs.contains_key(graph) {
        p.charge_bytes((NAME_ENTRY + graph.len()) as u64)?;
        graphs.insert(graph.to_string(), Nodes::new());
    }
    let Some(nodes) = graphs.get_mut(graph) else {
        unreachable!("the graph was just made")
    };
    if !nodes.contains_key(id) {
        p.charge_map(1, NAME_ENTRY + 2 * id.len())?;
        nodes.insert(id.to_string(), single("@id", id.into()));
    }
    let Some(node) = nodes.get_mut(id) else {
        unreachable!("the node was just made")
    };
    Ok(node)
}

/// The values of a property of a node map's node.
pub(super) fn values_entry<'a>(
    p: &Processor<'_>,
    node: &'a mut Map,
    property: &str,
) -> Result<&'a mut Vec<Value>> {
    if !node.contains_key(property) {
        p.charge_bytes((MAP_ENTRY + property.len()) as u64)?;
        p.charge_array(1)?;
        node.insert(property.to_string(), Value::Array(Vec::new()));
    }
    match node.get_mut(property) {
        Some(Value::Array(values)) => Ok(values),
        _ => unreachable!("a node map holds the values of a property in an array"),
    }
}

/// The nodes that have more than an `@id`.
fn full_nodes(p: &Processor<'_>, nodes: Nodes) -> Result<Vec<Value>> {
    p.charge_array(nodes.len())?;
    let nodes = nodes
        .into_values()
        .filter(|n| n.len() > 1 || !n.contains_key("@id"))
        .map(Value::Object)
        .collect();
    Ok(nodes)
}
