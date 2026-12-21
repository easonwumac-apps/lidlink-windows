//! The home link's listener: TCP on the tailnet port when free (so a phone can dial the Tailscale address), TLS-PSK.

use crate::host::Host;
use crate::session::Session;
use lidlink_core::wire::TAILNET_PORT;
use openssl::ssl::{Ssl, SslContext};
use socket2::{Domain, Protocol, Socket, Type};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

fn bind(address: SocketAddr, dual: bool) -> std::io::Result<TcpListener> {
    let domain = if address.is_ipv6() { Domain::IPV6 } else { Domain::IPV4 };
    let socket = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
    if dual {
        socket.set_only_v6(false)?;
    }
    socket.set_nonblocking(true)?;
    socket.bind(&address.into())?;
    socket.listen(64)?;
    TcpListener::from_std(socket.into())
}

/// Binds: a fixed loopback port for tests; otherwise the tailnet port (dual-stack), any port if it is taken.
pub fn listen(host: &Host) -> std::io::Result<TcpListener> {
    if let Some(port) = host.options.port {
        return bind(SocketAddr::from(([127, 0, 0, 1], port)), false);
    }
    for port in [TAILNET_PORT, 0] {
        if let Ok(listener) = bind(SocketAddr::from(([0u16; 8], port)), true) {
            return Ok(listener);
        }
        if let Ok(listener) = bind(SocketAddr::from(([0, 0, 0, 0], port)), false) {
            return Ok(listener);
        }
    }
    bind(SocketAddr::from(([0, 0, 0, 0], 0)), false)
}

pub async fn serve(host: Arc<Host>, listener: TcpListener, context: SslContext) {
    if let Ok(address) = listener.local_addr() {
        host.port.store(address.port(), Ordering::Relaxed);
        eprintln!("listening on {address}");
    }
    // Anyone who can reach the port can open connections before proving anything: their number is bounded.
    let handshakes = Arc::new(tokio::sync::Semaphore::new(32));
    let failures = Arc::new(AtomicU64::new(0));
    loop {
        let Ok((tcp, remote)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        };
        let Ok(permit) = handshakes.clone().try_acquire_owned() else { continue };
        let _ = tcp.set_nodelay(true);
        let host = host.clone();
        let context = context.clone();
        let failures = failures.clone();
        tokio::spawn(async move {
            let local = tcp.local_addr().ok();
            let Ok(ssl) = Ssl::new(&context) else { return };
            let Ok(mut stream) = tokio_openssl::SslStream::new(ssl, tcp) else { return };
            match tokio::time::timeout(Duration::from_secs(10), Pin::new(&mut stream).accept()).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    let n = failures.fetch_add(1, Ordering::Relaxed) + 1;
                    if n <= 20 || n % 1000 == 0 {
                        eprintln!("tls from {remote}: {e} ({n} failed so far)");
                    }
                    return;
                }
                Err(_) => return,
            }
            drop(permit);
            let (reader, writer) = tokio::io::split(stream);
            Session::run(host, reader, writer, false, Some(unmap(remote)), local.map(unmap)).await;
        });
    }
}

/// An IPv4 peer on the dual-stack socket arrives as ::ffff:a.b.c.d.
fn unmap(address: SocketAddr) -> SocketAddr {
    match address {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(v4.into(), v6.port()),
            None => address,
        },
        v4 => v4,
    }
}
