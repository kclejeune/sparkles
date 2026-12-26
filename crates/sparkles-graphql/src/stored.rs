//! Stored GraphQL queries (§11): the definitions of the stored-query catalog whose
//! `language` is `graphql`. A definition's parameters are the variables of its operation.
//! This module validates a definition against the installed schema, converts the textual
//! values of a query string or a form to the variables' types, and describes the variables
//! as JSON Schema for MCP tools.

use crate::error::{Code, GqlError};
use crate::{Compiled, Request};
use apollo_compiler::Node;
use apollo_compiler::ast::{Type, Value};
use apollo_compiler::executable::Operation;
use apollo_compiler::schema::ExtendedType;
use serde_json::{Map, Value as J, json};
use sparkles_core::error::{Error, Result};
use sparkles_core::stored::{Definition, RESERVED, RESERVED_GRAPHQL, Stored};
use std::collections::BTreeMap;

/// Why the current version of a stored query does not fit a schema.
#[derive(Clone, Debug)]
pub struct Broken {
    /// the query's name, with its owner when it is private
    pub name: String,
    pub reason: String,
}

/// The stored GraphQL queries of `queries` that `before` runs and `after` does not
/// (`None`: no schema). A query that already fails under `before` is not broken by the
/// change.
pub fn broken_by(
    before: Option<&Compiled>,
    after: Option<&Compiled>,
    queries: &[(String, Stored)],
) -> Vec<Broken> {
    let Some(before) = before else {
        return Vec::new();
    };
    queries
        .iter()
        .filter(|(_, s)| s.definition.is_graphql() && before.operation_of(&s.definition).is_ok())
        .filter_map(|(name, s)| {
            let reason = match after {
                None => "no GraphQL schema would be installed".to_string(),
                Some(after) => after.operation_of(&s.definition).err()?.message,
            };
            Some(Broken {
                name: match &s.definition.owner {
                    Some(owner) => format!("{name} (private to {owner})"),
                    None => name.clone(),
                },
                reason,
            })
        })
        .collect()
}

/// [`broken_by`] as a refusal that names the queries.
pub fn refuse_broken(
    before: Option<&Compiled>,
    after: Option<&Compiled>,
    queries: &[(String, Stored)],
) -> Result<()> {
    let broken = broken_by(before, after, queries);
    if broken.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = broken
        .iter()
        .map(|b| format!("{}: {}", b.name, b.reason))
        .collect();
    Err(Error::Conflict(format!(
        "the change breaks stored GraphQL queries ({}); change them first, or force the change",
        list.join("; ")
    )))
}

impl Compiled {
    /// The operation a stored definition runs, validated against this schema.
    fn operation_of(&self, def: &Definition) -> std::result::Result<Node<Operation>, GqlError> {
        let name = def.operation_name.as_deref();
        let doc = self.parse_document(&def.query, name, true)?;
        // no operation of the document, whichever one runs
        if doc.operations.iter().any(|op| !op.is_query()) {
            return Err(GqlError::new(
                Code::MethodNotAllowed,
                "a stored query holds query operations only, not a mutation",
            ));
        }
        doc.operations
            .get(name)
            .cloned()
            .map_err(|e| GqlError::new(Code::ValidationFailed, e.message().to_string()))
    }

    /// Check a GraphQL definition that a client stores: its document validates, it names
    /// one query operation, and no variable has the name of a request parameter.
    pub fn check_stored(&self, def: &Definition) -> Result<()> {
        let op = self.operation_of(def).map_err(|e| {
            let place = e
                .locations
                .first()
                .map_or(String::new(), |(l, c)| format!(" (line {l}, column {c})"));
            if e.code == Code::MethodNotAllowed {
                return Error::Invalid(
                    "the GraphQL document: a stored query holds query operations only, not a mutation"
                        .into(),
                );
            }
            // an unknown field also leaves its parent without a selection, so the first
            // error alone may not name the cause
            let more = e.extensions.get("more").and_then(J::as_array);
            let messages: Vec<&str> = std::iter::once(e.message.as_str())
                .chain(
                    more.into_iter()
                        .flatten()
                        .filter_map(|m| m["message"].as_str()),
                )
                .collect();
            Error::Invalid(format!(
                "the GraphQL document{place}: {}",
                messages.join("; ")
            ))
        })?;
        for v in &op.variables {
            let name = v.name.as_str();
            if RESERVED.contains(&name) || RESERVED_GRAPHQL.contains(&name) {
                return Err(Error::Invalid(format!(
                    "variable '${name}': the name is reserved for a request parameter"
                )));
            }
        }
        Ok(())
    }

    /// The request that runs a stored definition with `variables`. A definition that the
    /// schema no longer admits is [`Code::StoredQueryInvalid`].
    pub fn stored_request(
        &self,
        name: &str,
        def: &Definition,
        variables: Map<String, J>,
    ) -> std::result::Result<Request, GqlError> {
        let op = self.stored_operation(name, def)?;
        if let Some(k) = variables
            .keys()
            .find(|k| !op.variables.iter().any(|v| v.name == k.as_str()))
        {
            let known: Vec<&str> = op.variables.iter().map(|v| v.name.as_str()).collect();
            return Err(GqlError::new(
                Code::BadUserInput,
                if known.is_empty() {
                    format!("unknown variable '{k}': the stored query '{name}' has no variables")
                } else {
                    format!(
                        "unknown variable '{k}': the variables are {}",
                        known.join(", ")
                    )
                },
            ));
        }
        Ok(Request {
            query: def.query.clone(),
            operation_name: def.operation_name.clone(),
            variables,
        })
    }

    fn stored_operation(
        &self,
        name: &str,
        def: &Definition,
    ) -> std::result::Result<Node<Operation>, GqlError> {
        self.operation_of(def).map_err(|e| {
            GqlError::new(
                Code::StoredQueryInvalid,
                format!(
                    "the stored query '{name}' does not fit the installed schema: {}",
                    e.message
                ),
            )
            .with("storedQuery", name)
        })
    }

    /// The variables of a stored definition from the textual values of a query string or a
    /// form, where a repeated name is an array. `Int`, `Float` and `Boolean` values and
    /// input objects are read as JSON, and a variable of a list type takes one value or
    /// several. Text that does not fit stays text, and the coercion of the run refuses it.
    pub fn stored_variables(
        &self,
        name: &str,
        def: &Definition,
        text: BTreeMap<String, J>,
    ) -> std::result::Result<Map<String, J>, GqlError> {
        let op = self.stored_operation(name, def)?;
        Ok(text
            .into_iter()
            .map(|(k, v)| {
                let v = match op.variables.iter().find(|d| d.name == k.as_str()) {
                    Some(d) => self.read_text(&d.ty, v),
                    None => v,
                };
                (k, v)
            })
            .collect())
    }

    fn read_text(&self, ty: &Type, v: J) -> J {
        match ty {
            Type::List(item) | Type::NonNullList(item) => match v {
                J::Array(vs) => vs.into_iter().map(|v| self.read_text(item, v)).collect(),
                v => J::Array(vec![self.read_text(item, v)]),
            },
            Type::Named(n) | Type::NonNullNamed(n) => {
                let json = matches!(n.as_str(), "Int" | "Float" | "Boolean")
                    || matches!(self.api.types.get(n), Some(ExtendedType::InputObject(_)));
                match v {
                    J::String(s) if json => serde_json::from_str(s.trim()).unwrap_or(J::String(s)),
                    v => v,
                }
            }
        }
    }

    /// The variables of a stored definition as a JSON Schema object. Input object types
    /// are definitions under `$defs`, since a filter type refers to itself.
    pub fn stored_input_schema(&self, def: &Definition) -> std::result::Result<J, GqlError> {
        let op = self.operation_of(def)?;
        let mut defs = Map::new();
        let mut props = Map::new();
        let mut required: Vec<J> = Vec::new();
        for v in &op.variables {
            let mut s = self.type_schema(&v.ty, &mut defs);
            annotate(
                &mut s,
                Some(format!("GraphQL variable of type {}", v.ty)),
                v.default_value.as_deref(),
            );
            if v.ty.is_non_null() && v.default_value.is_none() {
                required.push(v.name.as_str().into());
            }
            props.insert(v.name.to_string(), s);
        }
        let mut out = json!({
            "type": "object",
            "additionalProperties": false,
            "properties": props,
        });
        if !required.is_empty() {
            out["required"] = J::Array(required);
        }
        if !defs.is_empty() {
            out["$defs"] = J::Object(defs);
        }
        Ok(out)
    }

    fn type_schema(&self, ty: &Type, defs: &mut Map<String, J>) -> J {
        let name = match ty {
            Type::List(item) | Type::NonNullList(item) => {
                return json!({ "type": "array", "items": self.type_schema(item, defs) });
            }
            Type::Named(n) | Type::NonNullNamed(n) => n,
        };
        match (name.as_str(), self.api.types.get(name)) {
            ("Int", _) => json!({ "type": "integer" }),
            ("Float", _) => json!({ "type": "number" }),
            ("Boolean", _) => json!({ "type": "boolean" }),
            (_, Some(ExtendedType::Enum(e))) => {
                json!({ "enum": e.values.keys().map(|k| k.as_str()).collect::<Vec<_>>() })
            }
            (n, Some(ExtendedType::InputObject(o))) => {
                if !defs.contains_key(n) {
                    // the entry stands before its fields are read, so recursion ends
                    defs.insert(n.to_string(), J::Null);
                    let mut props = Map::new();
                    let mut required: Vec<J> = Vec::new();
                    for (field, f) in &o.fields {
                        let mut s = self.type_schema(&f.ty, defs);
                        annotate(
                            &mut s,
                            f.description.as_ref().map(|d| d.to_string()),
                            f.default_value.as_deref(),
                        );
                        if f.ty.is_non_null() && f.default_value.is_none() {
                            required.push(field.as_str().into());
                        }
                        props.insert(field.to_string(), s);
                    }
                    let mut s = json!({
                        "type": "object",
                        "additionalProperties": false,
                        "properties": props,
                    });
                    if !required.is_empty() {
                        s["required"] = J::Array(required);
                    }
                    defs.insert(n.to_string(), s);
                }
                json!({ "$ref": format!("#/$defs/{n}") })
            }
            _ => json!({ "type": "string" }),
        }
    }
}

fn annotate(schema: &mut J, description: Option<String>, default: Option<&Value>) {
    if let Some(d) = description {
        schema["description"] = d.into();
    }
    if let Some(v) = default {
        schema["default"] = constant(v);
    }
}

/// A constant GraphQL value as JSON.
fn constant(v: &Value) -> J {
    match v {
        Value::Null | Value::Variable(_) => J::Null,
        Value::Enum(n) => n.as_str().into(),
        Value::String(s) => s.as_str().into(),
        Value::Float(f) => serde_json::from_str(f.as_str()).unwrap_or(J::Null),
        Value::Int(i) => serde_json::from_str(i.as_str()).unwrap_or(J::Null),
        Value::Boolean(b) => (*b).into(),
        Value::List(vs) => vs.iter().map(|v| constant(v)).collect(),
        Value::Object(fs) => J::Object(
            fs.iter()
                .map(|(k, v)| (k.to_string(), constant(v)))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests;
