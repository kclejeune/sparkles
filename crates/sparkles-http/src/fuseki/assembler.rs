//! Assembler bodies on `POST /$/datasets`: a Fuseki service description (`config.ttl`)
//! that creates one dataset. A description names one `fuseki:Service` with a
//! `fuseki:name` and a `fuseki:dataset`. The endpoints may be any of the operations
//! Sparkles serves, at the names it serves them at.
//!
//! This module checks the service and its endpoints. The converter of
//! `serve --fuseki-config` reads the dataset
//! ([`runtime`](sparkles_runtime::fuseki_config::runtime)), so text indexes, GeoSPARQL,
//! RDFS on read, inference and data files (`ja:data`) mean the same in both places.
//!
//! What has no equivalent is refused with a `400` that names it: access control in the
//! description, timeouts, custom endpoint names, Java classes, and services without a
//! write endpoint. `tdb2:location` is ignored, as Sparkles keeps its databases under its
//! data directory. `tdb2:unionDefaultGraph` must match `--union-default-graph`.

use oxrdf::{NamedOrBlankNode, Term};
use sparkles::sparql::FileLoads;
use sparkles_runtime::fuseki_config::{
    convert::DatasetPlan,
    endpoints,
    graph::{ConfigGraph, FUSEKI, RDF_TYPE, RDFS, as_subject, short, show_term},
    report::Report,
    runtime,
};

/// What a description asks for.
pub struct Spec {
    pub plan: DatasetPlan,
    pub report: Report,
}

/// Why a description is refused: a message, and the report of its elements.
#[derive(Debug)]
pub struct Refusal {
    pub message: String,
    pub report: Report,
}

impl Refusal {
    fn new(message: String) -> Refusal {
        let mut report = Report::default();
        report.unsupported("description", message.clone());
        Refusal { message, report }
    }
}

/// The server settings a description is checked against.
pub struct Server<'a> {
    pub union_default_graph: bool,
    pub gsp_direct_naming: &'a sparkles_runtime::state::GspDirectNaming,
    /// where relative file names of the description lead
    pub file_loads: &'a FileLoads,
}

/// Read a description in `format`.
pub fn parse(
    body: &[u8],
    format: oxrdfio::RdfFormat,
    server: &Server<'_>,
) -> Result<Spec, Refusal> {
    let failed = |e: anyhow::Error| Refusal::new(format!("Failed to read configuration: {e:#}"));
    let description = Description(runtime::parse(body, format, server.file_loads).map_err(failed)?);
    let service = description.service(server).map_err(Refusal::new)?;
    let (plan, report) =
        runtime::convert(description.0, &service, server.union_default_graph).map_err(failed)?;
    match (runtime::refusal(&report), plan) {
        (None, Some(plan)) => Ok(Spec { plan, report }),
        (message, _) => Err(Refusal {
            message: message.unwrap_or_else(|| "the service has no dataset".into()),
            report,
        }),
    }
}

struct Description(ConfigGraph);

/// The operations Sparkles serves and the endpoint names it serves them at (`""` is the
/// dataset URL itself).
fn served(op: &str, name: &str, server: &Server<'_>) -> Result<&'static [&'static str], String> {
    if matches!(op, "gsp-direct-rw" | "gsp-direct-r") {
        match server.gsp_direct_naming.mode(name) {
            None => {
                return Err(format!(
                    "fuseki:{op} needs a server started with --gsp-direct-naming for /{name}"
                ));
            }
            Some(sparkles_runtime::state::DirectMode::Read) if op == "gsp-direct-rw" => {
                return Err(format!(
                    "fuseki:gsp-direct-rw: /{name} serves direct graph names read-only \
                     (--gsp-direct-naming={name}=read)"
                ));
            }
            _ => {}
        }
    }
    sparkles_runtime::fuseki_config::endpoints::served_names(op)
        .ok_or_else(|| format!("the operation fuseki:{op} is not supported"))
}

impl Description {
    fn one(&self, s: &NamedOrBlankNode, p: &str) -> Result<Option<&Term>, String> {
        self.0.one(s, p).map_err(|e| e.to_string())
    }

    /// Refuse any property of `s` outside `allowed`.
    fn only(&self, s: &NamedOrBlankNode, what: &str, allowed: &[&str]) -> Result<(), String> {
        for t in self.0.about(s) {
            let p = t.predicate.as_str();
            if !allowed.contains(&p) && !p.starts_with(RDFS) {
                return Err(format!("{} on the {what} is not supported", short(p)));
            }
        }
        Ok(())
    }

    /// The one service, with its name and endpoints checked. The converter reports the
    /// users of `fuseki:allowedUsers`.
    fn service(&self, server: &Server<'_>) -> Result<NamedOrBlankNode, String> {
        let svc = self.0.single_service()?;
        let f = |l: &str| format!("{FUSEKI}{l}");
        let legacy = endpoints::LEGACY;
        let mut allowed: Vec<String> = vec![
            RDF_TYPE.into(),
            f("name"),
            f("dataset"),
            f("endpoint"),
            f("allowedUsers"),
        ];
        allowed.extend(legacy.iter().map(|(p, _)| f(p)));
        let allowed: Vec<&str> = allowed.iter().map(String::as_str).collect();
        self.only(&svc, "service", &allowed)?;

        let name = match self.one(&svc, &f("name"))? {
            Some(Term::Literal(l)) => l.value().trim().trim_start_matches('/').to_string(),
            Some(t) => {
                return Err(format!(
                    "Found {} : Service names are strings, which are then used to build the external URI",
                    show_term(t)
                ));
            }
            None => return Err("No name given in description of Fuseki service".into()),
        };
        if name.is_empty() {
            return Err("Empty dataset name".into());
        }

        // endpoints: (operation, name)
        let mut endpoints: Vec<(String, String)> = Vec::new();
        for (p, op) in legacy {
            for o in self.0.objects(&svc, &f(p)) {
                match o {
                    Term::Literal(l) => endpoints.push((op.into(), l.value().to_string())),
                    t => {
                        let endpoint =
                            as_subject(t).ok_or_else(|| format!("invalid fuseki:{p} endpoint"))?;
                        self.only(&endpoint, "endpoint", &[&f("name"), &f("allowedUsers")])?;
                        let name = match self.one(&endpoint, &f("name"))? {
                            Some(Term::Literal(l)) => l.value().to_owned(),
                            Some(t) => {
                                return Err(format!(
                                    "endpoint name {} is not a string",
                                    show_term(t)
                                ));
                            }
                            None => String::new(),
                        };
                        endpoints.push((op.into(), name));
                    }
                }
            }
        }
        for e in self.0.objects(&svc, &f("endpoint")) {
            let e = as_subject(e).ok_or("a fuseki:endpoint is not a resource")?;
            self.only(
                &e,
                "endpoint",
                &[&f("operation"), &f("name"), &f("allowedUsers")],
            )?;
            let op = match self.one(&e, &f("operation"))? {
                Some(Term::NamedNode(n)) => match n.as_str().strip_prefix(FUSEKI) {
                    Some(op) => op.to_string(),
                    None => {
                        return Err(format!(
                            "the operation {} is not supported",
                            short(n.as_str())
                        ));
                    }
                },
                Some(t) => return Err(format!("the operation {} is not supported", show_term(t))),
                None => return Err("an endpoint without fuseki:operation".into()),
            };
            let ename = match self.one(&e, &f("name"))? {
                Some(Term::Literal(l)) => l.value().to_string(),
                Some(t) => return Err(format!("endpoint name {} is not a string", show_term(t))),
                None => String::new(),
            };
            endpoints.push((op, ename));
        }
        for (op, ename) in &endpoints {
            let names = served(op, &name, server)?;
            if !names.contains(&ename.as_str()) {
                let at: Vec<String> = names
                    .iter()
                    .map(|n| {
                        if n.is_empty() {
                            format!("/{name}")
                        } else {
                            format!("/{name}/{n}")
                        }
                    })
                    .collect();
                return Err(format!(
                    "the endpoint name \u{201c}{ename}\u{201d} of fuseki:{op} is not supported: Sparkles serves it at {}",
                    at.join(", ")
                ));
            }
        }
        let writes = endpoints.iter().any(|(op, _)| endpoints::is_write(op));
        if !endpoints.is_empty() && !writes {
            return Err(
                "a read-only service is not supported: Sparkles serves every endpoint of a \
                 dataset (grant read access per dataset with --auth-config instead)"
                    .into(),
            );
        }

        match self.one(&svc, &f("dataset"))? {
            Some(t) if as_subject(t).is_some() => Ok(svc),
            Some(_) => Err("fuseki:dataset is not a resource".into()),
            None => Err(format!(
                "the service \u{201c}{name}\u{201d} has no fuseki:dataset"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use sparkles_runtime::fuseki_config::graph::{JA, TDB1, TDB2};
    use sparkles_runtime::state::GspDirectNaming;

    fn read(ttl: &str, naming: &GspDirectNaming) -> Result<Spec, Refusal> {
        let doc = format!(
            "@prefix fuseki: <{FUSEKI}> .\n@prefix ja: <{JA}> .\n@prefix tdb2: <{TDB2}> .\n\
             @prefix tdb: <{TDB1}> .\n@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n{ttl}"
        );
        let server = Server {
            union_default_graph: false,
            gsp_direct_naming: naming,
            file_loads: &FileLoads::Disabled,
        };
        parse(doc.as_bytes(), oxrdfio::RdfFormat::Turtle, &server)
    }

    /// The name of the dataset and whether it is in memory.
    fn parse_with(ttl: &str, naming: &GspDirectNaming) -> Result<(String, bool), String> {
        read(ttl, naming)
            .map(|s| (s.plan.name, s.plan.memory))
            .map_err(|r| {
                assert!(r.report.has_unsupported(), "{}", r.message);
                r.message
            })
    }

    fn spec(ttl: &str) -> Result<(String, bool), String> {
        parse_with(ttl, &GspDirectNaming::OFF)
    }

    #[test]
    fn direct_endpoints_need_their_dataset_named() {
        let naming = |v: &[&str]| {
            GspDirectNaming::parse(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
        };
        let body = |op: &str| {
            format!(
                r#"<#s> a fuseki:Service ; fuseki:name "new" ;
                     fuseki:endpoint [ fuseki:operation fuseki:update ] ;
                     fuseki:endpoint [ fuseki:operation fuseki:{op} ] ;
                     fuseki:dataset [ a ja:MemoryDataset ] ."#
            )
        };
        for op in ["gsp-direct-rw", "gsp-direct-r"] {
            let e = parse_with(&body(op), &naming(&["other=read"])).unwrap_err();
            assert!(e.contains("--gsp-direct-naming"), "{op}: {e}");
            assert!(parse_with(&body(op), &naming(&[""])).is_ok(), "{op}");
        }
        let e = parse_with(&body("gsp-direct-rw"), &naming(&["new=read"])).unwrap_err();
        assert!(e.contains("read-only"), "{e}");
        assert!(parse_with(&body("gsp-direct-r"), &naming(&["new=read"])).is_ok());
    }

    #[test]
    fn tdb2_service_with_endpoints() {
        let s = spec(
            r#"<#s> a fuseki:Service ; fuseki:name "ds" ;
                 fuseki:endpoint [ fuseki:operation fuseki:query ; fuseki:name "sparql" ] ;
                 fuseki:endpoint [ fuseki:operation fuseki:update ] ;
                 fuseki:endpoint [ fuseki:operation fuseki:gsp-rw ; fuseki:name "data" ] ;
                 fuseki:dataset <#d> .
               <#d> a tdb2:DatasetTDB2 ; tdb2:location "DB2" ."#,
        )
        .unwrap();
        assert_eq!(s, ("ds".into(), false));
    }

    #[test]
    fn legacy_properties_and_memory_datasets() {
        let s = spec(
            r#"[] a fuseki:Service ; fuseki:name "/mem" ; fuseki:serviceQuery "query" ;
                 fuseki:serviceUpdate "update" ; fuseki:serviceReadWriteGraphStore "data" ;
                 fuseki:dataset [ a ja:DatasetTxnMem ] ."#,
        )
        .unwrap();
        assert_eq!(s, ("mem".into(), true));
        let s = spec(
            r#"[] a fuseki:Service ; fuseki:name "m" ; fuseki:dataset [ a tdb2:DatasetTDB2 ; tdb2:location "--mem--" ] ."#,
        )
        .unwrap();
        assert_eq!(s, ("m".into(), true));
    }

    #[test]
    fn legacy_endpoint_resources_and_write_aliases() {
        for endpoint in [
            r#"fuseki:serviceUpdateQuads [ fuseki:name "update" ]"#,
            r#"fuseki:endpoint [ fuseki:operation fuseki:gsp_rw ; fuseki:name "data" ]"#,
            r#"fuseki:endpoint [ fuseki:operation fuseki:prefixes-rw ; fuseki:name "prefixes" ]"#,
        ] {
            let body = format!(
                r#"[] fuseki:name "x" ; {endpoint} ; fuseki:dataset [ a ja:MemoryDataset ] ."#
            );
            assert_eq!(spec(&body).unwrap().0, "x");
        }
        let bad = spec(r#"[] a fuseki:Service ; fuseki:name "x" ; fuseki:serviceUpdate [ fuseki:name "update"; fuseki:allowedUsers "me" ] ; fuseki:dataset [ a ja:MemoryDataset ] ."#).unwrap_err();
        assert!(bad.contains("allowedUsers"));
        let bad = spec(r#"[] a fuseki:Service ; fuseki:name "x" ; fuseki:dataset [ a ja:MemoryDataset ] . [] a fuseki:Service ."#).unwrap_err();
        assert!(bad.contains("Multiple"));
        let bad = spec(r#"[] a fuseki:Service ; fuseki:name "x" ; fuseki:dataset [ a tdb2:DatasetTDB2 ; tdb2:unionDefaultGraph "invalid" ] ."#).unwrap_err();
        assert!(bad.contains("boolean"));
    }

    #[test]
    fn mixed_typed_and_implicit_services_are_ambiguous() {
        let typed =
            r#"[] a fuseki:Service ; fuseki:name "x" ; fuseki:dataset [ a ja:MemoryDataset ] ."#;
        let implicit = r#"[] fuseki:name "y" ; fuseki:dataset [ a ja:MemoryDataset ] ."#;
        for body in [format!("{typed} {implicit}"), format!("{implicit} {typed}")] {
            assert!(spec(&body).unwrap_err().contains("Multiple"));
        }
    }

    #[test]
    fn every_type_of_a_dataset_is_read_or_refused() {
        let service = |dataset: &str| {
            spec(&format!(
                r#"@prefix text: <http://jena.apache.org/text#> .
                   [] a fuseki:Service ; fuseki:name "x" ; fuseki:dataset [ {dataset} ] ."#
            ))
        };
        for dataset in [
            "a ja:MemoryDataset, <urn:unsupported>",
            "a <urn:unsupported>, tdb2:DatasetTDB2",
            "a ja:RDFDataset, <urn:unsupported>",
            "a <urn:unsupported>",
            // the dataset inside a wrapper
            "a ja:DatasetRDFS ; ja:rdfsSchema <file:a.ttl> ; \
             ja:dataset [ a ja:MemoryDataset, <urn:unsupported> ]",
        ] {
            let e = service(dataset).unwrap_err();
            assert!(e.contains("urn:unsupported"), "{dataset}: {e}");
        }
        // the conversion would follow one of the two and drop the other
        for dataset in [
            "a ja:MemoryDataset, tdb2:DatasetTDB2",
            "a ja:MemoryDataset, text:TextDataset",
        ] {
            let e = service(dataset).unwrap_err();
            assert!(e.contains("several kinds"), "{dataset}: {e}");
        }
        // two names of one kind, and Jena's superclasses of every dataset
        for (dataset, memory) in [
            ("a ja:MemoryDataset, ja:DatasetTxnMem", true),
            ("a ja:RDFDataset, ja:Object, ja:MemoryDataset", true),
            ("a tdb2:DatasetTDB2, ja:RDFDataset", false),
        ] {
            assert_eq!(service(dataset).unwrap(), ("x".into(), memory), "{dataset}");
        }
    }

    #[test]
    fn server_timeouts_are_refused() {
        let service = |context: &str| {
            spec(&format!(
                r#"[] a fuseki:Server ; ja:context [ {context} ] .
                   [] a fuseki:Service ; fuseki:name "x" ; fuseki:dataset [ a ja:MemoryDataset ] ."#
            ))
        };
        for (context, what) in [
            (
                r#"ja:cxtName "arq:queryTimeout" ; ja:cxtValue "10000,60000""#,
                "server: query timeout 60 s",
            ),
            (
                r#"ja:cxtName "http://jena.apache.org/ARQ#queryTimeout" ; ja:cxtValue "1000""#,
                "server: query timeout 1 s",
            ),
            (
                r#"ja:cxtName "arq:updateTimeout" ; ja:cxtValue "2000""#,
                "server: update timeout 2 s",
            ),
            (
                r#"ja:cxtName "arq:queryTimeout" ; ja:cxtValue "soon""#,
                "not a timeout",
            ),
        ] {
            let e = service(context).unwrap_err();
            assert!(e.contains(what), "{context}: {e}");
        }
        // the server keeps its other settings, which the report says
        assert!(service(r#"ja:cxtName "arq:optFilterPlacement" ; ja:cxtValue "false""#).is_ok());
    }

    #[test]
    fn refusals_name_what_is_refused() {
        let e = spec(r#"[] a fuseki:Service ; fuseki:name "x" ; fuseki:dataset [ a <http://jena.apache.org/text#TextDataset> ] ."#).unwrap_err();
        assert!(e.contains("text:TextDataset has no text:index"), "{e}");
        let e = spec(r#"[] a fuseki:Service ; fuseki:name "x" ; fuseki:dataset [ a ja:MemoryDataset ; ja:dta "a.ttl" ] ."#).unwrap_err();
        assert!(e.contains("ja:dta"), "{e}");
        let e = spec(r#"[] a fuseki:Service ; fuseki:name "x" ; fuseki:dataset [ a ja:DatasetRDFS ; ja:rdfsSchema <file:a.ttl>, <file:b.ttl> ; ja:dataset [ a ja:MemoryDataset ] ] ."#).unwrap_err();
        assert!(e.contains("more than one ja:rdfsSchema"), "{e}");
        let e = spec(r#"[] a fuseki:Service ; fuseki:name "x" ; fuseki:dataset [ a ja:MemoryDataset ; ja:context [ ja:cxtName "arq:queryTimeout" ; ja:cxtValue "1000" ] ] ."#).unwrap_err();
        assert!(e.contains("--timeout"), "{e}");
        let e = spec(r#"[] a fuseki:Server ; fuseki:allowedUsers "u" . [] a fuseki:Service ; fuseki:name "x" ; fuseki:dataset [ a ja:MemoryDataset ] ."#).unwrap_err();
        assert!(e.contains("--auth-config"), "{e}");
        let e = spec(r#"[] a fuseki:Service ; fuseki:name "x" ; fuseki:dataset [ a <http://jena.apache.org/access#AccessControlledDataset> ; <http://jena.apache.org/access#registry> [ a <http://jena.apache.org/access#SecurityRegistry> ; <http://jena.apache.org/access#entry> ("u1" <urn:g1>) ] ; <http://jena.apache.org/access#dataset> [ a ja:MemoryDataset ] ] ."#).unwrap_err();
        assert!(
            e.contains("AccessControlledDataset") && e.contains("\"u1\" to urn:g1"),
            "{e}"
        );
        let e = spec(r#"[] a fuseki:Service ; fuseki:name "x" ; fuseki:endpoint [ fuseki:operation fuseki:query ; fuseki:name "q" ] ; fuseki:endpoint [ fuseki:operation fuseki:update ] ; fuseki:dataset [ a ja:MemoryDataset ] ."#).unwrap_err();
        assert!(e.contains("\u{201c}q\u{201d}"), "{e}");
        let e = spec(r#"[] a fuseki:Service ; fuseki:name "x" ; fuseki:endpoint [ fuseki:operation fuseki:query ] ; fuseki:dataset [ a ja:MemoryDataset ] ."#).unwrap_err();
        assert!(e.contains("read-only"), "{e}");
        // RDF Patch is served at the dataset URL and at `patch`, and is a write endpoint
        assert!(spec(r#"[] a fuseki:Service ; fuseki:name "x" ; fuseki:endpoint [ fuseki:operation fuseki:patch ] ; fuseki:dataset [ a ja:MemoryDataset ] ."#).is_ok());
        assert!(spec(r#"[] a fuseki:Service ; fuseki:name "x" ; fuseki:endpoint [ fuseki:operation fuseki:patch ; fuseki:name "patch" ] ; fuseki:dataset [ a ja:MemoryDataset ] ."#).is_ok());
        let e = spec(r#"[] a fuseki:Service ; fuseki:name "x" ; fuseki:dataset [ a tdb2:DatasetTDB2 ; tdb2:unionDefaultGraph true ] ."#).unwrap_err();
        assert!(e.contains("--union-default-graph"), "{e}");
        let e = spec(r#"[] a fuseki:Service ; fuseki:name "x" ; fuseki:allowedUsers "u" ; fuseki:dataset [ a ja:MemoryDataset ] ."#).unwrap_err();
        assert!(e.contains("--auth-config") && e.contains("\"u\""), "{e}");
        assert!(
            spec("<#a> <#b> <#c> .")
                .unwrap_err()
                .contains("No triple rdf:type fuseki:Service")
        );
        let e = spec(r#"[] a fuseki:Service ; fuseki:name "a" ; fuseki:dataset [ a ja:MemoryDataset ] . [] a fuseki:Service ; fuseki:name "b" ; fuseki:dataset [ a ja:MemoryDataset ] ."#).unwrap_err();
        assert!(e.contains("Multiple"), "{e}");
    }
}
