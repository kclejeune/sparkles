//! The framing algorithm (JSON-LD 1.1 Framing §4).

use super::context::{NAME_ENTRY, Scope};
use super::error::{ErrorCode, JsonLdError, Result};
use super::flatten::{DEFAULT_GRAPH, NodeMap, Nodes};
use super::options::{Embed, Options, Processor, on_stack};
use super::value::{
    MAP_ENTRY, Map, has, has_scheme, is_blank, is_empty_map, is_keyword, items, names_size, single,
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::rc::Rc;

const MERGED: &str = "@merged";

/// The flags that hold for one frame.
#[derive(Clone, Copy)]
struct Flags {
    embed: Embed,
    explicit: bool,
    require_all: bool,
}

/// The state of the algorithm that changes with the recursion.
#[derive(Clone, Copy)]
struct At<'g> {
    graph: &'g str,
    /// The subjects are values of a property.
    embedded: bool,
    /// The subjects go to the top level of the result.
    top: bool,
}

/// The nodes that refer to each node, for one property.
type Referrers<'g> = Rc<FxHashMap<&'g str, Vec<&'g str>>>;

struct Framer<'g, 'o> {
    p: &'g Processor<'o>,
    graphs: &'g BTreeMap<String, Nodes>,
    /// Graph and node of what is embedded below the current top-level match.
    embedded: FxHashSet<(&'g str, &'g str)>,
    /// Graph and node of the output around the current one.
    around: Vec<(&'g str, &'g str)>,
    referrers: FxHashMap<(&'g str, String), Referrers<'g>>,
}

fn invalid(message: impl Into<String>) -> JsonLdError {
    JsonLdError::new(ErrorCode::InvalidFrame, message)
}

impl Processor<'_> {
    /// Frame an expanded document, and compact the result with the frame's context.
    pub(super) fn frame_document(&self, expanded: Vec<Value>, frame: &Value) -> Result<Value> {
        let frame = match frame {
            Value::Array(a) if a.len() == 1 => &a[0],
            f => f,
        };
        let Value::Object(map) = frame else {
            return Err(invalid("a frame is a map"));
        };
        self.check_depth(frame)?;
        let empty = Value::Object(Map::new());
        let local = map.get("@context").unwrap_or(&empty);
        let base_url = self.opts.base.as_deref();
        let initial = self.initial_context()?;
        let expanded_frame = self.expand_document(&initial, frame, base_url, true)?;
        let context = self.process_context(&initial, local, base_url, Scope::LOCAL)?;
        let mut one_graph = false;
        for key in map.keys() {
            one_graph |= self.expand_vocab(&context, key)?.as_deref() == Some("@graph");
        }

        let mut nodes = NodeMap::new(self, expanded)?;
        // the merged graph of a document with one graph is that graph
        let mut graph = DEFAULT_GRAPH;
        if !one_graph && nodes.graphs.len() > 1 {
            graph = MERGED;
            let merged = nodes.merged(self)?;
            nodes.graphs.insert(MERGED.to_string(), merged);
        }
        let mut framer = Framer {
            p: self,
            graphs: &nodes.graphs,
            embedded: FxHashSet::default(),
            around: Vec::new(),
            referrers: FxHashMap::default(),
        };
        let subjects = framer.subjects(graph)?;
        let at = At {
            graph,
            embedded: false,
            top: true,
        };
        let mut framed = Vec::new();
        let top = sole_frame(&expanded_frame)?;
        framer.frame(at, &subjects, &top, &mut framed)?;

        let mut uses = FxHashMap::default();
        if self.opts.prune_blank_node_identifiers {
            framed
                .iter()
                .try_for_each(|v| self.count_blanks(v, &mut uses))?;
        }
        let mut cleaned = Vec::with_capacity(framed.len());
        for value in framed {
            self.clean(value, &uses, &mut cleaned)?;
        }
        let compacted = self.compact_document(&cleaned, local, !self.opts.omit_graph)?;
        let Value::Object(compacted) = compacted else {
            return Ok(compacted);
        };
        self.charge_map(compacted.len(), 0)?;
        let entries = compacted.into_iter().map(|(k, v)| {
            let v = if k == "@context" {
                v
            } else {
                self.null_values(v)?
            };
            Ok((k, v))
        });
        Ok(Value::Object(entries.collect::<Result<_>>()?))
    }
}

impl<'g> Framer<'g, '_> {
    fn subjects(&self, graph: &str) -> Result<Vec<&'g str>> {
        let Some(nodes) = self.graphs.get(graph) else {
            return Ok(Vec::new());
        };
        self.p
            .charge_bytes((nodes.len() * size_of::<&str>()) as u64)?;
        Ok(nodes.keys().map(String::as_str).collect())
    }

    /// The framing algorithm: append the subjects that match `frame` to `out`.
    fn frame(
        &mut self,
        at: At<'g>,
        subjects: &[&'g str],
        frame: &Map,
        out: &mut Vec<Value>,
    ) -> Result<()> {
        let p = self.p;
        p.nested(|| {
            validate(frame)?;
            let flags = Flags::of(frame, p.opts)?;
            let graphs = self.graphs;
            let Some(nodes) = graphs.get(at.graph) else {
                return Ok(());
            };
            for id in subjects {
                let Some((id, node)) = nodes.get_key_value(*id) else {
                    continue;
                };
                if self.matches(nodes, node, frame, flags.require_all)? {
                    self.frame_node(at, (id.as_str(), node), subjects, (frame, flags), out)?;
                }
            }
            Ok(())
        })
    }

    /// Step 4, for one matched subject.
    fn frame_node(
        &mut self,
        at: At<'g>,
        (id, node): (&'g str, &'g Map),
        subjects: &[&'g str],
        (frame, flags): (&Map, Flags),
        out: &mut Vec<Value>,
    ) -> Result<()> {
        let p = self.p;
        let key = (at.graph, id);
        if at.top {
            self.embedded.clear();
        }
        let before = self.embedded.contains(&key);
        if !at.embedded && before {
            return Ok(());
        }
        // the output, and the frame of what the frame does not name
        p.charge_map(node.len() + 1, id.len() + NAME_ENTRY)?;
        p.charge_map(3, 0)?;
        let mut output = single("@id", id.into());
        let reference = at.embedded
            && (flags.embed == Embed::Never
                || (flags.embed == Embed::Once && before)
                || self.around.contains(&key));
        if reference {
            out.push(Value::Object(output));
            return Ok(());
        }
        self.embedded.insert(key);
        p.step(self.around.len() as u64)?;
        self.around.push(key);

        if let Some((name, _)) = self.graphs.get_key_value(id) {
            let subframe = frame.get("@graph");
            if subframe.is_some() || at.graph != MERGED {
                let subframe = match subframe {
                    Some(f) => sole_frame(items(f))?,
                    None => Cow::Owned(Map::new()),
                };
                let at = At {
                    graph: name,
                    embedded: false,
                    top: false,
                };
                let mut nodes = Vec::new();
                self.frame(at, &self.subjects(name)?, &subframe, &mut nodes)?;
                insert_values(&mut output, "@graph", nodes);
            }
        }
        if let Some(subframes) = frame.get("@included") {
            let at = At {
                embedded: false,
                top: false,
                ..at
            };
            let mut included = Vec::new();
            for subframe in items(subframes) {
                if let Value::Object(subframe) = subframe {
                    self.frame(at, subjects, subframe, &mut included)?;
                }
            }
            insert_values(&mut output, "@included", included);
        }

        let below = At {
            embedded: true,
            top: false,
            ..at
        };
        let implicit = flags.implicit_frame();
        for (property, values) in node {
            if is_keyword(property) {
                p.charge_deep(values)?;
                output.insert(property.clone(), values.clone());
                continue;
            }
            let subframes = frame.get(property).map(items);
            if flags.explicit && subframes.is_none() {
                continue;
            }
            let mut result = Vec::new();
            for value in items(values) {
                if let Some(list) = value.get("@list") {
                    let list_frame = subframes
                        .and_then(|f| f.first())
                        .and_then(|f| f.get("@list"));
                    let list_frame = match list_frame {
                        Some(f) => sole_frame(items(f))?,
                        None => Cow::Borrowed(&implicit),
                    };
                    let mut framed = Vec::new();
                    for item in items(list) {
                        match self.reference(item) {
                            Some(id) => self.frame(below, &[id], &list_frame, &mut framed)?,
                            None => {
                                p.charge_deep(item)?;
                                framed.push(item.clone());
                            }
                        }
                    }
                    p.charge_map(1, "@list".len())?;
                    result.push(Value::Object(single("@list", Value::Array(framed))));
                } else if let Some(id) = self.reference(value) {
                    let subframe = match subframes {
                        Some(f) => sole_frame(f)?,
                        None => Cow::Borrowed(&implicit),
                    };
                    self.frame(below, &[id], &subframe, &mut result)?;
                } else if subframes.is_none_or(|f| {
                    f.is_empty()
                        || f.iter()
                            .filter_map(Value::as_object)
                            .any(|f| value_matches(f, value))
                }) {
                    p.charge_deep(value)?;
                    result.push(value.clone());
                }
            }
            p.charge_bytes(property.len() as u64)?;
            insert_values(&mut output, property, result);
        }

        self.add_defaults(frame, &mut output)?;

        if let Some(Value::Object(reverse)) = frame.get("@reverse") {
            p.charge_map(reverse.len(), names_size(reverse))?;
            let mut framed = Map::new();
            for (property, subframes) in reverse {
                let referrers = self.referrers(at.graph, property)?;
                let Some(sources) = referrers.get(id) else {
                    continue;
                };
                let mut result = Vec::new();
                let subframe = sole_frame(items(subframes))?;
                self.frame(below, sources, &subframe, &mut result)?;
                insert_values(&mut framed, property, result);
            }
            if !framed.is_empty() {
                output.insert("@reverse".into(), Value::Object(framed));
            }
        }
        self.around.pop();
        out.push(Value::Object(output));
        Ok(())
    }

    /// Step 4.7.4: the properties that the frame names and the output lacks.
    fn add_defaults(&self, frame: &Map, output: &mut Map) -> Result<()> {
        for (property, subframes) in frame {
            let subframe = items(subframes).first().and_then(Value::as_object);
            let default = subframe.and_then(|f| f.get("@default"));
            if output.contains_key(property)
                || (is_keyword(property) && (property != "@type" || default.is_none()))
            {
                continue;
            }
            let omit = match subframe {
                Some(f) => flag(f, "@omitDefault", self.p.opts.omit_default)?,
                None => self.p.opts.omit_default,
            };
            if omit {
                continue;
            }
            self.p
                .charge_map(1, MAP_ENTRY + property.len() + "@null".len())?;
            self.p.charge_array(1)?;
            let preserve = match default {
                Some(d) => {
                    self.p.charge_deep(d)?;
                    Value::Array(items(d).to_vec())
                }
                None => Value::Array(vec!["@null".into()]),
            };
            let preserve = Value::Object(single("@preserve", preserve));
            output.insert(property.clone(), Value::Array(vec![preserve]));
        }
        Ok(())
    }

    /// The node that a value refers to.
    fn reference(&self, value: &'g Value) -> Option<&'g str> {
        value
            .as_object()
            .filter(|m| m.len() == 1)
            .and_then(|m| m.get("@id"))
            .and_then(Value::as_str)
    }

    fn referrers(&mut self, graph: &'g str, property: &str) -> Result<Referrers<'g>> {
        self.p.charge_bytes(property.len() as u64)?;
        let key = (graph, property.to_string());
        if let Some(r) = self.referrers.get(&key) {
            return Ok(r.clone());
        }
        let mut referrers: FxHashMap<&'g str, Vec<&'g str>> = FxHashMap::default();
        let graphs = self.graphs;
        for (source, node) in graphs.get(graph).into_iter().flatten() {
            let Some(values) = node.get(property) else {
                continue;
            };
            self.p.step(1)?;
            for value in items(values) {
                if let Some(id) = self.reference(value) {
                    self.p.charge_bytes(NAME_ENTRY as u64)?;
                    referrers.entry(id).or_default().push(source);
                }
            }
        }
        let referrers = Rc::new(referrers);
        self.referrers.insert(key, referrers.clone());
        Ok(referrers)
    }

    /// The frame matching algorithm for one node.
    fn matches(&self, nodes: &Nodes, node: &Map, frame: &Map, require_all: bool) -> Result<bool> {
        self.p.step(1)?;
        let mut wildcard = true;
        let mut some = false;
        // both `@id` and `@type` have to match, whatever the flag
        for key in ["@id", "@type"] {
            let Some(pattern) = frame.get(key).map(items) else {
                continue;
            };
            wildcard = false;
            let values = node.get(key).map_or(&[][..], items);
            let any = pattern.iter().any(is_empty_map);
            let matched = if pattern.is_empty() {
                key == "@id" || values.is_empty()
            } else {
                (any && !values.is_empty())
                    || pattern
                        .iter()
                        .any(|p| has(p, "@default") || values.contains(p))
            };
            if !matched {
                return Ok(false);
            }
            some = true;
        }
        // then one match is there, and only a property that must be missing can undo it
        let decided = some && !require_all;
        for (key, patterns) in frame {
            if is_keyword(key) {
                continue;
            }
            wildcard = false;
            let patterns = items(patterns);
            let values = node.get(key).map_or(&[][..], items);
            if values.is_empty() && patterns.first().is_some_and(|p| has(p, "@default")) {
                continue;
            }
            let matched = if patterns.is_empty() {
                if !values.is_empty() {
                    return Ok(false);
                }
                true
            } else if decided {
                true
            } else {
                let mut matched = false;
                for pattern in patterns.iter().filter_map(Value::as_object) {
                    if self.any_matches(nodes, pattern, values, require_all)? {
                        matched = true;
                        break;
                    }
                }
                matched
            };
            if !matched && require_all {
                return Ok(false);
            }
            some |= matched;
        }
        Ok(wildcard || some)
    }

    /// Whether a value, node or list pattern matches any of `values`.
    fn any_matches(
        &self,
        nodes: &Nodes,
        pattern: &Map,
        values: &[Value],
        require_all: bool,
    ) -> Result<bool> {
        self.p.step(values.len() as u64)?;
        if let Some(list) = pattern.get("@list") {
            for value in values.iter().filter_map(|v| v.get("@list")) {
                if items(list).is_empty() {
                    return Ok(true);
                }
                for pattern in items(list).iter().filter_map(Value::as_object) {
                    if self.any_matches(nodes, pattern, items(value), require_all)? {
                        return Ok(true);
                    }
                }
            }
            return Ok(false);
        }
        if pattern.contains_key("@value") {
            return Ok(values
                .iter()
                .any(|v| has(v, "@value") && value_matches(pattern, v)));
        }
        let only_flags = pattern
            .keys()
            .all(|k| is_keyword(k) && k != "@id" && k != "@type");
        if only_flags {
            return Ok(!values.is_empty());
        }
        validate(pattern)?;
        for value in values {
            let node = value
                .get("@id")
                .and_then(Value::as_str)
                .and_then(|id| nodes.get(id));
            if let Some(node) = node
                && self
                    .p
                    .nested(|| self.matches(nodes, node, pattern, require_all))?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl Flags {
    fn of(frame: &Map, opts: &Options) -> Result<Flags> {
        let embed = match frame.get("@embed").and_then(|v| items(v).first()) {
            None => opts.embed,
            Some(v) => match v {
                Value::Bool(true) => Embed::Once,
                Value::Bool(false) => Embed::Never,
                v if v == "@always" => Embed::Always,
                v if v == "@once" => Embed::Once,
                v if v == "@never" => Embed::Never,
                v => {
                    return Err(JsonLdError::new(
                        ErrorCode::InvalidEmbedValue,
                        format!("@embed is {v}, not \"@always\", \"@once\" or \"@never\""),
                    ));
                }
            },
        };
        Ok(Flags {
            embed,
            explicit: flag(frame, "@explicit", opts.explicit)?,
            require_all: flag(frame, "@requireAll", opts.require_all)?,
        })
    }

    /// The frame of a property that the frame does not name.
    fn implicit_frame(self) -> Map {
        let embed = match self.embed {
            Embed::Always => "@always",
            Embed::Once => "@once",
            Embed::Never => "@never",
        };
        let mut frame = single("@embed", embed.into());
        frame.insert("@explicit".into(), self.explicit.into());
        frame.insert("@requireAll".into(), self.require_all.into());
        frame
    }
}

/// A flag of a frame that is a boolean.
fn flag(frame: &Map, name: &str, default: bool) -> Result<bool> {
    match frame.get(name).and_then(|v| items(v).first()) {
        None => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(v) if v == "true" => Ok(true),
        Some(v) if v == "false" => Ok(false),
        Some(v) => Err(invalid(format!("{name} is {v}, not a boolean"))),
    }
}

/// The one frame of an expanded value. A missing frame is the empty one.
fn sole_frame(frames: &[Value]) -> Result<Cow<'_, Map>> {
    match frames {
        [] => Ok(Cow::Owned(Map::new())),
        [Value::Object(frame)] => Ok(Cow::Borrowed(frame)),
        [_] => Err(invalid("a frame is a map")),
        _ => Err(invalid("more than one frame stands where one is allowed")),
    }
}

/// Step 1: what the `@id` and `@type` of a frame can hold.
fn validate(frame: &Map) -> Result<()> {
    for key in ["@id", "@type"] {
        for value in frame.get(key).map_or(&[][..], items) {
            let valid = match value {
                Value::String(s) => !is_blank(s) && has_scheme(s),
                Value::Object(m) => m.is_empty() || (key == "@type" && m.contains_key("@default")),
                _ => false,
            };
            if !valid {
                return Err(invalid(format!(
                    "the {key} of a frame is {value}, which is not an IRI or an empty map"
                )));
            }
        }
    }
    Ok(())
}

/// The value pattern matching algorithm.
fn value_matches(pattern: &Map, value: &Value) -> bool {
    let patterns = |key: &str| pattern.get(key).map_or(&[][..], items);
    let keys = ["@value", "@type", "@language"];
    if keys.iter().all(|k| patterns(k).is_empty()) {
        return true;
    }
    keys.into_iter().all(|key| {
        let allowed = patterns(key);
        match value.get(key) {
            None => allowed.is_empty() && key != "@value",
            Some(v) => allowed.iter().any(|a| {
                is_empty_map(a)
                    || a == v
                    || (key == "@language"
                        && matches!((a.as_str(), v.as_str()),
                            (Some(a), Some(v)) if a.eq_ignore_ascii_case(v)))
            }),
        }
    })
}

fn insert_values(output: &mut Map, property: &str, values: Vec<Value>) {
    if !values.is_empty() {
        output.insert(property.to_string(), Value::Array(values));
    }
}

impl Processor<'_> {
    /// Count the uses of each blank node identifier, as a name, a reference or a type.
    fn count_blanks(&self, value: &Value, uses: &mut FxHashMap<String, usize>) -> Result<()> {
        match value {
            Value::Array(a) => a.iter().try_for_each(|v| self.count_blanks(v, uses)),
            Value::Object(m) if !m.contains_key("@value") => self.nested(|| {
                for (key, value) in m {
                    if key == "@id" || key == "@type" {
                        for id in items(value).iter().filter_map(Value::as_str) {
                            if is_blank(id) {
                                self.charge_bytes((NAME_ENTRY + id.len()) as u64)?;
                                *uses.entry(id.to_string()).or_default() += 1;
                            }
                        }
                    }
                    self.count_blanks(value, uses)?;
                }
                Ok(())
            }),
            Value::Object(m) => {
                if let Some(ty) = m
                    .get("@type")
                    .and_then(Value::as_str)
                    .filter(|t| is_blank(t))
                {
                    self.charge_bytes((NAME_ENTRY + ty.len()) as u64)?;
                    *uses.entry(ty.to_string()).or_default() += 1;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Append a framed value to `out` with every `@preserve` replaced by what it holds, and
    /// without the blank node identifiers that are used once.
    fn clean(
        &self,
        value: Value,
        uses: &FxHashMap<String, usize>,
        out: &mut Vec<Value>,
    ) -> Result<()> {
        let Value::Object(mut m) = value else {
            out.push(value);
            return Ok(());
        };
        if let Some(preserved) = m.remove("@preserve") {
            match preserved {
                Value::Array(a) => out.extend(a),
                v => out.push(v),
            }
            return Ok(());
        }
        if m.contains_key("@value") {
            out.push(Value::Object(m));
            return Ok(());
        }
        let once = m
            .get("@id")
            .and_then(Value::as_str)
            .is_some_and(|id| uses.get(id) == Some(&1));
        if once {
            m.remove("@id");
        }
        out.push(self.clean_entries(m, uses)?);
        Ok(())
    }

    fn clean_entries(&self, map: Map, uses: &FxHashMap<String, usize>) -> Result<Value> {
        self.charge_map(map.len(), 0)?;
        self.nested(|| {
            let entries = map
                .into_iter()
                .map(|(k, v)| Ok((k, self.clean_entry(v, uses)?)));
            Ok(Value::Object(entries.collect::<Result<_>>()?))
        })
    }

    fn clean_entry(&self, value: Value, uses: &FxHashMap<String, usize>) -> Result<Value> {
        match value {
            Value::Array(a) => {
                self.charge_array(a.len())?;
                let mut out = Vec::with_capacity(a.len());
                for v in a {
                    self.clean(v, uses, &mut out)?;
                }
                Ok(Value::Array(out))
            }
            // the map of reverse properties
            Value::Object(m) => self.clean_entries(m, uses),
            v => Ok(v),
        }
    }

    /// Turn `@null` into null, and an array of nothing else into an empty one.
    fn null_values(&self, value: Value) -> Result<Value> {
        match value {
            Value::String(s) if s == "@null" => Ok(Value::Null),
            Value::Array(a) => on_stack(|| {
                self.charge_array(a.len())?;
                let had_null = a.iter().any(|v| v == "@null");
                let mut out = a
                    .into_iter()
                    .map(|v| self.null_values(v))
                    .collect::<Result<Vec<_>>>()?;
                if had_null && out.iter().all(Value::is_null) {
                    out.clear();
                }
                Ok(Value::Array(out))
            }),
            Value::Object(m) => self.nested(|| {
                self.charge_map(m.len(), 0)?;
                let entries = m.into_iter().map(|(k, v)| Ok((k, self.null_values(v)?)));
                Ok(Value::Object(entries.collect::<Result<_>>()?))
            }),
            v => Ok(v),
        }
    }
}
