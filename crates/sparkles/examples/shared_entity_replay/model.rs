//! Private typed comparison values and bounded supplied RDF/source delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Comparison {
    pub profile_version: u32,
    pub scope: String,
    pub input_ids: Vec<String>,
    pub assignments: Vec<Assignment>,
    pub conflicts: Vec<Conflict>,
    pub unknowns: Vec<Unknown>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Resolved,
    Unresolved,
}
impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Resolved => "resolved",
            Self::Unresolved => "unresolved",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Assignment {
    pub entity: String,
    pub status: Status,
    pub representative: Option<String>,
    pub decisions: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ConflictCode {
    Decision,
    Distinct,
    Kind,
}
impl ConflictCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Decision => "decision-conflict",
            Self::Distinct => "distinct-conflict",
            Self::Kind => "kind-conflict",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Conflict {
    pub code: ConflictCode,
    pub entities: Vec<String>,
    pub decisions: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum UnknownCode {
    PossibleMatch,
    UnavailableInput,
}
impl UnknownCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PossibleMatch => "possible-match",
            Self::UnavailableInput => "unavailable-input",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unknown {
    pub record: String,
    pub code: UnknownCode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    UnsupportedProfile,
    UnsupportedExtension,
    UnknownControlField,
    ImmutableRecordConflict,
    SourceDigestMismatch,
    ScopeMismatch,
    DecisionCycle,
    IncompleteInput,
    InvalidDomainRecord,
    UnresolvedReference,
    ReplayLimit,
    ReplayCancelled,
}
impl Failure {
    pub fn code(self) -> &'static str {
        match self {
            Self::UnsupportedProfile => "unsupported-profile",
            Self::UnsupportedExtension => "unsupported-extension",
            Self::UnknownControlField => "unknown-control-field",
            Self::ImmutableRecordConflict => "immutable-record-conflict",
            Self::SourceDigestMismatch => "source-digest-mismatch",
            Self::ScopeMismatch => "scope-mismatch",
            Self::DecisionCycle => "decision-cycle",
            Self::IncompleteInput => "incomplete-input",
            Self::InvalidDomainRecord => "invalid-domain-record",
            Self::UnresolvedReference => "unresolved-reference",
            Self::ReplayLimit => "replay-limit",
            Self::ReplayCancelled => "replay-cancelled",
        }
    }
}

/// A lower output cap for the private encoder, not the complete operation-memory budget.
#[derive(Clone, Copy)]
pub(crate) struct OutputLimit(pub usize);
pub(crate) const MAX_OUTPUT_BYTES: usize = 256 * 1024 * 1024;

pub(crate) const SR: &str = "urn:x-sparkles:representation:";
pub(crate) const EV: &str = "urn:x-sparkles:evidence:";
const DESCRIPTION_FIELDS: &[&str] = &["selection", "sourceRevision", "describes"];
pub(crate) const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
pub(crate) const PROV_REVISION: &str = "http://www.w3.org/ns/prov#wasRevisionOf";
pub(crate) type ReplayResult<T> = std::result::Result<T, Failure>;

/// Caller caps can only lower the reference-tool limits. No engine limit changes.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub decoded: usize,
    pub memory: usize,
    pub source: usize,
    pub entities: usize,
    pub descriptions: usize,
    pub claims: usize,
    pub decisions: usize,
    pub relations: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            decoded: 64 << 20,
            memory: 256 << 20,
            source: 16 << 20,
            entities: 10_000,
            descriptions: 20_000,
            claims: 50_000,
            decisions: 20_000,
            relations: 50_000,
        }
    }
}

pub(crate) struct Operation<'a> {
    pub control: &'a sparkles::task::Control,
    pub limits: Limits,
    used: std::rc::Rc<std::cell::Cell<usize>>,
    decoded: std::cell::Cell<usize>,
}
pub(crate) struct Charge {
    used: std::rc::Rc<std::cell::Cell<usize>>,
    bytes: usize,
}
impl Drop for Charge {
    fn drop(&mut self) {
        self.used.set(self.used.get() - self.bytes);
    }
}
impl<'a> Operation<'a> {
    pub fn new(control: &'a sparkles::task::Control, limits: Limits) -> ReplayResult<Self> {
        let max = Limits::default();
        if limits.decoded > max.decoded
            || limits.memory > max.memory
            || limits.source > max.source
            || limits.entities > max.entities
            || limits.descriptions > max.descriptions
            || limits.claims > max.claims
            || limits.decisions > max.decisions
            || limits.relations > max.relations
        {
            return Err(Failure::ReplayLimit);
        }
        let result = Self {
            control,
            limits,
            used: Default::default(),
            decoded: Default::default(),
        };
        result.check()?;
        Ok(result)
    }
    pub fn check(&self) -> ReplayResult<()> {
        self.control.check().map_err(|_| Failure::ReplayCancelled)
    }
    pub fn charge(&self, bytes: usize) -> ReplayResult<Charge> {
        self.check()?;
        let next = self
            .used
            .get()
            .checked_add(bytes)
            .ok_or(Failure::ReplayLimit)?;
        if next > self.limits.memory {
            return Err(Failure::ReplayLimit);
        }
        self.used.set(next);
        Ok(Charge {
            used: self.used.clone(),
            bytes,
        })
    }
    fn consume_decoded(&self, bytes: usize) -> ReplayResult<()> {
        self.check()?;
        let next = self
            .decoded
            .get()
            .checked_add(bytes)
            .ok_or(Failure::ReplayLimit)?;
        if next > self.limits.decoded {
            return Err(Failure::ReplayLimit);
        }
        self.decoded.set(next);
        Ok(())
    }
    pub fn used(&self) -> usize {
        self.used.get()
    }
}

/// A complete supplied delivery, not an authenticated C25 transaction. Named
/// subject IDs identify records; named/default graph coordinates remain content.
#[derive(Default)]
pub(crate) struct Graph {
    pub records: std::collections::BTreeMap<String, std::collections::HashSet<Statement>>,
    // Backing drops before its accounting owners, including on parser refusal.
    charges: Vec<Charge>,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Statement {
    pub graph: String,
    pub predicate: String,
    pub object: oxrdf::Term,
}
// RDF 1.2 triple terms retain their own subject and predicate as well as
// their possibly nested object. Walk that chain without allocating a rendering.
fn term_bytes(mut term: &oxrdf::Term) -> usize {
    let mut bytes = 0;
    loop {
        match term {
            oxrdf::Term::NamedNode(n) => return bytes + n.as_str().len(),
            oxrdf::Term::BlankNode(n) => return bytes + n.as_str().len(),
            oxrdf::Term::Literal(l) => {
                return bytes
                    + l.value().len()
                    + l.datatype().as_str().len()
                    + l.language().map_or(0, str::len);
            }
            oxrdf::Term::Triple(t) => {
                bytes += size_of::<oxrdf::Triple>()
                    + t.predicate.as_str().len()
                    + match &t.subject {
                        oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
                        oxrdf::NamedOrBlankNode::BlankNode(n) => n.as_str().len(),
                    };
                term = &t.object;
            }
        }
    }
}

impl Graph {
    /// Conservative retained registry size also bounds copies made by temporary
    /// semantic indexes. This includes full term bytes rather than just row count.
    pub fn workspace_bytes(&self) -> ReplayResult<usize> {
        self.charges.iter().try_fold(4096usize, |n, c| {
            n.checked_add(c.bytes).ok_or(Failure::ReplayLimit)
        })
    }
    pub fn load_documents(
        documents: &[(&[u8], oxrdfio::RdfFormat)],
        operation: &Operation<'_>,
    ) -> ReplayResult<Self> {
        operation.check()?;
        let total = documents.iter().try_fold(0usize, |sum, (bytes, _)| {
            sum.checked_add(bytes.len()).ok_or(Failure::ReplayLimit)
        })?;
        let _input = operation.charge(total)?;
        Self::parse_charged(documents, operation)
    }

    /// The caller owns and charges the borrowed slices. Retain only the
    /// statement allocations in the graph's semantic workspace estimate.
    pub(super) fn parse_charged(
        documents: &[(&[u8], oxrdfio::RdfFormat)],
        operation: &Operation<'_>,
    ) -> ReplayResult<Self> {
        operation.check()?;
        for (bytes, _) in documents {
            operation.consume_decoded(bytes.len())?;
        }
        let mut result = Self::default();
        result.charges.push(operation.charge(256)?);
        let mut category_counts = [0usize; 5];
        for (bytes, format) in documents {
            operation.check()?;
            // The slice parser borrows the delivery. Owned terms are
            // accounted below, independently of comments and whitespace.
            let _parser = operation.charge(4096)?;
            for quad in oxrdfio::RdfParser::from_format(*format).for_slice(bytes) {
                operation.check()?;
                let quad = quad.map_err(|_| Failure::InvalidDomainRecord)?;
                let subject = quad.subject.to_string();
                let subject = subject
                    .strip_prefix('<')
                    .and_then(|s| s.strip_suffix('>'))
                    .ok_or(Failure::InvalidDomainRecord)?;
                if matches!(quad.object, oxrdf::Term::BlankNode(_)) {
                    return Err(Failure::InvalidDomainRecord);
                }
                let graph = quad.graph_name.to_string();
                if graph.starts_with("_:") {
                    return Err(Failure::InvalidDomainRecord);
                }
                let predicate = quad.predicate.as_str();
                if predicate == RDF_TYPE
                    && let oxrdf::Term::NamedNode(kind) = &quad.object
                {
                    let category = match kind.as_str() {
                        "urn:x-sparkles:representation:Entity" => {
                            Some((0, operation.limits.entities))
                        }
                        "urn:x-sparkles:representation:Description" => {
                            Some((1, operation.limits.descriptions))
                        }
                        "urn:x-sparkles:evidence:Claim" => Some((2, operation.limits.claims)),
                        "urn:x-sparkles:evidence:ReviewDecision" => {
                            Some((3, operation.limits.decisions))
                        }
                        "urn:x-sparkles:representation:Relation" => {
                            Some((4, operation.limits.relations))
                        }
                        _ => None,
                    };
                    if let Some((index, cap)) = category
                        && !result.records.get(subject).is_some_and(|record| {
                            record
                                .iter()
                                .any(|s| s.predicate == RDF_TYPE && s.object == quad.object)
                        })
                    {
                        category_counts[index] += 1;
                        if category_counts[index] > cap {
                            return Err(Failure::ReplayLimit);
                        }
                    }
                }

                // Each record owns one subject key. Account for the decoded
                // values, hash buckets and charge handles independently of
                // the borrowed input and the serialized spelling of a term.
                let key = if result.records.contains_key(subject) {
                    0
                } else {
                    subject.len() + 256
                };
                let object = term_bytes(&quad.object);
                let estimate = key
                    .checked_add(graph.len())
                    .and_then(|n| n.checked_add(predicate.len()))
                    .and_then(|n| n.checked_add(object))
                    .and_then(|n| {
                        n.checked_add(4 * size_of::<Statement>() + 2 * size_of::<Charge>())
                    })
                    .ok_or(Failure::ReplayLimit)?;
                let charge = operation.charge(estimate)?;
                let statement = Statement {
                    graph,
                    predicate: predicate.to_owned(),
                    object: quad.object,
                };
                if result
                    .records
                    .get(subject)
                    .is_some_and(|record| record.contains(&statement))
                {
                    continue;
                }
                result
                    .records
                    .entry(subject.to_owned())
                    .or_default()
                    .insert(statement);
                result.charges.push(charge);
            }
        }
        result.check_counts(operation)?;
        Ok(result)
    }
    fn check_counts(&self, operation: &Operation<'_>) -> ReplayResult<()> {
        for (kind, cap) in [
            (format!("{SR}Entity"), operation.limits.entities),
            (format!("{SR}Description"), operation.limits.descriptions),
            (format!("{EV}Claim"), operation.limits.claims),
            (format!("{EV}ReviewDecision"), operation.limits.decisions),
            (format!("{SR}Relation"), operation.limits.relations),
        ] {
            let mut count = 0usize;
            for record in self.records.values() {
                operation.check()?;
                if record.iter().any(|s| {
                    s.predicate == RDF_TYPE
                        && matches!(&s.object, oxrdf::Term::NamedNode(n) if n.as_str() == kind)
                }) {
                    count += 1;
                    if count > cap {
                        return Err(Failure::ReplayLimit);
                    }
                }
            }
        }
        Ok(())
    }
    /// Complete record delivery is atomic: validate every existing ID before
    /// transferring any new record, so a contradictory re-delivery changes none.
    pub fn merge_delivery(
        &mut self,
        delivery: Self,
        operation: &Operation<'_>,
    ) -> ReplayResult<()> {
        for (id, record) in &delivery.records {
            operation.check()?;
            if self.records.get(id).is_some_and(|old| old != record) {
                return Err(Failure::ImmutableRecordConflict);
            }
        }
        if delivery
            .records
            .keys()
            .all(|id| self.records.contains_key(id))
        {
            return Ok(()); // Drop duplicate delivery backing and all its debits.
        }
        // The result count cap is checked before mutating this registry.
        let count = |kind: &str| {
            self.records
                .iter()
                .chain(
                    delivery
                        .records
                        .iter()
                        .filter(|(id, _)| !self.records.contains_key(*id)),
                )
                .filter(|(_, record)| {
                    record.iter().any(|s| {
                        s.predicate == RDF_TYPE
                            && matches!(&s.object, oxrdf::Term::NamedNode(n) if n.as_str() == kind)
                    })
                })
                .count()
        };
        for (kind, cap) in [
            (format!("{SR}Entity"), operation.limits.entities),
            (format!("{SR}Description"), operation.limits.descriptions),
            (format!("{EV}Claim"), operation.limits.claims),
            (format!("{EV}ReviewDecision"), operation.limits.decisions),
            (format!("{SR}Relation"), operation.limits.relations),
        ] {
            if count(&kind) > cap {
                return Err(Failure::ReplayLimit);
            }
        }
        let Self {
            records,
            mut charges,
        } = delivery;
        for (id, record) in records {
            self.records.entry(id).or_insert(record);
        }
        self.charges.append(&mut charges);
        Ok(())
    }
    pub fn objects<'a>(
        &'a self,
        id: &str,
        predicate: &str,
    ) -> std::collections::HashSet<&'a oxrdf::Term> {
        self.records
            .get(id)
            .into_iter()
            .flatten()
            .filter(|s| s.predicate == predicate)
            .map(|s| &s.object)
            .collect()
    }
    pub fn iris(&self, id: &str, predicate: &str) -> ReplayResult<Vec<String>> {
        let mut values = self
            .objects(id, predicate)
            .into_iter()
            .map(|value| match value {
                oxrdf::Term::NamedNode(value) => Ok(value.as_str().to_owned()),
                _ => Err(Failure::InvalidDomainRecord),
            })
            .collect::<ReplayResult<Vec<_>>>()?;
        values.sort_unstable_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        Ok(values)
    }
    pub fn one_iri(&self, id: &str, predicate: &str) -> ReplayResult<String> {
        let values = self.iris(id, predicate)?;
        if values.len() != 1 {
            return Err(Failure::InvalidDomainRecord);
        }
        Ok(values.into_iter().next().unwrap())
    }
    pub fn literal(&self, id: &str, predicate: &str) -> ReplayResult<String> {
        let values = self.objects(id, predicate);
        if values.len() != 1 {
            return Err(Failure::InvalidDomainRecord);
        }
        match values.into_iter().next().unwrap() {
            oxrdf::Term::Literal(value) => Ok(value.value().to_owned()),
            _ => Err(Failure::InvalidDomainRecord),
        }
    }
    pub fn has_type(&self, id: &str, kind: &str) -> bool {
        self.objects(id, RDF_TYPE)
            .into_iter()
            .any(|v| matches!(v, oxrdf::Term::NamedNode(n) if n.as_str() == kind))
    }
}

/// Charges live as long as the computed owned values; no partial value escapes
/// a failed replay. The caller may then encode through the fixed byte contract.
/// An owned helper result keeps its conservative budget debit until its backing
/// has dropped. Charges cannot be cloned independently of their allocation.
pub(crate) struct Owned<T> {
    pub value: T,
    pub _charges: Vec<Charge>,
}
impl<T: std::fmt::Debug> std::fmt::Debug for Owned<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.value.fmt(f)
    }
}

pub(crate) struct ComputedComparison {
    pub comparison: Comparison,
    pub _charges: Vec<Charge>,
}

impl Graph {
    /// Preserve precise replay diagnostics for unknown versions, unsupported
    /// extensions and missing dependencies before checking the shipped shapes.
    pub fn validate_domain(&self, operation: &Operation<'_>) -> ReplayResult<()> {
        for id in self.records.keys() {
            operation.check()?;
            let types = self.iris(id, RDF_TYPE)?;
            for kind in types.iter().filter_map(|kind| kind.strip_prefix(SR)) {
                // Output rows are never inputs to matching. They are validated by
                // Phase1's shapes and removed by the independent replay tests.
                if matches!(kind, "Assignment" | "Conflict") {
                    continue;
                }
                self.validate_control(id, kind, operation)?;
            }
        }
        Ok(())
    }
    #[cfg(feature = "shacl")]
    pub fn validate_shapes(&self, operation: &Operation<'_>) -> ReplayResult<()> {
        let ds = sparkles::Dataset::memory();
        ds.transaction(|tx| {
            for (id, statements) in &self.records {
                operation.control.check()?;
                let subject = oxrdf::NamedNodeRef::new_unchecked(id);
                for row in statements {
                    tx.insert(oxrdf::QuadRef::new(
                        subject,
                        oxrdf::NamedNodeRef::new_unchecked(&row.predicate),
                        row.object.as_ref(),
                        oxrdf::GraphNameRef::DefaultGraph,
                    ))?;
                }
            }
            Ok(())
        })
        .map_err(|_| {
            operation
                .check()
                .err()
                .unwrap_or(Failure::InvalidDomainRecord)
        })?;
        let shapes = sparkles_shacl::Shapes::parse(
            sparkles::shared_entity::profile(1).unwrap().shapes,
            oxrdfio::RdfFormat::Turtle,
            None,
        )
        .map_err(|_| Failure::UnsupportedProfile)?;
        let options = sparkles_shacl::ValidateOptions {
            deadline: operation.control.deadline,
            cancellation: Some(sparkles::task::Cancellation::from_flags([operation
                .control
                .cancel
                .flag()])),
            query_memory: Some((operation.limits.memory - operation.used()) as u64),
            parallel: false,
            max_results: Some(1),
            ..Default::default()
        };
        let report = ds.validation().shacl(&shapes, &options).map_err(|_| {
            operation
                .check()
                .err()
                .unwrap_or(Failure::InvalidDomainRecord)
        })?;
        if !report.conforms {
            return Err(Failure::InvalidDomainRecord);
        }
        Ok(())
    }
    pub fn validate_control(
        &self,
        id: &str,
        kind: &str,
        operation: &Operation<'_>,
    ) -> ReplayResult<()> {
        operation.check()?;
        let mut allowed = vec!["profileVersion", "extension"];
        let mut required = Vec::new();
        let mut optional = Vec::new();
        let mut sets = Vec::new();
        let mut literals = Vec::new();
        let mut integers = Vec::new();
        match kind {
            "Entity" => {
                required.extend(["domainScope", "entityKind"]);
                let entity_kind = self.one_iri(id, &format!("{SR}entityKind"))?;
                match entity_kind.strip_prefix(SR) {
                    Some(
                        "Person" | "Account" | "Organization" | "LegalEntity" | "EventEpisode"
                        | "PackageFamily" | "PackageVersion" | "SoftwareRelease" | "Build"
                        | "Artifact" | "Deployment" | "DeviceModel" | "DeviceInstance" | "Disease",
                    ) => {
                        optional.extend([
                            "digestAlgorithm",
                            "verificationStatus",
                            "verificationMethod",
                        ]);
                        literals.push("digestValue");
                        let paired = self.objects(id, &format!("{SR}digestAlgorithm")).is_empty()
                            == self.objects(id, &format!("{SR}digestValue")).is_empty();
                        if !paired {
                            return Err(Failure::InvalidDomainRecord);
                        }
                        let status = self.iris(id, &format!("{SR}verificationStatus"))?;
                        if status.iter().any(|s| {
                            s != &format!("{SR}Verified")
                                && s != &format!("{SR}UnknownVerification")
                        }) {
                            return Err(Failure::InvalidDomainRecord);
                        }
                        let has_digest = !self.objects(id, &format!("{SR}digestValue")).is_empty();
                        let has_method = !self
                            .objects(id, &format!("{SR}verificationMethod"))
                            .is_empty();
                        if (has_digest || has_method || !status.is_empty())
                            && entity_kind != format!("{SR}Artifact")
                        {
                            return Err(Failure::InvalidDomainRecord);
                        }
                        if status.iter().any(|s| s == &format!("{SR}Verified"))
                            && (!has_digest || !has_method)
                        {
                            return Err(Failure::InvalidDomainRecord);
                        }
                    }
                    Some("Place") => required.extend([
                        "administrativeLevel",
                        "geometry",
                        "geometryVersion",
                        "spatialUncertainty",
                    ]),
                    Some("CountObservation") => {
                        required.extend([
                            "measure",
                            "caseDefinition",
                            "population",
                            "geometryVersion",
                            "reportingAuthority",
                            "place",
                            "observedDuring",
                            "countMode",
                        ]);
                        optional.extend(["valueStatus", "denominator", "denominatorStatus"]);
                        literals.push("uncertaintyExpression");
                        integers.extend(["count", "lowerCount", "upperCount"]);
                        let mode = self.one_iri(id, &format!("{SR}countMode"))?;
                        if !matches!(
                            mode.as_str(),
                            "urn:x-sparkles:representation:Incident"
                                | "urn:x-sparkles:representation:Cumulative"
                        ) {
                            return Err(Failure::InvalidDomainRecord);
                        }
                        let count = self.objects(id, &format!("{SR}count"));
                        let unknown = self.iris(id, &format!("{SR}valueStatus"))?;
                        if count.is_empty() == unknown.is_empty()
                            || unknown.iter().any(|v| v != &format!("{SR}UnknownValue"))
                        {
                            return Err(Failure::InvalidDomainRecord);
                        }
                        let denominator = self.iris(id, &format!("{SR}denominator"))?;
                        let unknown_denominator =
                            self.iris(id, &format!("{SR}denominatorStatus"))?;
                        if denominator.is_empty() == unknown_denominator.is_empty()
                            || unknown_denominator
                                .iter()
                                .any(|v| v != &format!("{SR}UnknownDenominator"))
                        {
                            return Err(Failure::InvalidDomainRecord);
                        }
                        let lower = self.optional_integer(id, "lowerCount")?;
                        let upper = self.optional_integer(id, "upperCount")?;
                        if lower.is_some() != upper.is_some() {
                            return Err(Failure::InvalidDomainRecord);
                        }
                        if let (Some(lower), Some(upper)) = (&lower, &upper) {
                            if integer_cmp(lower, upper).is_gt() {
                                return Err(Failure::InvalidDomainRecord);
                            }
                            if let Some(value) = self.optional_integer(id, "count")?
                                && (integer_cmp(&value, lower).is_lt()
                                    || integer_cmp(&value, upper).is_gt())
                            {
                                return Err(Failure::InvalidDomainRecord);
                            }
                        }
                        let place = self.one_iri(id, &format!("{SR}place"))?;
                        if self.one_iri(&place, &format!("{SR}entityKind"))? != format!("{SR}Place")
                        {
                            return Err(Failure::InvalidDomainRecord);
                        }
                    }
                    _ => return Err(Failure::InvalidDomainRecord),
                }
            }
            "Description" => {
                self.require_references(id, "sourceRevision", EV, "SourceRevision", operation)?;
                self.require_references(id, "selection", EV, "EvidenceRef", operation)?;
                self.require_references(id, "describes", SR, "Entity", operation)?;
                required.extend(["domainScope", "sourceRevision", "selection"]);
                optional.push("describes");
                let selection = self.one_iri(id, &format!("{SR}selection"))?;
                if self.one_iri(&selection, &format!("{EV}sourceRevision"))?
                    != self.one_iri(id, &format!("{SR}sourceRevision"))?
                {
                    return Err(Failure::InvalidDomainRecord);
                }
            }
            "Identifier" => {
                required.extend(["authority", "realm", "identifierScope"]);
                literals.push("lexicalValue");
                self.literal_typed(id, "lexicalValue", "string", true)?;
            }
            "Identification" => {
                self.require_references(id, "identifier", SR, "Identifier", operation)?;
                self.require_references(id, "entity", SR, "Entity", operation)?;
                self.require_references(id, "claim", EV, "Claim", operation)?;
                required.extend(["domainScope", "identifier", "entity"]);
                sets.push("claim");
            }
            "Relation" => {
                self.require_references(id, "object", SR, "Entity", operation)?;
                self.require_references(id, "claim", EV, "Claim", operation)?;
                self.require_references(id, "roleAssignment", SR, "RoleAssignment", operation)?;
                let subject = self.one_iri(id, &format!("{SR}subject"))?;
                if !self.has_type(&subject, &format!("{SR}Entity"))
                    && !self.has_type(&subject, &format!("{SR}Description"))
                {
                    return Err(Failure::UnresolvedReference);
                }
                required.extend(["domainScope", "subject", "object", "relationKind"]);
                sets.extend(["claim", "roleAssignment"]);
                self.validate_relation(id)?;
            }
            "RoleAssignment" => {
                self.require_references(id, "participant", SR, "Entity", operation)?;
                required.extend(["participant", "role"]);
            }
            "ResolutionView" | "Projection" => {
                required.extend([
                    "domainScope",
                    "matchingPolicy",
                    "ontologyVersion",
                    "mappingVersion",
                    "normalizationVersion",
                    "recordedView",
                    "inputManifest",
                ]);
                if kind == "ResolutionView" {
                    sets.extend(["proposal", "decision"]);
                } else {
                    required.extend(["resolutionView", "projectionKind"]);
                    sets.push("claim");
                    if self.one_iri(id, &format!("{SR}projectionKind"))?
                        != format!("{SR}OfflineExpected")
                    {
                        return Err(Failure::InvalidDomainRecord);
                    }
                }
            }
            "Migration" => {
                required.extend(["fromVersion", "toVersion", "method", "inputManifest"]);
                sets.push("generatedRecord");
            }
            "Denominator" => {
                required.extend(["unit", "population", "observedDuring"]);
                literals.push("denominatorValue");
                self.literal_typed(id, "denominatorValue", "decimal", true)?;
            }
            "Extension" => {
                required.extend(["extensionProfile", "status"]);
                literals.push("payloadDigest");
                self.digest_literal(id, "payloadDigest")?;
                if self.one_iri(id, &format!("{SR}status"))? != format!("{SR}Uninterpreted") {
                    return Err(Failure::UnsupportedExtension);
                }
            }
            "InputManifest" => {
                sets.extend(["inputId", "requiredExtension"]);
                literals.push("contentDigest");
                self.digest_literal(id, "contentDigest")?;
                if !self.iris(id, &format!("{SR}requiredExtension"))?.is_empty() {
                    return Err(Failure::UnsupportedExtension);
                }
                if self
                    .iris(id, &format!("{SR}inputId"))?
                    .iter()
                    .any(|v| v == id)
                {
                    return Err(Failure::InvalidDomainRecord);
                }
            }
            "Policy" => required.extend([
                "positiveMatchRule",
                "separationRule",
                "conflictRule",
                "kindRule",
                "representativeRule",
                "stringRule",
            ]),
            _ => return Err(Failure::UnsupportedProfile),
        }
        self.literal_typed(id, "profileVersion", "integer", true)?;
        if self
            .literal(id, &format!("{SR}profileVersion"))?
            .parse::<u32>()
            .ok()
            != Some(1)
        {
            return Err(Failure::UnsupportedProfile);
        }
        for name in &required {
            self.one_iri(id, &format!("{SR}{name}"))?;
        }
        for name in &optional {
            if self.iris(id, &format!("{SR}{name}"))?.len() > 1 {
                return Err(Failure::InvalidDomainRecord);
            }
        }
        for name in &sets {
            self.iris(id, &format!("{SR}{name}"))?;
        }
        for name in &literals {
            self.literal_typed(
                id,
                name,
                if *name == "denominatorValue" {
                    "decimal"
                } else {
                    "string"
                },
                false,
            )?;
        }
        for name in &integers {
            self.optional_integer(id, name)?;
        }
        for name in ["claim", "generatedRecord", "inputId"] {
            if sets.contains(&name)
                && (name != "claim" || matches!(kind, "Identification" | "Relation"))
                && self.iris(id, &format!("{SR}{name}"))?.is_empty()
            {
                return Err(Failure::InvalidDomainRecord);
            }
        }
        for extension in self.iris(id, &format!("{SR}extension"))? {
            if !self.has_type(&extension, &format!("{SR}Extension")) {
                return Err(Failure::UnresolvedReference);
            }
        }
        allowed.extend(required);
        allowed.extend(optional);
        allowed.extend(sets);
        allowed.extend(literals);
        allowed.extend(integers);
        for statement in self.records.get(id).ok_or(Failure::UnresolvedReference)? {
            operation.check()?;
            let predicate = statement.predicate.as_str();
            if predicate == RDF_TYPE || predicate == "http://www.w3.org/2000/01/rdf-schema#label" {
                continue;
            }
            if matches!(kind, "Identification" | "Relation")
                && matches!(
                    predicate,
                    "urn:x-sparkles:valid-time:validDuring"
                        | "urn:x-sparkles:valid-time:occurredDuring"
                )
            {
                continue;
            }
            if kind == "Projection" && predicate == PROV_REVISION {
                continue;
            }
            if !predicate
                .strip_prefix(SR)
                .is_some_and(|name| allowed.contains(&name))
            {
                return Err(Failure::UnknownControlField);
            }
        }
        Ok(())
    }
    fn literal_typed(
        &self,
        id: &str,
        local: &str,
        datatype: &str,
        required: bool,
    ) -> ReplayResult<()> {
        let values = self.objects(id, &format!("{SR}{local}"));
        if values.len() > 1 || (required && values.is_empty()) {
            return Err(Failure::InvalidDomainRecord);
        }
        for value in values {
            if !matches!(value, oxrdf::Term::Literal(l) if l.datatype().as_str() == format!("http://www.w3.org/2001/XMLSchema#{datatype}"))
            {
                return Err(Failure::InvalidDomainRecord);
            }
            if datatype == "decimal" {
                let oxrdf::Term::Literal(value) = value else {
                    unreachable!()
                };
                let value = value.value();
                let digits = value
                    .strip_prefix('+')
                    .or_else(|| value.strip_prefix('-'))
                    .unwrap_or(value);
                if digits.is_empty()
                    || digits.bytes().any(|v| !v.is_ascii_digit() && v != b'.')
                    || digits.bytes().filter(|v| *v == b'.').count() > 1
                    || !digits.bytes().any(|v| v.is_ascii_digit())
                    || (value.starts_with('-')
                        && digits.bytes().any(|v| v.is_ascii_digit() && v != b'0'))
                {
                    return Err(Failure::InvalidDomainRecord);
                }
            }
        }
        Ok(())
    }
    pub fn optional_integer(&self, id: &str, local: &str) -> ReplayResult<Option<String>> {
        self.literal_typed(id, local, "integer", false)?;
        let values = self.objects(id, &format!("{SR}{local}"));
        let Some(oxrdf::Term::Literal(value)) = values.into_iter().next() else {
            return Ok(None);
        };
        let value = value.value();
        let digits = value
            .strip_prefix('+')
            .or_else(|| value.strip_prefix('-'))
            .unwrap_or(value);
        if digits.is_empty()
            || !digits.bytes().all(|v| v.is_ascii_digit())
            || (value.starts_with('-') && digits.bytes().any(|v| v != b'0'))
        {
            return Err(Failure::InvalidDomainRecord);
        }
        let normalized = digits.trim_start_matches('0');
        Ok(Some(
            if normalized.is_empty() {
                "0"
            } else {
                normalized
            }
            .to_owned(),
        ))
    }
    pub fn digest_literal(&self, id: &str, local: &str) -> ReplayResult<String> {
        self.literal_typed(id, local, "string", true)?;
        let value = self.literal(id, &format!("{SR}{local}"))?;
        value
            .parse::<sparkles_core::evidence::Sha256Digest>()
            .map_err(|_| Failure::InvalidDomainRecord)?;
        Ok(value)
    }
    fn validate_relation(&self, id: &str) -> ReplayResult<()> {
        let subject = self.one_iri(id, &format!("{SR}subject"))?;
        let object = self.one_iri(id, &format!("{SR}object"))?;
        let kind = self.one_iri(id, &format!("{SR}relationKind"))?;
        let object_kind = self.one_iri(&object, &format!("{SR}entityKind"))?;
        let subject_kind = if self.has_type(&subject, &format!("{SR}Description")) {
            format!("{SR}Description")
        } else {
            self.one_iri(&subject, &format!("{SR}entityKind"))?
        };
        let sk = subject_kind.strip_prefix(SR).unwrap_or("");
        let ok = object_kind.strip_prefix(SR).unwrap_or("");
        let valid = match kind.strip_prefix(SR) {
            Some("ControlsAccount") => sk == "Person" && ok == "Account",
            Some("RealizesOrganization") => sk == "LegalEntity" && ok == "Organization",
            Some("AccountingParentOf") => sk == "LegalEntity" && ok == "LegalEntity",
            Some("LocatedAt") => {
                matches!(
                    sk,
                    "Organization" | "LegalEntity" | "Deployment" | "DeviceInstance"
                ) && ok == "Place"
            }
            Some("VersionOf") => sk == "PackageVersion" && ok == "PackageFamily",
            Some("ReleaseContains") => sk == "SoftwareRelease" && ok == "PackageVersion",
            Some("BuildProduces") => sk == "Build" && ok == "Artifact",
            Some("DeploymentUses") => sk == "Deployment" && ok == "Artifact",
            Some("InstanceOfModel") => sk == "DeviceInstance" && ok == "DeviceModel",
            Some("ReportAboutEpisode") => sk == "Description" && ok == "EventEpisode",
            Some("ObservationAboutEpisode") => sk == "CountObservation" && ok == "EventEpisode",
            _ => false,
        };
        if valid {
            Ok(())
        } else {
            Err(Failure::InvalidDomainRecord)
        }
    }
}
fn integer_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.len()
        .cmp(&b.len())
        .then_with(|| a.as_bytes().cmp(b.as_bytes()))
}

impl Graph {
    pub fn verify_manifest(&self, id: &str, operation: &Operation<'_>) -> ReplayResult<()> {
        self.validate_control(id, "InputManifest", operation)?;
        let ids = self.iris(id, &format!("{SR}inputId"))?;
        let required = self.iris(id, &format!("{SR}requiredExtension"))?;
        let extensions = self.iris(id, &format!("{SR}extension"))?;
        let size = ids
            .iter()
            .chain(&required)
            .chain(&extensions)
            .try_fold(256usize, |n, id| {
                n.checked_add(
                    id.len()
                        .checked_mul(12)
                        .and_then(|n| n.checked_add(64))
                        .ok_or(Failure::ReplayLimit)?,
                )
                .ok_or(Failure::ReplayLimit)
            })?;
        let _encoding = operation.charge(size)?;
        let payload = format!(
            "{{\"profileVersion\":1,\"inputIds\":{},\"requiredExtensions\":{},\"extensionIds\":{}}}",
            serde_json::to_string(&ids).map_err(|_| Failure::InvalidDomainRecord)?,
            serde_json::to_string(&required).map_err(|_| Failure::InvalidDomainRecord)?,
            serde_json::to_string(&extensions).map_err(|_| Failure::InvalidDomainRecord)?
        );
        if payload.len() > operation.limits.source {
            return Err(Failure::ReplayLimit);
        }
        let digest =
            sparkles_core::evidence::Sha256Digest::of_bytes(payload.as_bytes(), operation.control)
                .map_err(|_| Failure::ReplayCancelled)?
                .to_string();
        if digest != self.digest_literal(id, "contentDigest")? {
            return Err(Failure::SourceDigestMismatch);
        }
        operation.check()
    }
}

/// Explicit local retained bytes. No locator is fetched or interpreted as authority.
#[derive(Default)]
pub(crate) struct RetainedSources {
    bytes: std::collections::BTreeMap<String, Vec<u8>>,
    charges: Vec<Charge>,
}
impl RetainedSources {
    pub fn insert(
        &mut self,
        graph: &Graph,
        revision: &str,
        mut reader: impl std::io::Read,
        operation: &Operation<'_>,
    ) -> ReplayResult<()> {
        operation.check()?;
        if !graph.has_type(revision, &format!("{EV}SourceRevision")) {
            return Err(Failure::UnresolvedReference);
        }
        let declared = graph.literal(revision, &format!("{EV}contentDigest"))?;
        declared
            .parse::<sparkles_core::evidence::Sha256Digest>()
            .map_err(|_| Failure::InvalidDomainRecord)?;
        let mut bytes = Vec::new();
        let mut charges = vec![operation.charge(revision.len() + 256)?];
        loop {
            operation.check()?;
            let mut block = [0u8; 8192];
            let n = reader
                .read(&mut block)
                .map_err(|_| Failure::IncompleteInput)?;
            if n == 0 {
                break;
            }
            if bytes.len().checked_add(n).ok_or(Failure::ReplayLimit)? > operation.limits.source {
                return Err(Failure::ReplayLimit);
            }
            charges.push(operation.charge(n + 64)?);
            bytes
                .try_reserve_exact(n)
                .map_err(|_| Failure::ReplayLimit)?;
            bytes.extend_from_slice(&block[..n]);
        }
        let digest = sparkles_core::evidence::Sha256Digest::of_bytes(&bytes, operation.control)
            .map_err(|_| Failure::ReplayCancelled)?
            .to_string();
        if digest != declared {
            return Err(Failure::SourceDigestMismatch);
        }
        if let Some(old) = self.bytes.get(revision) {
            if old != &bytes {
                return Err(Failure::ImmutableRecordConflict);
            }
            return Ok(());
        }
        self.bytes.insert(revision.to_owned(), bytes);
        self.charges.append(&mut charges);
        operation.check()
    }
    pub fn verify_selected(
        &self,
        graph: &Graph,
        manifest: &str,
        operation: &Operation<'_>,
    ) -> ReplayResult<()> {
        let _verification = operation.charge(
            graph
                .workspace_bytes()?
                .checked_mul(2)
                .ok_or(Failure::ReplayLimit)?,
        )?;
        graph.verify_manifest(manifest, operation)?;
        let ids: std::collections::BTreeSet<_> = graph
            .iris(manifest, &format!("{SR}inputId"))?
            .into_iter()
            .collect();
        let mut references = std::collections::BTreeSet::new();
        let mut visited = std::collections::BTreeSet::new();
        let mut pending: Vec<_> = ids.iter().cloned().collect();
        while let Some(id) = pending.pop() {
            operation.check()?;
            if !visited.insert(id.clone()) {
                continue;
            }
            graph.validate_input_role(&id, operation)?;
            if graph.has_type(&id, &format!("{EV}SourceRevision")) && !self.bytes.contains_key(&id)
            {
                return Err(Failure::IncompleteInput);
            }
            if graph.has_type(&id, &format!("{EV}EvidenceRef")) {
                references.insert(id.clone());
            }
            for dependency in graph.evidence_dependencies(&id, operation)? {
                operation.check()?;
                if !graph.records.contains_key(&dependency) {
                    return Err(Failure::UnresolvedReference);
                }
                if !visited.contains(&dependency) {
                    pending.push(dependency);
                }
            }
        }
        for reference in references {
            operation.check()?;
            let revision = graph.one_iri(&reference, &format!("{EV}sourceRevision"))?;
            if !ids.contains(&revision) {
                return Err(Failure::IncompleteInput);
            }
            self.verify_reference(graph, &reference, operation)?;
        }
        Ok(())
    }
    /// Reuse C25's strict lexical JSON selector and digest owner. This verifies
    /// retained values, not the truth of their claims or their real admission.
    pub fn verify_reference(
        &self,
        graph: &Graph,
        reference: &str,
        operation: &Operation<'_>,
    ) -> ReplayResult<()> {
        operation.check()?;
        if !graph.has_type(reference, &format!("{EV}EvidenceRef")) {
            return Err(Failure::UnresolvedReference);
        }
        if graph.one_iri(reference, &format!("{EV}method"))?
            != sparkles_core::evidence::JSON_LEXICAL_UTF8_V1
            || graph.literal(reference, &format!("{EV}methodVersion"))? != "1"
        {
            return Err(Failure::UnsupportedProfile);
        }
        let revision = graph.one_iri(reference, &format!("{EV}sourceRevision"))?;
        let source = self.bytes.get(&revision).ok_or(Failure::IncompleteInput)?;
        let _workspace = operation.charge(
            source
                .len()
                .checked_mul(4)
                .and_then(|v| v.checked_add(8192))
                .ok_or(Failure::ReplayLimit)?,
        )?;
        let source = std::str::from_utf8(source).map_err(|_| Failure::InvalidDomainRecord)?;
        let pointer = graph.literal(reference, &format!("{EV}jsonPointer"))?;
        let selected =
            sparkles_core::evidence::select_json_lexical_utf8(source, &pointer, operation.control)
                .map_err(|_| {
                    if operation.check().is_err() {
                        Failure::ReplayCancelled
                    } else {
                        Failure::InvalidDomainRecord
                    }
                })?;
        if selected.digest.to_string() != graph.literal(reference, &format!("{EV}valueDigest"))? {
            return Err(Failure::SourceDigestMismatch);
        }
        operation.check()
    }
}

impl Graph {
    /// The four declared version coordinates may be supplied external IRIs.
    /// Every other selected immutable input must be present before filtering.
    pub fn view_inputs(
        &self,
        view: &str,
        external_policy: Option<&str>,
        operation: &Operation<'_>,
    ) -> ReplayResult<Owned<std::collections::BTreeSet<String>>> {
        operation.check()?;
        let charge = operation.charge(
            self.workspace_bytes()?
                .checked_mul(2)
                .ok_or(Failure::ReplayLimit)?,
        )?;
        if !self.has_type(view, &format!("{SR}ResolutionView")) {
            return Err(Failure::UnresolvedReference);
        }
        self.validate_control(view, "ResolutionView", operation)?;
        let manifest = self.one_iri(view, &format!("{SR}inputManifest"))?;
        if !self.records.contains_key(&manifest) {
            return Err(Failure::IncompleteInput);
        }
        self.verify_manifest(&manifest, operation)?;
        let ids: std::collections::BTreeSet<_> = self
            .iris(&manifest, &format!("{SR}inputId"))?
            .into_iter()
            .collect();
        let mut external = std::collections::BTreeSet::new();
        if let Some(policy) = external_policy {
            external.insert(policy.to_owned());
        }
        for field in [
            "ontologyVersion",
            "mappingVersion",
            "normalizationVersion",
            "recordedView",
        ] {
            let id = self.one_iri(view, &format!("{SR}{field}"))?;
            if !ids.contains(&id) {
                return Err(Failure::IncompleteInput);
            }
            external.insert(id);
        }
        if !ids.contains(&self.one_iri(view, &format!("{SR}matchingPolicy"))?) {
            return Err(Failure::IncompleteInput);
        }
        for id in &ids {
            operation.check()?;
            if !self.records.contains_key(id) && !external.contains(id) {
                return Err(Failure::IncompleteInput);
            }
            self.validate_input_role(id, operation)?;
        }
        Ok(Owned {
            value: ids,
            _charges: vec![charge],
        })
    }
    fn require_type(&self, id: &str, namespace: &str, kind: &str) -> ReplayResult<()> {
        if !self.has_type(id, &format!("{namespace}{kind}")) {
            return Err(Failure::UnresolvedReference);
        }
        Ok(())
    }
    fn require_references(
        &self,
        id: &str,
        field: &str,
        namespace: &str,
        kind: &str,
        operation: &Operation<'_>,
    ) -> ReplayResult<()> {
        for target in self.iris(id, &format!("{SR}{field}"))? {
            operation.check()?;
            self.require_type(&target, namespace, kind)?;
        }
        Ok(())
    }
}

impl Graph {
    /// Interpreted control fields require their declared role even if an input
    /// has lost its type triple. Such a record must not disappear in filtering.
    pub fn validate_input_role(&self, id: &str, operation: &Operation<'_>) -> ReplayResult<()> {
        for (namespace, kind, fields) in [
            (
                EV,
                "ReviewDecision",
                &["reviewPolicy", "disposition", "targetDigest"][..],
            ),
            (EV, "IdentityProposal", &["entity", "relation"][..]),
            (EV, "Claim", &["claimKind", "polarity"][..]),
            (EV, "SourceRevision", &["sourceKey", "contentDigest"][..]),
            (
                EV,
                "EvidenceRef",
                &["jsonPointer", "valueDigest", "methodVersion"][..],
            ),
            (SR, "Entity", &["entityKind"][..]),
            (SR, "Description", DESCRIPTION_FIELDS),
            (
                SR,
                "Identifier",
                &["lexicalValue", "authority", "realm", "identifierScope"][..],
            ),
            (SR, "Identification", &["identifier"][..]),
            (SR, "Relation", &["relationKind", "roleAssignment"][..]),
            (SR, "RoleAssignment", &["participant", "role"][..]),
            (
                SR,
                "Policy",
                &[
                    "positiveMatchRule",
                    "separationRule",
                    "conflictRule",
                    "kindRule",
                    "representativeRule",
                    "stringRule",
                ][..],
            ),
        ] {
            operation.check()?;
            if fields
                .iter()
                .any(|field| !self.objects(id, &format!("{namespace}{field}")).is_empty())
            {
                self.require_type(id, namespace, kind)?;
            }
        }
        if !self
            .objects(id, "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies")
            .is_empty()
        {
            self.require_type(id, EV, "Claim")?;
        }
        Ok(())
    }
    /// Only declared record-valued links are followed. Vocabulary, version and
    /// authority IRIs do not become invented records or source locators.
    fn evidence_dependencies(
        &self,
        id: &str,
        operation: &Operation<'_>,
    ) -> ReplayResult<Vec<String>> {
        let mut result = Vec::new();
        for (kind, fields) in [
            (
                "Relation",
                &["subject", "object", "claim", "roleAssignment"][..],
            ),
            ("Identification", &["identifier", "entity", "claim"][..]),
            ("RoleAssignment", &["participant"][..]),
            (
                "Description",
                &["sourceRevision", "selection", "describes"][..],
            ),
        ] {
            operation.check()?;
            if self.has_type(id, &format!("{SR}{kind}")) {
                for field in fields {
                    result.extend(self.iris(id, &format!("{SR}{field}"))?);
                }
            }
        }
        if self.has_type(id, &format!("{EV}EvidenceRef")) {
            result.extend(self.iris(id, &format!("{EV}sourceRevision"))?);
        }
        if self.has_type(id, &format!("{EV}Claim")) {
            result.extend(self.iris(id, "http://www.w3.org/ns/prov#wasDerivedFrom")?);
            for term in self.objects(id, "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies") {
                operation.check()?;
                if let oxrdf::Term::Triple(triple) = term {
                    let is_report = triple.predicate.as_str() == format!("{SR}ReportAboutEpisode");
                    let oxrdf::NamedOrBlankNode::NamedNode(subject) = &triple.subject else {
                        if is_report {
                            return Err(Failure::InvalidDomainRecord);
                        }
                        continue;
                    };
                    let subject = subject.as_str();
                    if is_report {
                        self.require_type(subject, SR, "Description")?;
                        result.push(subject.to_owned());
                    } else if self.has_type(subject, &format!("{SR}Description"))
                        || DESCRIPTION_FIELDS
                            .iter()
                            .any(|field| !self.objects(subject, &format!("{SR}{field}")).is_empty())
                    {
                        result.push(subject.to_owned());
                    }
                }
            }
        }
        Ok(result)
    }
}
