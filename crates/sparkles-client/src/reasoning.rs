//! Typed reasoning: materialized inferences, automatic runs, query-time reasoning, RDFS on
//! read and explanations.

use crate::admin_types::{
    AutoReasonRequest, Explanation, InferenceExplainRequest, QueryReasoningSetting, RdfTerm,
    RdfTermValue, RdfsRequest, RdfsStatus, ReasonRequest, ReasoningStatus, TripleTerm,
};
use crate::client::{Req, read_json};
use crate::error::{Error, Result};
use crate::operations::json_body;
use crate::{AdminOptions, Dataset, Task, routes};
use oxrdf::{BaseDirection, NamedNode, Term};
use serde_json::Value;

impl Dataset {
    /// The status reply, whose `reasoning` member is null while nothing is recorded.
    async fn reasoning_reply(&self, request: Req) -> Result<Option<ReasoningStatus>> {
        let body = read_json(self.client.send(request).await?).await?;
        if body.get("reasoning").is_some_and(Value::is_null) {
            return Ok(None);
        }
        serde_json::from_value(body)
            .map(Some)
            .map_err(|e| Error::parse("JSON", e))
    }

    /// The dataset's materialized inferences (`GET /api/v1/datasets/{ds}/reasoning`), or `None` when it has
    /// no reasoning record.
    pub async fn reasoning_status(
        &self,
        options: &AdminOptions,
    ) -> Result<Option<ReasoningStatus>> {
        let request = self.admin(&routes::GET_REASONING, &[], &options.call)?;
        self.reasoning_reply(request).await
    }

    /// Start materializing inferences (`POST /api/v1/datasets/{ds}/reasoning`).
    pub async fn reason(&self, body: &ReasonRequest, options: &AdminOptions) -> Result<Task> {
        let mut request = self.admin(&routes::REASON, &[], &options.call)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// Remove the materialized inferences and return how many triples were removed.
    pub async fn clear_inferences(&self, options: &AdminOptions) -> Result<u64> {
        #[derive(serde::Deserialize)]
        struct Cleared {
            removed: u64,
        }
        let cleared: Cleared = self
            .admin_call(&routes::CLEAR_REASONING, &[], &options.call)
            .await?;
        Ok(cleared.removed)
    }

    /// Reason again automatically after commits, or stop doing so.
    pub async fn set_auto_reasoning(
        &self,
        body: &AutoReasonRequest,
        options: &AdminOptions,
    ) -> Result<Option<ReasoningStatus>> {
        let mut request = self.admin(
            &routes::PUT_SETTINGS,
            &[("kind", "reason-auto")],
            &options.call,
        )?;
        request.body(json_body(body)?);
        self.reasoning_reply(request).await
    }

    /// Remove the dataset's own automatic reasoning setting.
    pub async fn clear_auto_reasoning(
        &self,
        options: &AdminOptions,
    ) -> Result<Option<ReasoningStatus>> {
        let request = self.admin(
            &routes::RESET_SETTINGS,
            &[("kind", "reason-auto")],
            &options.call,
        )?;
        self.reasoning_reply(request).await
    }

    /// The dataset's query-time reasoning setting (`GET /api/v1/datasets/{ds}/settings/reason-query`).
    pub async fn query_reasoning(&self, options: &AdminOptions) -> Result<QueryReasoningSetting> {
        self.admin_call(
            &routes::GET_SETTINGS,
            &[("kind", "reason-query")],
            &options.call,
        )
        .await
    }

    pub async fn set_query_reasoning(
        &self,
        body: &QueryReasoningSetting,
        options: &AdminOptions,
    ) -> Result<QueryReasoningSetting> {
        let mut request = self.admin(
            &routes::PUT_SETTINGS,
            &[("kind", "reason-query")],
            &options.call,
        )?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    pub async fn clear_query_reasoning(
        &self,
        options: &AdminOptions,
    ) -> Result<QueryReasoningSetting> {
        self.admin_call(
            &routes::RESET_SETTINGS,
            &[("kind", "reason-query")],
            &options.call,
        )
        .await
    }

    /// Why a triple is entailed, or what is missing for it to be
    /// (`POST /api/v1/datasets/{ds}/reasoning/explain`). It is a read.
    pub async fn explain_inference(
        &self,
        body: &InferenceExplainRequest,
        options: &AdminOptions,
    ) -> Result<Explanation> {
        let mut request = self.admin(&routes::EXPLAIN_INFERENCE, &[], &options.call)?;
        request.safe = true;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// The RDFS-on-read schema (`GET /api/v1/datasets/{ds}/settings/rdfs`).
    pub async fn rdfs(&self, options: &AdminOptions) -> Result<RdfsStatus> {
        self.admin_call(&routes::GET_SETTINGS, &[("kind", "rdfs")], &options.call)
            .await
    }

    /// Answer queries under the RDFS schema of a graph.
    pub async fn set_rdfs(&self, body: &RdfsRequest, options: &AdminOptions) -> Result<RdfsStatus> {
        let mut request = self.admin(&routes::PUT_SETTINGS, &[("kind", "rdfs")], &options.call)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// Turn RDFS on read off.
    pub async fn clear_rdfs(&self, options: &AdminOptions) -> Result<RdfsStatus> {
        self.admin_call(&routes::RESET_SETTINGS, &[("kind", "rdfs")], &options.call)
            .await
    }
}

impl RdfTerm {
    fn plain(kind: &str, value: impl Into<String>) -> Self {
        Self {
            r#type: kind.into(),
            value: RdfTermValue::Alternative1(value.into()),
            datatype: None,
            its_dir: None,
            xml_lang: None,
            extra: Default::default(),
        }
    }

    /// The IRI, blank node label or lexical form. A triple term has none.
    pub fn as_str(&self) -> Option<&str> {
        match &self.value {
            RdfTermValue::Alternative1(value) => Some(value),
            RdfTermValue::Alternative2(_) => None,
        }
    }
}

impl From<NamedNode> for RdfTerm {
    fn from(node: NamedNode) -> Self {
        Self::plain("uri", node.into_string())
    }
}

impl From<Term> for RdfTerm {
    fn from(term: Term) -> Self {
        match term {
            Term::NamedNode(node) => node.into(),
            Term::BlankNode(node) => Self::plain("bnode", node.into_string()),
            Term::Literal(literal) => {
                let mut term = Self::plain("literal", literal.value());
                if let Some(tag) = literal.language() {
                    term.xml_lang = Some(tag.to_owned());
                    term.its_dir = match literal.direction() {
                        Some(BaseDirection::Ltr) => Some("ltr".to_owned()),
                        Some(BaseDirection::Rtl) => Some("rtl".to_owned()),
                        None => None,
                    };
                } else if literal.datatype() != oxrdf::vocab::xsd::STRING {
                    term.datatype = Some(literal.datatype().as_str().to_owned());
                }
                term
            }
            Term::Triple(triple) => {
                let triple = *triple;
                Self {
                    value: RdfTermValue::Alternative2(TripleTerm {
                        subject: Box::new(Term::from(triple.subject).into()),
                        predicate: Box::new(triple.predicate.into()),
                        object: Box::new(triple.object.into()),
                        extra: Default::default(),
                    }),
                    ..Self::plain("triple", "")
                }
            }
        }
    }
}
