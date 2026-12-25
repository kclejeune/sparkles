//! The Bolt v5 protocol for read-only Cypher queries (spec F29).
//!
//! The crate has three layers. The codec handles PackStream ([`packstream`]), message
//! chunks ([`frame`]) and the version handshake ([`handshake`]) on byte slices. The state
//! machine ([`state`]) turns messages into actions without doing I/O. The connection
//! driver ([`connection`]) owns a socket, its timeouts and the queue of requests, and
//! performs the actions through a [`Backend`], which the server implements.
//!
//! Everything here reads input of peers that nobody has authenticated, so a length is
//! checked before it is allocated and each stage has a limit.
#![forbid(unsafe_code)]

pub mod backend;
pub mod connection;
pub mod discovery;
pub mod frame;
pub mod handshake;
pub mod listener;
pub mod message;
pub mod packstream;
mod queue;
pub mod state;
pub mod status;
pub mod temporal;
mod wire;

pub use backend::{Account, Backend, Cancel};
pub use connection::{Config, Peer, Stats};
pub use handshake::Version;
pub use packstream::Value;
pub use status::{Failure, Note, Status};
