use super::*;

fn parse_evidence_json<'a, T: serde::Deserialize<'a>>(args: &'a str) -> sparkles::Result<T> {
    serde_json::from_str(args).map_err(|e| EngineError::invalid(e.to_string()))
}

fn de_bounded_strings<'de, const MAX: usize, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<String>, D::Error> {
    struct Visitor<const M: usize>;
    impl<'de, const M: usize> serde::de::Visitor<'de> for Visitor<M> {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "an array of at most {M} strings")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(M));
            loop {
                if out.len() == M {
                    if seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                        return Err(serde::de::Error::custom(format!(
                            "array exceeds the maximum of {M} entries"
                        )));
                    }
                    break;
                }
                match seq.next_element::<String>()? {
                    Some(item) => out.push(item),
                    None => break,
                }
            }
            Ok(out)
        }
    }
    deserializer.deserialize_seq(Visitor::<MAX>)
}

fn de_opt_limit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<usize>, D::Error> {
    struct Visitor;
    impl serde::de::Visitor<'_> for Visitor {
        type Value = Option<usize>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an optional unsigned integer")
        }
        fn visit_none<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_u64<E: serde::de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
            usize::try_from(v)
                .map(Some)
                .map_err(|_| E::custom("limit is too large"))
        }
        fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
            let n: u64 = v
                .parse()
                .map_err(|_| E::custom("limit must be an unsigned integer"))?;
            usize::try_from(n)
                .map(Some)
                .map_err(|_| E::custom("limit is too large"))
        }
    }
    deserializer.deserialize_any(Visitor)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceDetachArgs {
    graph: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceHoldsArgs {
    on_branch: Option<String>,
    after: Option<String>,
    #[serde(default, deserialize_with = "de_opt_limit")]
    limit: Option<usize>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceReleaseHoldArgs {
    id: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceResolveEnvelope<'a> {
    branch: Option<String>,
    #[serde(borrow)]
    request: Option<&'a serde_json::value::RawValue>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceWriteEnvelope<'a> {
    branch: Option<String>,
    principal: Option<String>,
    author: Option<String>,
    #[serde(borrow)]
    request: Option<&'a serde_json::value::RawValue>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceClaimStatesArgs {
    branch: Option<String>,
    at: Option<String>,
    policy: String,
    #[serde(deserialize_with = "de_bounded_strings::<{ sparkles::evidence::MAX_CLAIMS }, _>")]
    claims: Vec<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceResolveEntitiesArgs {
    branch: Option<String>,
    policy: String,
    #[serde(deserialize_with = "de_bounded_strings::<{ sparkles::evidence::MAX_RESOLVE }, _>")]
    entities: Vec<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceFindDependentsArgs {
    branch: Option<String>,
    #[serde(deserialize_with = "de_bounded_strings::<{ sparkles::evidence::MAX_CHANGED }, _>")]
    changed: Vec<String>,
    #[serde(default)]
    transitive: bool,
}

/// Evidence administration operations, reading raw JSON slices and bounded lists directly
/// without building intermediate `serde_json::Value` trees.
pub(super) fn run_evidence(
    ds: &Dataset,
    op: &str,
    args: &str,
    ctl: &sparkles::task::Control,
) -> sparkles::Result<(Value, Option<sparkles::access::Reservation>)> {
    let result = match op {
        "evidence.settings" => sparkles::evidence::binding::settings(ds)?,
        "evidence.configure" => sparkles::evidence::binding::configure(ds, args.as_bytes(), ctl)?,
        "evidence.detach" => {
            let req: EvidenceDetachArgs = parse_evidence_json(args)?;
            sparkles::evidence::binding::detach(ds, &req.graph)?
        }
        "evidence.holds" => {
            let req: EvidenceHoldsArgs = parse_evidence_json(args)?;
            sparkles::evidence::binding::holds(
                ds,
                req.on_branch.as_deref(),
                req.after.as_deref(),
                req.limit,
            )?
        }
        "evidence.acquireHold" => {
            sparkles::evidence::binding::acquire_hold_bytes(ds, args.as_bytes())?
        }
        "evidence.releaseHold" => {
            let req: EvidenceReleaseHoldArgs = parse_evidence_json(args)?;
            Value::Bool(sparkles::evidence::binding::release_hold(ds, &req.id)?)
        }
        "evidence.resolve" | "evidence.projectValidity" => {
            let env: EvidenceResolveEnvelope<'_> = parse_evidence_json(args)?;
            let req = env
                .request
                .ok_or_else(|| EngineError::invalid("request is required"))?;
            let bytes = req.get().as_bytes();
            if op == "evidence.projectValidity" {
                let (value, credit) = sparkles::evidence::binding::project_validity_bytes(
                    ds,
                    env.branch.as_deref(),
                    bytes,
                    ctl,
                )?;
                return Ok((value, Some(credit)));
            }
            sparkles::evidence::binding::resolve_bytes(ds, env.branch.as_deref(), bytes, ctl)?
        }
        "evidence.propose" => {
            let env: EvidenceWriteEnvelope<'_> = parse_evidence_json(args)?;
            let req = env
                .request
                .ok_or_else(|| EngineError::invalid("request is required"))?;
            sparkles::evidence::binding::propose_bytes(
                ds,
                env.branch.as_deref(),
                env.principal.as_deref(),
                env.author.as_deref(),
                req.get().as_bytes(),
                ctl,
            )?
        }
        "evidence.review" => {
            let env: EvidenceWriteEnvelope<'_> = parse_evidence_json(args)?;
            let req = env
                .request
                .ok_or_else(|| EngineError::invalid("request is required"))?;
            sparkles::evidence::binding::review_bytes(
                ds,
                env.branch.as_deref(),
                env.principal.as_deref(),
                env.author.as_deref(),
                req.get().as_bytes(),
                ctl,
            )?
        }
        "evidence.withdraw" => {
            let env: EvidenceWriteEnvelope<'_> = parse_evidence_json(args)?;
            let req = env
                .request
                .ok_or_else(|| EngineError::invalid("request is required"))?;
            sparkles::evidence::binding::withdraw_bytes(
                ds,
                env.branch.as_deref(),
                env.principal.as_deref(),
                env.author.as_deref(),
                req.get().as_bytes(),
                ctl,
            )?
        }
        "evidence.claimStates" => {
            let req: EvidenceClaimStatesArgs = parse_evidence_json(args)?;
            sparkles::evidence::binding::claim_states(
                ds,
                req.branch.as_deref(),
                req.at.as_deref(),
                &req.policy,
                &req.claims,
                ctl,
            )?
        }
        "evidence.resolveEntities" => {
            let req: EvidenceResolveEntitiesArgs = parse_evidence_json(args)?;
            sparkles::evidence::binding::resolve_entities(
                ds,
                req.branch.as_deref(),
                &req.policy,
                &req.entities,
                ctl,
            )?
        }
        "evidence.findDependents" => {
            let req: EvidenceFindDependentsArgs = parse_evidence_json(args)?;
            sparkles::evidence::binding::find_dependents(
                ds,
                req.branch.as_deref(),
                &req.changed,
                req.transitive,
                ctl,
            )?
        }
        _ => {
            return Err(EngineError::unsupported(format!(
                "unknown or disabled administration operation {op}"
            )));
        }
    };
    Ok((result, None))
}
