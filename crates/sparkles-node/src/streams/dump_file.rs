//! A path dump publishes one complete file. A stream dump has no such boundary.

use serde_json::Value;
use sparkles::{Dataset, Error, Result, codec::Codec, io::RdfSyntax};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn run(ds: &Dataset, path: &Path, options: &Value, flag: &AtomicBool) -> Result<u64> {
    let check = || -> Result<()> {
        if flag.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        Ok(())
    };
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
    sparkles_binding_support::export::publish(path, codec, &check, |writer| match graph {
        Some(graph) => ds.dump_graph(graph.as_ref(), writer, format),
        None => ds.dump(writer, format),
    })
}
