//! Multi-MB parser & deserializer throughput benchmark for `sparkles-io`.
//!
//! Run with:
//! `mbx run -p sparkles-io --example parser_bench --profile fast-release`

use oxrdf::vocab::xsd;
use oxrdf::{BlankNode, GraphName, Literal, NamedNode, Quad, Term};
use oxrdfio::RdfFormat;
use sparesults::{QueryResultsFormat, QueryResultsParser, ReaderQueryResultsParserOutput};
use sparkles_io::Error;
use sparkles_io::fast_nt::{parse_lines_borrowed, parse_lines_parallel_borrowed};
use sparkles_io::fast_ttl::{parse_ttl_borrowed, parse_ttl_parallel_borrowed};
use sparkles_io::io::{ParseMode, QuadSink, Source, parse_source, parse_source_into};
use sparkles_io::jena_formats::{
    JenaFormat, RdfWriter, ThriftResults, read as read_jena, read_thrift_slice,
    read_thrift_slice_borrowed,
};
use sparkles_io::sparql_results::{
    parse_sparql_json_borrowed, parse_sparql_json_owned, parse_sparql_thrift_borrowed,
    parse_sparql_tsv_borrowed, parse_sparql_tsv_owned, parse_sparql_xml_borrowed,
};
use std::fmt::Write as _;
use std::hint::black_box;
use std::time::{Duration, Instant};

struct CountSink(u64);

impl QuadSink for CountSink {
    #[inline]
    fn quad(&mut self, q: Quad) -> sparkles_io::Result<()> {
        black_box(q);
        self.0 += 1;
        Ok(())
    }

    fn finish(self) -> sparkles_io::Result<()> {
        black_box(self.0);
        Ok(())
    }
}

fn gen_ntriples(entities: usize) -> (Vec<u8>, usize) {
    let mut s = String::with_capacity(entities * 520);
    let mut count = 0usize;
    for i in 0..entities {
        let _ = writeln!(
            s,
            "<http://example.org/entity/{i}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/vocab/Person> ."
        );
        let _ = writeln!(
            s,
            "<http://example.org/entity/{i}> <http://xmlns.com/foaf/0.1/name> \"Person {i}\"@en ."
        );
        let _ = writeln!(
            s,
            "<http://example.org/entity/{i}> <http://example.org/vocab/age> \"{}\"^^<http://www.w3.org/2001/XMLSchema#integer> .",
            20 + (i % 60)
        );
        let _ = writeln!(
            s,
            "<http://example.org/entity/{i}> <http://example.org/vocab/knows> <http://example.org/entity/{}> .",
            (i * 7 + 1) % entities
        );
        let _ = writeln!(
            s,
            "_:b{i} <http://example.org/vocab/note> \"Note with \\\"quote\\\" and line\\nbreak for {i}\" ."
        );
        count += 5;
    }
    (s.into_bytes(), count)
}

fn gen_nquads(entities: usize) -> (Vec<u8>, usize) {
    let mut s = String::with_capacity(entities * 640);
    let mut count = 0usize;
    for i in 0..entities {
        let g = i % 16;
        let _ = writeln!(
            s,
            "<http://example.org/entity/{i}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://example.org/vocab/Person> <http://example.org/graph/{g}> ."
        );
        let _ = writeln!(
            s,
            "<http://example.org/entity/{i}> <http://xmlns.com/foaf/0.1/name> \"Person {i}\"@en <http://example.org/graph/{g}> ."
        );
        let _ = writeln!(
            s,
            "<http://example.org/entity/{i}> <http://example.org/vocab/age> \"{}\"^^<http://www.w3.org/2001/XMLSchema#integer> <http://example.org/graph/{g}> .",
            20 + (i % 60)
        );
        let _ = writeln!(
            s,
            "<http://example.org/entity/{i}> <http://example.org/vocab/knows> <http://example.org/entity/{}> <http://example.org/graph/{g}> .",
            (i * 7 + 1) % entities
        );
        let _ = writeln!(
            s,
            "_:b{i} <http://example.org/vocab/note> \"Plain literal number {i}\" <http://example.org/graph/{g}> ."
        );
        count += 5;
    }
    (s.into_bytes(), count)
}

fn gen_turtle(entities: usize) -> (Vec<u8>, usize) {
    let mut s = String::with_capacity(entities * 260);
    s.push_str(
        "@prefix ex: <http://example.org/entity/> .\n\
         @prefix v: <http://example.org/vocab/> .\n\
         @prefix foaf: <http://xmlns.com/foaf/0.1/> .\n\
         @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .\n\n",
    );
    let mut count = 0usize;
    for i in 0..entities {
        let _ = writeln!(
            s,
            "ex:p{i} a v:Person ;\n\
             \tfoaf:name \"Person {i}\"@en, \"Personne {i}\"@fr ;\n\
             \tv:age {} ;\n\
             \tv:score {}.5 ;\n\
             \tv:knows ex:p{}, ex:p{} .\n",
            20 + (i % 60),
            i % 100,
            (i * 7 + 1) % entities,
            (i * 13 + 3) % entities
        );
        count += 7;
    }
    (s.into_bytes(), count)
}

fn gen_trig(entities: usize) -> (Vec<u8>, usize) {
    let mut s = String::with_capacity(entities * 280);
    s.push_str(
        "@prefix ex: <http://example.org/entity/> .\n\
         @prefix v: <http://example.org/vocab/> .\n\
         @prefix g: <http://example.org/graph/> .\n\
         @prefix foaf: <http://xmlns.com/foaf/0.1/> .\n\n",
    );
    let mut count = 0usize;
    let group = 100usize;
    for base in (0..entities).step_by(group) {
        let gid = base / group;
        let _ = writeln!(s, "GRAPH g:g{gid} {{");
        for i in base..(base + group).min(entities) {
            let _ = writeln!(
                s,
                "  ex:p{i} a v:Person ;\n\
                 \tfoaf:name \"Person {i}\"@en ;\n\
                 \tv:age {} ;\n\
                 \tv:knows ex:p{}, ex:p{} .",
                20 + (i % 60),
                (i * 7 + 1) % entities,
                (i * 13 + 3) % entities
            );
            count += 5;
        }
        s.push_str("}\n");
    }
    (s.into_bytes(), count)
}

fn gen_quads(entities: usize) -> Vec<Quad> {
    let mut out = Vec::with_capacity(entities * 4);
    let rdf_type = NamedNode::new_unchecked("http://www.w3.org/1999/02/22-rdf-syntax-ns#type");
    let person = NamedNode::new_unchecked("http://example.org/vocab/Person");
    let foaf_name = NamedNode::new_unchecked("http://xmlns.com/foaf/0.1/name");
    let age_p = NamedNode::new_unchecked("http://example.org/vocab/age");
    let knows_p = NamedNode::new_unchecked("http://example.org/vocab/knows");
    for i in 0..entities {
        let subj = NamedNode::new_unchecked(format!("http://example.org/entity/{i}"));
        let g = GraphName::NamedNode(NamedNode::new_unchecked(format!(
            "http://example.org/graph/{}",
            i % 16
        )));
        out.push(Quad::new(
            subj.clone(),
            rdf_type.clone(),
            person.clone(),
            g.clone(),
        ));
        out.push(Quad::new(
            subj.clone(),
            foaf_name.clone(),
            Literal::new_language_tagged_literal_unchecked(format!("Person {i}"), "en"),
            g.clone(),
        ));
        out.push(Quad::new(
            subj.clone(),
            age_p.clone(),
            Literal::new_typed_literal(format!("{}", 20 + (i % 60)), xsd::INTEGER),
            g.clone(),
        ));
        out.push(Quad::new(
            BlankNode::new_unchecked(format!("b{i}")),
            knows_p.clone(),
            subj,
            g,
        ));
    }
    out
}

fn gen_jena(fmt: JenaFormat, quads: &[Quad]) -> Vec<u8> {
    let mut w = RdfWriter::new(fmt, Vec::new());
    for q in quads {
        w.quad(q).unwrap();
    }
    w.finish().unwrap()
}

fn gen_sparql_json(rows: usize) -> Vec<u8> {
    let mut s = String::with_capacity(rows * 260);
    s.push_str(
        "{\"head\":{\"vars\":[\"s\",\"name\",\"age\",\"knows\"]},\"results\":{\"bindings\":[",
    );
    for i in 0..rows {
        if i > 0 {
            s.push(',');
        }
        let _ = write!(
            s,
            "{{\"s\":{{\"type\":\"uri\",\"value\":\"http://example.org/entity/{i}\"}},\
             \"name\":{{\"type\":\"literal\",\"value\":\"Person {i}\",\"xml:lang\":\"en\"}},\
             \"age\":{{\"type\":\"literal\",\"value\":\"{}\",\"datatype\":\"http://www.w3.org/2001/XMLSchema#integer\"}}",
            20 + (i % 60)
        );
        if i % 4 != 0 {
            let _ = write!(
                s,
                ",\"knows\":{{\"type\":\"uri\",\"value\":\"http://example.org/entity/{}\"}}",
                (i * 7 + 1) % rows
            );
        }
        s.push('}');
    }
    s.push_str("]}}");
    s.into_bytes()
}

fn gen_sparql_tsv(rows: usize) -> Vec<u8> {
    let mut s = String::with_capacity(rows * 120);
    s.push_str("?s\t?name\t?age\t?knows\n");
    for i in 0..rows {
        if i % 4 != 0 {
            let _ = writeln!(
                s,
                "<http://example.org/entity/{i}>\t\"Person {i}\"@en\t{}\t<http://example.org/entity/{}>",
                20 + (i % 60),
                (i * 7 + 1) % rows
            );
        } else {
            let _ = writeln!(
                s,
                "<http://example.org/entity/{i}>\t\"Person {i}\"@en\t{}\t",
                20 + (i % 60)
            );
        }
    }
    s.into_bytes()
}

fn gen_sparql_xml(rows: usize) -> Vec<u8> {
    let mut s = String::with_capacity(rows * 340);
    s.push_str(
        "<?xml version=\"1.0\"?>\n\
         <sparql xmlns=\"http://www.w3.org/2005/sparql-results#\">\n\
         <head><variable name=\"s\"/><variable name=\"name\"/><variable name=\"age\"/><variable name=\"knows\"/></head>\n\
         <results>\n",
    );
    for i in 0..rows {
        let _ = write!(
            s,
            "<result>\
             <binding name=\"s\"><uri>http://example.org/entity/{i}</uri></binding>\
             <binding name=\"name\"><literal xml:lang=\"en\">Person {i}</literal></binding>\
             <binding name=\"age\"><literal datatype=\"http://www.w3.org/2001/XMLSchema#integer\">{}</literal></binding>",
            20 + (i % 60)
        );
        if i % 4 != 0 {
            let _ = write!(
                s,
                "<binding name=\"knows\"><uri>http://example.org/entity/{}</uri></binding>",
                (i * 7 + 1) % rows
            );
        }
        s.push_str("</result>\n");
    }
    s.push_str("</results></sparql>\n");
    s.into_bytes()
}

fn gen_sparql_thrift(rows: usize) -> Vec<u8> {
    let vars = vec![
        "s".to_owned(),
        "name".to_owned(),
        "age".to_owned(),
        "knows".to_owned(),
    ];
    let mut w = ThriftResults::new(Vec::new(), &vars).unwrap();
    for i in 0..rows {
        let s = Term::NamedNode(NamedNode::new_unchecked(format!(
            "http://example.org/entity/{i}"
        )));
        let name = Term::Literal(Literal::new_language_tagged_literal_unchecked(
            format!("Person {i}"),
            "en",
        ));
        let age = Term::Literal(Literal::new_typed_literal(
            format!("{}", 20 + (i % 60)),
            xsd::INTEGER,
        ));
        let knows = if i % 4 != 0 {
            Some(Term::NamedNode(NamedNode::new_unchecked(format!(
                "http://example.org/entity/{}",
                (i * 7 + 1) % rows
            ))))
        } else {
            None
        };
        w.row(&[Some(s), Some(name), Some(age), knows]).unwrap();
    }
    w.finish().unwrap()
}

fn bench<F: FnMut() -> usize>(name: &str, bytes: usize, rounds: usize, mut f: F) {
    let count = f();
    let mut best = Duration::MAX;
    for _ in 0..rounds {
        let t0 = Instant::now();
        let n = f();
        let dt = t0.elapsed();
        assert_eq!(n, count);
        best = best.min(dt);
    }
    let secs = best.as_secs_f64();
    let mb_s = (bytes as f64 / (1024.0 * 1024.0)) / secs;
    let items_s = count as f64 / secs;
    println!(
        "{name:<36} {:>7.2} MiB  {:>8.2} ms  {:>8.1} MiB/s  {:>12.0} items/s  ({count})",
        bytes as f64 / (1024.0 * 1024.0),
        secs * 1e3,
        mb_s,
        items_s
    );
}

fn main() {
    let rounds = 5;
    let threads = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(4);
    println!("sparkles-io parser benchmark (best of {rounds}, threads={threads})");
    println!(
        "{:<36} {:>11}  {:>11}  {:>14}  {:>20}",
        "benchmark", "size", "time", "throughput", "rate"
    );
    println!("{}", "-".repeat(103));

    // 1. N-Triples (~12 MiB)
    let (nt_bytes, nt_expected) = gen_ntriples(25_000);
    let nt_len = nt_bytes.len();
    let nt_src = Source::from_bytes(nt_bytes.clone(), RdfFormat::NTriples, None);
    bench("ntriples/parse_source_1t", nt_len, rounds, || {
        parse_source(&nt_src, 1, || CountSink(0)).unwrap();
        nt_expected
    });
    bench(
        &format!("ntriples/parse_source_{threads}t"),
        nt_len,
        rounds,
        || {
            parse_source(&nt_src, threads, || CountSink(0)).unwrap();
            nt_expected
        },
    );
    let mut nt_buf_src = nt_src;
    nt_buf_src.parse_mode = ParseMode::Buffered;
    bench("ntriples/parse_source_into", nt_len, rounds, || {
        let mut c = 0usize;
        parse_source_into(&nt_buf_src, |q| {
            black_box(q);
            c += 1;
            Ok(())
        })
        .unwrap();
        c
    });
    bench("ntriples/borrowed_1t", nt_len, rounds, || {
        let mut c = 0usize;
        parse_lines_borrowed::<Error>(&nt_bytes, RdfFormat::NTriples, None, false, "nt", |q| {
            black_box(q);
            c += 1;
            Ok(())
        })
        .unwrap();
        c
    });
    bench(
        &format!("ntriples/borrowed_{threads}t"),
        nt_len,
        rounds,
        || {
            let counts = parse_lines_parallel_borrowed::<Error, usize, _, _>(
                &nt_bytes,
                RdfFormat::NTriples,
                None,
                "nt",
                threads,
                || 0usize,
                |c, q| {
                    black_box(q);
                    *c += 1;
                    Ok(())
                },
            )
            .unwrap();
            counts.into_iter().sum()
        },
    );

    // 2. N-Quads (~15 MiB)
    let (nq_bytes, nq_expected) = gen_nquads(25_000);
    let nq_len = nq_bytes.len();
    let nq_src = Source::from_bytes(nq_bytes.clone(), RdfFormat::NQuads, None);
    bench("nquads/parse_source_1t", nq_len, rounds, || {
        parse_source(&nq_src, 1, || CountSink(0)).unwrap();
        nq_expected
    });
    bench(
        &format!("nquads/parse_source_{threads}t"),
        nq_len,
        rounds,
        || {
            parse_source(&nq_src, threads, || CountSink(0)).unwrap();
            nq_expected
        },
    );
    bench("nquads/borrowed_1t", nq_len, rounds, || {
        let mut c = 0usize;
        parse_lines_borrowed::<Error>(&nq_bytes, RdfFormat::NQuads, None, false, "nq", |q| {
            black_box(q);
            c += 1;
            Ok(())
        })
        .unwrap();
        c
    });
    bench(
        &format!("nquads/borrowed_{threads}t"),
        nq_len,
        rounds,
        || {
            let counts = parse_lines_parallel_borrowed::<Error, usize, _, _>(
                &nq_bytes,
                RdfFormat::NQuads,
                None,
                "nq",
                threads,
                || 0usize,
                |c, q| {
                    black_box(q);
                    *c += 1;
                    Ok(())
                },
            )
            .unwrap();
            counts.into_iter().sum()
        },
    );

    // 3. Turtle (~5.8 MiB)
    let (ttl_bytes, ttl_expected) = gen_turtle(45_000);
    let ttl_len = ttl_bytes.len();
    let ttl_src = Source::from_bytes(ttl_bytes.clone(), RdfFormat::Turtle, None);
    bench("turtle/parse_source_1t", ttl_len, rounds, || {
        parse_source(&ttl_src, 1, || CountSink(0)).unwrap();
        ttl_expected
    });
    bench(
        &format!("turtle/parse_source_{threads}t"),
        ttl_len,
        rounds,
        || {
            parse_source(&ttl_src, threads, || CountSink(0)).unwrap();
            ttl_expected
        },
    );
    bench("turtle/borrowed_1t", ttl_len, rounds, || {
        let mut c = 0usize;
        parse_ttl_borrowed::<Error>(
            &ttl_bytes,
            RdfFormat::Turtle,
            None,
            None,
            false,
            "ttl",
            |q| {
                black_box(q);
                c += 1;
                Ok(())
            },
        )
        .unwrap();
        c
    });
    bench(
        &format!("turtle/borrowed_{threads}t"),
        ttl_len,
        rounds,
        || {
            let (counts, _) = parse_ttl_parallel_borrowed::<Error, usize, _, _>(
                &ttl_bytes,
                RdfFormat::Turtle,
                None,
                None,
                "ttl",
                threads,
                || 0usize,
                |c, q| {
                    black_box(q);
                    *c += 1;
                    Ok(())
                },
            )
            .unwrap();
            counts.into_iter().sum()
        },
    );

    // 4. TriG (~4.7 MiB)
    let (trig_bytes, trig_expected) = gen_trig(50_000);
    let trig_len = trig_bytes.len();
    let trig_src = Source::from_bytes(trig_bytes.clone(), RdfFormat::TriG, None);
    bench("trig/parse_source_1t", trig_len, rounds, || {
        parse_source(&trig_src, 1, || CountSink(0)).unwrap();
        trig_expected
    });
    bench(
        &format!("trig/parse_source_{threads}t"),
        trig_len,
        rounds,
        || {
            parse_source(&trig_src, threads, || CountSink(0)).unwrap();
            trig_expected
        },
    );
    bench("trig/borrowed_1t", trig_len, rounds, || {
        let mut c = 0usize;
        parse_ttl_borrowed::<Error>(
            &trig_bytes,
            RdfFormat::TriG,
            None,
            None,
            false,
            "trig",
            |q| {
                black_box(q);
                c += 1;
                Ok(())
            },
        )
        .unwrap();
        c
    });
    bench(
        &format!("trig/borrowed_{threads}t"),
        trig_len,
        rounds,
        || {
            let (counts, _) = parse_ttl_parallel_borrowed::<Error, usize, _, _>(
                &trig_bytes,
                RdfFormat::TriG,
                None,
                None,
                "trig",
                threads,
                || 0usize,
                |c, q| {
                    black_box(q);
                    *c += 1;
                    Ok(())
                },
            )
            .unwrap();
            counts.into_iter().sum()
        },
    );

    // 5. Jena formats: RDF-Thrift, RDF-Protobuf, TriX, RDF/JSON
    let quads = gen_quads(25_000);
    let thrift_bytes = gen_jena(JenaFormat::Thrift, &quads);
    bench("rdf-thrift/read", thrift_bytes.len(), rounds, || {
        let mut c = 0usize;
        read_jena(JenaFormat::Thrift, &thrift_bytes[..], None, &mut |q| {
            black_box(q);
            c += 1;
            Ok(())
        })
        .unwrap();
        c
    });
    bench("rdf-thrift/slice_owned", thrift_bytes.len(), rounds, || {
        let mut c = 0usize;
        read_thrift_slice(&thrift_bytes, &mut |q| {
            black_box(q);
            c += 1;
            Ok(())
        })
        .unwrap();
        c
    });
    bench(
        "rdf-thrift/slice_borrowed",
        thrift_bytes.len(),
        rounds,
        || {
            let mut c = 0usize;
            read_thrift_slice_borrowed(&thrift_bytes, &mut |q| {
                black_box(q);
                c += 1;
                Ok(())
            })
            .unwrap();
            c
        },
    );

    let proto_bytes = gen_jena(JenaFormat::Protobuf, &quads);
    bench("rdf-protobuf/read", proto_bytes.len(), rounds, || {
        let mut c = 0usize;
        read_jena(JenaFormat::Protobuf, &proto_bytes[..], None, &mut |q| {
            black_box(q);
            c += 1;
            Ok(())
        })
        .unwrap();
        c
    });

    let trix_quads = &quads[..40_000];
    let trix_bytes = gen_jena(JenaFormat::TriX, trix_quads);
    bench("trix/read", trix_bytes.len(), rounds, || {
        let mut c = 0usize;
        read_jena(JenaFormat::TriX, &trix_bytes[..], None, &mut |q| {
            black_box(q);
            c += 1;
            Ok(())
        })
        .unwrap();
        c
    });

    let rj_quads = &quads[..40_000];
    let rj_bytes = gen_jena(JenaFormat::RdfJson, rj_quads);
    bench("rdf-json/read", rj_bytes.len(), rounds, || {
        let mut c = 0usize;
        read_jena(JenaFormat::RdfJson, &rj_bytes[..], None, &mut |q| {
            black_box(q);
            c += 1;
            Ok(())
        })
        .unwrap();
        c
    });

    // 6. SPARQL Results (sparesults baseline vs sparkles-io fast parsers)
    let sr_json = gen_sparql_json(40_000);
    bench("sparql-json/sparesults", sr_json.len(), rounds, || {
        let out = QueryResultsParser::from_format(QueryResultsFormat::Json)
            .for_reader(&sr_json[..])
            .unwrap();
        let ReaderQueryResultsParserOutput::Solutions(sols) = out else {
            panic!("expected solutions");
        };
        let mut c = 0usize;
        for s in sols {
            black_box(s.unwrap());
            c += 1;
        }
        c
    });
    bench("sparql-json/fast_owned", sr_json.len(), rounds, || {
        let mut c = 0usize;
        parse_sparql_json_owned::<Error>(&sr_json, |row| {
            black_box(row);
            c += 1;
            Ok(())
        })
        .unwrap();
        c
    });
    bench("sparql-json/fast_borrowed", sr_json.len(), rounds, || {
        let mut c = 0usize;
        parse_sparql_json_borrowed::<Error>(&sr_json, |row| {
            black_box(row);
            c += 1;
            Ok(())
        })
        .unwrap();
        c
    });

    let sr_tsv = gen_sparql_tsv(80_000);
    bench("sparql-tsv/sparesults", sr_tsv.len(), rounds, || {
        let out = QueryResultsParser::from_format(QueryResultsFormat::Tsv)
            .for_reader(&sr_tsv[..])
            .unwrap();
        let ReaderQueryResultsParserOutput::Solutions(sols) = out else {
            panic!("expected solutions");
        };
        let mut c = 0usize;
        for s in sols {
            black_box(s.unwrap());
            c += 1;
        }
        c
    });
    bench("sparql-tsv/fast_owned", sr_tsv.len(), rounds, || {
        let mut c = 0usize;
        parse_sparql_tsv_owned::<Error>(&sr_tsv, |row| {
            black_box(row);
            c += 1;
            Ok(())
        })
        .unwrap();
        c
    });
    bench("sparql-tsv/fast_borrowed", sr_tsv.len(), rounds, || {
        let mut c = 0usize;
        parse_sparql_tsv_borrowed::<Error>(&sr_tsv, |row| {
            black_box(row);
            c += 1;
            Ok(())
        })
        .unwrap();
        c
    });

    let sr_xml = gen_sparql_xml(30_000);
    bench("sparql-xml/sparesults", sr_xml.len(), rounds, || {
        let out = QueryResultsParser::from_format(QueryResultsFormat::Xml)
            .for_reader(&sr_xml[..])
            .unwrap();
        let ReaderQueryResultsParserOutput::Solutions(sols) = out else {
            panic!("expected solutions");
        };
        let mut c = 0usize;
        for s in sols {
            black_box(s.unwrap());
            c += 1;
        }
        c
    });
    bench("sparql-xml/fast_borrowed", sr_xml.len(), rounds, || {
        let mut c = 0usize;
        parse_sparql_xml_borrowed::<Error>(&sr_xml, |row| {
            black_box(row);
            c += 1;
            Ok(())
        })
        .unwrap();
        c
    });

    let sr_thrift = gen_sparql_thrift(40_000);
    bench(
        "sparql-thrift/fast_borrowed",
        sr_thrift.len(),
        rounds,
        || {
            let mut c = 0usize;
            parse_sparql_thrift_borrowed::<Error>(&sr_thrift, |row| {
                black_box(row);
                c += 1;
                Ok(())
            })
            .unwrap();
            c
        },
    );
}
