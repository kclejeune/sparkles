//! The errors of the JSON-LD algorithms.

use super::loader::LoadError;

macro_rules! error_codes {
    ($($(#[$doc:meta])* $variant:ident => $text:literal,)*) => {
        /// The error codes that the JSON-LD 1.1 API and Framing specifications define.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum ErrorCode {
            $($(#[$doc])* $variant,)*
        }

        impl ErrorCode {
            /// The code as the specifications spell it.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(ErrorCode::$variant => $text,)*
                }
            }
        }
    };
}

error_codes! {
    CollidingKeywords => "colliding keywords",
    ConflictingIndexes => "conflicting indexes",
    ContextOverflow => "context overflow",
    CyclicIriMapping => "cyclic IRI mapping",
    InvalidIdValue => "invalid @id value",
    InvalidImportValue => "invalid @import value",
    InvalidIncludedValue => "invalid @included value",
    InvalidIndexValue => "invalid @index value",
    InvalidNestValue => "invalid @nest value",
    InvalidPrefixValue => "invalid @prefix value",
    InvalidPropagateValue => "invalid @propagate value",
    InvalidProtectedValue => "invalid @protected value",
    InvalidReverseValue => "invalid @reverse value",
    InvalidVersionValue => "invalid @version value",
    InvalidBaseDirection => "invalid base direction",
    InvalidBaseIri => "invalid base IRI",
    InvalidContainerMapping => "invalid container mapping",
    InvalidContextEntry => "invalid context entry",
    InvalidContextNullification => "invalid context nullification",
    InvalidDefaultLanguage => "invalid default language",
    InvalidIriMapping => "invalid IRI mapping",
    InvalidJsonLiteral => "invalid JSON literal",
    InvalidKeywordAlias => "invalid keyword alias",
    InvalidLanguageMapValue => "invalid language map value",
    InvalidLanguageMapping => "invalid language mapping",
    InvalidLanguageTaggedString => "invalid language-tagged string",
    InvalidLanguageTaggedValue => "invalid language-tagged value",
    InvalidLocalContext => "invalid local context",
    InvalidRemoteContext => "invalid remote context",
    InvalidReverseProperty => "invalid reverse property",
    InvalidReversePropertyMap => "invalid reverse property map",
    InvalidReversePropertyValue => "invalid reverse property value",
    InvalidScopedContext => "invalid scoped context",
    InvalidSetOrListObject => "invalid set or list object",
    InvalidTermDefinition => "invalid term definition",
    InvalidTypeMapping => "invalid type mapping",
    InvalidTypeValue => "invalid type value",
    InvalidTypedValue => "invalid typed value",
    InvalidValueObject => "invalid value object",
    InvalidValueObjectValue => "invalid value object value",
    InvalidVocabMapping => "invalid vocab mapping",
    IriConfusedWithPrefix => "IRI confused with prefix",
    KeywordRedefinition => "keyword redefinition",
    LoadingRemoteContextFailed => "loading remote context failed",
    ProtectedTermRedefinition => "protected term redefinition",
    /// A frame that is not a single map, or whose `@id` or `@type` is not a pattern.
    InvalidFrame => "invalid frame",
    /// An `@embed` flag that is not `@always`, `@once`, `@never` or a boolean.
    InvalidEmbedValue => "invalid @embed value",
}

/// Why a JSON-LD algorithm stopped.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum JsonLdError {
    /// The document, context or frame breaks a rule of the specifications.
    #[error("{}: {message}", .code.as_str())]
    Processing { code: ErrorCode, message: String },
    /// The context loader refused a context or could not read it.
    #[error("loading remote context failed: <{iri}>: {source}")]
    Load {
        iri: String,
        #[source]
        source: LoadError,
    },
    /// One of the [`Limits`](super::Limits) was reached.
    #[error("the JSON-LD {what} exceeds the limit of {limit}")]
    Limit { what: &'static str, limit: u64 },
    /// The caller's cancellation check asked the algorithm to stop.
    #[error("JSON-LD processing was cancelled")]
    Cancelled,
    /// The input is not JSON.
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// RDF that JSON-LD 1.1 has no form for.
    #[error("{0}")]
    Unsupported(String),
}

impl JsonLdError {
    #[cold]
    pub(super) fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        JsonLdError::Processing {
            code,
            message: message.into(),
        }
    }

    /// The specifications' code of this error, when they define one for it.
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            JsonLdError::Processing { code, .. } => Some(*code),
            JsonLdError::Load { .. } => Some(ErrorCode::LoadingRemoteContextFailed),
            _ => None,
        }
    }

    /// Whether the error stops the whole operation whatever encloses it, so that an
    /// enclosing step does not replace it with an error of its own.
    pub(super) fn is_abort(&self) -> bool {
        matches!(self, JsonLdError::Limit { .. } | JsonLdError::Cancelled)
    }
}

impl From<JsonLdError> for crate::Error {
    fn from(e: JsonLdError) -> Self {
        match e {
            JsonLdError::Cancelled => crate::Error::Cancelled,
            JsonLdError::Unsupported(m) => crate::Error::Unsupported(m),
            JsonLdError::Json(e) => crate::Error::RdfParse(format!("invalid JSON: {e}")),
            e => crate::Error::Invalid(e.to_string()),
        }
    }
}

pub(super) type Result<T> = std::result::Result<T, JsonLdError>;
