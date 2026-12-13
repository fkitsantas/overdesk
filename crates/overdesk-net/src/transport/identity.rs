// SPDX-License-Identifier: AGPL-3.0-only
//! This device's certificate and key, and the verifier that leaves trust to the pinned fingerprint.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};
use zeroize::Zeroizing;

use super::error::{NetError, tls};
use crate::pairing::{Fingerprint, fingerprint};

/// TLS server name of a dial that proves nothing (first pairing); certificates are pinned by
/// fingerprint, never matched by name. A dial to a paired device sends a keyed name instead (see
/// [`super::gate::dial_name`]).
pub(super) const SERVER_NAME: &str = "overdesk";

/// This device's long-lived certificate and private key.
///
/// The certificate is self-signed; peers trust it only through the fingerprint pinned
/// at pairing time. The private key never leaves this struct except via the store.
pub struct Identity {
    /// Self-signed X.509 certificate in DER form, presented to the peers the node's gate allows.
    pub(super) cert: CertificateDer<'static>,
    /// PKCS#8 private key matching `cert`; it signs the TLS handshake, which proves to
    /// the peer that this device owns the certificate. Wiped on drop.
    key: Zeroizing<Vec<u8>>,
}

impl Identity {
    /// Generates a fresh self-signed certificate and key pair for this device.
    ///
    /// This only generates; [`crate::store::Store::identity`] persists the key through the
    /// OS key store (Keychain, DPAPI, Secret Service, or a 0600 file).
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Tls`] if key or certificate generation fails.
    pub fn generate() -> Result<Self, NetError> {
        // Named, as rcgen's default changes between versions and every Overdesk takes only this one (see `schemes`).
        let params = rcgen::CertificateParams::new(vec![SERVER_NAME.into()]).map_err(tls)?;
        let mut key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(tls)?;
        let cert = params.self_signed(&key).map(|c| c.der().clone());
        let der = Zeroizing::new(key.serialize_der());
        // serialize_der hands out a copy: rcgen's own buffer is freed unwiped unless wiped here, on every path.
        zeroize::Zeroize::zeroize(&mut key);
        Ok(Self {
            cert: cert.map_err(tls)?,
            key: der,
        })
    }

    /// SHA-256 fingerprint of this device's certificate: the value peers pin.
    pub fn fingerprint(&self) -> Fingerprint {
        fingerprint(&self.cert)
    }

    /// This device's certificate in DER form, as peers see it.
    ///
    /// Extension API used by Overdesk Pro: sent with a [`sign`](Self::sign) signature, it proves which
    /// device holds the key.
    #[doc(hidden)]
    pub fn cert_der(&self) -> &[u8] {
        &self.cert
    }

    /// Signs `msg` with this device's key: ECDSA P-256 over SHA-256, as 64 bytes `r || s`.
    ///
    /// Extension API used by Overdesk Pro: it proves that its caller holds this device's key.
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Tls`] if the key is unusable.
    #[doc(hidden)]
    pub fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, NetError> {
        use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
        let rng = aws_lc_rs::rand::SystemRandom::new();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &self.key)
            .map_err(|_| tls("unusable device key"))?;
        Ok(pair
            .sign(&rng, msg)
            .map_err(|_| tls("signing failed"))?
            .as_ref()
            .to_vec())
    }

    /// `(certificate DER, PKCS#8 private key DER)` for persisting.
    pub(crate) fn to_der(&self) -> (Vec<u8>, Zeroizing<Vec<u8>>) {
        (self.cert.to_vec(), self.key.clone())
    }

    /// Rebuilds an identity from bytes previously produced by [`Identity::to_der`].
    /// The pair is not validated here; a corrupt key is reported as [`NetError::Tls`]
    /// when [`Node::bind`] builds the TLS configuration.
    pub(crate) fn from_der(cert: Vec<u8>, key: Zeroizing<Vec<u8>>) -> Self {
        Self {
            cert: CertificateDer::from(cert),
            key,
        }
    }

    /// The certificate and signing key as one resolver for both the server and the client side of
    /// a configuration. The key is parsed from a borrow of the wiped buffer, so this code makes
    /// no copy of its own (the TLS library may keep one).
    ///
    /// # Errors
    ///
    /// Returns [`NetError::Tls`] if the key is unusable or is not the certificate's.
    pub(super) fn resolver(&self) -> Result<Arc<SingleCertAndKey>, NetError> {
        let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.as_slice()));
        let signing = rustls::crypto::aws_lc_rs::sign::any_supported_type(&der).map_err(tls)?;
        let certified = CertifiedKey::new(vec![self.cert.clone()], signing);
        certified.keys_match().map_err(tls)?;
        Ok(Arc::new(certified.into()))
    }
}

/// Skips certificate-chain validation only: Overdesk trusts by pinned fingerprint,
/// checked after the handshake. Handshake signatures are always verified, so a peer
/// must hold the private key of the certificate it presents.
#[derive(Debug)]
pub(super) struct PinLater(pub(super) Arc<CryptoProvider>);

/// [`PinLater`] for a dial to a paired device: the server's certificate must be the pinned one, or the
/// handshake aborts before our client certificate is sent, and the flag records that it did.
#[derive(Debug)]
pub(super) struct Expect(pub(super) PinLater, pub(super) Fingerprint, pub(super) AtomicBool);

impl Expect {
    /// Expects the certificate with fingerprint `peer`.
    pub(super) fn new(provider: Arc<CryptoProvider>, peer: Fingerprint) -> Self {
        Self(PinLater(provider), peer, AtomicBool::new(false))
    }

    /// Whether the server presented a certificate other than the expected one.
    pub(super) fn refused(&self) -> bool {
        self.2.load(Ordering::SeqCst)
    }
}

/// The signature half of both verifier traits, which are identical for the server and client side.
macro_rules! signature_methods {
    () => {
        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Err(rustls::Error::General("TLS 1.2 is not offered".into())) // only TLS 1.3 is configured
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            self.verify_signature(message, cert, dss)
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.schemes()
        }
    };
}

impl PinLater {
    /// Verifies a TLS 1.3 handshake signature, for both the server and the client side.
    fn verify_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        // rustls does not hold the peer to the schemes offered: refuse any other before parsing it.
        if dss.scheme != SignatureScheme::ECDSA_NISTP256_SHA256 {
            return Err(rustls::PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme.into());
        }
        verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    /// The one signature scheme our certificates use (ECDSA P-256, in every
    /// build so far), advertised to the peer. Offering less keeps the parsing of a
    /// peer's still unauthenticated certificate and signature to the one algorithm.
    fn schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ECDSA_NISTP256_SHA256]
    }
}

/// Lets [`signature_methods!`] reach the signature checks of the [`PinLater`] inside.
impl std::ops::Deref for Expect {
    type Target = PinLater;

    fn deref(&self) -> &PinLater {
        &self.0
    }
}

impl ServerCertVerifier for Expect {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if fingerprint(end_entity) == self.1 {
            Ok(ServerCertVerified::assertion())
        } else {
            self.2.store(true, Ordering::SeqCst);
            Err(rustls::Error::General("not the paired device".into()))
        }
    }

    signature_methods!();
}

impl ServerCertVerifier for PinLater {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    signature_methods!();
}

impl ClientCertVerifier for PinLater {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    signature_methods!();
}

#[cfg(test)]
mod tests;
