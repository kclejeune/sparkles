//! The result formats (spec F01 §7.2): Cypher JSON, and the SPARQL formats with exact
//! terms. A writer takes the typed rows of a cursor batch by batch, so that an answer is
//! written while the query still runs.

use crate::error::{CypherError, Notification, Result};
use crate::meter::Meter;
use crate::row::{Batch, Cell, Value, bytes, cell};
use crate::run::{Answer, Cursor, Explained, PAGE, Prepared};
use oxrdf::Variable;
use serde::Serialize;
use serde_json::Value as J;
use sparesults::{QueryResultsFormat, QueryResultsSerializer, WriterSolutionsSerializer};
use sparkles_core::sparql::{PlanInfo, depth, results::term_json};
use std::io::Write;

/// How an answer is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// the plain JSON of nodes, relationships, paths and values
    Json,
    /// SPARQL JSON results with the plan, the generated query and the notifications
    Sparkles,
    /// a SPARQL result format, whose cells are RDF terms
    Sparql(QueryResultsFormat),
}

impl Format {
    /// The formats of an `Accept` header, in order of preference. The first is the
    /// default.
    pub const OFFERS: [(&'static str, Format); 7] = [
        ("application/json", Format::Json),
        (
            "application/sparql-results+json",
            Format::Sparql(QueryResultsFormat::Json),
        ),
        ("application/x-sparkles+json", Format::Sparkles),
        (
            "application/sparql-results+xml",
            Format::Sparql(QueryResultsFormat::Xml),
        ),
        ("text/csv", Format::Sparql(QueryResultsFormat::Csv)),
        (
            "text/tab-separated-values",
            Format::Sparql(QueryResultsFormat::Tsv),
        ),
        ("application/xml", Format::Sparql(QueryResultsFormat::Xml)),
    ];

    /// The format of a media type or a short name: `json`, `srj`, `xml`, `csv`, `tsv` or
    /// `sparkles`.
    pub fn from_name(name: &str) -> Option<Format> {
        let base = name.split(';').next()?.trim().to_ascii_lowercase();
        if let Some((_, f)) = Format::OFFERS.iter().find(|(m, _)| *m == base) {
            return Some(*f);
        }
        Some(match base.as_str() {
            "json" => Format::Json,
            "sparkles" => Format::Sparkles,
            "srj" => Format::Sparql(QueryResultsFormat::Json),
            "srx" | "xml" => Format::Sparql(QueryResultsFormat::Xml),
            "csv" => Format::Sparql(QueryResultsFormat::Csv),
            "tsv" => Format::Sparql(QueryResultsFormat::Tsv),
            _ => return None,
        })
    }

    pub fn media_type(self) -> &'static str {
        match self {
            Format::Json => "application/json",
            Format::Sparkles => "application/x-sparkles+json",
            Format::Sparql(f) => f.media_type(),
        }
    }
}

fn io(e: std::io::Error) -> CypherError {
    CypherError::Engine(sparkles_core::Error::Io(e))
}

fn json(out: &mut impl Write, v: &(impl Serialize + ?Sized)) -> Result<()> {
    serde_json::to_writer(out, v).map_err(|e| io(e.into()))
}

/// What follows the rows of a JSON format.
struct Tail<'a> {
    prepared: &'a Prepared,
    notifications: &'a [Notification],
    /// the plan of a profiled run
    plan: Option<&'a PlanInfo>,
    meta: J,
}

/// An answer being written.
enum Writer<W: Write> {
    Json {
        out: W,
        first: bool,
    },
    /// SPARQL JSON results with more members
    Sparkles {
        out: W,
        first: bool,
        fields: Vec<String>,
        scratch: Meter,
    },
    Sparql {
        out: WriterSolutionsSerializer<W>,
        vars: Vec<Variable>,
        scratch: Meter,
    },
}

impl<W: Write> Writer<W> {
    fn start(mut out: W, format: Format, prepared: &Prepared) -> Result<Writer<W>> {
        let fields = prepared.fields();
        let scratch = Meter::new(&prepared.reader.budget)?;
        Ok(match format {
            Format::Json => {
                out.write_all(b"{\"data\":{\"fields\":").map_err(io)?;
                json(&mut out, fields)?;
                out.write_all(b",\"values\":[").map_err(io)?;
                Writer::Json { out, first: true }
            }
            Format::Sparkles => {
                out.write_all(b"{\"head\":{\"vars\":").map_err(io)?;
                json(&mut out, fields)?;
                out.write_all(b"},\"results\":{\"bindings\":[")
                    .map_err(io)?;
                Writer::Sparkles {
                    out,
                    first: true,
                    fields: fields.to_vec(),
                    scratch,
                }
            }
            Format::Sparql(f) => {
                let vars: Vec<Variable> = fields
                    .iter()
                    .map(|f| Variable::new_unchecked(f.as_str()))
                    .collect();
                Writer::Sparql {
                    out: QueryResultsSerializer::from_format(f)
                        .serialize_solutions_to_writer(out, vars.clone())
                        .map_err(io)?,
                    vars,
                    scratch,
                }
            }
        })
    }

    fn batch(&mut self, batch: &Batch) -> Result<()> {
        for row in batch.rows() {
            self.row(row)?;
        }
        Ok(())
    }

    fn row(&mut self, row: &[Value]) -> Result<()> {
        match self {
            Writer::Json { out, first } => {
                if !std::mem::take(first) {
                    out.write_all(b",").map_err(io)?;
                }
                json(out, row)
            }
            Writer::Sparkles {
                out,
                first,
                fields,
                scratch,
            } => {
                if !std::mem::take(first) {
                    out.write_all(b",").map_err(io)?;
                }
                out.write_all(b"{").map_err(io)?;
                let mut more = false;
                for (name, v) in fields.iter().zip(row) {
                    scratch.reset();
                    let Some(c) = cell(v, scratch)? else {
                        continue;
                    };
                    let t = match c {
                        Cell::Own(t) => t,
                        Cell::Ref(t) => t.into_owned(),
                    };
                    // the JSON value repeats the term
                    scratch.add(bytes(&t).saturating_mul(2))?;
                    if std::mem::replace(&mut more, true) {
                        out.write_all(b",").map_err(io)?;
                    }
                    json(out, name)?;
                    out.write_all(b":").map_err(io)?;
                    json(out, &term_json(&t))?;
                }
                out.write_all(b"}").map_err(io)
            }
            Writer::Sparql { out, vars, scratch } => {
                scratch.reset();
                let mut cells = Vec::with_capacity(row.len());
                for v in row {
                    cells.push(cell(v, scratch)?);
                }
                out.serialize(
                    vars.iter()
                        .zip(&cells)
                        .filter_map(|(v, c)| c.as_ref().map(|c| (v, c.as_ref()))),
                )
                .map_err(io)
            }
        }
    }

    fn finish(self, tail: Tail<'_>) -> Result<W> {
        let mut out = match self {
            Writer::Sparql { out, .. } => return out.finish().map_err(io),
            Writer::Json { mut out, .. } | Writer::Sparkles { mut out, .. } => {
                out.write_all(b"]}").map_err(io)?;
                out
            }
        };
        out.write_all(b",\"notifications\":").map_err(io)?;
        json(&mut out, tail.notifications)?;
        if let Some(plan) = tail.plan {
            let mut held = Meter::new(&tail.prepared.reader.budget)?;
            let (sparql, algebra) = tail.prepared.texts(&mut held)?;
            out.write_all(b",\"sparql\":").map_err(io)?;
            json(&mut out, &sparql)?;
            out.write_all(b",\"algebra\":").map_err(io)?;
            json(&mut out, &algebra)?;
            out.write_all(b",\"plan\":").map_err(io)?;
            // the plan is written by recursion
            depth::with_stack(plan.depth(), || json(&mut out, plan))?;
        }
        out.write_all(b",\"meta\":").map_err(io)?;
        json(&mut out, &tail.meta)?;
        out.write_all(b"}").map_err(io)?;
        Ok(out)
    }
}

/// Whether a format ends with the plan.
fn planned(format: Format, profile: bool) -> bool {
    match format {
        Format::Json => profile,
        Format::Sparkles => true,
        Format::Sparql(_) => false,
    }
}

impl Cursor {
    /// Pull the rows that are left and write them in `format`, a batch at a time. The
    /// JSON formats end with the `meta` of the finished run, and with `profile` the
    /// Cypher JSON has the plan too.
    pub fn write<W: Write>(
        &mut self,
        out: W,
        format: Format,
        profile: bool,
        meta: impl FnOnce(&Cursor) -> J,
    ) -> Result<W> {
        let mut w = Writer::start(out, format, self.prepared())?;
        while let Some(batch) = self.next_batch(PAGE)? {
            w.batch(&batch)?;
        }
        let mut plan = None;
        if planned(format, profile) {
            plan = Some(self.finish_plan()?);
        }
        let done = w.finish(Tail {
            prepared: self.prepared(),
            notifications: self.notifications(),
            plan: plan.as_ref(),
            meta: meta(self),
        });
        if let Some(plan) = plan {
            // a plan is dropped by recursion
            depth::with_stack(plan.depth(), move || drop(plan));
        }
        done
    }
}

impl Answer {
    /// Write the answer in `format`. The JSON formats end with `meta`, and with `profile`
    /// the Cypher JSON has the plan too, which only the first call can write.
    pub fn write<W: Write>(&mut self, out: W, format: Format, meta: J, profile: bool) -> Result<W> {
        let mut w = Writer::start(out, format, self.cursor.prepared())?;
        for b in &self.batches {
            w.batch(b)?;
        }
        let mut plan = None;
        if planned(format, profile) {
            plan = Some(self.cursor.finish_plan()?);
        }
        let done = w.finish(Tail {
            prepared: self.cursor.prepared(),
            notifications: self.cursor.notifications(),
            plan: plan.as_ref(),
            meta,
        });
        if let Some(plan) = plan {
            depth::with_stack(plan.depth(), move || drop(plan));
        }
        done
    }
}

impl Explained {
    /// Write the body of an `EXPLAIN` response.
    pub fn write<W: Write>(self, mut out: W) -> Result<W> {
        // writing and dropping a plan recurse
        depth::with_stack(self.plan.depth(), move || {
            json(&mut out, &self)?;
            drop(self);
            Ok(out)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_format_has_a_media_type_and_a_short_name() {
        for (media, f) in Format::OFFERS {
            assert_eq!(Format::from_name(media), Some(f));
        }
        assert_eq!(Format::from_name("sparkles"), Some(Format::Sparkles));
        assert_eq!(
            Format::from_name("application/json; charset=utf-8"),
            Some(Format::Json)
        );
        assert_eq!(Format::from_name("yaml"), None);
    }
}
