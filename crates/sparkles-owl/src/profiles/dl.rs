//! OWL 2 DL: the typing constraints (structural specification §5.8.1), the
//! restrictions on the reserved vocabulary (§5.1–§5.6) and the global restrictions on
//! the axiom closure (§11), with the triples a strict read cannot map.

use super::{Broken, Violation, broken, datatypes, individuals};
use crate::datatypes::Literals;
use crate::model::*;
use crate::read::{Ontology, Typing};
use crate::vocab;
use std::collections::{BTreeMap, BTreeSet};

const TYPING: &str = "OWL 2 Structural Specification §5.8.1";
const RESERVED: &str = "OWL 2 Structural Specification §5";
const GLOBAL: &str = "OWL 2 Structural Specification §11.2";
const HEADER: &str = "OWL 2 Mapping to RDF Graphs §3.1.2";
const MAPPING: &str = "OWL 2 Mapping to RDF Graphs §3";
const LITERALS: &str = "OWL 2 Structural Specification §5.7";
const RESTRICTIONS: &str = "OWL 2 Structural Specification §7.5";
const DEFINITIONS: &str = "OWL 2 Structural Specification §9.4";

/// The most unmapped triples listed one by one; the rest are counted in one violation.
const MAX_UNMAPPED: usize = 100;

type Ope = ObjectPropertyExpression;

pub(super) struct Dl {
    typing: Typing,
    /// the relation → of §11.1
    arrow: BTreeMap<Ope, BTreeSet<Ope>>,
    non_simple: BTreeSet<Ope>,
    /// chain axioms that no strict order of §11.2 can satisfy
    irregular: BTreeSet<Axiom>,
    /// how many datatype definitions each datatype has, and those defined in a cycle
    definitions: BTreeMap<String, usize>,
    cyclic: BTreeSet<String>,
    /// object property assertions between anonymous individuals, and the number of
    /// assertions linking each anonymous individual to a named one
    anon_edges: Vec<(String, String, Option<Axiom>)>,
    anon_named: BTreeMap<String, usize>,
    global: Vec<Violation>,
}

fn named_ope(p: &ObjectProperty) -> Ope {
    Ope::Property(p.clone())
}

pub(super) fn tick<E>(
    steps: &mut usize,
    stop: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    *steps = steps.wrapping_add(1);
    if (*steps & 31) == 0 {
        stop()?;
    }
    Ok(())
}

/// Two iterative DFS passes identify precisely the nontrivial strongly connected
/// components and self edges. A datatype pointing into a cycle is not cyclic.
fn cyclic_definitions<E>(
    defs: &BTreeMap<String, BTreeSet<String>>,
    steps: &mut usize,
    stop: &mut impl FnMut() -> Result<(), E>,
) -> Result<BTreeSet<String>, E> {
    let mut reverse: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut order = Vec::new();
    let mut cyclic = BTreeSet::new();
    for root in defs.keys() {
        tick(steps, stop)?;
        let mut stack = vec![(root.as_str(), false)];
        while let Some((d, done)) = stack.pop() {
            tick(steps, stop)?;
            if done {
                order.push(d);
            } else if seen.insert(d) {
                stack.push((d, true));
                for next in &defs[d] {
                    tick(steps, stop)?;
                    if next == d {
                        cyclic.insert(next.clone());
                    } else if defs.contains_key(next) {
                        reverse.entry(next).or_default().push(d);
                        stack.push((next, false));
                    }
                }
            }
        }
    }
    for root in order.into_iter().rev() {
        tick(steps, stop)?;
        if !seen.remove(root) {
            continue;
        }
        let mut stack = vec![root];
        while let Some(d) = stack.pop() {
            tick(steps, stop)?;
            if let Some(prev) = reverse.get(d) {
                for &p in prev {
                    tick(steps, stop)?;
                    if seen.remove(p) {
                        cyclic.insert(root.to_owned());
                        cyclic.insert(p.to_owned());
                        stack.push(p);
                    }
                }
            }
        }
    }
    Ok(cyclic)
}

impl Dl {
    pub(super) fn new(o: &Ontology) -> Dl {
        match Dl::new_polled(o, &mut || Ok::<(), std::convert::Infallible>(())) {
            Ok(dl) => dl,
            Err(never) => match never {},
        }
    }

    pub(super) fn new_polled<E>(
        o: &Ontology,
        stop: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Dl, E> {
        Self::build(o, stop, false)
    }

    fn build<E>(
        o: &Ontology,
        stop: &mut impl FnMut() -> Result<(), E>,
        routing: bool,
    ) -> Result<Dl, E> {
        let mut steps: usize = 0;
        stop()?;
        let mut dl = Dl {
            typing: Typing::default(),
            arrow: BTreeMap::new(),
            non_simple: BTreeSet::new(),
            irregular: BTreeSet::new(),
            definitions: BTreeMap::new(),
            cyclic: BTreeSet::new(),
            anon_edges: Vec::new(),
            anon_named: BTreeMap::new(),
            global: Vec::new(),
        };
        let mut composite: BTreeSet<Ope> = [
            named_ope(&ObjectProperty::top()),
            named_ope(&ObjectProperty::bottom()),
        ]
        .into_iter()
        .collect();
        let mut chains: Vec<(&Axiom, &Vec<Ope>, &Ope)> = Vec::new();
        let mut defs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for ax in o.axiom_set() {
            tick(&mut steps, stop)?;
            match &ax.kind {
                AxiomKind::SubObjectPropertyOf(SubObjectPropertyExpression::Expression(a), b) => {
                    dl.arrow_add(a, b)
                }
                AxiomKind::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), b)
                    if !super::axiom_exceeds_nesting(ax) =>
                {
                    if ps.len() > 1 {
                        composite.insert(b.clone());
                        composite.insert(b.inverse());
                    }
                    chains.push((ax, ps, b));
                }
                AxiomKind::EquivalentObjectProperties(ps) => {
                    // Only reachability is observable. Link every member in
                    // both directions to the first instead of forming a clique.
                    let mut members = ps.iter();
                    if let Some(a) = members.next() {
                        for b in members {
                            tick(&mut steps, stop)?;
                            dl.arrow_add(a, b);
                            dl.arrow_add(b, a);
                        }
                    }
                }
                AxiomKind::InverseObjectProperties(a, b) => {
                    dl.arrow_add(a, &b.inverse());
                    dl.arrow_add(&b.inverse(), a);
                }
                AxiomKind::SymmetricObjectProperty(a) => dl.arrow_add(a, &a.inverse()),
                AxiomKind::TransitiveObjectProperty(a) => {
                    composite.insert(a.clone());
                    composite.insert(a.inverse());
                }
                AxiomKind::DatatypeDefinition(d, _) if !super::axiom_exceeds_nesting(ax) => {
                    *dl.definitions.entry(d.as_str().to_string()).or_default() += 1;
                    // The first entity is the definition's name. A later
                    // occurrence of it in the range is a genuine self-edge.
                    let mut name = true;
                    let used = defs.entry(d.as_str().to_string()).or_default();
                    visit_axiom_entities(&ax.kind, &mut |entity| {
                        tick(&mut steps, stop)?;
                        if !name && let EntityRef::Datatype(iri) = entity {
                            used.insert(iri.to_string());
                        }
                        name = false;
                        Ok::<(), E>(())
                    })?;
                }
                _ => {}
            }
        }
        // §11.1: an expression is simple when no composite expression reaches it
        let mut stack: Vec<Ope> = composite.into_iter().collect();
        while let Some(x) = stack.pop() {
            tick(&mut steps, stop)?;
            if dl.non_simple.insert(x.clone())
                && let Some(next) = dl.arrow.get(&x)
            {
                for y in next {
                    tick(&mut steps, stop)?;
                    stack.push(y.clone());
                }
            }
        }
        stop()?;
        dl.regularity(&chains, &mut steps, stop)?;
        dl.arrow.clear();
        stop()?;
        dl.cyclic = cyclic_definitions(&defs, &mut steps, stop)?;
        // typing constraints between declarations (ordered deterministically via BTreeMap)
        let mut declared: BTreeMap<&str, crate::read::Kinds> = BTreeMap::new();
        for (k, v) in &o.typing.declared {
            tick(&mut steps, stop)?;
            declared.insert(k.as_str(), *v);
            // Streaming checks use only explicit declarations. Routing only
            // needs the ordered conflict check below.
            if !routing {
                dl.typing.declared.insert(k.clone(), *v);
            }
        }
        for (iri, kinds) in declared {
            tick(&mut steps, stop)?;
            let props: Vec<&str> = [
                EntityKind::ObjectProperty,
                EntityKind::DataProperty,
                EntityKind::AnnotationProperty,
            ]
            .into_iter()
            .filter(|k| kinds.has(*k) || crate::read::builtin_kind(iri) == Some(*k))
            .map(EntityKind::name)
            .collect();
            if props.len() > 1 {
                dl.global.push(Violation {
                    axiom: None,
                    graph: None,
                    rule: TYPING.into(),
                    message: format!("<{iri}> is declared as {}", props.join(" and ")),
                });
            }
            let class = kinds.has(EntityKind::Class)
                || crate::read::builtin_kind(iri) == Some(EntityKind::Class);
            let datatype = kinds.has(EntityKind::Datatype)
                || crate::read::builtin_kind(iri) == Some(EntityKind::Datatype);
            if class && datatype {
                dl.global.push(Violation {
                    axiom: None,
                    graph: None,
                    rule: TYPING.into(),
                    message: format!("<{iri}> is declared as Class and Datatype"),
                });
            }
        }
        if routing {
            // The router already accounted for mapping failures and ignores
            // header cardinality. It checks header literals one at a time.
            return Ok(dl);
        }
        // what a strict read refuses
        for (n, i) in o.unmapped.iter().enumerate() {
            tick(&mut steps, stop)?;
            if n == MAX_UNMAPPED {
                dl.global.push(Violation {
                    axiom: None,
                    graph: None,
                    rule: MAPPING.into(),
                    message: format!(
                        "{} more triples map to no axiom",
                        o.unmapped.len() - MAX_UNMAPPED
                    ),
                });
                break;
            }
            dl.global.push(Violation {
                axiom: None,
                graph: o.graph_of.get(*i).copied(),
                rule: MAPPING.into(),
                message: format!("the triple {} maps to no axiom", o.triples[*i]),
            });
        }
        // §3.1.2: exactly one ontology header must match
        if o.header_graph.is_none() {
            dl.global.push(Violation {
                axiom: None,
                graph: None,
                rule: HEADER.into(),
                message: "the graph has no ontology header (no node of rdf:type owl:Ontology)"
                    .into(),
            });
        }
        for d in &o.diagnostics {
            tick(&mut steps, stop)?;
            if d.code == "header" {
                dl.global.push(Violation {
                    axiom: None,
                    graph: None,
                    rule: HEADER.into(),
                    message: d.message.clone(),
                });
            }
            if d.code == "untyped" {
                dl.global.push(Violation {
                    axiom: None,
                    graph: d.triples.first().and_then(|i| o.graph_of.get(*i).copied()),
                    rule: MAPPING.into(),
                    message: d.message.clone(),
                });
            }
        }
        // the literals of the annotations of the ontology's header and of the headers of
        // the graphs it imports
        let headers = std::iter::once((o.header_graph, &o.header))
            .chain(o.other_headers.iter().map(|(g, h)| (Some(*g), h)));
        for (graph, h) in headers {
            tick(&mut steps, stop)?;
            let mut found = Vec::new();
            dl.literals(&Literals::of_annotations(&h.annotations), &mut found);
            dl.global.extend(found.into_iter().map(|b| Violation {
                axiom: None,
                graph,
                rule: b.rule.into(),
                message: b.message,
            }));
        }
        stop()?;
        Ok(dl)
    }

    fn arrow_add(&mut self, a: &Ope, b: &Ope) {
        self.arrow.entry(a.clone()).or_default().insert(b.clone());
        self.arrow
            .entry(a.inverse())
            .or_default()
            .insert(b.inverse());
    }

    /// The restriction on the property hierarchy of §11.2. Each chain member x
    /// requires x < y, with x and INV(x) sharing the same successors.
    fn regularity<E>(
        &mut self,
        chains: &[(&Axiom, &Vec<Ope>, &Ope)],
        steps: &mut usize,
        stop: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<(), E> {
        let top = named_ope(&ObjectProperty::top());
        let mut req: BTreeMap<&ObjectProperty, BTreeSet<&Ope>> = BTreeMap::new();
        let mut needs = Vec::new();
        for &(ax, ps, p) in chains {
            tick(steps, stop)?;
            let n = ps.len();
            if *p == top || n < 2 || (n == 2 && ps[0] == *p && ps[1] == *p) {
                continue;
            }
            let members = if ps[0] == *p {
                &ps[1..]
            } else if ps[n - 1] == *p {
                &ps[..n - 1]
            } else {
                &ps[..]
            };
            for x in members {
                tick(steps, stop)?;
                req.entry(x.named()).or_default().insert(p);
            }
            needs.push((ax, members));
        }
        let mut irregular = BTreeMap::new();
        for (ax, members) in needs {
            for x in members {
                tick(steps, stop)?;
                let a = x.named();
                if let Some(&bad) = irregular.get(a) {
                    if bad {
                        self.irregular.insert(ax.clone());
                        break;
                    }
                    continue;
                }
                // Each ordering root needs one union of the reachable role
                // subgraphs, even if many required successors share a tail.
                let mut reachable = BTreeSet::new();
                let mut seen = BTreeSet::new();
                let mut stack = vec![a];
                let mut bad = false;
                'order: while let Some(name) = stack.pop() {
                    tick(steps, stop)?;
                    if let Some(next) = req.get(name) {
                        for &z in next {
                            tick(steps, stop)?;
                            if seen.insert(z) {
                                if super::walk_roles(
                                    &self.arrow,
                                    z,
                                    &mut reachable,
                                    steps,
                                    stop,
                                    |y| y.named() == a,
                                )? {
                                    bad = true;
                                    break 'order;
                                }
                                stack.push(z.named());
                            }
                        }
                    }
                }
                irregular.insert(a, bad);
                if bad {
                    self.irregular.insert(ax.clone());
                    break;
                }
            }
        }
        Ok(())
    }

    fn simple(&self, p: &Ope, what: &str, out: &mut Vec<Broken>) {
        if self.non_simple.contains(p) {
            out.push(broken(
                GLOBAL,
                format!(
                    "{} is not a simple property and cannot be used in {what}",
                    crate::ofn::Renderer::default().ope(p)
                ),
            ));
        }
    }

    /// Walk in structural order so simple-property diagnostics remain stable.
    /// The anonymous-value diagnostic is emitted later, once per axiom.
    fn check_expression<E>(
        &self,
        root: &ClassExpression,
        out: &mut Vec<Broken>,
        steps: &mut usize,
        stop: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        use ClassExpression as C;
        let mut stack = vec![root];
        let mut anonymous = false;
        while let Some(c) = stack.pop() {
            tick(steps, stop)?;
            match c {
                C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
                    for child in cs.iter().rev() {
                        tick(steps, stop)?;
                        stack.push(child);
                    }
                }
                C::ObjectComplementOf(c)
                | C::ObjectSomeValuesFrom(_, c)
                | C::ObjectAllValuesFrom(_, c) => stack.push(c),
                C::ObjectMinCardinality(_, p, f)
                | C::ObjectMaxCardinality(_, p, f)
                | C::ObjectExactCardinality(_, p, f) => {
                    self.simple(p, c.type_name(), out);
                    if let Some(f) = f {
                        stack.push(f);
                    }
                }
                C::ObjectHasSelf(p) => self.simple(p, "ObjectHasSelf", out),
                C::ObjectOneOf(is) => {
                    for i in is {
                        tick(steps, stop)?;
                        anonymous |= matches!(i, Individual::Anonymous(_));
                    }
                }
                C::ObjectHasValue(_, Individual::Anonymous(_)) => anonymous = true,
                _ => {}
            }
        }
        Ok(anonymous)
    }

    fn class_expressions(ax: &AxiomKind) -> Vec<&ClassExpression> {
        use AxiomKind as K;
        match ax {
            K::SubClassOf(a, b) => vec![a, b],
            K::EquivalentClasses(cs) => cs.iter().collect(),
            K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => cs.iter().collect(),
            K::ObjectPropertyDomain(_, c)
            | K::ObjectPropertyRange(_, c)
            | K::DataPropertyDomain(_, c)
            | K::HasKey(c, _, _)
            | K::ClassAssertion(c, _) => vec![c],
            _ => Vec::new(),
        }
    }

    /// The lexical forms of literals (§5.7), the facet pairs of datatype restrictions
    /// (§7.5) and the use of defined datatypes in either (§9.4). A literal whose
    /// datatype is outside the OWL 2 datatype map and is not defined has no known lexical
    /// space; the datatype check reports that datatype instead.
    fn literals(&self, lits: &Literals<'_>, out: &mut Vec<Broken>) {
        let r = crate::ofn::Renderer::new(Vec::<(String, String)>::new());
        for (l, _annotation) in &lits.literals {
            let dt = l.datatype();
            if self.definitions.contains_key(dt) && !vocab::is_builtin_datatype(dt) {
                out.push(broken(
                    DEFINITIONS,
                    format!(
                        "the literal {} has the datatype <{dt}>, which a datatype definition defines and which therefore has no lexical forms",
                        r.literal(l)
                    ),
                ));
            } else if crate::datatypes::lexical(dt, l.value()) == Some(false) {
                out.push(broken(
                    LITERALS,
                    format!(
                        "the lexical form of {} is not in the lexical space of <{dt}>",
                        r.literal(l)
                    ),
                ));
            }
        }
        for (d, f) in &lits.restrictions {
            let d = d.as_str();
            if self.definitions.contains_key(d) && !vocab::is_builtin_datatype(d) {
                out.push(broken(
                    DEFINITIONS,
                    format!("the datatype <{d}> is defined by a datatype definition, so it supports no facets and cannot be restricted"),
                ));
            } else if let Some(m) = crate::datatypes::facet_problem(d, f.facet.as_str(), &f.value) {
                out.push(broken(RESTRICTIONS, m));
            }
        }
    }

    pub(super) fn axiom(&mut self, ax: &Axiom) -> Vec<Broken> {
        self.axiom_polled(ax, &mut || Ok::<_, std::convert::Infallible>(()))
            .unwrap()
    }

    pub(super) fn axiom_polled<E>(
        &mut self,
        ax: &Axiom,
        stop: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Vec<Broken>, E> {
        use AxiomKind as K;
        let mut steps = 0;
        let mut out = Vec::new();
        // typing constraints and the reserved vocabulary
        let sig = ax.signature();
        for e in &sig {
            tick(&mut steps, stop)?;
            let i = e.iri().as_str();
            let declared =
                matches!(e, Entity::NamedIndividual(_)) || self.typing.is_declared(i, e.kind());
            if !declared {
                out.push(broken(
                    TYPING,
                    format!("<{i}> is used as {} without a declaration", e.kind().name()),
                ));
            }
            if reserved_violation(i, e.kind()) {
                out.push(broken(
                    RESERVED,
                    format!(
                        "<{i}> is in the reserved vocabulary and cannot identify a {}",
                        e.kind().name()
                    ),
                ));
            }
        }
        // owl:topDataProperty only as the superproperty of SubDataPropertyOf
        let top_data = DataProperty::top();
        if sig.contains(&Entity::DataProperty(top_data.clone()))
            && !matches!(&ax.kind, K::SubDataPropertyOf(a, b) if *b == top_data && *a != top_data)
            && !matches!(&ax.kind, K::Declaration(_))
        {
            out.push(broken(
                GLOBAL,
                "owl:topDataProperty may occur only as the superproperty of SubDataPropertyOf",
            ));
        }
        // datatypes: built in, or defined by exactly one definition, without cycles
        for d in datatypes(&ax.kind) {
            let n = self.definitions.get(&d).copied().unwrap_or(0);
            if vocab::is_builtin_datatype(&d) {
                if n > 0 && matches!(&ax.kind, K::DatatypeDefinition(x, _) if x.as_str() == d) {
                    out.push(broken(
                        GLOBAL,
                        format!("the datatype definition redefines the built-in <{d}>"),
                    ));
                }
            } else if n != 1 {
                out.push(broken(
                    GLOBAL,
                    if n == 0 {
                        format!("the datatype <{d}> is neither built in nor defined by a datatype definition")
                    } else {
                        format!("the datatype <{d}> has {n} datatype definitions")
                    },
                ));
            }
        }
        if let K::DatatypeDefinition(d, _) = &ax.kind
            && self.cyclic.contains(d.as_str())
        {
            out.push(broken(
                GLOBAL,
                format!("the definition of <{}> is cyclic", d.as_str()),
            ));
        }
        // literals and facets
        self.literals(&Literals::of(ax), &mut out);
        // simple properties
        let mut anonymous_value = false;
        for c in Self::class_expressions(&ax.kind) {
            anonymous_value |= self.check_expression(c, &mut out, &mut steps, stop)?;
        }
        match &ax.kind {
            K::FunctionalObjectProperty(p) => self.simple(p, "FunctionalObjectProperty", &mut out),
            K::InverseFunctionalObjectProperty(p) => {
                self.simple(p, "InverseFunctionalObjectProperty", &mut out)
            }
            K::IrreflexiveObjectProperty(p) => {
                self.simple(p, "IrreflexiveObjectProperty", &mut out)
            }
            K::AsymmetricObjectProperty(p) => self.simple(p, "AsymmetricObjectProperty", &mut out),
            K::DisjointObjectProperties(ps) => {
                for p in ps {
                    self.simple(p, "DisjointObjectProperties", &mut out);
                }
            }
            K::DlSafeRule(rule) if !rule.is_dl_safe() => {
                out.push(broken(GLOBAL, "SWRL rule is not DL-safe"));
            }
            _ => {}
        }
        if self.irregular.contains(ax) {
            out.push(broken(
                GLOBAL,
                "the property chain makes the property hierarchy irregular: no strict order of the properties satisfies it",
            ));
        }
        // anonymous individuals
        if matches!(
            &ax.kind,
            K::SameIndividual(_)
                | K::DifferentIndividuals(_)
                | K::NegativeObjectPropertyAssertion(..)
                | K::NegativeDataPropertyAssertion(..)
        ) && individuals(&ax.kind)
            .iter()
            .any(|i| matches!(i, Individual::Anonymous(_)))
        {
            out.push(broken(
                GLOBAL,
                format!(
                    "anonymous individuals cannot occur in {}",
                    ax.axiom_type().name()
                ),
            ));
        }
        if anonymous_value {
            out.push(broken(
                GLOBAL,
                "anonymous individuals cannot occur in ObjectOneOf or ObjectHasValue",
            ));
        }
        if let K::ObjectPropertyAssertion(_, a, b) = &ax.kind {
            match (a, b) {
                (Individual::Anonymous(x), Individual::Anonymous(y)) => {
                    let (x, y) = (x.label().to_string(), y.label().to_string());
                    self.anon_named.entry(x.clone()).or_default();
                    self.anon_named.entry(y.clone()).or_default();
                    self.anon_edges.push((x, y, Some(ax.clone())));
                }
                (Individual::Anonymous(x), Individual::Named(_))
                | (Individual::Named(_), Individual::Anonymous(x)) => {
                    *self.anon_named.entry(x.label().to_string()).or_default() += 1;
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// The restrictions of the whole ontology, once every axiom was seen.
    pub(super) fn finish(&mut self) -> Vec<Violation> {
        match self.finish_polled(&mut || Ok::<(), std::convert::Infallible>(())) {
            Ok(out) => out,
            Err(never) => match never {},
        }
    }

    pub(super) fn finish_polled<E>(
        &mut self,
        stop: &mut impl FnMut() -> Result<(), E>,
    ) -> Result<Vec<Violation>, E> {
        let mut steps: usize = 0;
        let mut out = std::mem::take(&mut self.global);
        // the anonymous individual graph must be a forest of trees with one root each
        let nodes: Vec<String> = self.anon_named.keys().cloned().collect();
        let mut index: BTreeMap<&str, usize> = BTreeMap::new();
        for (i, n) in nodes.iter().enumerate() {
            tick(&mut steps, stop)?;
            index.insert(n.as_str(), i);
        }
        let mut parent: Vec<usize> = (0..nodes.len()).collect();
        fn find(p: &mut [usize], mut x: usize) -> usize {
            while p[x] != x {
                p[x] = p[p[x]];
                x = p[x];
            }
            x
        }
        for (x, y, ax) in &self.anon_edges {
            tick(&mut steps, stop)?;
            let (a, b) = (
                find(&mut parent, index[x.as_str()]),
                find(&mut parent, index[y.as_str()]),
            );
            if a == b {
                out.push(Violation {
                    axiom: ax.clone(),
                    graph: None,
                    rule: GLOBAL.into(),
                    message: format!(
                        "the assertions between anonymous individuals _:{x} and _:{y} do not form a tree"
                    ),
                });
            } else {
                parent[a] = b;
            }
        }
        let mut roots: BTreeMap<usize, bool> = BTreeMap::new();
        for (n, name) in nodes.iter().enumerate() {
            tick(&mut steps, stop)?;
            let r = find(&mut parent, n);
            let ok = self.anon_named.get(name).copied().unwrap_or(0) <= 1;
            *roots.entry(r).or_default() |= ok;
        }
        for (r, ok) in roots {
            tick(&mut steps, stop)?;
            if !ok {
                out.push(Violation {
                    axiom: None,
                    graph: None,
                    rule: GLOBAL.into(),
                    message: format!(
                        "every anonymous individual connected to _:{} is linked to more than one named individual",
                        nodes[r]
                    ),
                });
            }
        }
        stop()?;
        Ok(out)
    }
}

fn reserved_violation(i: &str, kind: EntityKind) -> bool {
    vocab::is_reserved(i)
        && !match kind {
            EntityKind::Class => i == vocab::OWL_THING || i == vocab::OWL_NOTHING,
            EntityKind::Datatype => vocab::is_builtin_datatype(i),
            EntityKind::ObjectProperty => {
                i == vocab::OWL_TOP_OBJECT_PROPERTY || i == vocab::OWL_BOTTOM_OBJECT_PROPERTY
            }
            EntityKind::DataProperty => {
                i == vocab::OWL_TOP_DATA_PROPERTY || i == vocab::OWL_BOTTOM_DATA_PROPERTY
            }
            EntityKind::AnnotationProperty => vocab::is_builtin_annotation_property(i),
            EntityKind::NamedIndividual => false,
        }
}

/// Global restrictions remaining after every axiom has passed the QL grammar.
/// Anonymous individuals, chains, cardinalities, self restrictions, SWRL and
/// facets have already failed there. Unmapped triples and missing declarations
/// are handled by the caller's lenient recovery. No diagnostic list is needed.
pub fn ql_global_violation<E>(
    o: &Ontology,
    stop: impl FnMut() -> Result<(), E>,
    mut admit: impl FnMut(usize) -> Result<(), E>,
) -> Result<bool, E> {
    let admit = std::cell::RefCell::new(&mut admit);
    ql_global_violation_with_scratch(
        o,
        stop,
        |bytes| (admit.borrow_mut())(bytes),
        |bytes| (admit.borrow_mut())(bytes),
    )
}

/// As [`ql_global_violation`], with an admission guard scoped to one literal's scratch.
pub fn ql_global_violation_with_scratch<E, H>(
    o: &Ontology,
    mut stop: impl FnMut() -> Result<(), E>,
    mut admit: impl FnMut(usize) -> Result<(), E>,
    mut admit_scratch: impl FnMut(usize) -> Result<H, E>,
) -> Result<bool, E> {
    let mut steps = 0;
    for iri in o.typing.declared.keys() {
        tick(&mut steps, &mut stop)?;
        // Ordered declaration table and up to two conflicting-kind messages.
        admit(1024usize.saturating_add(iri.len().saturating_mul(4)))?;
    }
    // Admit property graph nodes, inverse edges, datatype dependencies and
    // traversal stacks before building them. Ordinary class lists need none.
    for ax in o.axiom_set() {
        tick(&mut steps, &mut stop)?;
        if super::axiom_exceeds_nesting(ax) {
            return Ok(true);
        }
        visit_axiom_entities(&ax.kind, &mut |e| {
            tick(&mut steps, &mut stop)?;
            match e {
                EntityRef::ObjectProperty(p) => {
                    admit(4096usize.saturating_add(p.as_str().len().saturating_mul(16)))?
                }
                EntityRef::Datatype(d) => {
                    admit(1024usize.saturating_add(d.len().saturating_mul(4)))?
                }
                _ => {}
            }
            Ok::<(), E>(())
        })?;
    }
    let dl = Dl::build(o, &mut stop, true)?;
    if !dl.global.is_empty() || !dl.cyclic.is_empty() {
        return Ok(true);
    }

    fn bad_literal<E, H>(
        dl: &Dl,
        l: &Literal,
        stop: &mut impl FnMut() -> Result<(), E>,
        admit_scratch: &mut impl FnMut(usize) -> Result<H, E>,
    ) -> Result<bool, E> {
        let d = l.datatype();
        if dl.definitions.contains_key(d) && !vocab::is_builtin_datatype(d) {
            return Ok(true);
        }
        if d == vocab::RDF_XML_LITERAL {
            use sparkles_ontology::xml_literal::{lexical_checked, lexical_scratch_checked};
            let mut work = |_| stop();
            let bytes = lexical_scratch_checked(l.value(), &mut work)?;
            let _scratch = admit_scratch(bytes)?;
            return lexical_checked(l.value(), &mut work).map(|valid| !valid);
        }
        Ok(crate::datatypes::lexical(d, l.value()) == Some(false))
    }
    fn annotations<E, H>(
        dl: &Dl,
        set: &BTreeSet<Annotation>,
        header: bool,
        steps: &mut usize,
        stop: &mut impl FnMut() -> Result<(), E>,
        admit_scratch: &mut impl FnMut(usize) -> Result<H, E>,
    ) -> Result<bool, E> {
        for a in set {
            tick(steps, stop)?;
            if !header && reserved_violation(a.property.as_str(), EntityKind::AnnotationProperty) {
                return Ok(true);
            }
            if let AnnotationValue::Literal(l) = &a.value
                && (bad_literal(dl, l, stop, admit_scratch)?
                    || (!header
                        && l.language().is_none()
                        && reserved_violation(l.datatype(), EntityKind::Datatype)))
            {
                return Ok(true);
            }
            if annotations(dl, &a.annotations, header, steps, stop, admit_scratch)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    for h in std::iter::once(&o.header).chain(o.other_headers.iter().map(|(_, h)| h)) {
        tick(&mut steps, &mut stop)?;
        if annotations(
            &dl,
            &h.annotations,
            true,
            &mut steps,
            &mut stop,
            &mut admit_scratch,
        )? {
            return Ok(true);
        }
    }
    use AxiomKind as K;
    for ax in o.axiom_set() {
        tick(&mut steps, &mut stop)?;
        let declaration = matches!(ax.kind, K::Declaration(_));
        let mut bad = false;
        visit_axiom_entities(&ax.kind, &mut |e| {
            tick(&mut steps, &mut stop)?;
            bad |= match e {
                EntityRef::Class(c) => reserved_violation(c.as_str(), EntityKind::Class),
                EntityRef::ObjectProperty(p) => {
                    reserved_violation(p.as_str(), EntityKind::ObjectProperty)
                }
                EntityRef::DataProperty(p) => {
                    reserved_violation(p.as_str(), EntityKind::DataProperty)
                        || (!declaration
                            && p.as_str() == vocab::OWL_TOP_DATA_PROPERTY
                            && !matches!(&ax.kind, K::SubDataPropertyOf(a, b) if a != b && b.as_str() == vocab::OWL_TOP_DATA_PROPERTY))
                }
                EntityRef::Datatype(d) => {
                    reserved_violation(d, EntityKind::Datatype)
                        || (!declaration
                            && !vocab::is_builtin_datatype(d)
                            && dl.definitions.get(d) != Some(&1))
                }
                EntityRef::AnnotationProperty(p) => {
                    reserved_violation(p.as_str(), EntityKind::AnnotationProperty)
                }
                EntityRef::NamedIndividual(i) => {
                    reserved_violation(i.as_str(), EntityKind::NamedIndividual)
                }
                _ => false,
            };
            Ok::<(), E>(())
        })?;
        if bad
            || annotations(
                &dl,
                &ax.annotations,
                false,
                &mut steps,
                &mut stop,
                &mut admit_scratch,
            )?
        {
            return Ok(true);
        }
        match &ax.kind {
            K::DatatypeDefinition(d, _) if vocab::is_builtin_datatype(d.as_str()) => {
                return Ok(true);
            }
            K::DataPropertyAssertion(_, _, l)
            | K::AnnotationAssertion(_, _, AnnotationValue::Literal(l))
                if bad_literal(&dl, l, &mut stop, &mut admit_scratch)? =>
            {
                return Ok(true);
            }
            K::AsymmetricObjectProperty(p) if dl.non_simple.contains(p) => return Ok(true),
            K::DisjointObjectProperties(ps) => {
                for p in ps {
                    tick(&mut steps, &mut stop)?;
                    if dl.non_simple.contains(p) {
                        return Ok(true);
                    }
                }
            }
            _ => {}
        }
    }
    stop()?;
    Ok(false)
}

#[cfg(test)]
mod regularity_tests {
    use super::*;

    #[test]
    fn routing_matches_filtered_ql_report_for_grammar_valid_axioms() {
        use crate::profiles::{Profile, axiom_violations, visit_violations_polled};
        let top = DataProperty::new(vocab::OWL_TOP_DATA_PROPERTY);
        let p = DataProperty::new("urn:p");
        let d = Datatype::new("urn:d");
        for (ax, expected) in [
            (
                Axiom::disjoint_classes(
                    ["urn:c", "urn:d"].map(|c| ClassExpression::Class(Class::new(c))),
                ),
                false,
            ),
            (
                Axiom::disjoint_classes(
                    ["urn:c", "http://www.w3.org/2002/07/owl#sameAs"]
                        .map(|c| ClassExpression::Class(Class::new(c))),
                ),
                true,
            ),
            (
                Axiom::new(AxiomKind::SubDataPropertyOf(p.clone(), top.clone())),
                false,
            ),
            (Axiom::new(AxiomKind::SubDataPropertyOf(top, p)), true),
            (
                Axiom::new(AxiomKind::AsymmetricObjectProperty(Ope::Property(
                    ObjectProperty::top(),
                ))),
                true,
            ),
            (
                Axiom::new(AxiomKind::DatatypeDefinition(
                    d.clone(),
                    DataRange::Datatype(d),
                )),
                true,
            ),
        ] {
            assert!(axiom_violations(&ax, Profile::Ql).is_empty());
            let mut o = Ontology::default();
            o.axioms.insert(ax, Vec::new());
            let mut blocked = false;
            visit_violations_polled(
                &o,
                Profile::Ql,
                || Ok::<(), ()>(()),
                |rule, axiom, _| {
                    blocked |=
                        rule != HEADER && rule != MAPPING && !(rule == TYPING && axiom.is_some());
                    Ok(true)
                },
            )
            .unwrap();
            assert_eq!(blocked, expected, "{:?}", o.axioms.keys().next());
            assert_eq!(
                ql_global_violation(&o, || Ok::<(), ()>(()), |_| Ok(())).unwrap(),
                blocked
            );
        }
    }

    #[test]
    fn cancellation_inside_chain_order_and_property_reachability() {
        let prop = |i| Ope::Property(ObjectProperty::new(format!("urn:p{i}")));
        let axioms: Vec<_> = (0..64)
            .map(|i| {
                Axiom::new(AxiomKind::SubObjectPropertyOf(
                    SubObjectPropertyExpression::Chain(vec![prop(i), prop(100)]),
                    prop(i + 1),
                ))
            })
            .collect();
        let chains: Vec<_> = axioms
            .iter()
            .map(|ax| {
                let AxiomKind::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), p) =
                    &ax.kind
                else {
                    unreachable!()
                };
                (ax, ps, p)
            })
            .collect();
        let mut dl = Dl::new(&Ontology::default());
        let mut steps = 0;
        let mut polls = 0;
        // Each chain consumes three ticks to build the ordering. Cancel one
        // interval into the first long walk, before any outer iteration ends.
        let result = dl.regularity(&chains, &mut steps, &mut || {
            polls += 1;
            if polls == 7 { Err("order") } else { Ok(()) }
        });
        assert_eq!(result, Err("order"));
        assert_eq!(steps, 3 * chains.len() + 32);
        for i in 0..128 {
            dl.arrow_add(&prop(i), &prop(i + 1));
        }
        let mut steps = 0;
        assert_eq!(
            super::super::walk_roles(
                &dl.arrow,
                &prop(0),
                &mut BTreeSet::new(),
                &mut steps,
                &mut || Err("reach"),
                |_| false
            ),
            Err("reach")
        );
        assert_eq!(steps, 32);
    }
}
