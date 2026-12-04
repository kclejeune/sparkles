//! Shared JSON Schema 2020-12 and OpenAPI 3.1 builders and declarative macros.
//!
//! Constructing `serde_json::Map` values through small functions and targeted
//! `macro_rules!` builders avoids deeply nested `serde_json::json!()` macro
//! expansions, eliminates duplicate `required` lists, and keeps route and schema
//! definitions concise without changing a single byte of the emitted OpenAPI JSON.

use crate::{api_doc, sref};
pub(crate) use serde_json::{Map, Value as J};

// ------------------------------------------------------------------ scalar schemas --

pub(crate) fn string() -> J {
    type_schema("string")
}

pub(crate) fn int() -> J {
    type_schema("integer")
}

pub(crate) fn num() -> J {
    type_schema("number")
}

pub(crate) fn boolean() -> J {
    type_schema("boolean")
}

pub(crate) fn null() -> J {
    type_schema("null")
}

pub(crate) fn any() -> J {
    J::Object(Map::new())
}

pub(crate) fn any_obj() -> J {
    type_schema("object")
}

pub(crate) fn type_schema(ty: &str) -> J {
    let mut m = Map::new();
    m.insert("type".into(), J::String(ty.into()));
    J::Object(m)
}

pub(crate) fn nullable(ty: &str) -> J {
    let mut m = Map::new();
    m.insert(
        "type".into(),
        J::Array(vec![J::String(ty.into()), J::String("null".into())]),
    );
    J::Object(m)
}

pub(crate) fn types_of(types: &[&str]) -> J {
    let mut m = Map::new();
    m.insert(
        "type".into(),
        J::Array(types.iter().map(|t| J::String((*t).into())).collect()),
    );
    J::Object(m)
}

pub(crate) fn string_enum(values: &[&str]) -> J {
    let mut m = Map::new();
    m.insert("type".into(), J::String("string".into()));
    m.insert(
        "enum".into(),
        J::Array(values.iter().map(|v| J::String((*v).into())).collect()),
    );
    J::Object(m)
}

pub(crate) fn const_val(v: impl Into<J>) -> J {
    let mut m = Map::new();
    m.insert("const".into(), v.into());
    J::Object(m)
}

pub(crate) fn str_const(v: &str) -> J {
    string().extra("const", v)
}

pub(crate) fn uuid() -> J {
    string().format("uuid")
}

pub(crate) fn date_time() -> J {
    string().format("date-time")
}

pub(crate) fn uri() -> J {
    string().format("uri")
}

pub(crate) fn int0() -> J {
    int().min(0)
}

pub(crate) fn int1() -> J {
    int().min(1)
}

pub(crate) fn int_range(min: i64, max: i64) -> J {
    int().min(min).max(max)
}

pub(crate) fn str_len(min: usize, max: usize) -> J {
    string().min_len(min).max_len(max)
}

pub(crate) fn array(items: J) -> J {
    let mut m = Map::new();
    m.insert("type".into(), J::String("array".into()));
    m.insert("items".into(), items);
    J::Object(m)
}

pub(crate) fn strings() -> J {
    array(string())
}

pub(crate) fn sref_array(name: &str) -> J {
    array(sref(name))
}

pub(crate) fn one_of(items: impl IntoIterator<Item = J>) -> J {
    let mut m = Map::new();
    m.insert("oneOf".into(), J::Array(items.into_iter().collect()));
    J::Object(m)
}

pub(crate) fn any_of(items: impl IntoIterator<Item = J>) -> J {
    let mut m = Map::new();
    m.insert("anyOf".into(), J::Array(items.into_iter().collect()));
    J::Object(m)
}

pub(crate) fn all_of(items: impl IntoIterator<Item = J>) -> J {
    let mut m = Map::new();
    m.insert("allOf".into(), J::Array(items.into_iter().collect()));
    J::Object(m)
}

/// A schema or `null` (`oneOf: [v, null]`).
pub(crate) fn or_null(v: J) -> J {
    one_of([v, null()])
}

/// `null` or a schema (`oneOf: [null, v]`).
pub(crate) fn null_or(v: J) -> J {
    one_of([null(), v])
}

/// A schema or `null` (`anyOf: [v, null]`).
pub(crate) fn any_or_null(v: J) -> J {
    any_of([v, null()])
}

/// `null` or a schema (`anyOf: [null, v]`).
pub(crate) fn null_or_any(v: J) -> J {
    any_of([null(), v])
}

/// An object whose values match `additional`.
pub(crate) fn map_of(additional: J) -> J {
    let mut m = Map::new();
    m.insert("type".into(), J::String("object".into()));
    m.insert("additionalProperties".into(), additional);
    J::Object(m)
}

/// A free-form object, with a description.
pub(crate) fn any_object(description: &str) -> J {
    map_of(J::Bool(true)).desc(description)
}

/// An object with these members, of which `required` must be present.
pub(crate) fn obj(required: &[&str], props: J) -> J {
    let mut m = Map::new();
    m.insert("type".into(), J::String("object".into()));
    m.insert("properties".into(), props);
    if !required.is_empty() {
        m.insert(
            "required".into(),
            J::Array(required.iter().map(|r| J::String((*r).into())).collect()),
        );
    }
    J::Object(m)
}

/// An object with exactly these members, of which `required` must be present.
pub(crate) fn closed(required: &[&str], props: J) -> J {
    obj(required, props).closed_obj()
}

/// Internal helper called by object schema macros.
pub(crate) fn build_obj(required: Vec<J>, props: Map<String, J>, additional: Option<bool>) -> J {
    let mut m = Map::new();
    m.insert("type".into(), J::String("object".into()));
    m.insert("properties".into(), J::Object(props));
    if !required.is_empty() {
        m.insert("required".into(), J::Array(required));
    }
    if let Some(ap) = additional {
        m.insert("additionalProperties".into(), J::Bool(ap));
    }
    J::Object(m)
}

// ------------------------------------------------------------------ HTTP helpers --

/// A single media-type map entry `{ "application/json": { "schema": schema } }`.
pub(crate) fn json_media(schema: J) -> J {
    media_content([("application/json", schema)])
}

/// A media-type content map `{ media_type: { "schema": schema }, ... }`.
pub(crate) fn media_content<'a>(entries: impl IntoIterator<Item = (&'a str, J)>) -> J {
    let mut m = Map::new();
    for (ct, schema) in entries {
        let mut inner = Map::new();
        inner.insert("schema".into(), schema);
        m.insert(ct.into(), J::Object(inner));
    }
    J::Object(m)
}

/// A response header entry `{ "description": desc, "schema": schema }`.
pub(crate) fn hdr(description: &str, schema: J) -> J {
    let mut m = Map::new();
    m.insert("description".into(), J::String(description.into()));
    m.insert("schema".into(), schema);
    J::Object(m)
}

/// A string-typed response header entry.
pub(crate) fn hdr_str(description: &str) -> J {
    hdr(description, string())
}

// --------------------------------------------------------------- fluent SchemaExt --

/// Fluent schema modifiers on `serde_json::Value`.
pub(crate) trait SchemaExt: Sized {
    fn desc(self, description: &str) -> Self;
    fn title(self, title: &str) -> Self;
    fn doc(self, description: &str, anchor: &str) -> Self;
    fn ext_docs(self, anchor: &str) -> Self;
    fn default_val(self, v: impl Into<J>) -> Self;
    fn min(self, v: impl Into<J>) -> Self;
    fn max(self, v: impl Into<J>) -> Self;
    fn excl_min(self, v: impl Into<J>) -> Self;
    fn min_len(self, n: usize) -> Self;
    fn max_len(self, n: usize) -> Self;
    fn min_items(self, n: usize) -> Self;
    fn max_items(self, n: usize) -> Self;
    fn max_props(self, n: usize) -> Self;
    fn pattern(self, p: &str) -> Self;
    fn format(self, f: &str) -> Self;
    fn examples(self, v: J) -> Self;
    fn open_obj(self) -> Self;
    fn closed_obj(self) -> Self;
    fn extra(self, key: &str, v: impl Into<J>) -> Self;
}

impl SchemaExt for J {
    fn desc(self, description: &str) -> Self {
        self.extra("description", description)
    }
    fn title(self, title: &str) -> Self {
        self.extra("title", title)
    }
    fn doc(self, description: &str, anchor: &str) -> Self {
        self.desc(description).ext_docs(anchor)
    }
    fn ext_docs(self, anchor: &str) -> Self {
        let mut ext = Map::new();
        ext.insert("url".into(), J::String(api_doc(anchor)));
        self.extra("externalDocs", J::Object(ext))
    }
    fn default_val(self, v: impl Into<J>) -> Self {
        self.extra("default", v)
    }
    fn min(self, v: impl Into<J>) -> Self {
        self.extra("minimum", v)
    }
    fn max(self, v: impl Into<J>) -> Self {
        self.extra("maximum", v)
    }
    fn excl_min(self, v: impl Into<J>) -> Self {
        self.extra("exclusiveMinimum", v)
    }
    fn min_len(self, n: usize) -> Self {
        self.extra("minLength", n)
    }
    fn max_len(self, n: usize) -> Self {
        self.extra("maxLength", n)
    }
    fn min_items(self, n: usize) -> Self {
        self.extra("minItems", n)
    }
    fn max_items(self, n: usize) -> Self {
        self.extra("maxItems", n)
    }
    fn max_props(self, n: usize) -> Self {
        self.extra("maxProperties", n)
    }
    fn pattern(self, p: &str) -> Self {
        self.extra("pattern", p)
    }
    fn format(self, f: &str) -> Self {
        self.extra("format", f)
    }
    fn examples(self, v: J) -> Self {
        self.extra("examples", v)
    }
    fn open_obj(self) -> Self {
        self.extra("additionalProperties", true)
    }
    fn closed_obj(self) -> Self {
        self.extra("additionalProperties", false)
    }
    fn extra(mut self, key: &str, v: impl Into<J>) -> Self {
        if let J::Object(ref mut m) = self {
            m.insert(key.into(), v.into());
        }
        self
    }
}

// ------------------------------------------------------------------ schema macros --

/// Internal recursive field filler for object schema macros.
macro_rules! __fill_props {
    ($req:ident, $props:ident $(,)?) => {};
    ($req:ident, $props:ident, .. $base:expr $(, $($rest:tt)*)?) => {
        if let $crate::builders::J::Object(__m) = $base {
            $props.extend(__m);
        }
        $( $crate::builders::__fill_props!($req, $props, $($rest)*); )?
    };
    ($req:ident, $props:ident, * $k:tt : $v:expr => $d:expr $(, $($rest:tt)*)?) => {
        {
            let __k: String = ($k).into();
            $req.push($crate::builders::J::String(__k.clone()));
            $props.insert(__k, $crate::builders::SchemaExt::desc($v, $d));
        }
        $( $crate::builders::__fill_props!($req, $props, $($rest)*); )?
    };
    ($req:ident, $props:ident, * $k:tt : $v:expr $(, $($rest:tt)*)?) => {
        {
            let __k: String = ($k).into();
            $req.push($crate::builders::J::String(__k.clone()));
            $props.insert(__k, $v);
        }
        $( $crate::builders::__fill_props!($req, $props, $($rest)*); )?
    };
    ($req:ident, $props:ident, $k:tt : $v:expr => $d:expr $(, $($rest:tt)*)?) => {
        $props.insert(($k).into(), $crate::builders::SchemaExt::desc($v, $d));
        $( $crate::builders::__fill_props!($req, $props, $($rest)*); )?
    };
    ($req:ident, $props:ident, $k:tt : $v:expr $(, $($rest:tt)*)?) => {
        $props.insert(($k).into(), $v);
        $( $crate::builders::__fill_props!($req, $props, $($rest)*); )?
    };
}

/// Build a JSON property map `{ "k": v, ... }` with optional `=> "description"` and `..base`.
macro_rules! props {
    ($($body:tt)*) => {{
        let mut __req: Vec<$crate::builders::J> = Vec::new();
        let mut __props = $crate::builders::Map::new();
        $crate::builders::__fill_props!(__req, __props, $($body)*);
        let _ = __req;
        $crate::builders::J::Object(__props)
    }};
}

/// Build an object schema (`{ "type": "object", "properties": ..., "required"?: ... }`).
///
/// Prefix required fields with `*`. An optional leading `req: [...],` seeds the `required`
/// list (useful when spreading shared properties with `..base`).
macro_rules! obj_schema {
    (req: [$($r:expr),* $(,)?], $($body:tt)*) => {{
        let mut __req: Vec<$crate::builders::J> = vec![$($crate::builders::J::String(($r).into())),*];
        let mut __props = $crate::builders::Map::new();
        $crate::builders::__fill_props!(__req, __props, $($body)*);
        $crate::builders::build_obj(__req, __props, None)
    }};
    ($($body:tt)*) => {{
        let mut __req: Vec<$crate::builders::J> = Vec::new();
        let mut __props = $crate::builders::Map::new();
        $crate::builders::__fill_props!(__req, __props, $($body)*);
        $crate::builders::build_obj(__req, __props, None)
    }};
}

/// Build a closed object schema (`additionalProperties: false`).
macro_rules! closed_schema {
    (req: [$($r:expr),* $(,)?], $($body:tt)*) => {{
        let mut __req: Vec<$crate::builders::J> = vec![$($crate::builders::J::String(($r).into())),*];
        let mut __props = $crate::builders::Map::new();
        $crate::builders::__fill_props!(__req, __props, $($body)*);
        $crate::builders::build_obj(__req, __props, Some(false))
    }};
    ($($body:tt)*) => {{
        let mut __req: Vec<$crate::builders::J> = Vec::new();
        let mut __props = $crate::builders::Map::new();
        $crate::builders::__fill_props!(__req, __props, $($body)*);
        $crate::builders::build_obj(__req, __props, Some(false))
    }};
}

/// Build an open object schema (`additionalProperties: true`).
macro_rules! open_schema {
    (req: [$($r:expr),* $(,)?], $($body:tt)*) => {{
        let mut __req: Vec<$crate::builders::J> = vec![$($crate::builders::J::String(($r).into())),*];
        let mut __props = $crate::builders::Map::new();
        $crate::builders::__fill_props!(__req, __props, $($body)*);
        $crate::builders::build_obj(__req, __props, Some(true))
    }};
    ($($body:tt)*) => {{
        let mut __req: Vec<$crate::builders::J> = Vec::new();
        let mut __props = $crate::builders::Map::new();
        $crate::builders::__fill_props!(__req, __props, $($body)*);
        $crate::builders::build_obj(__req, __props, Some(true))
    }};
}

/// Register an object schema with `put`, with optional description and `docs/API.md` anchor.
macro_rules! put_obj {
    ($put:expr, $name:expr => { $($body:tt)* }) => {
        $put($name, $crate::builders::obj_schema! { $($body)* });
    };
    ($put:expr, $name:expr, $desc:expr => { $($body:tt)* }) => {
        $put($name, $crate::builders::SchemaExt::desc(
            $crate::builders::obj_schema! { $($body)* },
            $desc,
        ));
    };
    ($put:expr, $name:expr, $desc:expr, $anchor:expr => { $($body:tt)* }) => {
        $put($name, $crate::builders::SchemaExt::doc(
            $crate::builders::obj_schema! { $($body)* },
            $desc,
            $anchor,
        ));
    };
}

/// Register a closed object schema (`additionalProperties: false`) with `put`.
macro_rules! put_closed {
    ($put:expr, $name:expr => { $($body:tt)* }) => {
        $put($name, $crate::builders::closed_schema! { $($body)* });
    };
    ($put:expr, $name:expr, $desc:expr => { $($body:tt)* }) => {
        $put($name, $crate::builders::SchemaExt::desc(
            $crate::builders::closed_schema! { $($body)* },
            $desc,
        ));
    };
    ($put:expr, $name:expr, $desc:expr, $anchor:expr => { $($body:tt)* }) => {
        $put($name, $crate::builders::SchemaExt::doc(
            $crate::builders::closed_schema! { $($body)* },
            $desc,
            $anchor,
        ));
    };
}

/// Register an open object schema (`additionalProperties: true`) with `put`.
macro_rules! put_open {
    ($put:expr, $name:expr => { $($body:tt)* }) => {
        $put($name, $crate::builders::open_schema! { $($body)* });
    };
    ($put:expr, $name:expr, $desc:expr => { $($body:tt)* }) => {
        $put($name, $crate::builders::SchemaExt::desc(
            $crate::builders::open_schema! { $($body)* },
            $desc,
        ));
    };
    ($put:expr, $name:expr, $desc:expr, $anchor:expr => { $($body:tt)* }) => {
        $put($name, $crate::builders::SchemaExt::doc(
            $crate::builders::open_schema! { $($body)* },
            $desc,
            $anchor,
        ));
    };
}

// ------------------------------------------------------------------ route macros --

/// Build a response headers map `{ "Header": { "description": ..., "schema": ... }, ... }`.
macro_rules! __fill_headers {
    ($map:ident $(,)?) => {};
    ($map:ident, $name:tt => $desc:expr $(, $($rest:tt)*)?) => {
        $map.insert(($name).into(), $crate::builders::hdr_str($desc));
        $( $crate::builders::__fill_headers!($map, $($rest)*); )?
    };
    ($map:ident, $name:tt : $val:expr $(, $($rest:tt)*)?) => {
        $map.insert(($name).into(), $val);
        $( $crate::builders::__fill_headers!($map, $($rest)*); )?
    };
}

macro_rules! headers {
    ($($body:tt)*) => {{
        let mut __map = $crate::builders::Map::new();
        $crate::builders::__fill_headers!(__map, $($body)*);
        $crate::builders::J::Object(__map)
    }};
}

/// Declare a group of OpenAPI operations sharing a tag (and optional default `see` anchor
/// and/or `wrap` transform applied before per-operation modifiers).
macro_rules! routes {
    ($p:expr, tag = $tag:expr $(, see = $see:expr)? $(, wrap = $wrap:expr)? => {
        $(
            $method:tt $route:expr => $id:expr, $summary:tt
            $( . $fn:ident ( $($arg:expr),* $(,)? ) )* ;
        )*
    }) => {
        {
            let __p: &mut $crate::Paths = $p;
            let __tag: &str = $tag;
            let __init = |__op: $crate::Op| -> $crate::Op {
                #[allow(unused_mut)]
                let mut __op = __op;
                $( __op = __op.see($see); )?
                $( __op = ($wrap)(__op); )?
                __op
            };
            $(
                {
                    #[allow(unused_mut)]
                    let mut __op = __init($crate::op($method, $route, $id, __tag, $summary));
                    $( __op = __op.$fn($($arg),*); )*
                    __p.add(__op);
                }
            )*
        }
    };
}

pub(crate) use {
    __fill_headers, __fill_props, closed_schema, headers, obj_schema, open_schema, props,
    put_closed, put_obj, put_open, routes,
};
