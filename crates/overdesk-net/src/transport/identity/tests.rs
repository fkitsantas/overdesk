use super::*;

/// Only ECDSA P-256 is offered, and a freshly generated identity can sign with it, so
/// pairing keeps working (certificates of every build use that scheme).
#[test]
fn only_the_scheme_our_certificates_use_is_offered() {
    let schemes = PinLater(Arc::new(crate::transport::provider())).schemes();
    assert_eq!(schemes, [SignatureScheme::ECDSA_NISTP256_SHA256]);
    let id = Identity::generate().unwrap();
    let signer = rustls::crypto::aws_lc_rs::sign::any_supported_type(&PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        id.key.as_slice(),
    )))
    .unwrap();
    assert!(signer.choose_scheme(&schemes).is_some());
}

#[test]
fn der_round_trip_keeps_the_key() {
    let id = Identity::generate().unwrap();
    let (cert, key) = id.to_der();
    assert_eq!(Identity::from_der(cert, key).fingerprint(), id.fingerprint());
}

#[test]
fn a_signature_verifies_with_this_devices_key_and_only_for_its_message() {
    use aws_lc_rs::signature::{
        ECDSA_P256_SHA256_FIXED, ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair, UnparsedPublicKey,
    };
    let id = Identity::generate().unwrap();
    let sig = id.sign(b"overdesk-test-message-1").unwrap();
    assert_eq!(sig.len(), 64, "r || s");
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &id.key).unwrap();
    let public = UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, pair.public_key().as_ref().to_vec());
    assert!(public.verify(b"overdesk-test-message-1", &sig).is_ok());
    assert!(public.verify(b"overdesk-test-message-2", &sig).is_err());
    assert_eq!(crate::pairing::fingerprint(id.cert_der()), id.fingerprint());
}

#[test]
fn a_damaged_key_signs_nothing_and_says_so() {
    let (cert, _) = Identity::generate().unwrap().to_der();
    let damaged = Identity::from_der(cert, Zeroizing::new(vec![0; 8]));
    assert!(matches!(damaged.sign(b"msg"), Err(NetError::Tls(why)) if why == "unusable device key"));
}

/// A handshake signature as it comes off the wire: scheme ECDSA P-256 SHA-256, two bytes of signature.
fn wire_signature() -> DigitallySignedStruct {
    wire_signature_of([0x04, 0x03])
}

/// The same, with the given two scheme bytes.
fn wire_signature_of(scheme: [u8; 2]) -> DigitallySignedStruct {
    use rustls::internal::msgs::codec::{Codec, Reader};
    let [a, b] = scheme;
    DigitallySignedStruct::read(&mut Reader::init(&[a, b, 0x00, 0x02, 0xAB, 0xCD])).unwrap()
}

#[test]
fn tls_12_is_never_accepted_and_a_forged_tls_13_signature_fails_on_both_sides() {
    use rustls::client::danger::ServerCertVerifier as Server;
    use rustls::server::danger::ClientCertVerifier as Client;
    let provider = Arc::new(crate::transport::provider());
    let (cert, dss) = (
        CertificateDer::from(Identity::generate().unwrap().cert_der().to_vec()),
        wire_signature(),
    );
    let pin = PinLater(provider);
    let refused =
        |e: Result<_, rustls::Error>| matches!(e, Err(rustls::Error::General(m)) if m == "TLS 1.2 is not offered");
    assert!(refused(Server::verify_tls12_signature(&pin, b"msg", &cert, &dss)));
    assert!(refused(Client::verify_tls12_signature(&pin, b"msg", &cert, &dss)));
    assert!(
        Server::verify_tls13_signature(&pin, b"msg", &cert, &dss).is_err(),
        "two bytes sign nothing"
    );
    assert!(Client::verify_tls13_signature(&pin, b"msg", &cert, &dss).is_err());
    assert_eq!(
        Server::supported_verify_schemes(&pin),
        [SignatureScheme::ECDSA_NISTP256_SHA256]
    );
}

#[test]
fn a_signature_scheme_we_never_advertised_is_refused_before_it_is_parsed() {
    use rustls::client::danger::ServerCertVerifier as Server;
    use rustls::server::danger::ClientCertVerifier as Client;
    let pin = PinLater(Arc::new(crate::transport::provider()));
    let cert = CertificateDer::from(Identity::generate().unwrap().cert_der().to_vec());
    let ed25519 = wire_signature_of([0x08, 0x07]);
    let unadvertised = rustls::Error::PeerMisbehaved(rustls::PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme);
    assert_eq!(
        Server::verify_tls13_signature(&pin, b"msg", &cert, &ed25519).unwrap_err(),
        unadvertised
    );
    assert_eq!(
        Client::verify_tls13_signature(&pin, b"msg", &cert, &ed25519).unwrap_err(),
        unadvertised
    );
}
