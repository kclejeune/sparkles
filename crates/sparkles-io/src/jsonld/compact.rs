//! The compaction algorithm (JSON-LD 1.1 API §6.1).

use super::context::{Container, Context, Direction, Scope, compact_parts};
use super::error::{ErrorCode, JsonLdError, Result};
use super::options::Processor;
use super::value::{
    MAP_ENTRY, Map, add_value, has, into_items, is_empty_map, is_graph_object, items, map_entry,
    single,
};
use serde_json::Value;
use std::rc::Rc;

/// The property that a value goes to, and the array rule of that property.
struct Target<'a> {
    context: &'a Rc<Context>,
    /// The expanded property.
    iri: &'a str,
    /// The term, compact IRI or IRI that stands for it.
    key: &'a str,
    container: Container,
    as_array: bool,
}

impl Processor<'_> {
    /// Compact an expanded document against a context. The result is always a map, and
    /// has an `@graph` entry for more than one node or when `in_graph` is set.
    pub(super) fn compact_document(
        &self,
        expanded: &[Value],
        context: &Value,
        in_graph: bool,
    ) -> Result<Value> {
        let local = context
            .as_object()
            .and_then(|m| m.get("@context"))
            .unwrap_or(context);
        self.check_depth(local)?;
        let mut active = self.process_context(
            &self.initial_context()?,
            local,
            self.opts.base.as_deref(),
            Scope::LOCAL,
        )?;
        if !self.opts.compact_to_relative {
            let mut absolute = self.derive(&active)?;
            absolute.base = None;
            active = Rc::new(absolute);
        }
        let mut nodes = self.compact_items(&active, None, expanded)?;
        let mut result = match nodes.pop() {
            None if !in_graph => Map::new(),
            Some(Value::Object(node))
                if nodes.is_empty() && !in_graph && self.opts.compact_arrays =>
            {
                node
            }
            last => {
                nodes.extend(last);
                self.charge_map(1, 0)?;
                single(self.alias(&active, "@graph")?, Value::Array(nodes))
            }
        };
        // a context that says nothing is left out
        self.charge_deep(local)?;
        let says = |c: &Value| !c.is_null() && !is_empty_map(c);
        let local = match local {
            Value::Array(all) => {
                Value::Array(all.iter().filter(|c| !is_empty_map(c)).cloned().collect())
            }
            c => c.clone(),
        };
        if items(&local).iter().any(says) {
            result.insert("@context".into(), local);
        }
        Ok(Value::Object(result))
    }

    fn compact(
        &self,
        context: &Rc<Context>,
        property: Option<&str>,
        element: &Value,
    ) -> Result<Value> {
        self.nested(|| match element {
            Value::Array(a) => {
                let mut result = self.compact_items(context, property, a)?;
                let unwrap = result.len() == 1
                    && self.opts.compact_arrays
                    && !matches!(property, Some("@graph" | "@set"))
                    && !context
                        .container(property)
                        .any(Container::LIST.and(Container::SET));
                match result.pop() {
                    Some(only) if unwrap => return Ok(only),
                    last => result.extend(last),
                }
                Ok(Value::Array(result))
            }
            Value::Object(m) => self.compact_map(context, property, m),
            scalar => {
                self.charge(scalar)?;
                Ok(scalar.clone())
            }
        })
    }

    fn compact_items(
        &self,
        context: &Rc<Context>,
        property: Option<&str>,
        elements: &[Value],
    ) -> Result<Vec<Value>> {
        self.charge_array(elements.len())?;
        let mut result = Vec::with_capacity(elements.len());
        for element in elements {
            let compacted = self.compact(context, property, element)?;
            // the null of a JSON literal is a value
            if !compacted.is_null() || is_json(element) {
                result.push(compacted);
            }
        }
        Ok(result)
    }

    fn compact_map(
        &self,
        context: &Rc<Context>,
        property: Option<&str>,
        element: &Map,
    ) -> Result<Value> {
        // the definition holds in the context before it changes below
        let property_def = property.and_then(|p| context.term(p));
        let mut active = context.clone();
        if let Some(previous) = &context.previous
            && !element.contains_key("@value")
            && !(element.len() == 1 && element.contains_key("@id"))
        {
            active = previous.clone();
        }
        active = self.scoped(&active, property_def, Scope::PROPERTY)?;
        if let Some(value) = self.compact_value(&active, property, element)? {
            return Ok(value);
        }
        if let Some(list) = element.get("@list")
            && active.container(property).any(Container::LIST)
        {
            return Ok(Value::Array(self.compact_items(
                &active,
                property,
                items(list),
            )?));
        }

        let type_scoped = active.clone();
        let named = element.get("@type").map_or(&[][..], items);
        self.charge_bytes((named.len() * size_of::<String>()) as u64)?;
        let mut types = Vec::with_capacity(named.len());
        for ty in named {
            if let Some(ty) = ty.as_str() {
                types.push(self.compact_iri(&type_scoped, ty, None, true, false)?);
            }
        }
        types.sort_unstable();
        for ty in &types {
            active = self.scoped(&active, type_scoped.term(ty), Scope::TYPE)?;
        }

        self.charge_map(element.len(), 0)?;
        let mut result = Map::new();
        for (key, value) in self.entries(element)? {
            self.step(1)?;
            match key.as_str() {
                "@id" => {
                    let id = match value.as_str() {
                        Some(id) => self.compact_iri(&active, id, None, false, false)?.into(),
                        None => {
                            self.charge_deep(value)?;
                            value.clone()
                        }
                    };
                    result.insert(self.alias(&active, "@id")?, id);
                }
                "@type" => {
                    self.charge_array(items(value).len())?;
                    let compact = |v: &Value| match v.as_str() {
                        Some(ty) => self
                            .compact_iri(&type_scoped, ty, None, true, false)
                            .map(Value::String),
                        None => {
                            self.charge_deep(v)?;
                            Ok(v.clone())
                        }
                    };
                    let compacted = match value {
                        Value::Array(a) => {
                            Value::Array(a.iter().map(compact).collect::<Result<_>>()?)
                        }
                        v => compact(v)?,
                    };
                    let alias = self.alias(&active, "@type")?;
                    // the type of a value object is always a string
                    let as_array = !element.contains_key("@value")
                        && (!self.opts.compact_arrays
                            || active.container(Some(&alias)).any(Container::SET));
                    add_value(&mut result, &alias, compacted, as_array);
                }
                "@reverse" => self.compact_reverse(&active, value, &mut result)?,
                "@index" if active.container(property).any(Container::INDEX) => {}
                "@direction" | "@index" | "@language" | "@value" => {
                    self.charge_deep(value)?;
                    result.insert(self.alias(&active, key)?, value.clone());
                }
                _ => self.compact_property(&active, property, key, value, &mut result)?,
            }
        }
        Ok(Value::Object(result))
    }

    /// Append a value to an entry of the map at `key`, as language and other maps do.
    fn add_to_map(
        &self,
        result: &mut Map,
        key: &str,
        entry: &str,
        value: Value,
        as_array: bool,
    ) -> Result<()> {
        self.charge_bytes((MAP_ENTRY + entry.len()) as u64)?;
        self.charge_array(1)?;
        add_value(self.entry_map(result, key)?, entry, value, as_array);
        Ok(())
    }

    /// The map at `key`, counted when it is new.
    fn entry_map<'a>(&self, result: &'a mut Map, key: &str) -> Result<&'a mut Map> {
        if !result.contains_key(key) {
            self.charge_map(1, key.len())?;
        }
        Ok(map_entry(result, key))
    }

    /// Step 12.3: the reverse properties that a reverse term can carry move into the node
    /// object, and the others stay below `@reverse`.
    fn compact_reverse(
        &self,
        context: &Rc<Context>,
        value: &Value,
        result: &mut Map,
    ) -> Result<()> {
        let Value::Object(compacted) = self.compact(context, Some("@reverse"), value)? else {
            return Ok(());
        };
        self.charge_map(compacted.len(), 0)?;
        let mut rest = Map::new();
        for (property, value) in compacted {
            if context.term(&property).is_some_and(|d| d.reverse) {
                let as_array = !self.opts.compact_arrays
                    || context.container(Some(&property)).any(Container::SET);
                add_value(result, &property, value, as_array);
            } else {
                rest.insert(property, value);
            }
        }
        if !rest.is_empty() {
            result.insert(self.alias(context, "@reverse")?, Value::Object(rest));
        }
        Ok(())
    }

    /// Steps 12.7 and 12.8: an entry that holds values, nodes, lists or graphs.
    fn compact_property(
        &self,
        context: &Rc<Context>,
        property: Option<&str>,
        iri: &str,
        value: &Value,
        result: &mut Map,
    ) -> Result<()> {
        let reverse = property == Some("@reverse");
        let empty = value.as_array().is_some_and(Vec::is_empty);
        let values = if empty {
            std::slice::from_ref(value)
        } else {
            items(value)
        };
        for item in values {
            let key = self.compact_iri(context, iri, Some(item), true, reverse)?;
            // the values of one property can go to a term each
            self.charge_bytes((MAP_ENTRY + key.len()) as u64)?;
            self.charge_array(1)?;
            let def = context.term(&key);
            let nested = match def.and_then(|d| d.nest.as_deref()) {
                None => &mut *result,
                Some(nest) => {
                    if self.expand_vocab(context, nest)?.as_deref() != Some("@nest") {
                        return Err(JsonLdError::new(
                            ErrorCode::InvalidNestValue,
                            format!("'{key}' nests in '{nest}', which is not an alias of @nest"),
                        ));
                    }
                    self.entry_map(result, nest)?
                }
            };
            if empty {
                add_value(nested, &key, Value::Array(Vec::new()), true);
                continue;
            }
            let container = context.container(Some(&key));
            let target = Target {
                context,
                iri,
                key: &key,
                container,
                as_array: !self.opts.compact_arrays
                    || container.any(Container::SET)
                    || matches!(iri, "@graph" | "@list"),
            };
            let map = item.as_object();
            if is_json(item) && context.type_mapping(Some(&key)) == Some("@json") {
                self.compact_json(&target, item, nested)?;
            } else if let Some((map, list)) = map.and_then(|m| Some((m, m.get("@list")?))) {
                self.compact_list(&target, map, items(list), nested)?;
            } else if let Some((map, graph)) = map
                .filter(|_| is_graph_object(item))
                .and_then(|m| Some((m, m.get("@graph")?)))
            {
                self.compact_graph(&target, map, graph, nested)?;
            } else if let Some(map) = map
                && !container.any(Container::GRAPH)
                && container.any(
                    Container::LANGUAGE
                        .and(Container::INDEX)
                        .and(Container::ID)
                        .and(Container::TYPE),
                )
            {
                self.compact_into_map(&target, map, item, nested)?;
            } else {
                let compacted = self.compact(context, Some(&key), item)?;
                add_value(nested, &key, compacted, target.as_array);
            }
        }
        Ok(())
    }

    /// A JSON literal whose term has the type `@json`. All that such a term holds reads as
    /// one literal, so it takes the literal as it is, whatever its container, and only one.
    /// A second literal, and one with an index, is written out in full.
    fn compact_json(&self, target: &Target<'_>, item: &Value, result: &mut Map) -> Result<()> {
        let Target { context, key, .. } = *target;
        if let Some(value) = item.get("@value")
            && !has(item, "@index")
            && !result.contains_key(key)
        {
            self.charge_deep(value)?;
            result.insert(key.to_string(), value.clone());
            return Ok(());
        }
        if context.type_mapping(Some(target.iri)) == Some("@json") {
            return Err(JsonLdError::Unsupported(format!(
                "'{key}' has the type @json, and holds an index or more than one literal"
            )));
        }
        let compacted = self.compact(context, Some(target.iri), item)?;
        self.charge_bytes(target.iri.len() as u64)?;
        add_value(result, target.iri, compacted, target.as_array);
        Ok(())
    }

    /// Step 12.8.7.
    fn compact_list(
        &self,
        target: &Target<'_>,
        item: &Map,
        list: &[Value],
        result: &mut Map,
    ) -> Result<()> {
        let Target { context, key, .. } = *target;
        if target.container.any(Container::LIST) && !result.contains_key(key) {
            let list = self.compact_items(context, Some(key), list)?;
            result.insert(key.to_string(), Value::Array(list));
            return Ok(());
        }
        // a list container holds one list, so a second list is written out in full
        let key = if target.container.any(Container::LIST) {
            if key == target.iri {
                return Err(JsonLdError::Unsupported(format!(
                    "'{key}' has the container @list and more than one list"
                )));
            }
            target.iri
        } else {
            key
        };
        let list = self.compact_items(context, Some(key), list)?;
        self.charge_map(2, key.len())?;
        let mut object = single(self.alias(context, "@list")?, Value::Array(list));
        if let Some(index) = item.get("@index") {
            self.charge(index)?;
            object.insert(self.alias(context, "@index")?, index.clone());
        }
        add_value(result, key, Value::Object(object), target.as_array);
        Ok(())
    }

    /// Step 12.8.8.
    fn compact_graph(
        &self,
        target: &Target<'_>,
        item: &Map,
        graph: &Value,
        result: &mut Map,
    ) -> Result<()> {
        let Target {
            context,
            key,
            container,
            as_array,
            ..
        } = *target;
        let id = item.get("@id").and_then(Value::as_str);
        let compacted = self.compact(context, Some(key), graph)?;
        if container.any(Container::GRAPH) {
            let map_key = if container.any(Container::ID) {
                Some(match id {
                    Some(id) => self.compact_iri(context, id, None, false, false)?,
                    None => self.alias(context, "@none")?,
                })
            } else if container.any(Container::INDEX) && id.is_none() {
                Some(match item.get("@index").and_then(Value::as_str) {
                    Some(index) => {
                        self.charge_bytes(index.len() as u64)?;
                        index.to_string()
                    }
                    None => self.alias(context, "@none")?,
                })
            } else {
                None
            };
            if let Some(map_key) = map_key {
                return self.add_to_map(result, key, &map_key, compacted, as_array);
            }
            let count = items(graph).len();
            if id.is_none() && count > 0 {
                // several objects would read as several graphs
                let compacted = if count > 1 {
                    self.charge_map(1, 0)?;
                    Value::Object(single(self.alias(context, "@included")?, compacted))
                } else {
                    compacted
                };
                add_value(result, key, compacted, as_array);
                return Ok(());
            }
        }
        self.charge_map(3, 0)?;
        let mut object = single(self.alias(context, "@graph")?, compacted);
        if let Some(id) = id {
            let id = self.compact_iri(context, id, None, false, false)?;
            object.insert(self.alias(context, "@id")?, id.into());
        }
        if let Some(index) = item.get("@index") {
            self.charge(index)?;
            object.insert(self.alias(context, "@index")?, index.clone());
        }
        add_value(result, key, Value::Object(object), as_array);
        Ok(())
    }

    /// Step 12.8.9: a value of a language, index, id or type map.
    fn compact_into_map(
        &self,
        target: &Target<'_>,
        map: &Map,
        item: &Value,
        result: &mut Map,
    ) -> Result<()> {
        let Target {
            context,
            key,
            container,
            as_array,
            ..
        } = *target;
        if container.any(Container::LANGUAGE) {
            let (_, direction) = context.string_defaults(Some(key));
            let own_direction = map.get("@direction").and_then(Value::as_str);
            let value = map.get("@value").filter(|v| {
                v.is_string()
                    && !map.contains_key("@type")
                    && own_direction == direction.map(Direction::as_str)
            });
            let Some(value) = value else {
                // a language map holds only strings, in the direction of its term
                let compacted = self.compact(context, Some(target.iri), item)?;
                self.charge_bytes(target.iri.len() as u64)?;
                add_value(result, target.iri, compacted, as_array);
                return Ok(());
            };
            let map_key = match map.get("@language").and_then(Value::as_str) {
                Some(language) => {
                    self.charge_bytes(language.len() as u64)?;
                    language.to_string()
                }
                None => self.alias(context, "@none")?,
            };
            self.charge(value)?;
            return self.add_to_map(result, key, &map_key, value.clone(), as_array);
        }

        let mut compacted = self.compact(context, Some(key), item)?;
        let index_key = context.term(key).and_then(|d| d.index.as_deref());
        let map_key = if container.any(Container::INDEX) {
            match index_key.filter(|k| *k != "@index") {
                None => match map.get("@index").and_then(Value::as_str) {
                    Some(index) => {
                        self.charge_bytes(index.len() as u64)?;
                        Some(index.to_string())
                    }
                    None => None,
                },
                // a term keeps its name. Compacting its IRI could give the name of another
                // term or none, since that choice depends on the type of the value. An IRI
                // or a compact IRI is compacted even when it is defined as a term
                Some(term) if compact_parts(term).is_none() && context.term(term).is_some() => {
                    take_first(&mut compacted, term, as_array)
                }
                Some(index_key) => {
                    let property = self
                        .expand_vocab(context, index_key)?
                        .unwrap_or_else(|| index_key.to_string());
                    let property = self.compact_iri(context, &property, None, true, false)?;
                    take_first(&mut compacted, &property, as_array)
                }
            }
        } else if container.any(Container::ID) {
            take_first(&mut compacted, &self.alias(context, "@id")?, false)
        } else {
            let alias = self.alias(context, "@type")?;
            let type_array = context.container(Some(&alias)).any(Container::SET);
            let ty = take_first(&mut compacted, &alias, type_array);
            // what is left may be a mere reference, which can be a string
            if let Some(id) = map.get("@id")
                && let Some(m) = compacted.as_object()
                && m.len() == 1
                && let Some(only) = m.keys().next()
                && self.expand_vocab(context, only)?.as_deref() == Some("@id")
            {
                self.charge_map(1, 0)?;
                self.charge(id)?;
                let reference = Value::Object(single("@id", id.clone()));
                compacted = self.compact(context, Some(key), &reference)?;
            }
            ty
        };
        let map_key = match map_key {
            Some(k) => k,
            None => self.alias(context, "@none")?,
        };
        self.add_to_map(result, key, &map_key, compacted, as_array)
    }
}

fn is_json(value: &Value) -> bool {
    value.get("@type").is_some_and(|t| t == "@json")
}

/// Take the first value of an entry when it is a string, and leave the others.
fn take_first(node: &mut Value, key: &str, as_array: bool) -> Option<String> {
    let map = node.as_object_mut()?;
    if !map.get(key).and_then(|v| items(v).first())?.is_string() {
        return None;
    }
    let mut rest = map.remove(key).map(into_items).unwrap_or_default();
    let first = rest.remove(0);
    if !rest.is_empty() {
        add_value(map, key, Value::Array(rest), as_array);
    }
    match first {
        Value::String(first) => Some(first),
        _ => None,
    }
}
