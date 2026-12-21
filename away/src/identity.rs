//! This computer's certificate for the away link and the fingerprint pinning both ways.

use std::sync::Arc;

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, Error, SignatureScheme};

pub const ALPN: &[u8] = b"lidlink";
pub(crate) const IDLE_TIMEOUT_MS: u32 = 30_000;

/// A fingerprint is the SHA-256 of a certificate's DER.
pub type Fingerprint = [u8; 32];

#[allow(deprecated)]
pub(crate) fn ring_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

#[derive(Clone)]
pub struct Identity {
    pub cert_der: Vec<u8>,
    /// PKCS#8.
    pub key_der: Vec<u8>,
}

impl Identity {
    /// A P-256 key and a minimal self-signed X.509 v3 certificate (CN=lidlink, valid 2020-2050, ECDSA-SHA256), the
    /// same bytes `PeerIdentity.certificate` builds on the phone and the Mac.
    pub fn generate() -> Identity {
        let mut serial: [u8; 8] = lidlink_core::random_bytes();
        serial[0] = (serial[0] & 0x7F).max(1);
        Identity::with_serial(&serial)
    }

    /// `serial` is put in the INTEGER as given, so it may be non-minimal or negative.
    pub(crate) fn with_serial(serial: &[u8]) -> Identity {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).expect("system random");
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).expect("own key");

        let ecdsa_sha256 = der::oid(&[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02]);
        let name = der::seq(&der::set(&der::seq(&[der::oid(&[0x55, 0x04, 0x03]), der::tlv(0x0C, b"lidlink")].concat())));
        let spki = der::seq(
            &[
                der::seq(&[der::oid(&[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01]), der::oid(&[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07])].concat()),
                der::tlv(0x03, &[&[0u8][..], pair.public_key().as_ref()].concat()),
            ]
            .concat(),
        );
        let tbs = der::seq(
            &[
                der::tlv(0xA0, &der::tlv(0x02, &[2])),
                der::tlv(0x02, serial),
                der::seq(&ecdsa_sha256),
                name.clone(),
                der::seq(&[der::tlv(0x17, b"200101000000Z"), der::tlv(0x17, b"491231235959Z")].concat()),
                name,
                spki,
            ]
            .concat(),
        );
        let signature = pair.sign(&rng, &tbs).expect("sign");
        let cert = der::seq(&[tbs, der::seq(&ecdsa_sha256), der::tlv(0x03, &[&[0u8][..], signature.as_ref()].concat())].concat());
        Identity { cert_der: cert, key_der: pkcs8.as_ref().to_vec() }
    }

    pub fn fingerprint(&self) -> [u8; 32] {
        fingerprint_of(&self.cert_der)
    }

    fn chain_and_key(&self) -> (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>) {
        (vec![CertificateDer::from(self.cert_der.clone())], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_der.clone())))
    }
}

pub fn fingerprint_of(cert_der: &[u8]) -> Fingerprint {
    lidlink_core::pairing::sha256(&[cert_der])
}

mod der {
    pub fn tlv(tag: u8, value: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        if value.len() < 0x80 {
            out.push(value.len() as u8);
        } else {
            let bytes: Vec<u8> = value.len().to_be_bytes().iter().copied().skip_while(|b| *b == 0).collect();
            out.push(0x80 | bytes.len() as u8);
            out.extend(bytes);
        }
        out.extend_from_slice(value);
        out
    }
    pub fn seq(value: &[u8]) -> Vec<u8> {
        tlv(0x30, value)
    }
    pub fn set(value: &[u8]) -> Vec<u8> {
        tlv(0x31, value)
    }
    pub fn oid(bytes: &[u8]) -> Vec<u8> {
        tlv(0x06, bytes)
    }
}

pub(crate) type Trusts = Arc<dyn Fn(&Fingerprint) -> bool + Send + Sync>;

/// Accepts a peer by the fingerprint of its certificate alone: no chain, names or dates, as on the phone.
struct Pinned {
    trusts: Trusts,
    provider: Arc<CryptoProvider>,
}

impl std::fmt::Debug for Pinned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pinned")
    }
}

impl Pinned {
    fn new(trusts: Trusts) -> Arc<Pinned> {
        Arc::new(Pinned { trusts, provider: ring_provider() })
    }

    fn check(&self, cert: &CertificateDer<'_>) -> Result<(), Error> {
        if (self.trusts)(&fingerprint_of(cert)) {
            Ok(())
        } else {
            Err(Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer))
        }
    }

    fn schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }

    /// The handshake signature, checked against the key of the pinned certificate. The certificate is not parsed by
    /// webpki (it refuses odd serials such as non-minimal or negative ones, which a phone may produce): the key is
    /// read by `spki_key` and ring checks the signature.
    fn signed(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        let algorithm: &'static dyn ring::signature::VerificationAlgorithm = match dss.scheme {
            SignatureScheme::ECDSA_NISTP256_SHA256 => &ring::signature::ECDSA_P256_SHA256_ASN1,
            SignatureScheme::ECDSA_NISTP384_SHA384 => &ring::signature::ECDSA_P384_SHA384_ASN1,
            SignatureScheme::ED25519 => &ring::signature::ED25519,
            SignatureScheme::RSA_PSS_SHA256 => &ring::signature::RSA_PSS_2048_8192_SHA256,
            SignatureScheme::RSA_PSS_SHA384 => &ring::signature::RSA_PSS_2048_8192_SHA384,
            SignatureScheme::RSA_PSS_SHA512 => &ring::signature::RSA_PSS_2048_8192_SHA512,
            _ => return Err(Error::PeerMisbehaved(rustls::PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme)),
        };
        let key = spki_key(cert).ok_or(Error::InvalidCertificate(rustls::CertificateError::BadEncoding))?;
        ring::signature::UnparsedPublicKey::new(algorithm, key)
            .verify(message, dss.signature())
            .map(|_| HandshakeSignatureValid::assertion())
            .map_err(|_| Error::InvalidCertificate(rustls::CertificateError::BadSignature))
    }
}

/// The subjectPublicKey bits of a certificate, found by walking the DER without checking anything else in it.
fn spki_key<'a>(cert: &'a [u8]) -> Option<&'a [u8]> {
    fn next<'a>(data: &mut &'a [u8]) -> Option<(u8, &'a [u8])> {
        let (&tag, rest) = data.split_first()?;
        let (&first, rest) = rest.split_first()?;
        let (length, rest) = if first < 0x80 {
            (first as usize, rest)
        } else {
            let count = (first & 0x7F) as usize;
            if count == 0 || count > 4 || rest.len() < count {
                return None;
            }
            (rest[..count].iter().fold(0usize, |n, b| (n << 8) | *b as usize), &rest[count..])
        };
        if rest.len() < length {
            return None;
        }
        *data = &rest[length..];
        Some((tag, &rest[..length]))
    }
    let mut cert = cert;
    let (_, body) = next(&mut cert)?;
    let mut body = body;
    let (_, tbs) = next(&mut body)?;
    let mut tbs = tbs;
    // [0] version (when present), serial, then signature, issuer, validity and subject
    let (tag, _) = next(&mut tbs)?;
    if tag == 0xA0 {
        next(&mut tbs)?;
    }
    for _ in 0..4 {
        next(&mut tbs)?;
    }
    let (_, spki) = next(&mut tbs)?;
    let mut spki = spki;
    next(&mut spki)?;
    let (tag, bits) = next(&mut spki)?;
    (tag == 0x03 && bits.first() == Some(&0)).then(|| &bits[1..])
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(&self, end_entity: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, Error> {
        self.check(end_entity).map(|_| ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        self.signed(message, cert, dss)
    }
    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        self.signed(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

impl ClientCertVerifier for Pinned {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(&self, end_entity: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: UnixTime) -> Result<ClientCertVerified, Error> {
        self.check(end_entity).map(|_| ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        self.signed(message, cert, dss)
    }
    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
        self.signed(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

fn transport() -> Arc<quinn::TransportConfig> {
    let mut transport = quinn::TransportConfig::default();
    transport.max_idle_timeout(Some(quinn::VarInt::from_u32(IDLE_TIMEOUT_MS).into()));
    transport.keep_alive_interval(Some(std::time::Duration::from_secs(10)));
    Arc::new(transport)
}

/// QUIC accepting any peer whose fingerprint passes `trusts`, which must also present a certificate.
pub(crate) fn server_config(identity: &Identity, trusts: Trusts) -> Result<quinn::ServerConfig, String> {
    let (chain, key) = identity.chain_and_key();
    let mut tls = rustls::ServerConfig::builder_with_provider(ring_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| e.to_string())?
        .with_client_cert_verifier(Pinned::new(trusts))
        .with_single_cert(chain, key)
        .map_err(|e| e.to_string())?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls).map_err(|e| e.to_string())?));
    config.transport_config(transport());
    Ok(config)
}

/// QUIC to one peer, accepted only if its certificate has exactly this fingerprint.
pub(crate) fn client_config(identity: &Identity, peer: Fingerprint) -> Result<quinn::ClientConfig, String> {
    let (chain, key) = identity.chain_and_key();
    let mut tls = rustls::ClientConfig::builder_with_provider(ring_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Pinned::new(Arc::new(move |seen| *seen == peer)))
        .with_client_auth_cert(chain, key)
        .map_err(|e| e.to_string())?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let mut config = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls).map_err(|e| e.to_string())?));
    config.transport_config(transport());
    Ok(config)
}

/// The fingerprint of the certificate the peer of a ready connection presented.
pub(crate) fn peer_fingerprint(connection: &quinn::Connection) -> Option<Fingerprint> {
    let chain = connection.peer_identity()?.downcast::<Vec<CertificateDer<'static>>>().ok()?;
    chain.first().map(|cert| fingerprint_of(cert))
}
