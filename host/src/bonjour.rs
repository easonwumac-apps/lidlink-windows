//! Advertises `<hostID>._lidlink._tcp.local` through Windows' own mDNS responder, so the phone's Bonjour browser finds
//! this computer by the name its pairing carries.

use std::ffi::c_void;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::NetworkManagement::Dns::{
    DnsServiceConstructInstance, DnsServiceDeRegister, DnsServiceFreeInstance, DnsServiceRegister, DNS_QUERY_REQUEST_VERSION1,
    DNS_SERVICE_INSTANCE, DNS_SERVICE_REGISTER_REQUEST,
};

/// DNS_REQUEST_PENDING (winerror.h).
const DNS_REQUEST_PENDING: u32 = 9506;

pub struct Advertisement {
    instance: *mut DNS_SERVICE_INSTANCE,
}

unsafe impl Send for Advertisement {}

/// The instance it reports is not freed here: whether it aliases ours is undocumented, and a double free would crash.
unsafe extern "system" fn registered(status: u32, _context: *const c_void, _instance: *const DNS_SERVICE_INSTANCE) {
    if status != 0 {
        eprintln!("bonjour: register status {status}");
    }
}

impl Advertisement {
    pub fn start(host_id: &str, port: u16) -> Option<Advertisement> {
        let computer = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "lidlink-pc".into());
        let service = HSTRING::from(format!("{host_id}._lidlink._tcp.local"));
        let hostname = HSTRING::from(format!("{computer}.local"));
        let instance = unsafe {
            DnsServiceConstructInstance(PCWSTR(service.as_ptr()), PCWSTR(hostname.as_ptr()), None, None, port, 0, 0, 0, std::ptr::null(), std::ptr::null())
        };
        if instance.is_null() {
            return None;
        }
        let request = DNS_SERVICE_REGISTER_REQUEST {
            Version: DNS_QUERY_REQUEST_VERSION1.0,
            InterfaceIndex: 0,
            pServiceInstance: instance,
            pRegisterCompletionCallback: Some(registered),
            pQueryContext: std::ptr::null_mut(),
            hCredentials: Default::default(),
            unicastEnabled: false.into(),
        };
        let status = unsafe { DnsServiceRegister(&request, None) };
        if status != DNS_REQUEST_PENDING {
            eprintln!("bonjour: DnsServiceRegister {status}");
            unsafe { DnsServiceFreeInstance(instance) };
            return None;
        }
        Some(Advertisement { instance })
    }
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        let request = DNS_SERVICE_REGISTER_REQUEST {
            Version: DNS_QUERY_REQUEST_VERSION1.0,
            InterfaceIndex: 0,
            pServiceInstance: self.instance,
            pRegisterCompletionCallback: Some(registered),
            pQueryContext: std::ptr::null_mut(),
            hCredentials: Default::default(),
            unicastEnabled: false.into(),
        };
        unsafe {
            DnsServiceDeRegister(&request, None);
            DnsServiceFreeInstance(self.instance);
        }
    }
}
