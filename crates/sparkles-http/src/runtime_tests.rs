//! Runtime tests that exercise private HTTP hooks.

#[cfg(feature = "auth")]
mod governance;
mod linked_data;
#[cfg(feature = "otel")]
mod otel;
