//! STUN from the away port itself. The QUIC endpoint owns that UDP socket, so it is wrapped:
//! binding responses for a pending transaction are taken out of the receive path, everything else goes to QUIC, and
//! requests leave through the same socket, so the router maps the very 5-tuple QUIC uses.

use std::collections::HashMap;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use tokio::sync::oneshot;

use lidlink_core::wire::AwayAddress;

/// By address first: DNS filters block STUN names to stop WebRTC address leaks, and a blocked name hangs for the timeout.
pub const LITERALS: [&str; 2] = ["74.125.250.129:19302", "162.159.207.0:3478"];
pub const SERVERS: [&str; 2] = ["stun.l.google.com:19302", "stun.cloudflare.com:3478"];
const MAGIC: [u8; 4] = [0x21, 0x12, 0xA4, 0x42];
const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mapped {
    pub host: String,
    pub port: u16,
}

pub fn request() -> ([u8; 20], [u8; 12]) {
    let transaction: [u8; 12] = lidlink_core::random_bytes();
    let mut data = [0u8; 20];
    data[..2].copy_from_slice(&[0x00, 0x01]);
    data[4..8].copy_from_slice(&MAGIC);
    data[8..].copy_from_slice(&transaction);
    (data, transaction)
}

fn transaction_of(data: &[u8]) -> Option<[u8; 12]> {
    if data.len() >= 20 && data[0] == 0x01 && data[1] == 0x01 && data[4..8] == MAGIC {
        data[8..20].try_into().ok()
    } else {
        None
    }
}

/// The XOR-MAPPED-ADDRESS (IPv4) of a binding success response for this transaction.
pub fn parse(data: &[u8], transaction: &[u8; 12]) -> Option<Mapped> {
    if transaction_of(data)? != *transaction {
        return None;
    }
    let mut index = 20;
    while index + 4 <= data.len() {
        let kind = u16::from_be_bytes([data[index], data[index + 1]]);
        let length = u16::from_be_bytes([data[index + 2], data[index + 3]]) as usize;
        let value = index + 4;
        if value + length > data.len() {
            return None;
        }
        if kind == 0x0020 && length >= 8 && data[value + 1] == 0x01 {
            let port = u16::from_be_bytes([data[value + 2], data[value + 3]]) ^ 0x2112;
            let octets: Vec<u8> = (0..4).map(|i| data[value + 4 + i] ^ MAGIC[i]).collect();
            return Some(Mapped { host: Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3]).to_string(), port });
        }
        index = value + length.div_ceil(4) * 4;
    }
    None
}

type Pending = Arc<Mutex<HashMap<[u8; 12], oneshot::Sender<Vec<u8>>>>>;

/// The socket QUIC runs on, which also answers STUN questions.
#[derive(Debug)]
pub struct StunSocket {
    inner: Arc<dyn AsyncUdpSocket>,
    pending: Pending,
}

impl StunSocket {
    pub fn new(inner: Arc<dyn AsyncUdpSocket>) -> Arc<StunSocket> {
        Arc::new(StunSocket { inner, pending: Pending::default() })
    }

    /// Asks one server and waits up to the timeout.
    pub async fn query(&self, server: SocketAddr) -> Option<Mapped> {
        let (request, transaction) = request();
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(transaction, tx);
        let result = async {
            self.send(server, &request).await.ok()?;
            let response = rx.await.ok()?;
            parse(&response, &transaction)
        };
        let mapped = tokio::time::timeout(TIMEOUT, result).await.ok().flatten();
        self.pending.lock().unwrap().remove(&transaction);
        mapped
    }

    /// Literal address first, then the name in case it moved; not both at once (the second would be refused).
    pub async fn ask(&self, index: usize) -> Option<Mapped> {
        if let Some(mapped) = self.query_text(LITERALS[index]).await {
            return Some(mapped);
        }
        self.query_text(SERVERS[index]).await
    }

    async fn query_text(&self, server: &str) -> Option<Mapped> {
        let addresses: Vec<SocketAddr> = tokio::net::lookup_host(server).await.ok()?.collect();
        for address in addresses {
            if let Some(mapped) = self.query(address).await {
                return Some(mapped);
            }
        }
        None
    }

    /// The public address for this port; `strict` when a second server sees another port.
    pub async fn locate(&self) -> Option<AwayAddress> {
        let first = self.ask(0).await?;
        let second = self.ask(1).await;
        let strict = second.is_some_and(|second| second.port != first.port);
        Some(AwayAddress { host: first.host, port: first.port, strict, time: lidlink_core::swift_now() })
    }

    async fn send(&self, destination: SocketAddr, contents: &[u8]) -> io::Result<()> {
        let destination = match destination {
            SocketAddr::V4(v4) if self.inner.local_addr()?.is_ipv6() => SocketAddr::new(IpAddr::V6(v4.ip().to_ipv6_mapped()), v4.port()),
            other => other,
        };
        let transmit = Transmit { destination, ecn: None, contents, segment_size: None, src_ip: None };
        loop {
            match self.inner.try_send(&transmit) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => tokio::time::sleep(Duration::from_millis(5)).await,
                other => return other,
            }
        }
    }

    fn take_responses(&self, buffers: &mut [IoSliceMut<'_>], meta: &mut [RecvMeta], count: usize) -> usize {
        let mut pending = self.pending.lock().unwrap();
        if pending.is_empty() {
            return count;
        }
        let mut kept = 0;
        for i in 0..count {
            let length = meta[i].len;
            let single = meta[i].stride >= length;
            let waiting = if single { transaction_of(&buffers[i][..length]).and_then(|t| pending.remove(&t)) } else { None };
            match waiting {
                Some(tx) => {
                    let _ = tx.send(buffers[i][..length].to_vec());
                }
                None => {
                    if kept != i {
                        let data = buffers[i][..length].to_vec();
                        buffers[kept][..length].copy_from_slice(&data);
                        meta[kept] = meta[i];
                    }
                    kept += 1;
                }
            }
        }
        kept
    }
}

impl AsyncUdpSocket for StunSocket {
    fn create_io_poller(self: Arc<Self>) -> std::pin::Pin<Box<dyn UdpPoller>> {
        self.inner.clone().create_io_poller()
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        self.inner.try_send(transmit)
    }

    fn poll_recv(&self, cx: &mut Context, bufs: &mut [IoSliceMut<'_>], meta: &mut [RecvMeta]) -> Poll<io::Result<usize>> {
        loop {
            match self.inner.poll_recv(cx, bufs, meta) {
                Poll::Ready(Ok(count)) => match self.take_responses(bufs, meta, count) {
                    0 if count > 0 => continue,
                    kept => return Poll::Ready(Ok(kept)),
                },
                other => return other,
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        self.inner.max_transmit_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.inner.max_receive_segments()
    }

    fn may_fragment(&self) -> bool {
        self.inner.may_fragment()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 5769 section 2.2: the sample IPv4 response (SOFTWARE attribute, then XOR-MAPPED-ADDRESS 192.0.2.1:32853).
    fn sample() -> (Vec<u8>, [u8; 12]) {
        let transaction = [0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae];
        let mut data = vec![0x01, 0x01, 0x00, 0x14, 0x21, 0x12, 0xa4, 0x42];
        data.extend_from_slice(&transaction);
        data.extend_from_slice(&[0x80, 0x22, 0x00, 0x0b]);
        data.extend_from_slice(b"test vector");
        data.push(0x20);
        data.extend_from_slice(&[0x00, 0x20, 0x00, 0x08, 0x00, 0x01, 0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43]);
        let length = (data.len() - 20) as u16;
        data[2..4].copy_from_slice(&length.to_be_bytes());
        (data, transaction)
    }

    #[test]
    fn xor_mapped_address_is_decoded_after_a_padded_attribute() {
        let (data, transaction) = sample();
        assert_eq!(parse(&data, &transaction), Some(Mapped { host: "192.0.2.1".into(), port: 32853 }));
    }

    #[test]
    fn another_transaction_or_a_truncated_answer_is_ignored() {
        let (data, transaction) = sample();
        let mut other = transaction;
        other[0] ^= 1;
        assert_eq!(parse(&data, &other), None);
        assert_eq!(parse(&data[..data.len() - 3], &transaction), None);
        let (request, _) = request();
        assert_eq!(parse(&request, &transaction), None);
    }
}
