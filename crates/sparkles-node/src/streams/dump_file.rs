//! A path dump publishes one complete file. A stream dump has no such boundary.

use serde_json::Value;
use sparkles::{Dataset, Error, Result, codec::Codec, io::RdfSyntax};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// The serializers write each quad in several short pieces. This many bytes of them are
/// joined before the encoder, which polls the dump's controls at every write, sees them.
const JOINED: usize = 32 << 10;

/// Whether a dump may go on, which its encoder asks between writes.
pub(super) fn check(flag: &AtomicBool, deadline: Option<Instant>) -> Result<()> {
    if flag.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    if deadline.is_some_and(|d| d <= Instant::now()) {
        return Err(Error::Timeout);
    }
    Ok(())
}

pub(super) fn serialize(
    ds: &Dataset,
    graph: Option<&oxrdf::GraphName>,
    format: RdfSyntax,
    writer: &mut dyn Write,
) -> Result<u64> {
    let mut out = BufWriter::with_capacity(JOINED, writer);
    let count = match graph {
        Some(graph) => ds.dump_graph(graph.as_ref(), &mut out, format)?,
        None => ds.dump(&mut out, format)?,
    };
    // Not `flush`, which would also end a block of the codec.
    out.into_inner().map_err(|e| e.into_error())?;
    Ok(count)
}

pub(super) fn run(
    ds: &Dataset,
    path: &Path,
    options: &Value,
    flag: &AtomicBool,
    deadline: Option<Instant>,
) -> Result<u64> {
    let check = || check(flag, deadline);
    check()?;
    let format = match &options["format"] {
        Value::Null => {
            RdfSyntax::from_path(path).ok_or_else(|| Error::invalid("cannot infer dump format"))?
        }
        Value::String(_) => super::syntax(options)?,
        _ => return Err(Error::invalid("unsupported RDF format")),
    };
    if format == RdfSyntax::OwlFunctional {
        return Err(Error::Unsupported(
            "the OWL functional-style syntax is read, not written: the ontology handle writes axioms".into(),
        ));
    }
    let codec = match &options["compression"] {
        Value::Null => Codec::from_extension(path).unwrap_or_default(),
        Value::String(_) => super::codec(options)?,
        _ => return Err(Error::invalid("compression must be a string")),
    };
    if !codec.supported() {
        return Err(Error::Unsupported(format!(
            "built without {}",
            codec.name()
        )));
    }
    let graph = super::dump_graph(options, format)?;
    let limit = match options.get("maxBytes") {
        None => None,
        Some(n) => Some(
            n.as_u64()
                .ok_or_else(|| Error::invalid("maxBytes must be a non-negative integer"))?,
        ),
    };
    sparkles_binding_support::export::publish_within(path, codec, limit, &check, |writer| {
        serialize(ds, graph.as_ref(), format, writer)
    })
}
