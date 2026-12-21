//! This computer's addresses.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use windows::Win32::NetworkManagement::IpHelper::{GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6};

/// Unicast addresses of adapters that are up, loopback excluded.
pub fn addresses() -> Vec<IpAddr> {
    let mut size = 16 * 1024u32;
    let mut buffer = vec![0u8; size as usize];
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST;
    let mut status = unsafe { GetAdaptersAddresses(AF_UNSPEC.0 as u32, flags, None, Some(buffer.as_mut_ptr() as *mut _), &mut size) };
    if status == 111 {
        buffer = vec![0u8; size as usize];
        status = unsafe { GetAdaptersAddresses(AF_UNSPEC.0 as u32, flags, None, Some(buffer.as_mut_ptr() as *mut _), &mut size) };
    }
    if status != 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut adapter = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !adapter.is_null() {
        let a = unsafe { &*adapter };
        if a.OperStatus == IfOperStatusUp {
            let mut unicast = a.FirstUnicastAddress;
            while !unicast.is_null() {
                let u = unsafe { &*unicast };
                let sockaddr = u.Address.lpSockaddr;
                if !sockaddr.is_null() {
                    let family = unsafe { (*sockaddr).sa_family };
                    if family == AF_INET {
                        let v4 = unsafe { &*(sockaddr as *const SOCKADDR_IN) };
                        let ip = Ipv4Addr::from(u32::from_be(unsafe { v4.sin_addr.S_un.S_addr }));
                        if !ip.is_loopback() && !ip.is_link_local() {
                            out.push(IpAddr::V4(ip));
                        }
                    } else if family == AF_INET6 {
                        let v6 = unsafe { &*(sockaddr as *const SOCKADDR_IN6) };
                        let ip = Ipv6Addr::from(unsafe { v6.sin6_addr.u.Byte });
                        if !ip.is_loopback() {
                            out.push(IpAddr::V6(ip));
                        }
                    }
                }
                unicast = u.Next;
            }
        }
        adapter = a.Next;
    }
    out
}

/// The Tailscale address (100.64.0.0/10), while Tailscale is up.
pub fn tailnet() -> Option<Ipv4Addr> {
    addresses().into_iter().find_map(|ip| match ip {
        IpAddr::V4(v4) if v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]) => Some(v4),
        _ => None,
    })
}
