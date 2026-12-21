//! Wake-on-LAN, as the Mac does it: a magic packet for another computer on this network (WAKE frame), and this PC's own
//! wake info for `HostInfo`.

use lidlink_core::wire::Wake;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
    IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{AF_INET, AF_UNSPEC, SOCKADDR_IN};

const PORT: u16 = 9;
const IF_TYPE_ETHERNET: u32 = 6;
const IF_TYPE_WIFI: u32 = 71;

/// Six 0xFF, then the hardware address sixteen times; None unless `hardware` holds 12 hex digits.
pub fn packet(hardware: &str) -> Option<Vec<u8>> {
    let digits: Vec<u8> = hardware.chars().filter(char::is_ascii_hexdigit).map(|c| c.to_digit(16).unwrap() as u8).collect();
    if digits.len() != 12 {
        return None;
    }
    let mac: Vec<u8> = digits.chunks(2).map(|pair| pair[0] << 4 | pair[1]).collect();
    let mut out = vec![0xFF; 6];
    for _ in 0..16 {
        out.extend_from_slice(&mac);
    }
    Some(out)
}

/// Sends the packet to the network's broadcast address and to everyone (port 9); false if nothing was sent.
pub fn send(wake: &Wake) -> bool {
    let Some(packet) = packet(&wake.hardware) else { return false };
    let mut targets = Vec::new();
    if let Ok(broadcast) = wake.broadcast.parse::<Ipv4Addr>() {
        targets.push(SocketAddr::from((broadcast, PORT)));
    }
    targets.push(SocketAddr::from((Ipv4Addr::BROADCAST, PORT)));
    send_to(&packet, &targets)
}

/// A WAKE frame's payload (JSON `HostInfo.Wake`).
pub fn handle(payload: &[u8]) -> bool {
    serde_json::from_slice::<Wake>(payload).map(|wake| send(&wake)).unwrap_or(false)
}

fn send_to(packet: &[u8], targets: &[SocketAddr]) -> bool {
    let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else { return false };
    let _ = socket.set_broadcast(true);
    let mut sent = false;
    for target in targets {
        if socket.send_to(packet, target).is_ok_and(|n| n == packet.len()) {
            sent = true;
        }
    }
    sent
}

struct Candidate {
    metric: u32,
    wired: bool,
    mac: [u8; 6],
    address: Ipv4Addr,
    prefix: u8,
}

fn broadcast(address: Ipv4Addr, prefix: u8) -> Ipv4Addr {
    let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix.min(32) as u32) };
    Ipv4Addr::from(u32::from(address) | !mask)
}

/// The adapter Windows prefers for the default route (lowest metric, wired first on a tie) and its network.
fn pick(mut candidates: Vec<Candidate>) -> Option<Wake> {
    candidates.sort_by_key(|c| (c.metric, !c.wired));
    let c = candidates.first()?;
    Some(Wake { hardware: c.mac.iter().map(|b| format!("{b:02x}")).collect(), broadcast: broadcast(c.address, c.prefix).to_string() })
}

/// This PC's own wake info: the wired or Wi-Fi adapter that is up with an IPv4 address and a default gateway.
pub fn own() -> Option<Wake> {
    let mut size = 32 * 1024u32;
    let mut buffer = vec![0u8; size as usize];
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut status = unsafe { GetAdaptersAddresses(AF_UNSPEC.0 as u32, flags, None, Some(buffer.as_mut_ptr() as *mut _), &mut size) };
    if status == 111 {
        buffer = vec![0u8; size as usize];
        status = unsafe { GetAdaptersAddresses(AF_UNSPEC.0 as u32, flags, None, Some(buffer.as_mut_ptr() as *mut _), &mut size) };
    }
    if status != 0 {
        return None;
    }
    let mut candidates = Vec::new();
    let mut adapter = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !adapter.is_null() {
        let a = unsafe { &*adapter };
        adapter = a.Next;
        if a.OperStatus != IfOperStatusUp || !(a.IfType == IF_TYPE_ETHERNET || a.IfType == IF_TYPE_WIFI) || a.PhysicalAddressLength != 6 {
            continue;
        }
        let mut gateway = false;
        let mut g = a.FirstGatewayAddress;
        while !g.is_null() {
            let entry = unsafe { &*g };
            let sockaddr = entry.Address.lpSockaddr;
            gateway |= !sockaddr.is_null() && unsafe { (*sockaddr).sa_family } == AF_INET;
            g = entry.Next;
        }
        if !gateway {
            continue;
        }
        let mut unicast = a.FirstUnicastAddress;
        while !unicast.is_null() {
            let u = unsafe { &*unicast };
            unicast = u.Next;
            let sockaddr = u.Address.lpSockaddr;
            if sockaddr.is_null() || unsafe { (*sockaddr).sa_family } != AF_INET {
                continue;
            }
            let v4 = unsafe { &*(sockaddr as *const SOCKADDR_IN) };
            let address = Ipv4Addr::from(u32::from_be(unsafe { v4.sin_addr.S_un.S_addr }));
            if address.is_loopback() || address.is_link_local() || address.is_unspecified() {
                continue;
            }
            let mut mac = [0u8; 6];
            mac.copy_from_slice(&a.PhysicalAddress[..6]);
            candidates.push(Candidate {
                metric: a.Ipv4Metric,
                wired: a.IfType == IF_TYPE_ETHERNET,
                mac,
                address,
                prefix: u.OnLinkPrefixLength,
            });
            break;
        }
    }
    pick(candidates)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_packet_bytes() {
        let p = packet("AA:bb-cc dd:ee:01").unwrap();
        assert_eq!(p.len(), 102);
        assert_eq!(&p[..6], &[0xFF; 6]);
        for i in 0..16 {
            assert_eq!(&p[6 + i * 6..12 + i * 6], &[0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x01]);
        }
        assert!(packet("aabbccddee").is_none());
        assert!(packet("aabbccddeeffaa").is_none());
        assert!(packet("zzbbccddeeff").is_none());
    }

    #[test]
    fn sends_the_packet_to_a_test_socket() {
        let listener = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
        let target = listener.local_addr().unwrap();
        let expected = packet("0123456789ab").unwrap();
        assert!(send_to(&expected, &[target]));
        let mut got = [0u8; 200];
        let n = listener.recv(&mut got).unwrap();
        assert_eq!(&got[..n], &expected[..]);
    }

    #[test]
    fn bad_hardware_sends_nothing() {
        assert!(!send(&Wake { hardware: "nope".into(), broadcast: "127.0.0.1".into() }));
        assert!(!handle(b"not json"));
    }

    #[test]
    fn broadcast_from_prefix() {
        assert_eq!(broadcast(Ipv4Addr::new(192, 168, 1, 37), 24), Ipv4Addr::new(192, 168, 1, 255));
        assert_eq!(broadcast(Ipv4Addr::new(10, 1, 2, 3), 16), Ipv4Addr::new(10, 1, 255, 255));
        assert_eq!(broadcast(Ipv4Addr::new(172, 16, 5, 9), 22), Ipv4Addr::new(172, 16, 7, 255));
    }

    #[test]
    fn picks_lowest_metric_then_wired() {
        let c = |metric, wired, last: u8| Candidate { metric, wired, mac: [0, 0, 0, 0, 0, last], address: Ipv4Addr::new(192, 168, 0, 5), prefix: 24 };
        let wake = pick(vec![c(25, false, 1), c(10, true, 2), c(10, false, 3)]).unwrap();
        assert_eq!(wake, Wake { hardware: "000000000002".into(), broadcast: "192.168.0.255".into() });
        let wake = pick(vec![c(10, false, 3), c(10, true, 4)]).unwrap();
        assert_eq!(wake.hardware, "000000000004");
        assert!(pick(Vec::new()).is_none());
    }

    #[test]
    fn own_is_well_formed() {
        if let Some(wake) = own() {
            assert_eq!(wake.hardware.len(), 12);
            assert!(wake.hardware.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
            assert!(wake.broadcast.parse::<Ipv4Addr>().is_ok());
        }
    }
}
