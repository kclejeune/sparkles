//! The sockets of the listener, with the TLS of the HTTP listener or without it.

use sparkles_runtime::auth::Peer;
use std::io;
use std::net::SocketAddr;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

#[derive(Clone)]
pub enum Transport {
    Plain,
    #[cfg(feature = "tls")]
    Tls(sparkles_runtime::tls::Sessions),
}

pub trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Duplex for T {}

impl sparkles_bolt::listener::Transport for Transport {
    type Certificate = Peer;
    type Stream = Box<dyn Duplex>;

    async fn open(
        &self,
        socket: TcpStream,
        #[cfg_attr(not(feature = "tls"), allow(unused_variables))] peer: SocketAddr,
    ) -> io::Result<(Box<dyn Duplex>, Option<Peer>)> {
        match self {
            Transport::Plain => Ok((Box::new(socket), None)),
            #[cfg(feature = "tls")]
            Transport::Tls(sessions) => {
                let (stream, peer) = sessions.open(socket, peer).await?;
                Ok((Box::new(stream), Some(peer)))
            }
        }
    }
}
