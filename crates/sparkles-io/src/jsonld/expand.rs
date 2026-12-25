//! The expansion algorithm and value expansion (JSON-LD 1.1 API §5).

use super::context::{Container, Context, Direction, Scope};
use super::error::{ErrorCode, JsonLdError, Result};
use super::options::Processor;
use super::value::{
    MAP_ENTRY, Map, add_value, entry_items, has, has_scheme, into_items, is_empty_map,
    is_graph_object, is_keyword, is_scalar, items, map_entry, single,
};
use serde_json::Value;
use std::rc::Rc;

/// What stays the same for the elements below one another.
#[derive(Clone, Copy)]
struct Env<'a> {
    base_url: Option<&'a str>,
    /// Expand a frame, whose patterns and flags a document may not hold.
    frame: bool,
    /// The element is a value of an index, id or type map.
    from_map: bool,
}

/// The contexts that the entries of one map expand in.
struct Entries<'a> {
    context: &'a Rc<Context>,
    /// The context before the scoped contexts of the element's types.
    type_scoped: &'a Rc<Context>,
    property: Option<&'a str>,
    /// Whether the element's type is `@json`.
    json: bool,
}

fn error(code: ErrorCode, message: impl Into<String>) -> JsonLdError {
    JsonLdError::new(code, message)
}

impl Processor<'_> {
    /// Expand a document, or a frame, to an array of node objects.
    pub(super) fn expand_document(
        &self,
        context: &Rc<Context>,
        document: &Value,
        base_url: Option<&str>,
        frame: bool,
    ) -> Result<Vec<Value>> {
        let env = Env {
            base_url,
            frame,
            from_map: false,
        };
        self.check_depth(document)?;
        let expanded = match self.expand(context, None, document, env)? {
            None => return Ok(Vec::new()),
            Some(Value::Object(mut m)) if m.len() == 1 && m.contains_key("@graph") => {
                m.remove("@graph").unwrap_or_default()
            }
            Some(v) => v,
        };
        Ok(into_items(expanded))
    }

    fn expand(
        &self,
        context: &Rc<Context>,
        property: Option<&str>,
        element: &Value,
        env: Env<'_>,
    ) -> Result<Option<Value>> {
        self.nested(|| match element {
            Value::Null => Ok(None),
            Value::Array(a) => self.expand_array(context, property, a, env).map(Some),
            Value::Object(m) => self.expand_map(context, property, m, env),
            scalar => {
                if matches!(property, None | Some("@graph")) {
                    return Ok(None);
                }
                let context = self.scoped(
                    context,
                    property.and_then(|p| context.term(p)),
                    Scope::PROPERTY,
                )?;
                self.expand_value(&context, property, scalar).map(Some)
            }
        })
    }

    fn expand_array(
        &self,
        context: &Rc<Context>,
        property: Option<&str>,
        array: &[Value],
        env: Env<'_>,
    ) -> Result<Value> {
        let in_list = context.container(property).any(Container::LIST);
        self.charge_array(array.len())?;
        let mut result = Vec::with_capacity(array.len());
        for item in array {
            match self.expand(context, property, item, env)? {
                None => {}
                Some(Value::Array(a)) if in_list => {
                    self.charge_map(1, "@list".len())?;
                    result.push(Value::Object(single("@list", Value::Array(a))));
                }
                Some(Value::Array(a)) => result.extend(a),
                Some(v) => result.push(v),
            }
        }
        Ok(Value::Array(result))
    }

    /// Steps 7 to 20, for a map.
    fn expand_map(
        &self,
        context: &Rc<Context>,
        property: Option<&str>,
        element: &Map,
        env: Env<'_>,
    ) -> Result<Option<Value>> {
        // the definition holds in the context before it changes below
        let property_def = property.and_then(|p| context.term(p));
        let mut active = context.clone();
        if let Some(previous) = &context.previous
            && !env.from_map
        {
            let reference = element.len() == 1 && self.names(context, element, &["@id"])?;
            if !reference && !self.names(context, element, &["@value"])? {
                active = previous.clone();
            }
        }
        active = self.scoped(&active, property_def, Scope::PROPERTY)?;
        if let Some(local) = element.get("@context") {
            active = self.process_context(&active, local, env.base_url, Scope::LOCAL)?;
        }
        let type_scoped = active.clone();
        let mut input_type = None;
        for (key, value) in self.entries(element)? {
            if self.expand_key(&type_scoped, key)?.as_deref() != Some("@type") {
                continue;
            }
            let named = items(value);
            self.charge_bytes((named.len() * size_of::<&str>()) as u64)?;
            let mut types: Vec<&str> = Vec::with_capacity(named.len());
            types.extend(named.iter().filter_map(Value::as_str));
            if input_type.is_none()
                && let Some(ty) = types.last()
            {
                input_type = self.expand_vocab(&type_scoped, ty)?;
            }
            types.sort_unstable();
            for ty in types {
                active = self.scoped(&active, type_scoped.term(ty), Scope::TYPE)?;
            }
        }
        let env = Env {
            from_map: false,
            ..env
        };
        let mut result = Map::new();
        self.expand_entries(
            Entries {
                context: &active,
                type_scoped: &type_scoped,
                property,
                json: input_type.as_deref() == Some("@json"),
            },
            element,
            env,
            &mut result,
        )?;
        let Some(result) = finish_map(result, env.frame)? else {
            return Ok(None);
        };
        // free-floating values, and references that say nothing
        if let Value::Object(m) = &result
            && matches!(property, None | Some("@graph"))
        {
            let floating = m.is_empty() && !env.frame
                || m.contains_key("@value")
                || m.contains_key("@list")
                || (m.len() == 1 && m.contains_key("@id") && !env.frame);
            if floating {
                return Ok(None);
            }
        }
        Ok(Some(result))
    }

    /// Whether a key of a map expands to one of `keywords`.
    fn names(&self, context: &Context, map: &Map, keywords: &[&str]) -> Result<bool> {
        for key in map.keys() {
            let expanded = self.expand_key(context, key)?;
            if expanded.is_some_and(|e| keywords.contains(&&*e)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The map of reverse properties of a node object.
    fn reverse_entry<'a>(&self, result: &'a mut Map) -> Result<&'a mut Map> {
        if !result.contains_key("@reverse") {
            self.charge_map(1, "@reverse".len())?;
        }
        Ok(map_entry(result, "@reverse"))
    }

    /// `{"@graph": [item]}`.
    fn graph_object(&self, item: Value) -> Result<Value> {
        self.charge_map(1, "@graph".len())?;
        self.charge_array(1)?;
        Ok(Value::Object(single(
            "@graph",
            Value::Array(into_items(item)),
        )))
    }

    /// Steps 13 and 14: the entries of a map, and of the maps nested in it with `@nest`,
    /// into `result`.
    fn expand_entries(
        &self,
        at: Entries<'_>,
        element: &Map,
        env: Env<'_>,
        result: &mut Map,
    ) -> Result<()> {
        let context = at.context;
        // an entry of the element makes at most one here
        self.charge_map(element.len(), 0)?;
        let mut nests = Vec::new();
        for (key, value) in self.entries(element)? {
            if key == "@context" {
                continue;
            }
            let Some(expanded) = self.expand_key(context, key)? else {
                continue;
            };
            self.charge_bytes(expanded.len() as u64)?;
            if is_keyword(&expanded) {
                if &*expanded == "@nest" {
                    if at.property == Some("@reverse") {
                        return Err(keyword_in_reverse(&expanded));
                    }
                    nests.push((key, value));
                } else {
                    self.expand_keyword(&at, &expanded, value, env, result)?;
                }
                continue;
            }
            if !expanded.contains(':') {
                continue;
            }
            let Some(expanded_value) = self.expand_property(context, key, value, env)? else {
                continue;
            };
            self.charge_array(1)?;
            if context.term(key).is_some_and(|d| d.reverse) {
                let reverse = self.reverse_entry(result)?;
                add_reverse(reverse, &expanded, into_items(expanded_value))?;
            } else {
                add_value(result, &expanded, expanded_value, true);
            }
        }
        for (key, value) in nests {
            for nested in items(value) {
                let map = match nested {
                    Value::Object(m) if !self.names(context, m, &["@value"])? => m,
                    _ => {
                        return Err(error(
                            ErrorCode::InvalidNestValue,
                            format!("'{key}' nests a value that is not a map of properties"),
                        ));
                    }
                };
                let scoped = self.scoped(context, context.term(key), Scope::PROPERTY)?;
                self.nested(|| {
                    self.expand_entries(
                        Entries {
                            context: &scoped,
                            property: Some(key),
                            ..at
                        },
                        map,
                        env,
                        result,
                    )
                })?;
            }
        }
        Ok(())
    }

    /// Step 13.4: an entry whose key is a keyword or an alias of one.
    fn expand_keyword(
        &self,
        at: &Entries<'_>,
        keyword: &str,
        value: &Value,
        env: Env<'_>,
        result: &mut Map,
    ) -> Result<()> {
        let context = at.context;
        if at.property == Some("@reverse") {
            return Err(keyword_in_reverse(keyword));
        }
        if result.contains_key(keyword) && !matches!(keyword, "@included" | "@type") {
            return Err(error(
                ErrorCode::CollidingKeywords,
                format!("two entries expand to {keyword}"),
            ));
        }
        // these copy what the entry holds, and the others expand it value by value
        if !matches!(
            keyword,
            "@default" | "@graph" | "@included" | "@list" | "@reverse" | "@set"
        ) {
            self.charge_deep(value)?;
        }
        let expanded = match keyword {
            "@id" => self.expand_id(context, value, env.frame)?,
            "@type" => {
                let types = self.expand_types(at.type_scoped, value, env.frame)?;
                match result.remove("@type") {
                    Some(before) => {
                        let mut all = into_items(before);
                        all.extend(into_items(types));
                        Value::Array(all)
                    }
                    None => types,
                }
            }
            "@graph" => {
                let graph = self.expand(context, Some("@graph"), value, env)?;
                Value::Array(graph.map(into_items).unwrap_or_default())
            }
            "@included" => {
                // a value or list object expands to nothing here, which would hide it
                for node in items(value) {
                    match node {
                        Value::Object(m) if !self.names(context, m, &["@value", "@list"])? => {}
                        _ => {
                            return Err(error(
                                ErrorCode::InvalidIncludedValue,
                                "@included holds something other than node objects",
                            ));
                        }
                    }
                }
                let included = self.expand(context, None, value, env)?;
                let included = included.map(into_items).unwrap_or_default();
                add_value(result, "@included", Value::Array(included), true);
                return Ok(());
            }
            "@value" => {
                let pattern =
                    env.frame && (is_empty_map(value) || items(value).iter().all(is_scalar));
                if !at.json && !value.is_null() && !is_scalar(value) && !pattern {
                    return Err(error(
                        ErrorCode::InvalidValueObjectValue,
                        format!("@value is {value}, which is neither a scalar nor null"),
                    ));
                }
                match value {
                    v if env.frame && !at.json && !v.is_null() => Value::Array(items(v).to_vec()),
                    v => v.clone(),
                }
            }
            "@language" => string_entry(value, env.frame, |_| true).ok_or_else(|| {
                error(
                    ErrorCode::InvalidLanguageTaggedString,
                    format!("@language is {value}, not a string"),
                )
            })?,
            "@direction" => string_entry(value, env.frame, |d| Direction::parse(d).is_some())
                .ok_or_else(|| {
                    error(
                        ErrorCode::InvalidBaseDirection,
                        format!("@direction is {value}, which is not \"ltr\" or \"rtl\""),
                    )
                })?,
            "@index" => match value {
                Value::String(_) => value.clone(),
                _ => {
                    return Err(error(
                        ErrorCode::InvalidIndexValue,
                        format!("@index is {value}, not a string"),
                    ));
                }
            },
            "@list" => {
                if matches!(at.property, None | Some("@graph")) {
                    return Ok(());
                }
                let list = self.expand(context, at.property, value, env)?;
                Value::Array(list.map(into_items).unwrap_or_default())
            }
            "@set" => self
                .expand(context, at.property, value, env)?
                .unwrap_or_default(),
            "@reverse" => return self.expand_reverse(context, value, env, result),
            "@default" if env.frame => self.expand_default(at, value, env)?,
            "@embed" | "@explicit" | "@omitDefault" | "@requireAll" if env.frame => {
                // the flag itself, also when it is written as a value object
                let flags = items(value).iter().map(|v| match v.get("@value") {
                    Some(inner) => inner.clone(),
                    None => v.clone(),
                });
                Value::Array(flags.collect())
            }
            // the other keywords have no meaning here
            _ => return Ok(()),
        };
        result.insert(keyword.to_string(), expanded);
        Ok(())
    }

    fn expand_id(&self, context: &Context, value: &Value, frame: bool) -> Result<Value> {
        let expand = |s: &str| -> Result<Value> {
            let id = self.expand_iri(context, s, false, true)?;
            Ok(id.map_or(Value::Null, Value::String))
        };
        self.charge_array(items(value).len())?;
        match value {
            Value::String(s) if frame => Ok(Value::Array(vec![expand(s)?])),
            Value::String(s) => expand(s),
            Value::Object(m) if frame && m.is_empty() => Ok(Value::Array(vec![value.clone()])),
            Value::Array(a) if frame && a.iter().all(|v| v.is_string() || is_empty_map(v)) => {
                let ids = a.iter().map(|v| match v.as_str() {
                    Some(id) => expand(id),
                    None => Ok(v.clone()),
                });
                Ok(Value::Array(ids.collect::<Result<_>>()?))
            }
            _ => Err(error(
                ErrorCode::InvalidIdValue,
                format!("@id is {value}, not a string"),
            )),
        }
    }

    /// The values of `@type`, a string for a string and an array for an array.
    fn expand_types(&self, context: &Context, value: &Value, frame: bool) -> Result<Value> {
        let invalid = || {
            error(
                ErrorCode::InvalidTypeValue,
                format!("@type is {value}, which is not a string or an array of strings"),
            )
        };
        let expand = |v: &Value| match v {
            Value::String(s) => {
                let ty = self.expand_iri(context, s, true, true)?;
                Ok(ty.map_or(Value::Null, Value::String))
            }
            _ => Err(invalid()),
        };
        self.charge_array(items(value).len())?;
        match value {
            Value::String(_) => expand(value),
            Value::Array(a) if frame && a.len() == 1 && is_empty_map(&a[0]) => Ok(value.clone()),
            Value::Array(a) => Ok(Value::Array(a.iter().map(expand).collect::<Result<_>>()?)),
            Value::Object(m) if frame && m.is_empty() => Ok(value.clone()),
            Value::Object(m) if frame && m.len() == 1 && m.contains_key("@default") => {
                let types = entry_items(m, "@default");
                self.charge_map(1, "@default".len())?;
                self.charge_array(types.len())?;
                let types = types.iter().map(expand).collect::<Result<_>>()?;
                Ok(Value::Object(single("@default", Value::Array(types))))
            }
            _ => Err(invalid()),
        }
    }

    /// The values of a frame's `@default`, which expand as values of the property do.
    /// `@null` stands for itself.
    fn expand_default(&self, at: &Entries<'_>, value: &Value, env: Env<'_>) -> Result<Value> {
        self.charge_array(items(value).len())?;
        let mut defaults = Vec::with_capacity(items(value).len());
        for item in items(value) {
            if item == "@null" {
                self.charge(item)?;
                defaults.push(item.clone());
                continue;
            }
            let env = Env {
                frame: false,
                ..env
            };
            if let Some(v) = self.expand(at.context, at.property, item, env)? {
                defaults.extend(into_items(v));
            }
        }
        Ok(Value::Array(defaults))
    }

    /// Step 13.4.13: a map of reverse properties.
    fn expand_reverse(
        &self,
        context: &Rc<Context>,
        value: &Value,
        env: Env<'_>,
        result: &mut Map,
    ) -> Result<()> {
        if !value.is_object() {
            return Err(error(
                ErrorCode::InvalidReverseValue,
                format!("@reverse is {value}, not a map"),
            ));
        }
        let Some(Value::Object(expanded)) = self.expand(context, Some("@reverse"), value, env)?
        else {
            return Ok(());
        };
        for (property, values) in expanded {
            if property == "@reverse" {
                // reversed twice, so an ordinary property
                if let Value::Object(twice) = values {
                    for (property, values) in twice {
                        add_value(result, &property, values, true);
                    }
                }
            } else {
                add_reverse(self.reverse_entry(result)?, &property, into_items(values))?;
            }
        }
        Ok(())
    }

    /// Steps 13.5 to 13.12: the value of an entry whose key expands to an IRI.
    fn expand_property(
        &self,
        context: &Rc<Context>,
        key: &str,
        value: &Value,
        env: Env<'_>,
    ) -> Result<Option<Value>> {
        let container = context.container(Some(key));
        if context.type_mapping(Some(key)) == Some("@json") {
            self.charge_map(2, 0)?;
            self.charge_deep(value)?;
            let mut literal = single("@value", value.clone());
            literal.insert("@type".into(), "@json".into());
            return Ok(Some(Value::Object(literal)));
        }
        let expanded = match value {
            Value::Object(m) if container.any(Container::LANGUAGE) => {
                self.expand_language_map(context, key, m)?
            }
            Value::Object(m)
                if container.any(Container::INDEX.and(Container::TYPE).and(Container::ID)) =>
            {
                self.expand_index_map(context, key, m, env)?
            }
            _ => match self.expand(context, Some(key), value, env)? {
                Some(v) => v,
                None => return Ok(None),
            },
        };
        let expanded = if container.any(Container::LIST) && !has(&expanded, "@list") {
            self.charge_map(1, "@list".len())?;
            self.charge_array(1)?;
            Value::Object(single("@list", Value::Array(into_items(expanded))))
        } else {
            expanded
        };
        if container.any(Container::GRAPH) && !container.any(Container::ID.and(Container::INDEX)) {
            let items = into_items(expanded);
            self.charge_array(items.len())?;
            let graphs = items.into_iter().map(|item| self.graph_object(item));
            return Ok(Some(Value::Array(graphs.collect::<Result<_>>()?)));
        }
        Ok(Some(expanded))
    }

    /// Step 13.7: strings by their language.
    fn expand_language_map(&self, context: &Context, key: &str, map: &Map) -> Result<Value> {
        let (_, direction) = context.string_defaults(Some(key));
        let mut values = Vec::new();
        for (language, strings) in self.entries(map)? {
            let tagged = language != "@none"
                && self.expand_vocab(context, language)?.as_deref() != Some("@none");
            for item in items(strings) {
                if item.is_null() {
                    continue;
                }
                if !item.is_string() {
                    return Err(error(
                        ErrorCode::InvalidLanguageMapValue,
                        format!("the language map of '{key}' holds {item}, not a string"),
                    ));
                }
                self.charge_map(3, if tagged { language.len() } else { 0 })?;
                self.charge(item)?;
                let mut value = single("@value", item.clone());
                if tagged {
                    value.insert("@language".into(), language.as_str().into());
                }
                if let Some(d) = direction {
                    value.insert("@direction".into(), d.as_str().into());
                }
                values.push(Value::Object(value));
            }
        }
        Ok(Value::Array(values))
    }

    /// Step 13.8: values by an index, an `@id` or a type.
    fn expand_index_map(
        &self,
        context: &Rc<Context>,
        key: &str,
        map: &Map,
        env: Env<'_>,
    ) -> Result<Value> {
        let container = context.container(Some(key));
        let index_key = context
            .term(key)
            .and_then(|d| d.index.as_deref())
            .unwrap_or("@index");
        let mut values = Vec::new();
        for (index, index_value) in self.entries(map)? {
            let mut map_context = context.clone();
            if container.any(Container::ID.and(Container::TYPE)) {
                if let Some(previous) = &context.previous {
                    map_context = previous.clone();
                }
                if container.any(Container::TYPE) {
                    let def = map_context.clone();
                    map_context = self.scoped(&map_context, def.term(index), Scope::TYPE)?;
                }
            }
            let expanded_index = self.expand_vocab(context, index)?;
            let named = expanded_index.as_deref() != Some("@none");
            let env = Env {
                from_map: true,
                ..env
            };
            let expanded = self
                .expand(&map_context, Some(key), index_value, env)?
                .map(into_items)
                .unwrap_or_default();
            let named_size = index.len() + expanded_index.as_ref().map_or(0, String::len);
            for item in expanded {
                self.charge_bytes((MAP_ENTRY + named_size) as u64)?;
                let item = if container.any(Container::GRAPH) && !is_graph_object(&item) {
                    self.graph_object(item)?
                } else {
                    item
                };
                let Value::Object(mut item) = item else {
                    continue;
                };
                if !named {
                    // the entry says nothing about its values
                } else if container.any(Container::INDEX) && index_key != "@index" {
                    self.charge_array(1)?;
                    let mut own = vec![self.expand_value(
                        context,
                        Some(index_key),
                        &index.as_str().into(),
                    )?];
                    let property = self
                        .expand_vocab(context, index_key)?
                        .unwrap_or_else(|| index_key.to_string());
                    own.extend(item.remove(&property).map(into_items).unwrap_or_default());
                    if item.contains_key("@value") {
                        return Err(error(
                            ErrorCode::InvalidValueObject,
                            format!("'{key}' indexes a value by the property '{index_key}'"),
                        ));
                    }
                    item.insert(property, Value::Array(own));
                } else if container.any(Container::INDEX) {
                    if !item.contains_key("@index") {
                        item.insert("@index".into(), index.as_str().into());
                    }
                } else if container.any(Container::ID) {
                    if !item.contains_key("@id") {
                        let id = self.expand_iri(context, index, false, true)?;
                        item.insert("@id".into(), id.map_or(Value::Null, Value::String));
                    }
                } else if let Some(ty) = expanded_index.clone() {
                    self.charge_array(1)?;
                    let mut types = vec![Value::String(ty)];
                    types.extend(item.remove("@type").map(into_items).unwrap_or_default());
                    item.insert("@type".into(), Value::Array(types));
                }
                values.push(Value::Object(item));
            }
        }
        Ok(Value::Array(values))
    }

    /// The value expansion algorithm (§5.3), for a scalar.
    fn expand_value(
        &self,
        context: &Context,
        property: Option<&str>,
        value: &Value,
    ) -> Result<Value> {
        let mapping = context.type_mapping(property);
        self.charge_map(3, 0)?;
        let result = match (mapping, value) {
            (Some(ty @ ("@id" | "@vocab")), Value::String(s)) => {
                let id = self.expand_iri(context, s, ty == "@vocab", true)?;
                single("@id", id.map_or(Value::Null, Value::String))
            }
            _ => {
                self.charge(value)?;
                let mut result = single("@value", value.clone());
                match mapping {
                    Some(ty) if !matches!(ty, "@id" | "@vocab" | "@none") => {
                        self.charge_bytes(ty.len() as u64)?;
                        result.insert("@type".into(), ty.into());
                    }
                    _ if value.is_string() => {
                        let (language, direction) = context.string_defaults(property);
                        if let Some(l) = language {
                            self.charge_bytes(l.len() as u64)?;
                            result.insert("@language".into(), l.into());
                        }
                        if let Some(d) = direction {
                            result.insert("@direction".into(), d.as_str().into());
                        }
                    }
                    _ => {}
                }
                result
            }
        };
        Ok(Value::Object(result))
    }
}

fn keyword_in_reverse(keyword: &str) -> JsonLdError {
    error(
        ErrorCode::InvalidReversePropertyMap,
        format!("a map of reverse properties holds the keyword {keyword}"),
    )
}

fn add_reverse(reverse: &mut Map, property: &str, values: Vec<Value>) -> Result<()> {
    if values.iter().any(|v| has(v, "@value") || has(v, "@list")) {
        return Err(error(
            ErrorCode::InvalidReversePropertyValue,
            format!("the reverse property <{property}> has a value that is not a node"),
        ));
    }
    add_value(reverse, property, Value::Array(values), true);
    Ok(())
}

/// The value of `@language` or `@direction`: a string that `valid` accepts, or in a frame
/// also an empty map or an array of strings, always as an array.
fn string_entry(value: &Value, frame: bool, valid: fn(&str) -> bool) -> Option<Value> {
    let ok = |v: &Value| v.as_str().is_some_and(valid);
    if !frame {
        return ok(value).then(|| value.clone());
    }
    items(value)
        .iter()
        .all(|v| ok(v) || is_empty_map(v))
        .then(|| Value::Array(items(value).to_vec()))
}

/// Steps 15 to 18: check a value object, a set and a list, and unwrap what needs it.
fn finish_map(mut result: Map, frame: bool) -> Result<Option<Value>> {
    if let Some(value) = result.get("@value") {
        let allowed = result.keys().all(|k| {
            matches!(
                k.as_str(),
                "@direction" | "@index" | "@language" | "@type" | "@value"
            ) || (frame && is_keyword(k))
        });
        let tagged = result.contains_key("@language") || result.contains_key("@direction");
        if !allowed || (!frame && tagged && result.contains_key("@type")) {
            return Err(error(
                ErrorCode::InvalidValueObject,
                "a value object holds entries that do not go together",
            ));
        }
        let ty = result.get("@type");
        if ty.is_some_and(|t| t == "@json") {
            return Ok(Some(Value::Object(result)));
        }
        if value.is_null() || value.as_array().is_some_and(Vec::is_empty) {
            return Ok(None);
        }
        if frame {
            return Ok(Some(Value::Object(result)));
        }
        if result.contains_key("@language") && !value.is_string() {
            return Err(error(
                ErrorCode::InvalidLanguageTaggedValue,
                format!("{value} has a language, but is not a string"),
            ));
        }
        if let Some(ty) = ty
            && !ty.as_str().is_some_and(has_scheme)
        {
            return Err(error(
                ErrorCode::InvalidTypedValue,
                format!("{value} has the type {ty}, which is not an IRI"),
            ));
        }
        return Ok(Some(Value::Object(result)));
    }
    if let Some(ty) = result.get_mut("@type")
        && !ty.is_array()
    {
        *ty = Value::Array(vec![ty.take()]);
    }
    if result.contains_key("@set") || result.contains_key("@list") {
        if result.len() > 2 || (result.len() == 2 && !result.contains_key("@index")) {
            return Err(error(
                ErrorCode::InvalidSetOrListObject,
                "a set or list object holds entries besides @index",
            ));
        }
        if let Some(set) = result.remove("@set") {
            return Ok((!set.is_null()).then_some(set));
        }
    }
    if result.len() == 1 && result.contains_key("@language") {
        return Ok(None);
    }
    Ok(Some(Value::Object(result)))
}
