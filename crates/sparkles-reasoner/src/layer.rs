//! Conversion between evaluator and snapshot ids. Keep exact asserted spellings
//! apart from the products they support. A class costs one equality row.

use super::*;
use sparkles_core::store::{DerivedFacts, WriteTxn};

/// Destination of a materialization. Graph storage preserves the original
/// WAL, history and backup behavior.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Storage {
    #[default]
    Graph,
    Layer,
}

/// Internal equality implementation switch kept as a temporary compatibility bridge for
/// downstream server/HTTP/CLI callers before v1 removal. Both modes produce identical RDF answers.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Equality {
    Rules,
    Representatives,
}

impl Equality {
    #[doc(hidden)]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rules => "rules",
            Self::Representatives => "representatives",
        }
    }
}

/// Build in evaluator ids first. An admitted row covers the row buffer,
/// seven ordered keys and the temporary local-to-store id table.
pub(crate) fn collect(
    g: &graph::Graph,
    terms: &Terms,
    independent: Option<&equiv::EquivTable>,
    check: &dyn Fn() -> anyhow::Result<()>,
    mut generalized: impl FnMut([u64; 3]) -> anyhow::Result<()>,
) -> anyhow::Result<(DerivedFacts, Held)> {
    let mut f = DerivedFacts::default();
    let mut held = Held::try_new(g.budget(), 16384)?;
    let eq = independent.or_else(|| g.equiv());
    // A blank node can be equal to a property but cannot itself occupy
    // the predicate position of an RDF triple. Filter individual products
    // in that exceptional case using the engine's existing exact exporter.
    if let Some(eq) = g.equiv()
        && eq.member_count() > 0
    {
        let (roots, _charge) = eq.try_sorted_roots(g.budget())?;
        for root in roots {
            check()?;
            if eq
                .members(root)
                .is_some_and(|members| members.iter().any(|&x| terms.kind(x) != terms::Kind::Iri))
            {
                equiv::stream_derived_ids(g, None, |t| {
                    check()?;
                    if terms.valid(&t) {
                        held.try_grow(640)?;
                        f.rows.push(t);
                    } else {
                        generalized(t)?;
                    }
                    Ok(true)
                })?;
                return Ok((f, held));
            }
        }
    }
    for r in g.offset()..g.len() {
        if r % 256 == 0 {
            check()?;
        }
        if !g.alive(r) || g.flagged(r) {
            continue;
        }
        let t = g.triple(r);
        if ir::lower::is_key(t[1]) || eq.is_some_and(|e| t[1] == e.same_as_id()) {
            continue;
        }
        if !terms.valid(&t) {
            generalized(t)?;
            continue;
        }
        held.try_grow(640)?;
        f.rows.push(eq.map_or(t, |e| e.canonical(t)));
    }
    if let Some(eq) = eq.filter(|e| !e.is_empty()) {
        let same = eq.same_as_id();
        f.same_as = Some(same);
        let (roots, _charge) = eq.try_sorted_roots(g.budget())?;
        for root in roots {
            check()?;
            let members = eq.members(root).expect("plural root");
            held.try_grow(640 + members.len().saturating_mul(256))?;
            let mut class = Vec::with_capacity(members.len());
            class.push(root);
            for (i, &x) in members.iter().enumerate() {
                if i % 1024 == 0 {
                    check()?;
                }
                if x != root {
                    class.push(x);
                }
                if eq.has_self_triple(x) {
                    f.diagonal.push(x);
                }
            }
            f.classes.push(class);
            f.rows.push([root, same, root]);
        }
        let (extra, _charge) = eq.try_extra_derived_selfs(g.budget(), &|| check().is_err())?;
        for x in extra {
            if !eq.is_plural(x) {
                held.try_grow(640)?;
                f.rows.push([x, same, x]);
                f.diagonal.push(x);
            }
        }
        if !f.classes.is_empty()
            && let Some(base) = g.base()
        {
            let mut failure = None;
            base.for_each_metered(None, None, None, &mut |_| check(), |t| {
                if !t.iter().any(|&x| eq.is_plural(x)) {
                    return true;
                }
                if t[1] == same && !eq.is_plural(t[0]) {
                    return true;
                }
                if let Err(e) = held.try_grow(640) {
                    failure = Some(e);
                    return false;
                }
                f.asserted.push(t);
                // Keep every asserted exclusion, but avoid staging another
                // copy of a class diagonal or an adjacent identical product.
                // The layer builder treats canonical rows as a set.
                let row = eq.canonical(t);
                if !(row[1] == same && row[0] == row[2] && eq.is_plural(row[0]))
                    && f.rows.last() != Some(&row)
                {
                    f.rows.push(row);
                }
                true
            })?;
            if let Some(e) = failure {
                return Err(e.into());
            }
        }
    }
    check()?;
    Ok((f, held))
}

pub(crate) fn stage(
    txn: &mut WriteTxn<'_>,
    g: &graph::Graph,
    terms: &Terms,
    opts: &ReasonOptions,
    independent: Option<&equiv::EquivTable>,
    generalized: &mut FxHashSet<[u64; 3]>,
    generalized_held: &mut Held,
) -> anyhow::Result<Written> {
    // The per-round ceiling only bounds this update's additions. Check
    // surviving evaluator triples before projecting any equality products.
    if g.live() > opts.max_inferred {
        let mut retained = 0;
        for row in g.offset()..g.len() {
            if row % 256 == 0 {
                check_run_controls(opts)?;
            }
            if g.alive(row) && !g.flagged(row) && !ir::lower::is_key(g.triple(row)[1]) {
                retained += 1;
                if retained > opts.max_inferred {
                    return Err(InferredLimitExceeded {
                        limit: opts.max_inferred,
                        context: " (retained inferred triples)".into(),
                    }
                    .into());
                }
            }
        }
    }
    let (mut f, held) = collect(g, terms, independent, &|| check_run_controls(opts), |t| {
        maintain::insert_generalized(generalized, generalized_held, t)?;
        Ok(())
    })?;
    let mut stored = FxHashMap::default();
    for t in &mut f.rows {
        check_run_controls(opts)?;
        *t = store_ids(txn, terms, &mut stored, t)?.map(|x| x.0);
    }
    let mut id =
        |x: u64| -> anyhow::Result<u64> { Ok(store_ids(txn, terms, &mut stored, &[x; 3])?[0].0) };
    for x in f
        .classes
        .iter_mut()
        .flatten()
        .chain(&mut f.diagonal)
        .chain(&mut f.same_as)
    {
        check_run_controls(opts)?;
        *x = id(*x)?;
    }
    let removed = txn.base().derived_layer().map_or(0, |l| l.len());
    let inferred = txn.stage_derived(f)?;
    Ok(Written {
        added: inferred,
        removed,
        inferred,
        stored,
        generalized: generalized.len() as u64,
        change: None,
        change_triples: None,
        staging_held: Some(held),
    })
}

/// A fragment in which equality commutes with the other rule instances.
/// Application predicates have no joins on their values. Domain and range
/// can type an endpoint, but their schema predicates must not be aliased.
/// The maintained tier then needs only the original spellings. Removing a
/// bridge cannot strand a rewritten proof in it. Replaying the surviving
/// links costs one union per link, with no rule-round barrier.
pub(crate) fn independent(
    base: &facts::Base,
    opts: &ReasonOptions,
    budget: &Arc<Budget>,
) -> anyhow::Result<Option<equiv::EquivTable>> {
    let snap = &base.snap;
    let same = snap
        .lookup_iri(equiv::OWL_SAME_AS)
        .map_or(Id::UNDEF.0, |x| x.0);
    let app = |id| {
        snap.key(Id(id)).is_some_and(|k| {
            k.starts_with(b"<")
                && !k.starts_with(b"<http://www.w3.org/")
                && !k.starts_with(b"<https://www.w3.org/")
        })
    };
    let mut eq = equiv::EquivTable::new(same, true, FxHashSet::default(), budget)?;
    let mut failure = None;
    let mut poll = |_| check_run_controls(opts);
    if same != Id::UNDEF.0
        && !base.for_each_metered(None, Some(same), None, &mut poll, |[s, _, o]| {
            if !app(s) || !app(o) {
                return false;
            }
            if s == o
                && let Err(e) = eq.record_base_self(s)
            {
                failure = Some(e);
                return false;
            }
            if s != o
                && let Err(e) = eq.union(s, o)
            {
                failure = Some(e);
                return false;
            }
            true
        })?
    {
        if let Some(e) = failure {
            return Err(e.into());
        }
        return Ok(None);
    }
    let iri = |s| snap.lookup_iri(s).map(|x| x.0);
    let ty = iri(oxrdf::vocab::rdf::TYPE.as_str());
    let domain = iri(oxrdf::vocab::rdfs::DOMAIN.as_str());
    let range = iri(oxrdf::vocab::rdfs::RANGE.as_str());
    let different = iri("http://www.w3.org/2002/07/owl#differentFrom");
    let eligible = base.for_each_metered(None, None, None, &mut poll, |[s, p, o]| {
        if p == same {
            return true;
        }
        if Some(p) == domain || Some(p) == range {
            return app(s) && app(o) && !eq.is_plural(s) && !eq.is_plural(o);
        }
        if Some(p) == ty {
            return app(s) && app(o) && !eq.is_plural(o);
        }
        (app(p) || Some(p) == different)
            && app(s)
            && (app(o) || snap.term_kind(Id(o)) == sparkles_core::store::TermKind::Literal)
    })?;
    Ok(eligible.then_some(eq))
}

pub(crate) fn omit_replacement(compiled: &mut RunRules) -> anyhow::Result<()> {
    anyhow::ensure!(compiled.has_relations(), "expected the RL program");
    let rules = compiled.rules_mut();
    let before = rules.len();
    rules.retain(|r| {
        !matches!(
            r.name.as_str(),
            "eq-rep-s" | "eq-rep-p" | "eq-rep-o" | "eq-trans" | "eq-sym"
        )
    });
    anyhow::ensure!(
        before - rules.len() == 5,
        "unrecognized RL equality program"
    );
    Ok(())
}

/// General B/F maintenance may hold explicit proof spellings. Fold its
/// surviving equality edges back into classes for publication. The full
/// program must have closed under all three replacement rules first.
pub(crate) fn repack(
    graph: &graph::Graph,
    terms: &Terms,
    opts: &ReasonOptions,
) -> anyhow::Result<Option<equiv::EquivTable>> {
    let Some(same) = terms.lookup_id(&oxrdf::Term::NamedNode(oxrdf::NamedNode::new_unchecked(
        equiv::OWL_SAME_AS,
    ))) else {
        return Ok(None);
    };
    let mut eq = equiv::EquivTable::new(same, true, FxHashSet::default(), graph.budget())?;
    let mut edge = |s, o, asserted| -> anyhow::Result<bool> {
        if terms.kind(s) != terms::Kind::Iri
            || terms.kind(o) != terms::Kind::Iri
            || (s != o && (s == same || o == same))
        {
            return Ok(false);
        }
        if s != o {
            eq.union(s, o)?;
        } else if asserted {
            eq.record_base_self(s)?;
        } else {
            eq.record_derived_self_exact(s)?;
        }
        Ok(true)
    };
    if let Some(base) = graph.base() {
        let mut failure = None;
        if !base.for_each_metered(
            None,
            Some(same),
            None,
            &mut |_| check_run_controls(opts),
            |[s, _, o]| match edge(s, o, true) {
                Ok(ret) => ret,
                Err(e) => {
                    failure = Some(e);
                    false
                }
            },
        )? {
            if let Some(e) = failure {
                return Err(e);
            }
            return Ok(None);
        }
    }
    for r in graph.offset()..graph.len() {
        if r % 256 == 0 {
            check_run_controls(opts)?;
        }
        if !graph.alive(r) || graph.flagged(r) {
            continue;
        }
        let [s, p, o] = graph.triple(r);
        if p == same && !edge(s, o, false)? {
            return Ok(None);
        }
    }
    Ok(Some(eq))
}
