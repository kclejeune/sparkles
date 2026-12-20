//! The external bridge accepts a server-owned runner. The runner sees the
//! selected ontology in functional syntax without import directives, never
//! the dataset, its path, a credential or a URL to resolve.
use super::*;
use serde::Deserialize;
use serde_json::{Value, json};

/// Limits shared by the sandbox launcher and pre-spawn memory admission.
pub const EXTERNAL_DL_ADDRESS_SPACE: u64 = 1 << 30;
pub const EXTERNAL_DL_TMPFS: u64 = 64 << 20;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    format: u32,
    consistent: bool,
    axioms: Vec<String>,
    unsatisfiable: Vec<String>,
}

fn decode(bytes: &[u8]) -> Result<(Response, Vec<Axiom>)> {
    let invalid = || Error::invalid("invalid external DL response");
    let response: Response = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if response.format != 1 {
        return Err(Error::invalid("unsupported external DL response version"));
    }
    if response
        .axioms
        .len()
        .saturating_add(response.unsatisfiable.len())
        > 10000
        || (!response.consistent
            && (!response.axioms.is_empty() || !response.unsatisfiable.is_empty()))
    {
        return Err(invalid());
    }
    let mut axioms = Vec::new();
    for text in &response.axioms {
        let ax = sparkles_owl::ofn_read::parse_axiom(text, &[]).map_err(|_| invalid())?;
        if !taxonomy_axiom(&ax) {
            return Err(invalid());
        }
        sparkles_owl::validate::axiom(&ax).map_err(|_| invalid())?;
        axioms.push(ax);
    }
    for iri in &response.unsatisfiable {
        let c = sparkles_owl::Class::parse(iri).map_err(|_| invalid())?;
        axioms.push(Axiom::sub_class_of(c, sparkles_owl::Class::nothing()));
    }
    Ok((response, axioms))
}

impl Ontologies {
    /// Run the caller's isolated adapter, validate the entire reply, then use
    /// the native classifier's provenance and guarded taxonomy transaction.
    pub fn external_classification(
        &self,
        req: &OntologyRequest,
        c: &ClassifyRequest,
        opts: &QueryOptions,
        run_adapter: impl FnOnce(&[u8], &dyn Fn() -> Result<()>) -> Result<Vec<u8>>,
    ) -> Result<(Value, Option<EditOutcome>)> {
        if req.inferences
            || req.imports == ImportMode::Fetch
            || (c.target.is_some() && req.at.is_some())
        {
            return Err(Error::invalid(
                "external DL needs local asserted inputs and writes only at the head",
            ));
        }
        let opts = self.anchored(opts)?;
        let o = self.open(req, &opts)?;
        let work = working(&opts, &o);
        let renderer = sparkles_owl::ofn::Renderer::new(std::iter::empty::<(String, String)>());
        let mut input = String::from("Ontology(\n");
        let mut push = |ax: &Axiom| -> Result<()> {
            check(&opts)?;
            let room = (16usize << 20).saturating_sub(input.len() + 3);
            let text = renderer
                .axiom_bounded(ax, room)
                .ok_or_else(|| Error::invalid("external DL input exceeds 16 MiB"))?;
            work.lock().grow(128 + text.len() as u64 * 4)?;
            input.push_str(&text);
            input.push('\n');
            Ok(())
        };
        for ax in o.ontology.axiom_set() {
            push(ax)?;
        }
        if c.assertions {
            o.assertions_with_memory(&opts, Some(&work), |a, _, _| {
                if let Some(ax) = a {
                    push(&ax)?;
                }
                Ok(true)
            })?;
        }
        input.push_str(")\n");
        // Hold admission through the child lifetime, including its writable
        // filesystem and the parent's reply decoding allowance.
        work.lock()
            .grow(EXTERNAL_DL_ADDRESS_SPACE + EXTERNAL_DL_TMPFS + (32 << 20))?;
        let bytes = run_adapter(input.as_bytes(), &|| check(&opts))?;
        check(&opts)?;
        if bytes.len() > 4 << 20 {
            return Err(Error::invalid("external DL output exceeds 4 MiB"));
        }
        let (reply, axioms) = decode(&bytes)?;
        let mut body = json!({"engine":"external","commit":o.snapshot.commit,"consistent":reply.consistent,
            "axioms":reply.axioms,"unsatisfiable":reply.unsatisfiable});
        check(&opts)?;
        let written = if let Some(target) = &c.target {
            if !reply.consistent {
                return Err(Error::invalid("cannot publish an inconsistent taxonomy"));
            }
            Some(self.write_taxonomy(req, &o, axioms, target, c, &opts)?)
        } else {
            None
        };
        if let Some(e) = &written {
            body["written"] = super::super::wire::edit_body_bounded(e, &renderer, 4 << 20);
        }
        Ok((body, written))
    }
}

#[test]
fn external_reply_rejects_unknown_formats_and_non_taxonomy_output() {
    for (version, axiom, ok) in [
        (2, "SubClassOf(<urn:A> <urn:B>)", false),
        (1, "ClassAssertion(<urn:A> <urn:b>)", false),
        (1, "SubClassOf(<urn:A> <urn:B>)", true),
    ] {
        let value = json!({"format":version,"consistent":true,"axioms":[axiom],"unsatisfiable":[]});
        assert_eq!(decode(value.to_string().as_bytes()).is_ok(), ok);
    }
}

#[test]
fn adapter_receives_a_flat_ontology_and_only_valid_results_publish() {
    let ds = crate::Dataset::memory();
    ds.update("INSERT DATA { <urn:A> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:B> }")
        .unwrap();
    let commit = ds.store().snapshot().commit;
    let c = ClassifyRequest {
        target: Some(GraphRef::Named("urn:result".into())),
        ..Default::default()
    };
    let classify = |format| {
        ds.ontology().external_classification(
            &Default::default(),
            &c,
            &Default::default(),
            |input, check| {
                check()?;
                let text = std::str::from_utf8(input).unwrap();
                assert!(text.contains("SubClassOf(<urn:A> <urn:B>)"), "{text}");
                let reply = json!({
                    "format": format,
                    "consistent": true,
                    "axioms": ["SubClassOf(<urn:A> <urn:B>)"],
                    "unsatisfiable": []
                });
                Ok(reply.to_string().into_bytes())
            },
        )
    };
    assert!(classify(99).is_err());
    assert_eq!(ds.store().snapshot().commit, commit);
    let (reply, receipt) = classify(1).unwrap();
    assert_eq!(reply["commit"], commit);
    assert_eq!(
        reply["written"]["inserted"],
        receipt.as_ref().unwrap().inserted
    );
    assert!(receipt.unwrap().inserted > 0);
    assert_eq!(ds.store().snapshot().commit, commit + 1);
}

#[test]
fn external_admission_covers_the_child_and_tmpfs_before_spawn() {
    let ds = crate::Dataset::memory();
    let opts = QueryOptions {
        max_memory_bytes: Some(EXTERNAL_DL_ADDRESS_SPACE + (32 << 20)),
        ..Default::default()
    };
    let result = ds.ontology().external_classification(
        &Default::default(),
        &Default::default(),
        &opts,
        |_, _| panic!("unadmitted child"),
    );
    assert!(
        matches!(result, Err(Error::BudgetExceeded(b)) if b.requested >= EXTERNAL_DL_ADDRESS_SPACE + EXTERNAL_DL_TMPFS)
    );
}
