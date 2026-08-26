use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use eew_domain::{
    ContentHash, EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
    RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
    TransportSessionId, UtcTimestamp,
};

use crate::CaptureError;

const MAGIC: [u8; 8] = *b"EEWCAP01";

/// Fixed byte length of the format-1 magic and integer prefix.
pub const CAPTURE_ENVELOPE_PREFIX_BYTES: usize = 8 + 2 + 4 + 8;

/// Maximum serialized metadata-header length accepted by format 1 (64 KiB).
pub const MAX_CAPTURE_HEADER_BYTES: usize = 64 * 1024;

/// The only capture-envelope version this reader and writer currently support.
pub const CAPTURE_FORMAT_VERSION: u16 = 1;

/// Maximum accepted payload size for the groundwork format (16 MiB).
pub const MAX_CAPTURE_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HeaderV1 {
    schema_version: u16,
    record_id: String,
    provider: String,
    endpoint: String,
    session: String,
    source_original: String,
    source_canonical: String,
    sequence: u64,
    arrival_utc_unix_nanos: i64,
    arrival_monotonic_nanos: u64,
    evidence_class: EvidenceClass,
    payload_length: u64,
    payload_sha256: String,
}

/// Encoded envelope bytes and the authenticated identity values used by a manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncodedEnvelope {
    bytes: Vec<u8>,
    record_id: ContentHash,
    payload_hash: ContentHash,
    chunk_id: ContentHash,
}

impl EncodedEnvelope {
    /// Returns complete versioned envelope bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Returns the deterministic record identity hash.
    #[must_use]
    pub const fn record_id(&self) -> ContentHash {
        self.record_id
    }

    /// Returns the exact payload hash.
    #[must_use]
    pub const fn payload_hash(&self) -> ContentHash {
        self.payload_hash
    }

    /// Returns the hash of the complete envelope.
    #[must_use]
    pub const fn chunk_id(&self) -> ContentHash {
        self.chunk_id
    }
}

/// Decoded and integrity-checked envelope data.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedEnvelope {
    record: RawTransportRecord,
    record_id: ContentHash,
    payload_hash: ContentHash,
}

impl DecodedEnvelope {
    /// Returns the reconstructed record.
    #[must_use]
    pub const fn record(&self) -> &RawTransportRecord {
        &self.record
    }

    /// Consumes the envelope and returns the reconstructed record.
    #[must_use]
    pub fn into_record(self) -> RawTransportRecord {
        self.record
    }

    /// Returns the record identity hash.
    #[must_use]
    pub const fn record_id(&self) -> ContentHash {
        self.record_id
    }

    /// Returns the payload hash.
    #[must_use]
    pub const fn payload_hash(&self) -> ContentHash {
        self.payload_hash
    }
}

/// Encodes one validated record without changing any payload byte.
pub fn encode_envelope(record: &RawTransportRecord) -> Result<EncodedEnvelope, CaptureError> {
    if record.payload().len() > MAX_CAPTURE_PAYLOAD_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "payload exceeds the format-1 16 MiB limit",
        });
    }
    let payload_hash = sha256(record.payload());
    let record_id = capture_record_identity_hash(record.metadata().identity())?;
    let identity = record.metadata().identity();
    let payload_length =
        u64::try_from(record.payload().len()).map_err(|_| CaptureError::MalformedLength {
            reason: "payload length does not fit an unsigned 64-bit field",
        })?;
    let header = HeaderV1 {
        schema_version: CAPTURE_FORMAT_VERSION,
        record_id: record_id.to_hex(),
        provider: identity.provider().as_str().to_owned(),
        endpoint: identity.endpoint().as_str().to_owned(),
        session: identity.session().as_str().to_owned(),
        source_original: identity.source().original().to_owned(),
        source_canonical: identity.source().canonical().to_owned(),
        sequence: identity.sequence().get(),
        arrival_utc_unix_nanos: record.metadata().arrival_utc().utc().unix_nanos(),
        arrival_monotonic_nanos: record.metadata().arrival_monotonic().nanos(),
        evidence_class: record.metadata().evidence_class(),
        payload_length,
        payload_sha256: payload_hash.to_hex(),
    };
    let header_bytes = serde_json::to_vec(&header).map_err(|source| CaptureError::JsonEncode {
        kind: "capture envelope header",
        source,
    })?;
    if header_bytes.len() > MAX_CAPTURE_HEADER_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "metadata header exceeds the 64 KiB limit",
        });
    }
    let header_length =
        u32::try_from(header_bytes.len()).map_err(|_| CaptureError::MalformedLength {
            reason: "metadata header length does not fit an unsigned 32-bit field",
        })?;
    let capacity = CAPTURE_ENVELOPE_PREFIX_BYTES
        .checked_add(header_bytes.len())
        .and_then(|value| value.checked_add(record.payload().len()))
        .ok_or(CaptureError::MalformedLength {
            reason: "complete envelope length overflowed platform limits",
        })?;
    let mut bytes = Vec::with_capacity(capacity);
    bytes.extend_from_slice(&MAGIC);
    bytes.extend_from_slice(&CAPTURE_FORMAT_VERSION.to_be_bytes());
    bytes.extend_from_slice(&header_length.to_be_bytes());
    bytes.extend_from_slice(&payload_length.to_be_bytes());
    bytes.extend_from_slice(&header_bytes);
    bytes.extend_from_slice(record.payload());
    let chunk_id = sha256(&bytes);
    Ok(EncodedEnvelope {
        bytes,
        record_id,
        payload_hash,
        chunk_id,
    })
}

/// Decodes and validates one format-1 envelope from an untrusted byte slice.
pub fn decode_envelope(bytes: &[u8]) -> Result<DecodedEnvelope, CaptureError> {
    if bytes.len() < CAPTURE_ENVELOPE_PREFIX_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "input is shorter than the fixed prefix",
        });
    }
    let magic = bytes.get(..8).ok_or(CaptureError::MalformedLength {
        reason: "missing magic prefix",
    })?;
    if magic != MAGIC {
        return Err(CaptureError::InvalidMagic);
    }
    let version = read_u16(bytes, 8)?;
    if version != CAPTURE_FORMAT_VERSION {
        return Err(CaptureError::UnsupportedVersion {
            kind: "capture envelope",
            found: version,
            supported: CAPTURE_FORMAT_VERSION,
        });
    }
    let header_length =
        usize::try_from(read_u32(bytes, 10)?).map_err(|_| CaptureError::MalformedLength {
            reason: "header length cannot be represented on this platform",
        })?;
    if header_length > MAX_CAPTURE_HEADER_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "metadata header exceeds the 64 KiB limit",
        });
    }
    let payload_length =
        usize::try_from(read_u64(bytes, 14)?).map_err(|_| CaptureError::MalformedLength {
            reason: "payload length cannot be represented on this platform",
        })?;
    if payload_length > MAX_CAPTURE_PAYLOAD_BYTES {
        return Err(CaptureError::MalformedLength {
            reason: "payload exceeds the format-1 16 MiB limit",
        });
    }
    let header_end = CAPTURE_ENVELOPE_PREFIX_BYTES
        .checked_add(header_length)
        .ok_or(CaptureError::MalformedLength {
            reason: "header end overflowed platform limits",
        })?;
    let payload_end =
        header_end
            .checked_add(payload_length)
            .ok_or(CaptureError::MalformedLength {
                reason: "payload end overflowed platform limits",
            })?;
    if payload_end != bytes.len() {
        return Err(CaptureError::MalformedLength {
            reason: "declared lengths do not equal the complete input length",
        });
    }
    let header_bytes = bytes.get(CAPTURE_ENVELOPE_PREFIX_BYTES..header_end).ok_or(
        CaptureError::MalformedLength {
            reason: "metadata header is truncated",
        },
    )?;
    let payload = bytes
        .get(header_end..payload_end)
        .ok_or(CaptureError::MalformedLength {
            reason: "payload is truncated",
        })?;
    let header: HeaderV1 =
        serde_json::from_slice(header_bytes).map_err(|source| CaptureError::JsonParse {
            kind: "capture envelope header",
            source,
        })?;
    if header.schema_version != CAPTURE_FORMAT_VERSION {
        return Err(CaptureError::UnsupportedVersion {
            kind: "capture envelope metadata",
            found: header.schema_version,
            supported: CAPTURE_FORMAT_VERSION,
        });
    }
    if header.payload_length != read_u64(bytes, 14)? {
        return Err(CaptureError::FieldMismatch {
            field: "payload_length",
            expected: read_u64(bytes, 14)?.to_string(),
            observed: header.payload_length.to_string(),
        });
    }
    let payload_hash = sha256(payload);
    let expected_payload_hash = ContentHash::from_hex(&header.payload_sha256)?;
    if payload_hash != expected_payload_hash {
        return Err(CaptureError::HashMismatch {
            object: "payload",
            expected: expected_payload_hash.to_hex(),
            observed: payload_hash.to_hex(),
        });
    }
    let identity = RecordIdentity::new(
        ProviderId::new(header.provider)?,
        EndpointId::new(header.endpoint)?,
        TransportSessionId::new(header.session)?,
        SourceIdentity::new(header.source_original, header.source_canonical)?,
        RecordSequence::new(header.sequence)?,
    );
    let record_id = capture_record_identity_hash(&identity)?;
    let expected_record_id = ContentHash::from_hex(&header.record_id)?;
    if record_id != expected_record_id {
        return Err(CaptureError::HashMismatch {
            object: "record identity",
            expected: expected_record_id.to_hex(),
            observed: record_id.to_hex(),
        });
    }
    let metadata = RawRecordMetadata::new(
        identity,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
            header.arrival_utc_unix_nanos,
        )?),
        MonotonicTimestamp::from_nanos(header.arrival_monotonic_nanos),
        header.evidence_class,
    );
    let record = RawTransportRecord::new(metadata, payload.to_vec())?;
    Ok(DecodedEnvelope {
        record,
        record_id,
        payload_hash,
    })
}

pub(crate) fn sha256(bytes: &[u8]) -> ContentHash {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    ContentHash::from_bytes(digest)
}

/// Returns the format-1 canonical hash of one validated transport identity.
pub fn capture_record_identity_hash(
    identity: &RecordIdentity,
) -> Result<ContentHash, CaptureError> {
    let bytes = serde_json::to_vec(identity).map_err(|source| CaptureError::JsonEncode {
        kind: "record identity",
        source,
    })?;
    Ok(sha256(&bytes))
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, CaptureError> {
    let raw: [u8; 2] = bytes
        .get(offset..offset + 2)
        .ok_or(CaptureError::MalformedLength {
            reason: "missing unsigned 16-bit field",
        })?
        .try_into()
        .map_err(|_| CaptureError::MalformedLength {
            reason: "invalid unsigned 16-bit field",
        })?;
    Ok(u16::from_be_bytes(raw))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, CaptureError> {
    let raw: [u8; 4] = bytes
        .get(offset..offset + 4)
        .ok_or(CaptureError::MalformedLength {
            reason: "missing unsigned 32-bit field",
        })?
        .try_into()
        .map_err(|_| CaptureError::MalformedLength {
            reason: "invalid unsigned 32-bit field",
        })?;
    Ok(u32::from_be_bytes(raw))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, CaptureError> {
    let raw: [u8; 8] = bytes
        .get(offset..offset + 8)
        .ok_or(CaptureError::MalformedLength {
            reason: "missing unsigned 64-bit field",
        })?
        .try_into()
        .map_err(|_| CaptureError::MalformedLength {
            reason: "invalid unsigned 64-bit field",
        })?;
    Ok(u64::from_be_bytes(raw))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::{Just, any, prop_assert, prop_assert_eq, proptest};

    use eew_domain::{
        EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
        RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
        TransportSessionId, UtcTimestamp,
    };

    use super::{CAPTURE_FORMAT_VERSION, decode_envelope, encode_envelope};

    fn record(payload: Vec<u8>) -> Result<RawTransportRecord, Box<dyn std::error::Error>> {
        let identity = RecordIdentity::new(
            ProviderId::new("fixture-provider")?,
            EndpointId::new("fixture://local")?,
            TransportSessionId::new("fixture-session-1")?,
            SourceIdentity::new("FDSN:XX_TEST_00_BHZ", "FDSN:XX_TEST_00_BHZ")?,
            RecordSequence::new(7)?,
        );
        let metadata = RawRecordMetadata::new(
            identity,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
            MonotonicTimestamp::from_nanos(9_000),
            EvidenceClass::SyntheticFaultInjection,
        );
        Ok(RawTransportRecord::new(metadata, payload)?)
    }

    proptest! {
        #[test]
        fn arbitrary_non_empty_payload_round_trips(
            payload in proptest::collection::vec(any::<u8>(), 1..4096),
            marker in Just(CAPTURE_FORMAT_VERSION),
        ) {
            let source = record(payload.clone());
            prop_assert_eq!(marker, 1);
            prop_assert!(source.is_ok());
            if let Ok(source) = source {
                let encoded = encode_envelope(&source);
                prop_assert!(encoded.is_ok());
                if let Ok(encoded) = encoded {
                    let decoded = decode_envelope(encoded.bytes());
                    prop_assert!(decoded.is_ok());
                    if let Ok(decoded) = decoded {
                        prop_assert_eq!(decoded.record().payload(), payload.as_slice());
                        prop_assert_eq!(decoded.record().metadata(), source.metadata());
                    }
                }
            }
        }
    }

    #[test]
    fn unsupported_version_is_explicit() -> Result<(), Box<dyn std::error::Error>> {
        let encoded = encode_envelope(&record(vec![1, 2, 3])?)?;
        let mut bytes = encoded.bytes().to_vec();
        let version = 2_u16.to_be_bytes();
        if let Some(destination) = bytes.get_mut(8..10) {
            destination.copy_from_slice(&version);
        }
        let error = decode_envelope(&bytes).expect_err("version 2 must be rejected");
        assert_eq!(error.category().as_str(), "unsupported_version");
        Ok(())
    }

    #[test]
    fn corrupt_payload_fails_hash_check() -> Result<(), Box<dyn std::error::Error>> {
        let encoded = encode_envelope(&record(vec![1, 2, 3])?)?;
        let mut bytes = encoded.bytes().to_vec();
        if let Some(last) = bytes.last_mut() {
            *last ^= 0xff;
        }
        let error = decode_envelope(&bytes).expect_err("corruption must be rejected");
        assert_eq!(error.category().as_str(), "integrity");
        Ok(())
    }
}
