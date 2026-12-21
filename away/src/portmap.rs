//! Asks the home router to forward the away port to this computer (NAT-PMP first,
//! then UPnP IGD), so a phone can reach it directly with no hole to punch.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use igd_next::aio::tokio::{search_gateway, Tokio};
use igd_next::aio::Gateway;
use igd_next::{AddPortError, PortMappingProtocol, SearchOptions};
use tokio::net::UdpSocket;

use lidlink_core::wire::AwayAddress;

const LEASE_SECS: u32 = 7200;
const NATPMP_PORT: u16 = 5351;

/// 10/8, 172.16/12, 192.168/16 and carrier-grade 100.64/10: an outside address no phone can reach.
pub fn is_private(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168) || (a == 100 && (64..=127).contains(&b)) || a == 0
}

/// The address phones can use, or none when the router has no usable outside address (double NAT) or gave no port.
pub fn outside(ip: Ipv4Addr, port: u16) -> Option<AwayAddress> {
    (port != 0 && !is_private(ip)).then(|| AwayAddress::new(ip.to_string(), port))
}

/// What the router granted.
pub struct Lease {
    pub ip: Ipv4Addr,
    pub port: u16,
    pub lifetime: Duration,
    via: Via,
}

enum Via {
    NatPmp(Ipv4Addr),
    Upnp(Gateway<Tokio>),
}

/// Asks for a mapping (or renews it); None when no router answers or it refuses.
pub async fn map(port: u16) -> Option<Lease> {
    if let Some(lease) = natpmp(port).await {
        return Some(lease);
    }
    upnp(port).await
}

/// Takes the mapping back; the lease would end anyway, this just does not leave the port open.
pub async fn unmap(lease: Lease, internal: u16) {
    match lease.via {
        Via::NatPmp(gateway) => {
            if let Some(socket) = connect(gateway).await {
                let _ = socket.send(&natpmp_map_request(internal, 0, 0)).await;
            }
        }
        Via::Upnp(gateway) => {
            let _ = gateway.remove_port(PortMappingProtocol::UDP, lease.port).await;
        }
    }
}

// NAT-PMP (RFC 6886)

pub fn natpmp_external_request() -> [u8; 2] {
    [0, 0]
}

pub fn natpmp_map_request(internal: u16, suggested: u16, lifetime: u32) -> [u8; 12] {
    let mut data = [0u8; 12];
    data[1] = 1;
    data[4..6].copy_from_slice(&internal.to_be_bytes());
    data[6..8].copy_from_slice(&suggested.to_be_bytes());
    data[8..].copy_from_slice(&lifetime.to_be_bytes());
    data
}

/// The router's outside address from an answer to `natpmp_external_request`.
pub fn natpmp_parse_external(data: &[u8]) -> Option<Ipv4Addr> {
    if data.len() < 12 || data[0] != 0 || data[1] != 128 || u16::from_be_bytes([data[2], data[3]]) != 0 {
        return None;
    }
    Some(Ipv4Addr::new(data[8], data[9], data[10], data[11]))
}

/// The outside port and lease seconds from an answer to `natpmp_map_request` for this internal port.
pub fn natpmp_parse_map(data: &[u8], internal: u16) -> Option<(u16, u32)> {
    if data.len() < 16 || data[0] != 0 || data[1] != 129 || u16::from_be_bytes([data[2], data[3]]) != 0 {
        return None;
    }
    if u16::from_be_bytes([data[8], data[9]]) != internal {
        return None;
    }
    Some((u16::from_be_bytes([data[10], data[11]]), u32::from_be_bytes([data[12], data[13], data[14], data[15]])))
}

async fn connect(gateway: Ipv4Addr) -> Option<UdpSocket> {
    let socket = UdpSocket::bind("0.0.0.0:0").await.ok()?;
    socket.connect(SocketAddr::from((gateway, NATPMP_PORT))).await.ok()?;
    Some(socket)
}

/// One request, resent with a doubling wait, as the RFC does (shorter: a router without NAT-PMP is the common case).
async fn exchange(socket: &UdpSocket, request: &[u8]) -> Option<Vec<u8>> {
    let mut wait = Duration::from_millis(250);
    for _ in 0..3 {
        socket.send(request).await.ok()?;
        let mut buffer = [0u8; 32];
        if let Ok(Ok(n)) = tokio::time::timeout(wait, socket.recv(&mut buffer)).await {
            return Some(buffer[..n].to_vec());
        }
        wait *= 2;
    }
    None
}

async fn natpmp(port: u16) -> Option<Lease> {
    let std::net::IpAddr::V4(gateway) = default_net::get_default_gateway().ok()?.ip_addr else { return None };
    let socket = connect(gateway).await?;
    let ip = natpmp_parse_external(&exchange(&socket, &natpmp_external_request()).await?)?;
    let (external, lifetime) = natpmp_parse_map(&exchange(&socket, &natpmp_map_request(port, port, LEASE_SECS)).await?, port)?;
    Some(Lease { ip, port: external, lifetime: Duration::from_secs(lifetime.into()), via: Via::NatPmp(gateway) })
}

async fn upnp(port: u16) -> Option<Lease> {
    let gateway = search_gateway(SearchOptions { timeout: Some(Duration::from_secs(2)), ..Default::default() }).await.ok()?;
    let std::net::IpAddr::V4(ip) = gateway.get_external_ip().await.ok()? else { return None };
    // The address this computer shows the router: where it would reach the gateway from.
    let probe = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    probe.connect(gateway.addr).ok()?;
    let local = SocketAddr::new(probe.local_addr().ok()?.ip(), port);
    let mut lease = LEASE_SECS;
    let added = match gateway.add_port(PortMappingProtocol::UDP, port, local, lease, "Lidlink").await {
        // Some routers only keep permanent mappings.
        Err(AddPortError::OnlyPermanentLeasesSupported) => {
            lease = 0;
            gateway.add_port(PortMappingProtocol::UDP, port, local, 0, "Lidlink").await
        }
        other => other,
    };
    added.ok()?;
    let lifetime = Duration::from_secs(if lease == 0 { 3600 } else { lease.into() });
    Some(Lease { ip, port, lifetime, via: Via::Upnp(gateway) })
}

/// When to renew: halfway through the lease, not sooner than a minute.
pub fn renew_after(lifetime: Duration) -> Duration {
    (lifetime / 2).max(Duration::from_secs(60))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_and_carrier_grade_outside_addresses_are_refused() {
        for text in ["10.1.2.3", "172.16.0.1", "172.31.255.255", "192.168.1.1", "100.64.0.1", "100.127.255.255", "0.0.0.0"] {
            assert!(is_private(text.parse().unwrap()), "{text}");
            assert_eq!(outside(text.parse().unwrap(), 5000), None, "{text}");
        }
        for text in ["172.15.0.1", "172.32.0.1", "100.63.255.255", "100.128.0.1", "203.0.113.9", "8.8.8.8"] {
            assert!(!is_private(text.parse().unwrap()), "{text}");
        }
        assert_eq!(outside("203.0.113.9".parse().unwrap(), 0), None);
        let found = outside("203.0.113.9".parse().unwrap(), 41234).unwrap();
        assert_eq!((found.host.as_str(), found.port, found.strict), ("203.0.113.9", 41234, false));
    }

    #[test]
    fn natpmp_requests_are_laid_out_as_the_rfc_says() {
        assert_eq!(natpmp_map_request(0x1234, 0x5678, 7200), [0, 1, 0, 0, 0x12, 0x34, 0x56, 0x78, 0, 0, 0x1c, 0x20]);
        assert_eq!(natpmp_external_request(), [0, 0]);
    }

    #[test]
    fn natpmp_answers_are_parsed_and_errors_refused() {
        let external = [0, 128, 0, 0, 0, 0, 0, 9, 203, 0, 113, 9];
        assert_eq!(natpmp_parse_external(&external), Some("203.0.113.9".parse().unwrap()));
        let mut refused = external;
        refused[3] = 2;
        assert_eq!(natpmp_parse_external(&refused), None);
        assert_eq!(natpmp_parse_external(&external[..8]), None);

        let map = [0, 129, 0, 0, 0, 0, 0, 9, 0x12, 0x34, 0xA0, 0x01, 0, 0, 0x1c, 0x20];
        assert_eq!(natpmp_parse_map(&map, 0x1234), Some((0xA001, 7200)));
        assert_eq!(natpmp_parse_map(&map, 0x1235), None);
        let mut failed = map;
        failed[3] = 4;
        assert_eq!(natpmp_parse_map(&failed, 0x1234), None);
        assert_eq!(natpmp_parse_map(&map[..12], 0x1234), None);
    }

    #[test]
    fn renewal_is_halfway_but_not_busier_than_a_minute() {
        assert_eq!(renew_after(Duration::from_secs(7200)), Duration::from_secs(3600));
        assert_eq!(renew_after(Duration::from_secs(30)), Duration::from_secs(60));
    }

    /// Against this machine's own router: `cargo test -p lidlink-away live_portmap -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn live_portmap() {
        let socket = UdpSocket::bind("0.0.0.0:0").await.unwrap();
        let port = socket.local_addr().unwrap().port();
        match map(port).await {
            Some(lease) => {
                let via = if matches!(lease.via, Via::NatPmp(_)) { "NAT-PMP" } else { "UPnP" };
                eprintln!("router granted {via}: {}:{} for {:?}, usable by phones: {:?}", lease.ip, lease.port, lease.lifetime, outside(lease.ip, lease.port));
                unmap(lease, port).await;
            }
            None => eprintln!("router refused or does not answer"),
        }
    }
}
