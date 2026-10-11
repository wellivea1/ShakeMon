use super::*;
use crate::{
    ErrorCategory, OpaqueId, PROTOCOL_ERROR_SCHEMA, PROTOCOL_VERSION, ProtocolErrorMessage,
    Recoverability, TypedError,
};

fn at(nanos: i64) -> ProtocolTimestamp {
    ProtocolTimestamp::from_utc(
        eew_domain::UtcTimestamp::from_unix_nanos(1_700_000_000_000_000_000 + nanos).unwrap(),
    )
}
fn clock(nanos: u64) -> ReceiveClock {
    ReceiveClock {
        utc: at(i64::try_from(nanos).unwrap()),
        monotonic: MonotonicTimestamp::from_nanos(nanos),
    }
}
fn signer() -> DevelopmentSigner {
    let document = signature::Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    DevelopmentSigner::from_pkcs8(document.as_ref()).unwrap()
}
fn nonce(n: u8) -> Sha256Hex {
    Sha256Hex::from_content_hash(ContentHash::from_bytes([n; 32]))
}
fn message(text: &str) -> LogicalMessage {
    LogicalMessage::ProtocolError(Box::new(ProtocolErrorMessage {
        schema_version: PROTOCOL_ERROR_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: OpaqueId::new("message_id", "message.authored").unwrap(),
        generated_utc: at(0),
        service_instance_id: None,
        stream_epoch: None,
        expected_sequence: None,
        error: TypedError {
            category: ErrorCategory::MalformedMessage,
            message: text.to_owned(),
            recoverability: Recoverability::RetrySameConnection,
            details: None,
        },
    }))
}

#[test]
fn ed25519_primitive_matches_rfc8032_empty_message_vector() {
    // Public TEST 1 from RFC 8032 section 7.1. Never a deployment key.
    let seed = decode_hex::<32>("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
        .unwrap();
    let key = signature::Ed25519KeyPair::from_seed_unchecked(&seed).unwrap();
    assert_eq!(
        hex::encode(key.public_key().as_ref()),
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
    );
    let expected = decode_hex::<64>(concat!(
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155",
        "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    ))
    .unwrap();
    assert_eq!(key.sign(b"").as_ref(), expected);
    signature::UnparsedPublicKey::new(&signature::ED25519, key.public_key())
        .verify(b"", &expected)
        .unwrap();
}

#[test]
fn signatures_bind_exact_original_bytes_metadata_trust_and_fresh_session() -> Result<(), SignedError>
{
    let key = signer();
    let pin = TrustedBackendKey::from_hex(&key.public_key_hex()).unwrap();
    let mut sender = key.session(nonce(1));
    let sent = sender
        .sign(&message("authored é / \"line\"\n"), at(0), 65536)
        .unwrap();
    let wire = serde_json::to_vec(&sent).unwrap();
    let received: SignedMessage = serde_json::from_slice(&wire).unwrap();
    if let Ok(path) = std::env::var("EEW_SIGNED_REFERENCE_OUTPUT") {
        let public_reference = serde_json::json!({
            "public_key_hex": key.public_key_hex(),
            "signed_message": received,
        });
        std::fs::write(path, serde_json::to_vec_pretty(&public_reference).unwrap()).unwrap();
    }
    let receiver = || SignedReceiver::new(vec![pin.clone()], nonce(1), 65536).unwrap();
    let VerifiedMessage::New(decoded) = receiver().verify(&received, clock(1)).unwrap() else {
        return Err(SignedError::Sequence);
    };
    assert_eq!(serde_json::to_string(&decoded).unwrap(), sent.message_utf8);
    for field in [
        "key_sha256",
        "session_nonce",
        "sequence",
        "issued_utc",
        "expires_utc",
        "message_utf8",
        "signature_hex",
        "qualification",
        "signature_algorithm",
        "schema_version",
    ] {
        let mut bad = serde_json::to_value(&received).unwrap();
        bad[field] = match field {
            "key_sha256" | "session_nonce" => serde_json::json!("a".repeat(64)),
            "sequence" => serde_json::json!("2"),
            "issued_utc" => serde_json::to_value(at(1)).unwrap(),
            "expires_utc" => serde_json::to_value(at(29_000_000_000)).unwrap(),
            "signature_hex" => serde_json::json!("0".repeat(128)),
            _ => serde_json::json!("tampered"),
        };
        assert!(
            receiver()
                .verify(&serde_json::from_value(bad).unwrap(), clock(2))
                .is_err(),
            "{field}"
        );
    }
    assert!(matches!(
        SignedReceiver::new(vec![pin], nonce(2), 65536)
            .unwrap()
            .verify(&sent, clock(1)),
        Err(SignedError::SessionMismatch)
    ));
    let revoked = TrustedBackendKey::from_hex(&signer().public_key_hex()).unwrap();
    assert!(matches!(
        SignedReceiver::new(vec![revoked], nonce(1), 65536)
            .unwrap()
            .verify(&sent, clock(1)),
        Err(SignedError::UntrustedKey)
    ));
    Ok(())
}

#[test]
fn ordered_idempotent_delivery_refuses_gaps_old_conflicts_expiry_and_clock_steps_atomically() {
    let key = signer();
    let pin = TrustedBackendKey::from_hex(&key.public_key_hex()).unwrap();
    let mut sender = key.session(nonce(1));
    let first = sender.sign(&message("first"), at(0), 65536).unwrap();
    let second = sender.sign(&message("second"), at(1), 65536).unwrap();
    let mut receiver = SignedReceiver::new(vec![pin], nonce(1), 65536).unwrap();
    assert!(matches!(
        receiver.verify(&second, clock(2)),
        Err(SignedError::Sequence)
    ));
    assert!(matches!(
        receiver.verify(&first, clock(2)).unwrap(),
        VerifiedMessage::New(_)
    ));
    assert!(matches!(
        receiver.verify(&first, clock(3)).unwrap(),
        VerifiedMessage::Duplicate
    ));
    let mut another = key.session(nonce(1));
    let conflict = another
        .sign(&message("different first"), at(0), 65536)
        .unwrap();
    assert!(matches!(
        receiver.verify(&conflict, clock(4)),
        Err(SignedError::Sequence)
    ));
    let stepped = ReceiveClock {
        utc: at(2_000_000_005),
        monotonic: MonotonicTimestamp::from_nanos(5),
    };
    assert!(matches!(
        receiver.verify(&second, stepped),
        Err(SignedError::ClockDiscontinuity)
    ));
    assert!(matches!(
        receiver.verify(&second, clock(5)).unwrap(),
        VerifiedMessage::New(_)
    ));
    assert!(matches!(
        receiver.verify(&first, clock(6)),
        Err(SignedError::Sequence)
    ));
    assert!(matches!(
        receiver.verify(&second, clock(30_000_000_001)),
        Err(SignedError::Expired)
    ));
    assert!(matches!(
        receiver.verify(&second, clock(4)),
        Err(SignedError::ClockDiscontinuity)
    ));
}

#[test]
fn invalid_key_bounds_unsigned_messages_and_noncanonical_sequences_cannot_downgrade() {
    let key = signer();
    let pin = TrustedBackendKey::from_hex(&key.public_key_hex()).unwrap();
    assert!(TrustedBackendKey::from_hex(&key.public_key_hex().to_uppercase()).is_err());
    assert!(DevelopmentSigner::from_pkcs8(b"not a key").is_err());
    assert!(SignedReceiver::new(vec![], nonce(1), 1024).is_err());
    assert!(SignedReceiver::new(vec![pin.clone(), pin.clone()], nonce(1), 1024).is_err());
    assert!(signed_frame_limit(u32::MAX).is_err());
    let mut sender = key.session(nonce(1));
    assert!(sender.sign(&message("large"), at(0), 1).is_err());
    let signed = sender.sign(&message("valid"), at(0), 65536).unwrap();
    assert_eq!(
        signed.sequence, "1",
        "failed encoding must not advance the sender"
    );
    for seq in ["0", "01", "+1", "18446744073709551616"] {
        let mut bad = signed.clone();
        bad.sequence = seq.to_owned();
        assert!(
            SignedReceiver::new(vec![pin.clone()], nonce(1), 65536)
                .unwrap()
                .verify(&bad, clock(1))
                .is_err()
        );
    }
    let mut future = SignedReceiver::new(vec![pin], nonce(1), 65536).unwrap();
    assert!(matches!(
        future.verify(
            &signed,
            ReceiveClock {
                utc: at(-1),
                monotonic: MonotonicTimestamp::from_nanos(0)
            }
        ),
        Err(SignedError::Expired)
    ));
}
