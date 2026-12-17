//! Incremental readers for the HTTP adapter. Rows use the embedded term model.
use crate::errors::{invalid, new_err};
use crate::io::PyFileReader;
use crate::results::{PyQuerySolution, Vars};
use crate::terms::{PyVariable, quad_to_py};
use pyo3::prelude::*;
use sparesults::{QueryResultsFormat, QueryResultsParser, ReaderQueryResultsParserOutput};
use std::sync::Arc;

enum Reader {
    Select(
        Box<sparesults::ReaderSolutionsParser<PyFileReader>>,
        Arc<Vars>,
    ),
    Graph(Box<oxrdfio::ReaderQuadParser<PyFileReader>>),
}

#[pyclass(module = "sparkles._sparkles", name = "_HttpRows")]
pub(crate) struct HttpRows(Reader);

#[pymethods]
impl HttpRows {
    #[new]
    fn new(py: Python<'_>, stream: Py<PyAny>, graph: bool) -> PyResult<Self> {
        let input = PyFileReader::new(stream);
        if graph {
            let parser = oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NQuads);
            return Ok(Self(Reader::Graph(Box::new(parser.for_reader(input)))));
        }
        let output = py
            .detach(|| QueryResultsParser::from_format(QueryResultsFormat::Json).for_reader(input))
            .map_err(|e| new_err(py, "ParseError", e.to_string()))?;
        let ReaderQueryResultsParserOutput::Solutions(rows) = output else {
            return Err(invalid(py, "expected SELECT solutions"));
        };
        let names: Vec<_> = rows
            .variables()
            .iter()
            .map(|v| v.as_str().to_owned())
            .collect();
        Ok(Self(Reader::Select(Box::new(rows), Vars::new(&names))))
    }

    #[getter]
    fn variables(&self) -> Vec<PyVariable> {
        match &self.0 {
            Reader::Select(_, vars) => vars
                .names()
                .iter()
                .map(|name| PyVariable { name: name.clone() })
                .collect(),
            Reader::Graph(_) => Vec::new(),
        }
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__<'py>(&mut self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        match &mut self.0 {
            Reader::Select(rows, vars) => {
                let row = py
                    .detach(|| {
                        rows.next()
                            .transpose()
                            .map(|r| r.map(|row| row.values().to_vec()))
                    })
                    .map_err(|e| new_err(py, "ParseError", e.to_string()))?;
                row.map(|values| {
                    Bound::new(py, PyQuerySolution::new(vars.clone(), values)).map(Bound::into_any)
                })
                .transpose()
            }
            Reader::Graph(rows) => {
                let quad = py
                    .detach(|| rows.next().transpose())
                    .map_err(|e| new_err(py, "RdfSyntaxError", e.to_string()))?;
                quad.map(|q| quad_to_py(py, q)).transpose()
            }
        }
    }
}
