//! Where the contexts that a document names by IRI come from.
//!
//! Nothing here opens a network connection. [`OfflineLoader`], the default, refuses every
//! IRI, and [`MapLoader`] serves the contexts it was given. An application that wants to
//! fetch contexts supplies its own transport to [`PolicyLoader`], which hands it only the
//! IRIs that a [`RemotePolicy`] permits and checks where a redirect ended.

use serde_json::Value;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;

/// Why a loader did not return a context.
#[derive(Clone, Debug, thiserror::Error)]
#[error("{0}")]
pub struct LoadError(String);

impl LoadError {
    pub fn new(message: impl Into<String>) -> Self {
        LoadError(message.into())
    }
}

/// A context document and the IRI it was read from, which relative context IRIs in it
/// resolve against.
#[derive(Clone, Debug)]
pub struct RemoteDocument {
    pub document_url: String,
    pub document: Arc<Value>,
}

/// Resolves the IRI of a remote context, or of an `@import`, to a document. An operation
/// asks for each IRI once and keeps the answer until it ends.
pub trait ContextLoader: Send + Sync {
    fn load(&self, iri: &str) -> Result<RemoteDocument, LoadError>;
}

/// Refuses every context.
#[derive(Clone, Copy, Debug, Default)]
pub struct OfflineLoader;

impl ContextLoader for OfflineLoader {
    fn load(&self, _iri: &str) -> Result<RemoteDocument, LoadError> {
        Err(LoadError::new(
            "remote contexts are not loaded, and this one is not registered locally",
        ))
    }
}

/// Serves contexts held in memory, and asks another loader for the rest.
#[derive(Clone)]
pub struct MapLoader {
    documents: HashMap<String, Arc<Value>>,
    fallback: Arc<dyn ContextLoader>,
}

impl Default for MapLoader {
    fn default() -> Self {
        MapLoader {
            documents: HashMap::new(),
            fallback: Arc::new(OfflineLoader),
        }
    }
}

impl MapLoader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Serve `document`, a map with an `@context` entry, for `iri`.
    pub fn insert(&mut self, iri: impl Into<String>, document: Value) -> &mut Self {
        self.documents.insert(iri.into(), Arc::new(document));
        self
    }

    /// The loader to ask for a context that this one does not hold.
    pub fn with_fallback(mut self, fallback: Arc<dyn ContextLoader>) -> Self {
        self.fallback = fallback;
        self
    }

    pub fn is_empty(&self) -> bool {
        self.documents.is_empty()
    }
}

impl ContextLoader for MapLoader {
    fn load(&self, iri: &str) -> Result<RemoteDocument, LoadError> {
        match self.documents.get(iri) {
            Some(document) => Ok(RemoteDocument {
                document_url: iri.to_string(),
                document: document.clone(),
            }),
            None => self.fallback.load(iri),
        }
    }
}

/// The remote contexts that an application allows. An empty policy permits none.
///
/// Origins are matched whole, so `https://example.org` does not permit
/// `https://example.org.evil.test`, and an IRI with user information is always refused.
#[derive(Clone, Debug, Default)]
pub struct RemotePolicy {
    origins: Vec<(String, String)>,
}

impl RemotePolicy {
    /// Permit the contexts of an `http` or `https` origin such as `https://schema.org`.
    /// The origin has no path, query or user information.
    pub fn allow_origin(&mut self, origin: &str) -> Result<&mut Self, LoadError> {
        let iri = oxiri::Iri::parse(origin)
            .map_err(|e| LoadError::new(format!("invalid origin '{origin}': {e}")))?;
        let bare = matches!(iri.path(), "" | "/") && iri.query().is_none();
        let origin_of = origin_of(origin).filter(|_| bare && iri.fragment().is_none());
        self.origins.push(
            origin_of.ok_or_else(|| {
                LoadError::new(format!("'{origin}' is not an http or https origin"))
            })?,
        );
        Ok(self)
    }

    /// Whether the policy permits fetching `iri`.
    pub fn permits(&self, iri: &str) -> bool {
        origin_of(iri).is_some_and(|o| self.origins.contains(&o))
    }

    /// Whether an address is on the public internet. A transport checks each address that
    /// a permitted host name resolves to before it connects, so that a name which points
    /// into the private network is not followed there.
    pub fn is_public_address(address: IpAddr) -> bool {
        match address {
            IpAddr::V4(a) => {
                let [first, second, third, _] = a.octets();
                !(a.is_unspecified()
                    || a.is_loopback()
                    || a.is_private()
                    || a.is_link_local()
                    || a.is_multicast()
                    || a.is_broadcast()
                    || a.is_documentation()
                    || first == 0
                    || first >= 240
                    // shared address space, IETF assignments and benchmarking
                    || (first == 100 && (64..128).contains(&second))
                    || (first == 192 && second == 0 && third == 0)
                    || (first == 198 && (18..20).contains(&second)))
            }
            IpAddr::V6(a) => {
                if let Some(v4) = a.to_ipv4() {
                    // mapped and compatible addresses, and also `::1`
                    return a.to_ipv4_mapped().is_some() && Self::is_public_address(v4.into());
                }
                let s = a.segments();
                // only global unicast, without documentation, Teredo, 6to4 and NAT64,
                // which can carry a private IPv4 address
                (s[0] & 0xe000) == 0x2000
                    && !(s[0] == 0x2001 && (s[1] == 0 || s[1] == 0x0db8))
                    && s[0] != 0x2002
            }
        }
    }
}

/// The scheme and lower-case authority of an `http` or `https` IRI without user
/// information, with the scheme's own port left out.
fn origin_of(iri: &str) -> Option<(String, String)> {
    let iri = oxiri::Iri::parse(iri).ok()?;
    let scheme = iri.scheme().to_ascii_lowercase();
    let port = match scheme.as_str() {
        "http" => ":80",
        "https" => ":443",
        _ => return None,
    };
    let authority = iri.authority()?.to_ascii_lowercase();
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let authority = authority.strip_suffix(port).unwrap_or(&authority);
    Some((
        scheme,
        authority.strip_suffix(':').unwrap_or(authority).to_string(),
    ))
}

/// Fetches the contexts that a [`RemotePolicy`] permits with the application's transport.
///
/// The transport follows redirects at its own discretion and reports the final IRI as
/// [`RemoteDocument::document_url`]. A final IRI that the policy does not permit is
/// refused, but by then the transport has made the request, so a transport that follows
/// redirects also checks each hop with [`RemotePolicy::permits`] and each address with
/// [`RemotePolicy::is_public_address`].
pub struct PolicyLoader<F> {
    policy: RemotePolicy,
    fetch: F,
}

impl<F> PolicyLoader<F>
where
    F: Fn(&str) -> Result<RemoteDocument, LoadError> + Send + Sync,
{
    pub fn new(policy: RemotePolicy, fetch: F) -> Self {
        PolicyLoader { policy, fetch }
    }
}

impl<F> ContextLoader for PolicyLoader<F>
where
    F: Fn(&str) -> Result<RemoteDocument, LoadError> + Send + Sync,
{
    fn load(&self, iri: &str) -> Result<RemoteDocument, LoadError> {
        if !self.policy.permits(iri) {
            return Err(LoadError::new("the context policy does not permit it"));
        }
        let document = (self.fetch)(iri)?;
        if !self.policy.permits(&document.document_url) {
            return Err(LoadError::new(format!(
                "it redirects to <{}>, which the context policy does not permit",
                document.document_url
            )));
        }
        Ok(document)
    }
}
