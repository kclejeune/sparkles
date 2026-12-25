//! Conversion between expanded JSON-LD and RDF (JSON-LD 1.1 API §8).

use super::canonical::{canonical_json, canonical_size, xsd_double};
use super::context::{Direction, NAME_ENTRY};
use super::error::{ErrorCode, JsonLdError, Result};
use super::flatten::{DEFAULT_GRAPH, Issuer, NodeMap, Nodes, node_entry, values_entry};
use super::options::{Processor, RdfDirection};
use super::value::{Map, hash_value, is_blank, is_keyword, items, parsed_size, single};
use oxrdf::{
    BaseDirection, BlankNode, GraphName, Literal, NamedNode, NamedOrBlankNode, Quad, Term,
};
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use serde_json::{Number, Value};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};

const RDF_FIRST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#first";
const RDF_REST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest";
const RDF_NIL: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#nil";
const RDF_LIST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#List";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const RDF_JSON: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#JSON";
const RDF_VALUE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#value";
const RDF_LANGUAGE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#language";
const RDF_DIRECTION: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#direction";
const XSD_STRING: &str = "http://www.w3.org/2001/XMLSchema#string";
const XSD_BOOLEAN: &str = "http://www.w3.org/2001/XMLSchema#boolean";
const XSD_INTEGER: &str = "http://www.w3.org/2001/XMLSchema#integer";
const XSD_DOUBLE: &str = "http://www.w3.org/2001/XMLSchema#double";
const I18N: &str = "https://www.w3.org/ns/i18n#";

/// A quad whose predicate can be a blank node, as generalized RDF allows.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GeneralizedQuad {
    pub subject: NamedOrBlankNode,
    pub predicate: NamedOrBlankNode,
    pub object: Term,
    pub graph_name: GraphName,
}

/// The IRI or blank node that a string names, unless it is malformed or relative.
fn resource(id: &str) -> Option<NamedOrBlankNode> {
    match id.strip_prefix("_:") {
        Some(label) => BlankNode::new(label).ok().map(Into::into),
        None => NamedNode::new(id).ok().map(Into::into),
    }
}

fn known(iri: &str) -> NamedNode {
    NamedNode::new_unchecked(iri)
}

fn known_node(iri: &str) -> NamedOrBlankNode {
    known(iri).into()
}

fn node_len(node: &NamedOrBlankNode) -> usize {
    match node {
        NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
        NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
    }
}

fn graph_len(graph: &GraphName) -> usize {
    match graph {
        GraphName::NamedNode(n) => n.as_str().len(),
        GraphName::BlankNode(b) => b.as_str().len(),
        GraphName::DefaultGraph => 0,
    }
}

/// The triples of one graph on their way to `sink`.
struct Writer<'a> {
    p: &'a Processor<'a>,
    graph: GraphName,
    /// Keep the triples whose predicate is a blank node.
    generalized: bool,
    issuer: &'a mut Issuer,
    sink: &'a mut dyn FnMut(GeneralizedQuad),
}

impl Writer<'_> {
    /// Send a triple on. The object was charged where it was made.
    fn emit(
        &mut self,
        subject: &NamedOrBlankNode,
        predicate: &NamedOrBlankNode,
        object: impl Into<Term>,
    ) -> Result<()> {
        let names = node_len(subject) + node_len(predicate) + graph_len(&self.graph);
        self.p
            .charge_bytes((size_of::<GeneralizedQuad>() + names) as u64)?;
        (self.sink)(GeneralizedQuad {
            subject: subject.clone(),
            predicate: predicate.clone(),
            object: object.into(),
            graph_name: self.graph.clone(),
        });
        Ok(())
    }

    fn fresh(&mut self) -> BlankNode {
        let id = self.issuer.fresh();
        BlankNode::new_unchecked(id.trim_start_matches("_:"))
    }
}

impl Processor<'_> {
    /// The deserialization algorithm: every well-formed triple of a node map. A property
    /// that is a blank node is left out with all of its values unless `generalized`.
    pub(super) fn write_rdf(
        &self,
        map: NodeMap,
        generalized: bool,
        sink: &mut dyn FnMut(GeneralizedQuad),
    ) -> Result<()> {
        let NodeMap {
            graphs, mut issuer, ..
        } = map;
        for (name, nodes) in &graphs {
            let graph = if name == DEFAULT_GRAPH {
                GraphName::DefaultGraph
            } else {
                match resource(name) {
                    Some(g) => g.into(),
                    None => continue,
                }
            };
            let mut out = Writer {
                p: self,
                graph,
                generalized,
                issuer: &mut issuer,
                sink: &mut *sink,
            };
            for (id, node) in nodes {
                if let Some(subject) = resource(id) {
                    self.write_node(&subject, node, &mut out)?;
                }
            }
        }
        Ok(())
    }

    fn write_node(
        &self,
        subject: &NamedOrBlankNode,
        node: &Map,
        out: &mut Writer<'_>,
    ) -> Result<()> {
        for (property, values) in node {
            if property == "@type" {
                for ty in items(values) {
                    self.step(1)?;
                    self.charge(ty)?;
                    if let Some(ty) = ty.as_str().and_then(resource) {
                        out.emit(subject, &known_node(RDF_TYPE), ty)?;
                    }
                }
                continue;
            }
            if is_keyword(property) {
                continue;
            }
            // before the objects, whose lists would be left without the triple
            if is_blank(property) && !out.generalized {
                continue;
            }
            let Some(predicate) = resource(property) else {
                continue;
            };
            for value in items(values) {
                if let Some(object) = self.object(value, out)? {
                    out.emit(subject, &predicate, object)?;
                }
            }
        }
        Ok(())
    }

    /// Object to RDF conversion. The triples that the object needs go out before the one
    /// that it stands in.
    fn object(&self, item: &Value, out: &mut Writer<'_>) -> Result<Option<Term>> {
        self.step(1)?;
        let Value::Object(item) = item else {
            return Ok(None);
        };
        if let Some(value) = item.get("@value") {
            return self.literal(item, value, out);
        }
        if let Some(list) = item.get("@list") {
            return self.nested(|| self.list(items(list), out)).map(Some);
        }
        let Some(id) = item.get("@id").and_then(Value::as_str) else {
            return Ok(None);
        };
        self.charge_bytes(id.len() as u64)?;
        Ok(resource(id).map(Into::into))
    }

    fn list(&self, list: &[Value], out: &mut Writer<'_>) -> Result<Term> {
        if list.is_empty() {
            return Ok(known(RDF_NIL).into());
        }
        let head = out.fresh();
        let mut node = NamedOrBlankNode::from(head.clone());
        for (i, item) in list.iter().enumerate() {
            if let Some(object) = self.object(item, out)? {
                out.emit(&node, &known_node(RDF_FIRST), object)?;
            }
            if i + 1 == list.len() {
                out.emit(&node, &known_node(RDF_REST), known(RDF_NIL))?;
            } else {
                let next = out.fresh();
                out.emit(&node, &known_node(RDF_REST), next.clone())?;
                node = next.into();
            }
        }
        Ok(head.into())
    }

    fn literal(&self, item: &Map, value: &Value, out: &mut Writer<'_>) -> Result<Option<Term>> {
        let ty = match item.get("@type") {
            None | Some(Value::Null) => None,
            Some(Value::String(t)) => Some(t.as_str()),
            Some(_) => return Ok(None),
        };
        if ty == Some("@json") {
            self.charge_bytes(canonical_size(value))?;
            let text = canonical_json(value);
            return Ok(Some(
                Literal::new_typed_literal(text, known(RDF_JSON)).into(),
            ));
        }
        let language = item.get("@language").and_then(Value::as_str);
        self.charge(value)?;
        let tags = ty.map_or(0, str::len) + language.map_or(0, str::len);
        self.charge_bytes(tags as u64)?;
        let datatype = match ty.map(NamedNode::new) {
            None => None,
            Some(Ok(t)) => Some(t),
            Some(Err(_)) => return Ok(None),
        };
        let (lexical, native) = match value {
            Value::Bool(b) => (b.to_string(), Some(XSD_BOOLEAN)),
            Value::Number(n) => {
                let (lexical, native) = number(n, ty == Some(XSD_DOUBLE));
                (lexical, Some(native))
            }
            Value::String(s) => (s.clone(), None),
            _ => return Ok(None),
        };
        // also when a direction makes another literal of it
        if language.is_some_and(|l| Literal::new_language_tagged_literal("", l).is_err()) {
            return Ok(None);
        }
        let direction = item.get("@direction").and_then(Value::as_str);
        if let (Some(direction), Some(form)) = (direction, self.opts.rdf_direction) {
            let language = language.map(str::to_lowercase);
            return match form {
                RdfDirection::I18nDatatype => {
                    let language = language.unwrap_or_default();
                    let datatype = NamedNode::new(format!("{I18N}{language}_{direction}"));
                    Ok(datatype
                        .ok()
                        .map(|d| Literal::new_typed_literal(lexical, d).into()))
                }
                RdfDirection::CompoundLiteral => {
                    let node = out.fresh();
                    let subject = NamedOrBlankNode::from(node.clone());
                    let string = Literal::new_simple_literal;
                    out.emit(&subject, &known_node(RDF_VALUE), string(lexical))?;
                    if let Some(language) = language {
                        out.emit(&subject, &known_node(RDF_LANGUAGE), string(language))?;
                    }
                    let direction = string(direction.to_string());
                    out.emit(&subject, &known_node(RDF_DIRECTION), direction)?;
                    Ok(Some(node.into()))
                }
            };
        }
        let literal = match (datatype, native, language) {
            (Some(datatype), ..) => Literal::new_typed_literal(lexical, datatype),
            (None, Some(native), _) => Literal::new_typed_literal(lexical, known(native)),
            (None, None, Some(l)) => match Literal::new_language_tagged_literal(lexical, l) {
                Ok(literal) => literal,
                Err(_) => return Ok(None),
            },
            (None, None, None) => Literal::new_simple_literal(lexical),
        };
        Ok(Some(literal.into()))
    }
}

/// The lexical form and the datatype of a JSON number.
fn number(n: &Number, double: bool) -> (String, &'static str) {
    if !double && !n.is_f64() {
        return (n.to_string(), XSD_INTEGER);
    }
    let f = n.as_f64().unwrap_or_default();
    if double || f.fract() != 0.0 || f.abs() >= 1e21 {
        (xsd_double(f), XSD_DOUBLE)
    } else if f == 0.0 {
        ("0".to_string(), XSD_INTEGER)
    } else {
        (format!("{f:.0}"), XSD_INTEGER)
    }
}

/// Where a value stands: a position in the values of a node's property.
#[derive(Clone, Debug)]
struct Usage {
    graph: String,
    node: String,
    property: String,
    position: usize,
}

impl Usage {
    fn size(&self) -> u64 {
        let names = self.graph.len() + self.node.len() + self.property.len();
        (size_of::<Usage>() + names) as u64
    }
}

/// An RDF collection whose nodes a list object can replace.
struct List {
    head: Usage,
    /// The list nodes from the last to the first.
    nodes: Vec<String>,
    /// How many arrays and maps the deepest item nests.
    depth: usize,
}

/// The serialization algorithm, which takes the quads one by one.
pub(super) struct Reader<'p, 'o> {
    p: &'p Processor<'o>,
    graphs: BTreeMap<String, Nodes>,
    /// Hashes of the values so far with their place, as in [`NodeMap`].
    seen: FxHashSet<u64>,
    /// The only use of each blank node object, or `None` once it has another.
    referenced: FxHashMap<String, Option<Usage>>,
    nil_usages: Vec<Usage>,
    /// Graph and blank node of the possible compound literals.
    compound: Vec<(String, String)>,
}

impl<'p, 'o> Reader<'p, 'o> {
    pub(super) fn new(p: &'p Processor<'o>) -> Self {
        Reader {
            p,
            graphs: BTreeMap::from([(DEFAULT_GRAPH.to_string(), Nodes::new())]),
            seen: FxHashSet::default(),
            referenced: FxHashMap::default(),
            nil_usages: Vec::new(),
            compound: Vec::new(),
        }
    }

    pub(super) fn push(&mut self, quad: &Quad) -> Result<()> {
        // the names, before they are copied below. A literal is charged on its own
        let object_len = match &quad.object {
            Term::NamedNode(n) => n.as_str().len(),
            Term::BlankNode(b) => b.as_str().len(),
            _ => 0,
        };
        let names = node_len(&quad.subject)
            + quad.predicate.as_str().len()
            + graph_len(&quad.graph_name)
            + object_len;
        let p = self.p;
        p.charge_bytes(names as u64)?;
        let graph = match &quad.graph_name {
            GraphName::DefaultGraph => Cow::Borrowed(DEFAULT_GRAPH),
            GraphName::NamedNode(n) => Cow::Borrowed(n.as_str()),
            GraphName::BlankNode(b) => {
                // a graph name is a use that a list node cannot have
                let name = b.to_string();
                if !matches!(self.referenced.get(&name), Some(None)) {
                    self.referenced.insert(name.clone(), None);
                }
                Cow::Owned(name)
            }
        };
        let subject = match &quad.subject {
            NamedOrBlankNode::NamedNode(n) => Cow::Borrowed(n.as_str()),
            NamedOrBlankNode::BlankNode(b) => Cow::Owned(b.to_string()),
        };
        let predicate = quad.predicate.as_str();
        let (object, value) = match &quad.object {
            Term::NamedNode(n) => (Some(Cow::Borrowed(n.as_str())), Value::Null),
            Term::BlankNode(b) => (Some(Cow::Owned(b.to_string())), Value::Null),
            Term::Literal(l) => (None, p.literal_object(l)?),
            Term::Triple(_) => {
                return Err(JsonLdError::Unsupported(
                    "JSON-LD 1.1 cannot express a triple term".into(),
                ));
            }
        };
        let is_type = predicate == RDF_TYPE && object.is_some() && !self.p.opts.use_rdf_type;
        let property = if is_type { "@type" } else { predicate };
        let value = match object.as_deref() {
            Some(o) if is_type => Value::from(o),
            Some(o) => {
                p.charge_map(1, o.len())?;
                Value::Object(single("@id", o.into()))
            }
            None => value,
        };
        // before the value is compared or printed, which recurses into a JSON literal
        self.fits(&graph, p.containers(&value)?)?;

        if graph != DEFAULT_GRAPH && !self.graphs.contains_key(graph.as_ref()) {
            node_entry(p, &mut self.graphs, DEFAULT_GRAPH, &graph)?;
        }
        let mut hasher = FxHasher::default();
        (graph.as_ref(), subject.as_ref(), property).hash(&mut hasher);
        hash_value(&value, &mut hasher);
        p.charge_array(1)?;
        let new = self.seen.insert(hasher.finish());
        let node = node_entry(p, &mut self.graphs, &graph, &subject)?;
        let values = values_entry(p, node, property)?;
        if !new {
            p.step(values.len() as u64)?;
            if values.contains(&value) {
                return Ok(());
            }
        }
        values.push(value);
        let position = values.len() - 1;

        if predicate == RDF_DIRECTION
            && self.p.opts.rdf_direction == Some(RdfDirection::CompoundLiteral)
        {
            let pair = 2 * size_of::<String>() + graph.len() + subject.len();
            p.charge_bytes(pair as u64)?;
            self.compound.push((graph.to_string(), subject.to_string()));
        }
        // only the uses of list nodes and of the end of a list matter below
        let Some(object) = object.filter(|o| is_blank(o) || (o == RDF_NIL && !is_type)) else {
            return Ok(());
        };
        p.charge_bytes((NAME_ENTRY + size_of::<Usage>() + 2 * names) as u64)?;
        let usage = || Usage {
            graph: graph.to_string(),
            node: subject.to_string(),
            property: property.to_string(),
            position,
        };
        if object == RDF_NIL {
            self.nil_usages.push(usage());
        } else if let Some(used) = self.referenced.get_mut(object.as_ref()) {
            *used = None;
        } else {
            let usage = (!is_type).then(usage);
            self.referenced.insert(object.into_owned(), usage);
        }
        Ok(())
    }

    /// The expanded document of the quads.
    pub(super) fn finish(mut self) -> Result<Vec<Value>> {
        let p = self.p;
        // a blank node described in two graphs has to keep its identifier
        if self.graphs.len() > 1 {
            let mut described = FxHashSet::default();
            for nodes in self.graphs.values() {
                for (id, node) in nodes {
                    if !is_blank(id) || node.len() <= 1 {
                        continue;
                    }
                    p.charge_bytes((NAME_ENTRY + id.len()) as u64)?;
                    if !described.insert(id.as_str()) {
                        self.referenced.insert(id.clone(), None);
                    }
                }
            }
        }
        for (graph, id) in std::mem::take(&mut self.compound) {
            self.convert_compound(&graph, &id)?;
        }
        self.convert_lists()?;

        let mut default = self.graphs.remove(DEFAULT_GRAPH).unwrap_or_default();
        for (name, nodes) in self.graphs {
            p.charge_map(1, 2 * name.len())?;
            let entry = default
                .entry(name)
                .or_insert_with_key(|name| single("@id", name.as_str().into()));
            entry.insert("@graph".into(), described_nodes(p, nodes)?);
        }
        match described_nodes(p, default)? {
            Value::Array(nodes) => Ok(nodes),
            other => Ok(vec![other]),
        }
    }

    /// Step 6.1: replace the reference to a compound literal by a value object.
    fn convert_compound(&mut self, graph: &str, id: &str) -> Result<()> {
        self.p.step(1)?;
        let Some(Some(usage)) = self.referenced.get(id) else {
            return Ok(());
        };
        if usage.graph != graph {
            return Ok(());
        }
        self.p.charge_bytes(usage.size())?;
        let usage = usage.clone();
        let Some(node) = self.graphs.get(graph).and_then(|g| g.get(id)) else {
            return Ok(());
        };
        // only a node that is nothing but a compound literal goes away
        let whole = node
            .keys()
            .all(|k| matches!(k.as_str(), "@id" | RDF_VALUE | RDF_LANGUAGE | RDF_DIRECTION));
        let text = |property: &str| {
            let value = only(node, property)?.as_object()?;
            value
                .get("@value")
                .filter(|v| v.is_string() && value.len() == 1)
        };
        let (Some(value), Some(direction)) = (text(RDF_VALUE), text(RDF_DIRECTION)) else {
            return Ok(());
        };
        let language = text(RDF_LANGUAGE);
        if !whole || (language.is_none() && node.contains_key(RDF_LANGUAGE)) {
            return Ok(());
        }
        if direction
            .as_str()
            .is_none_or(|d| Direction::parse(d).is_none())
        {
            return Err(JsonLdError::new(
                ErrorCode::InvalidBaseDirection,
                format!("a compound literal has the direction {direction}"),
            ));
        }
        self.p.charge_map(3, 0)?;
        for text in [Some(value), Some(direction), language]
            .into_iter()
            .flatten()
        {
            self.p.charge(text)?;
        }
        let mut literal = single("@value", value.clone());
        literal.insert("@direction".into(), direction.clone());
        if let Some(language) = language {
            let tag = language.as_str().unwrap_or_default();
            if Literal::new_language_tagged_literal("", tag).is_err() {
                return Err(JsonLdError::new(
                    ErrorCode::InvalidLanguageTaggedString,
                    format!("a compound literal has the language {language}"),
                ));
            }
            literal.insert("@language".into(), language.clone());
        }
        if let Some(nodes) = self.graphs.get_mut(graph) {
            nodes.remove(id);
        }
        if let Some(place) = self.value_mut(&usage) {
            *place = Value::Object(literal);
        }
        Ok(())
    }

    /// Steps 6.2 to 6.4: replace collections by list objects.
    fn convert_lists(&mut self) -> Result<()> {
        // the lists, and below for each a place, an outer list and a count
        let list = size_of::<List>() + 2 * size_of::<String>() + 4 * size_of::<usize>();
        self.p.charge_bytes((self.nil_usages.len() * list) as u64)?;
        let mut lists = Vec::with_capacity(self.nil_usages.len());
        let mut list_of: FxHashMap<(String, String), usize> = FxHashMap::default();
        for usage in std::mem::take(&mut self.nil_usages) {
            let mut list = List {
                head: usage,
                nodes: Vec::new(),
                depth: 0,
            };
            while let Some((previous, depth)) = self.list_node_usage(&list.head)? {
                list.depth = list.depth.max(depth);
                self.p.step(1)?;
                let node = std::mem::replace(&mut list.head, previous);
                list_of.insert((node.graph, node.node.clone()), lists.len());
                list.nodes.push(node.node);
            }
            lists.push(list);
        }
        // a list that is an item of another goes first, and lists that hold each other
        // stay as they are
        let outer: Vec<Option<usize>> = lists
            .iter()
            .map(|l| {
                let place = (l.head.graph.clone(), l.head.node.clone());
                list_of.get(&place).copied()
            })
            .collect();
        let mut waiting = vec![0usize; lists.len()];
        for o in outer.iter().flatten() {
            waiting[*o] += 1;
        }
        let mut ready: Vec<usize> = (0..lists.len()).filter(|i| waiting[*i] == 0).collect();
        while let Some(i) = ready.pop() {
            // a list object is a map and an array around its items
            let depth = lists[i].depth + 2;
            self.fits(&lists[i].head.graph, depth)?;
            self.convert_list(&lists[i])?;
            if let Some(o) = outer[i] {
                lists[o].depth = lists[o].depth.max(depth);
                waiting[o] -= 1;
                if waiting[o] == 0 {
                    ready.push(o);
                }
            }
        }
        Ok(())
    }

    /// Fail when a value that nests `depth` arrays and maps would nest too deep in the
    /// document. It is in the array of a property, in the map of a node, in an array of
    /// nodes, and in a named graph also in the array and the map of that graph.
    fn fits(&self, graph: &str, depth: usize) -> Result<()> {
        let around = if graph == DEFAULT_GRAPH { 3 } else { 5 };
        let max_depth = self.p.opts.limits.max_depth;
        if depth.saturating_add(around) > max_depth {
            return Err(JsonLdError::Limit {
                what: "nesting depth",
                limit: max_depth as u64,
            });
        }
        Ok(())
    }

    /// A copy of what [`Reader::list_node`] finds, with the depth of the item.
    fn list_node_usage(&self, usage: &Usage) -> Result<Option<(Usage, usize)>> {
        let Some((previous, item)) = self.list_node(usage) else {
            return Ok(None);
        };
        self.p.charge_bytes(previous.size() + NAME_ENTRY as u64)?;
        Ok(Some((previous.clone(), self.p.containers(item)?)))
    }

    /// The only use of the node of `usage` and the item of that node, when it is a
    /// well-formed list node and `usage` its `rdf:rest`.
    fn list_node(&self, usage: &Usage) -> Option<(&Usage, &Value)> {
        if usage.property != RDF_REST || !is_blank(&usage.node) {
            return None;
        }
        let previous = self.referenced.get(&usage.node)?.as_ref()?;
        let node = self.graphs.get(&usage.graph)?.get(&usage.node)?;
        let item = only(node, RDF_FIRST)?;
        only(node, RDF_REST)?;
        let plain = node.iter().all(|(k, v)| match k.as_str() {
            "@id" | RDF_FIRST | RDF_REST => true,
            "@type" => items(v).iter().all(|t| t == RDF_LIST),
            _ => false,
        });
        (plain && previous.graph == usage.graph).then_some((previous, item))
    }

    fn convert_list(&mut self, list: &List) -> Result<()> {
        self.p.step(list.nodes.len() as u64)?;
        self.p.charge_map(1, "@list".len())?;
        self.p.charge_array(list.nodes.len())?;
        let mut values = Vec::with_capacity(list.nodes.len());
        if let Some(graph) = self.graphs.get_mut(&list.head.graph) {
            for id in list.nodes.iter().rev() {
                let first = graph.remove(id).and_then(|mut n| n.remove(RDF_FIRST));
                if let Some(Value::Array(mut first)) = first {
                    values.append(&mut first);
                }
            }
        }
        if let Some(place) = self.value_mut(&list.head) {
            *place = Value::Object(single("@list", Value::Array(values)));
        }
        Ok(())
    }

    fn value_mut(&mut self, usage: &Usage) -> Option<&mut Value> {
        self.graphs
            .get_mut(&usage.graph)?
            .get_mut(&usage.node)?
            .get_mut(&usage.property)?
            .as_array_mut()?
            .get_mut(usage.position)
    }
}

/// The value of a property that has exactly one.
fn only<'a>(node: &'a Map, property: &str) -> Option<&'a Value> {
    match node.get(property)?.as_array()?.as_slice() {
        [value] => Some(value),
        _ => None,
    }
}

fn described_nodes(p: &Processor<'_>, nodes: Nodes) -> Result<Value> {
    p.charge_array(nodes.len())?;
    let nodes = nodes
        .into_values()
        .filter(|n| n.len() > 1)
        .map(Value::Object)
        .collect();
    Ok(nodes)
}

impl Processor<'_> {
    /// RDF to object conversion, for a literal.
    fn literal_object(&self, literal: &Literal) -> Result<Value> {
        let lexical = literal.value();
        let datatype = literal.datatype();
        let datatype = datatype.as_str();
        let tags = datatype.len() + literal.language().map_or(0, str::len);
        self.charge_map(3, lexical.len() + tags)?;
        if let Some(language) = literal.language() {
            let mut object = single("@value", lexical.into());
            object.insert("@language".into(), language.into());
            if let Some(direction) = literal.direction() {
                let direction = match direction {
                    BaseDirection::Ltr => "ltr",
                    BaseDirection::Rtl => "rtl",
                };
                object.insert("@direction".into(), direction.into());
            }
            return Ok(Value::Object(object));
        }
        if datatype == XSD_STRING {
            return Ok(Value::Object(single("@value", lexical.into())));
        }
        if datatype == RDF_JSON {
            self.charge_bytes(parsed_size(lexical))?;
            let value: Value = serde_json::from_str(lexical).map_err(|e| {
                JsonLdError::new(
                    ErrorCode::InvalidJsonLiteral,
                    format!("an rdf:JSON literal is not JSON: {e}"),
                )
            })?;
            let mut object = single("@value", value);
            object.insert("@type".into(), "@json".into());
            return Ok(Value::Object(object));
        }
        if self.opts.use_native_types
            && let Some(native) = native_value(lexical, datatype)
        {
            return Ok(Value::Object(single("@value", native)));
        }
        if self.opts.rdf_direction == Some(RdfDirection::I18nDatatype)
            && let Some((language, direction)) =
                datatype.strip_prefix(I18N).and_then(|f| f.split_once('_'))
            && Direction::parse(direction).is_some()
        {
            let mut object = single("@value", lexical.into());
            if !language.is_empty() {
                object.insert("@language".into(), language.into());
            }
            object.insert("@direction".into(), direction.into());
            return Ok(Value::Object(object));
        }
        let mut object = single("@value", lexical.into());
        object.insert("@type".into(), datatype.into());
        Ok(Value::Object(object))
    }
}

/// The JSON value of a literal, unless its lexical form is invalid or its value is not
/// one that JSON numbers hold.
fn native_value(lexical: &str, datatype: &str) -> Option<Value> {
    match datatype {
        XSD_BOOLEAN => match lexical {
            "true" | "1" => Some(true.into()),
            "false" | "0" => Some(false.into()),
            _ => None,
        },
        XSD_INTEGER => {
            let digits = lexical.strip_prefix(['+', '-']).unwrap_or(lexical);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let number = lexical.strip_prefix('+').unwrap_or(lexical);
            number
                .parse::<i64>()
                .map(Value::from)
                .or_else(|_| number.parse::<u64>().map(Value::from))
                .ok()
        }
        XSD_DOUBLE => {
            // the names of infinity and NaN that Rust also reads are no JSON numbers
            let numeric =
                |b: u8| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E');
            if !lexical.bytes().all(numeric) {
                return None;
            }
            let number = lexical.parse::<f64>().ok()?;
            Number::from_f64(number).map(Value::Number)
        }
        _ => None,
    }
}
