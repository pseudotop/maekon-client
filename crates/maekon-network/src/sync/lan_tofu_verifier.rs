//! TOFU certificate-fingerprint verifier (LAN sync, rustls `ServerCertVerifier`).
//!
//! Pin I/O is handled by the async code *around* the handshake. This verifier
//! performs only a synchronous, pure comparison over the data handed to it at
//! construction time. The computed fingerprint is stored in `captured`, so the
//! caller can `upsert_pin` after a successful first-contact handshake. The
//! verifier itself performs no I/O and no async/block_on.

use std::sync::Arc;

use parking_lot::Mutex;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, Error as RustlsError, SignatureScheme};
use sha2::{Digest, Sha256, Sha384};

/// Hex length of a legacy SHA-256 TOFU certificate fingerprint.
const LEGACY_SHA256_HEX_LEN: usize = 64;

/// SHA-384 hex of the DER bytes (the primary fingerprint stored as the pin; ADR-099 Phase B-1).
pub(super) fn fingerprint_hex(der: &[u8]) -> String {
    hex::encode(Sha384::digest(der))
}

/// Legacy SHA-256 hex of the DER bytes for backward-compatible verification of pre-ADR-099 pins.
pub(super) fn legacy_sha256_hex(der: &[u8]) -> String {
    hex::encode(Sha256::digest(der))
}

fn is_legacy_sha256_pin(fp: &str) -> bool {
    fp.len() == LEGACY_SHA256_HEX_LEN && fp.bytes().all(|b| b.is_ascii_hexdigit())
}

/// TOFU rejection cause. Distinguishes the security-significant case
/// (presented cert differs from an *already-stored* pin = possible MITM /
/// peer key change) from benign or already-handled cases, so the async caller
/// can decide whether to revoke the stored pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TofuReject {
    /// Pin already revoked (caller short-circuits before the handshake; the
    /// verifier never normally sees this since `build_peer_client` pre-checks).
    AlreadyRevoked,
    /// Presented fingerprint does not match an existing, non-revoked pin.
    /// This is the case that SHOULD revoke the stored pin.
    PinMismatch,
    /// First contact, but the mDNS-advertised fingerprint disagreed with the
    /// presented cert. No stored pin exists to revoke (could be an mDNS race).
    AdvertisedMismatch,
}

impl TofuReject {
    /// Human-readable reason surfaced in the rustls error string.
    pub(super) fn reason(self) -> &'static str {
        match self {
            TofuReject::AlreadyRevoked => "peer pin is revoked",
            TofuReject::PinMismatch => {
                "presented fingerprint does not match the pinned one (possible MITM)"
            }
            TofuReject::AdvertisedMismatch => {
                "mDNS-advertised fingerprint does not match the presented cert"
            }
        }
    }
}

/// Pure TOFU decision with SHA-384 primary comparison and legacy 64-hex SHA-256 fallback.
///
/// `Ok(true)` = first contact (the caller must upsert the SHA-384 pin);
/// `Ok(false)` = matched the existing pin (no write);
/// `Err(TofuReject)` = rejected (with the cause).
pub(super) fn tofu_decision_with_legacy(
    presented_sha384: &str,
    presented_sha256: &str,
    advertised_fp: Option<&str>,
    stored_pin: Option<(String, bool)>,
) -> Result<bool, TofuReject> {
    match stored_pin {
        Some((_, true)) => Err(TofuReject::AlreadyRevoked),
        Some((pinned, false)) => {
            let matched = if is_legacy_sha256_pin(&pinned) {
                pinned.eq_ignore_ascii_case(presented_sha256)
            } else {
                pinned == presented_sha384
            };
            if matched {
                Ok(false)
            } else {
                Err(TofuReject::PinMismatch)
            }
        }
        None => match advertised_fp {
            Some(adv) => {
                let matched = if is_legacy_sha256_pin(adv) {
                    adv.eq_ignore_ascii_case(presented_sha256)
                } else {
                    adv == presented_sha384
                };
                if matched {
                    Ok(true)
                } else {
                    Err(TofuReject::AdvertisedMismatch)
                }
            }
            None => Ok(true),
        },
    }
}

/// Pure TOFU decision for direct fingerprint equality (used by unit tests and callers
/// comparing two digests of the same algorithm).
#[cfg(test)]
pub(super) fn tofu_decision(
    presented_fp: &str,
    advertised_fp: Option<&str>,
    stored_pin: Option<(String, bool)>,
) -> Result<bool, TofuReject> {
    tofu_decision_with_legacy(presented_fp, presented_fp, advertised_fp, stored_pin)
}

/// TOFU fingerprint-pin verifier for LAN sync.
///
/// The caller (Task 5) reads the pin (async) and injects `stored_pin` +
/// `advertised_fp` at construction time, then reads `captured` after a
/// successful handshake to upsert the pin on first contact. On rejection — in
/// particular a mismatch against an existing pin (`PinMismatch`) — it sets the
/// `pin_mismatch` cell to signal that the async caller may revoke the pin after
/// the handshake fails.
#[derive(Debug)]
pub(super) struct TofuVerifier {
    pub advertised_fp: Option<String>,
    pub stored_pin: Option<(String, bool)>,
    /// Receives the computed fingerprint on a first-contact accept (Ok(true)).
    pub captured: Arc<Mutex<Option<String>>>,
    /// Set to `true` when rejected due to a mismatch against an existing
    /// (non-revoked) pin. The verifier cannot perform async I/O, so after the
    /// handshake fails the caller reads this signal to `revoke_pin`.
    pub pin_mismatch: Arc<Mutex<bool>>,
    /// The default rustls provider to delegate signature verification to.
    pub provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for TofuVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        let fp_sha384 = fingerprint_hex(end_entity.as_ref());
        let fp_sha256 = legacy_sha256_hex(end_entity.as_ref());
        match tofu_decision_with_legacy(
            &fp_sha384,
            &fp_sha256,
            self.advertised_fp.as_deref(),
            self.stored_pin.clone(),
        ) {
            Ok(first_contact) => {
                if first_contact {
                    *self.captured.lock() = Some(fp_sha384);
                }
                Ok(ServerCertVerified::assertion())
            }
            Err(reject) => {
                // Signal a stored-pin mismatch so the async caller can revoke the
                // pin (the verifier itself cannot perform async storage I/O).
                if reject == TofuReject::PinMismatch {
                    *self.pin_mismatch.lock() = true;
                }
                Err(RustlsError::General(format!(
                    "LAN TOFU rejected: {}",
                    reject.reason()
                )))
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // tofu_decision(presented_fp, advertised_fp, stored_pin) -> Result<bool, TofuReject>
    // Ok(true)  = first-contact pin (caller should upsert)
    // Ok(false) = matched an existing pin (no write)
    // Err(_)    = reject (cause carried by TofuReject)

    #[test]
    fn revoked_pin_is_rejected() {
        let err = tofu_decision("fp", Some("fp"), Some(("fp".into(), true))).unwrap_err();
        assert_eq!(err, TofuReject::AlreadyRevoked);
        assert_eq!(err.reason(), "peer pin is revoked");
    }
    #[test]
    fn matching_pin_passes_no_write() {
        assert_eq!(
            tofu_decision("fp", Some("fp"), Some(("fp".into(), false))),
            Ok(false)
        );
    }
    #[test]
    fn pin_mismatch_is_rejected() {
        // The security-significant branch: presented cert differs from an
        // existing non-revoked pin → PinMismatch (the cause the caller revokes on).
        let err =
            tofu_decision("fp-new", Some("fp-new"), Some(("fp-old".into(), false))).unwrap_err();
        assert_eq!(err, TofuReject::PinMismatch);
        assert_eq!(
            err.reason(),
            "presented fingerprint does not match the pinned one (possible MITM)"
        );
    }
    #[test]
    fn first_contact_with_matching_mdns_pins() {
        assert_eq!(tofu_decision("fp", Some("fp"), None), Ok(true));
    }
    #[test]
    fn first_contact_with_mismatched_mdns_is_rejected() {
        // No stored pin exists, so this is NOT a PinMismatch (nothing to revoke).
        let err = tofu_decision("fp", Some("other"), None).unwrap_err();
        assert_eq!(err, TofuReject::AdvertisedMismatch);
        assert_eq!(
            err.reason(),
            "mDNS-advertised fingerprint does not match the presented cert"
        );
    }
    #[test]
    fn first_contact_without_mdns_is_pure_tofu() {
        assert_eq!(tofu_decision("fp", None, None), Ok(true));
    }
    #[test]
    fn fingerprint_is_sha384_hex_with_legacy_sha256_compat() {
        let der = b"\x01\x02\x03";
        let fp384 = fingerprint_hex(der);
        let fp256 = legacy_sha256_hex(der);
        assert_eq!(fp384.len(), 96);
        assert_eq!(
            fp384,
            "86229dc6d2ffbeac7380744154aa700291c064352a0dbdc77b9ed3f2c8e1dac4dc325867d39ddff1d2629b7a393d47f6"
        );
        assert_eq!(
            fp256,
            "039058c6f2c0cb492c533b0a4d14ef77cc0f78abccced5287d84a1a2011cfb81"
        );
        // Direct boundary checks for is_legacy_sha256_pin (kills true/false/&&/== mutants).
        assert!(is_legacy_sha256_pin(&fp256));
        assert!(!is_legacy_sha256_pin(&fp384));
        assert!(!is_legacy_sha256_pin(&"z".repeat(64)));
        assert!(!is_legacy_sha256_pin("abcd"));

        // Primary SHA-384 stored pin match and mismatch.
        assert_eq!(
            tofu_decision_with_legacy(&fp384, &fp256, Some(&fp384), Some((fp384.clone(), false))),
            Ok(false)
        );
        let wrong384 = "a".repeat(96);
        assert_eq!(
            tofu_decision_with_legacy(
                &fp384,
                &fp256,
                Some(&fp384),
                Some((wrong384.clone(), false))
            ),
            Err(TofuReject::PinMismatch)
        );

        // First-contact advertised fingerprint match and mismatch for both SHA-384 and legacy SHA-256.
        assert_eq!(
            tofu_decision_with_legacy(&fp384, &fp256, Some(&fp384), None),
            Ok(true)
        );
        assert_eq!(
            tofu_decision_with_legacy(&fp384, &fp256, Some(&wrong384), None),
            Err(TofuReject::AdvertisedMismatch)
        );
        assert_eq!(
            tofu_decision_with_legacy(&fp384, &fp256, Some(&fp256), None),
            Ok(true)
        );
        let wrong256 = "0".repeat(64);
        assert_eq!(
            tofu_decision_with_legacy(&fp384, &fp256, Some(&wrong256), None),
            Err(TofuReject::AdvertisedMismatch)
        );

        // Existing 64-hex SHA-256 pin still matches (case-insensitive) without false MITM revocation.
        assert_eq!(
            tofu_decision_with_legacy(
                &fp384,
                &fp256,
                Some(&fp384),
                Some((fp256.to_ascii_uppercase(), false))
            ),
            Ok(false)
        );
        // Tampered 64-hex SHA-256 pin is still rejected as PinMismatch.
        assert_eq!(
            tofu_decision_with_legacy(&fp384, &fp256, Some(&fp384), Some((wrong256, false))),
            Err(TofuReject::PinMismatch)
        );
        // Revoked legacy pin stays fail-closed.
        assert_eq!(
            tofu_decision_with_legacy(&fp384, &fp256, Some(&fp384), Some((fp256.clone(), true))),
            Err(TofuReject::AlreadyRevoked)
        );
    }

    #[test]
    fn tofu_verifier_captures_sha384_and_rejects_mismatch() {
        let der = b"\x01\x02\x03";
        let fp384 = fingerprint_hex(der);
        let fp256 = legacy_sha256_hex(der);
        let cert = CertificateDer::from(der.as_slice());
        let server_name = ServerName::try_from("localhost").unwrap();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());

        // First contact captures the SHA-384 fingerprint.
        let captured = Arc::new(Mutex::new(None));
        let pin_mismatch = Arc::new(Mutex::new(false));
        let verifier = TofuVerifier {
            advertised_fp: Some(fp384.clone()),
            stored_pin: None,
            captured: captured.clone(),
            pin_mismatch: pin_mismatch.clone(),
            provider: provider.clone(),
        };
        verifier
            .verify_server_cert(&cert, &[], &server_name, &[], UnixTime::now())
            .expect("first contact with matching advertised SHA-384 must succeed");
        assert_eq!(*captured.lock(), Some(fp384.clone()));
        assert!(!*pin_mismatch.lock());

        // Legacy SHA-256 pin passes without mutating captured or pin_mismatch.
        let captured_legacy = Arc::new(Mutex::new(None));
        let pin_mismatch_legacy = Arc::new(Mutex::new(false));
        let legacy_verifier = TofuVerifier {
            advertised_fp: Some(fp384.clone()),
            stored_pin: Some((fp256, false)),
            captured: captured_legacy.clone(),
            pin_mismatch: pin_mismatch_legacy.clone(),
            provider: provider.clone(),
        };
        legacy_verifier
            .verify_server_cert(&cert, &[], &server_name, &[], UnixTime::now())
            .expect("matching legacy 64-hex SHA-256 pin must succeed");
        assert_eq!(*captured_legacy.lock(), None);
        assert!(!*pin_mismatch_legacy.lock());

        // Stored-pin mismatch rejects and signals pin_mismatch.
        let pin_mismatch_bad = Arc::new(Mutex::new(false));
        let bad_verifier = TofuVerifier {
            advertised_fp: Some(fp384),
            stored_pin: Some(("0".repeat(64), false)),
            captured: Arc::new(Mutex::new(None)),
            pin_mismatch: pin_mismatch_bad.clone(),
            provider,
        };
        let err = bad_verifier
            .verify_server_cert(&cert, &[], &server_name, &[], UnixTime::now())
            .expect_err("stored-pin mismatch must reject server cert");
        assert!(
            err.to_string().contains("does not match the pinned one"),
            "unexpected rejection error: {err}"
        );
        assert!(*pin_mismatch_bad.lock());
    }
}
