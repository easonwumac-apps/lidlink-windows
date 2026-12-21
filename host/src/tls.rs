//! TLS 1.2 with a pre-shared key per pairing, as the phone's Network.framework speaks it (`Pairing.parameters`).

use openssl::ssl::{SslContext, SslContextBuilder, SslMethod, SslVersion};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// Identity ("host.device" or "host.device#generation") to its PSK (HMAC of the identity under the pairing key).
pub type PskTable = Arc<RwLock<HashMap<String, [u8; 32]>>>;

/// ECDHE first for forward secrecy, plain PSK for phones that offer only that.
const CIPHERS: &str = "ECDHE-PSK-CHACHA20-POLY1305:PSK-AES128-GCM-SHA256";

pub fn server_context(table: PskTable) -> Result<SslContext, openssl::error::ErrorStack> {
    let mut builder = SslContextBuilder::new(SslMethod::tls_server())?;
    builder.set_min_proto_version(Some(SslVersion::TLS1_2))?;
    builder.set_max_proto_version(Some(SslVersion::TLS1_2))?;
    builder.set_cipher_list(CIPHERS)?;
    builder.set_psk_server_callback(move |_ssl, identity, out| {
        let Some(identity) = identity.and_then(|i| std::str::from_utf8(i).ok()) else { return Ok(0) };
        let Some(psk) = table.read().unwrap().get(identity).copied() else { return Ok(0) };
        if out.len() < psk.len() {
            return Ok(0);
        }
        out[..psk.len()].copy_from_slice(&psk);
        Ok(psk.len())
    });
    Ok(builder.build())
}

/// The phone's side, for the test client.
#[allow(dead_code)]
pub fn client_context(identity: String, psk: [u8; 32]) -> Result<SslContext, openssl::error::ErrorStack> {
    let mut builder = SslContextBuilder::new(SslMethod::tls_client())?;
    builder.set_min_proto_version(Some(SslVersion::TLS1_2))?;
    builder.set_max_proto_version(Some(SslVersion::TLS1_2))?;
    builder.set_cipher_list(CIPHERS)?;
    builder.set_psk_client_callback(move |_ssl, _hint, identity_out, psk_out| {
        let name = identity.as_bytes();
        if identity_out.len() <= name.len() || psk_out.len() < psk.len() {
            return Ok(0);
        }
        identity_out[..name.len()].copy_from_slice(name);
        identity_out[name.len()] = 0;
        psk_out[..psk.len()].copy_from_slice(&psk);
        Ok(psk.len())
    });
    Ok(builder.build())
}
