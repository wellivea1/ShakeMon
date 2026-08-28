use std::str;

use eew_capture::{
    CaptureClockObservationV2, CaptureClockStateV2, CaptureConnectionObservationV2,
    CaptureExposureReferenceV2, CaptureFormatV2Record, CaptureFormatV2Registration,
    CaptureGapLossDispositionV2, CaptureParserDispositionV2, CaptureResumeDispositionV2,
    CaptureResumeObservationV2, CaptureRunExecutionContext, CaptureSequenceDispositionV2,
    CaptureTransportObservationV2, MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES, decode_capture_chunk_v2,
    prepare_capture_chunk_v2, verify_capture_manifest_bytes_versioned,
};
use eew_domain::{
    EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
    RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
    TransportSessionId, UtcTimestamp,
};

const HARNESS_PREFIX_BYTES: usize = 1 + 4;
const MAX_DECODED_SEED_BYTES: usize = 512 * 1024;
const DEFAULT_MANIFEST_FILE: &str =
    "0000000000000000000000000000000000000000000000000000000000000000.manifest.json";
const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    let data = trim_one_line_ending(data);
    exercise_case(data);
    if let Some(decoded) = decode_hex_seed(data)
        .or_else(|| decode_manifest_repeat_seed(data))
        .or_else(|| decode_compact_case(data))
    {
        exercise_case(&decoded);
    }
}

fn exercise_case(data: &[u8]) {
    let _result = decode_capture_chunk_v2(data);
    if let Some((manifest_file, manifest_bytes, chunk_bytes)) = split_manifest_input(data) {
        let _result =
            verify_capture_manifest_bytes_versioned(manifest_file, manifest_bytes, chunk_bytes);
    }
}

fn split_manifest_input(data: &[u8]) -> Option<(&str, &[u8], &[u8])> {
    let prefix = data.get(..HARNESS_PREFIX_BYTES)?;
    let manifest_file_length = usize::from(prefix[0]);
    let manifest_length =
        usize::try_from(u32::from_be_bytes(prefix.get(1..5)?.try_into().ok()?)).ok()?;
    let manifest_file_end = HARNESS_PREFIX_BYTES.checked_add(manifest_file_length)?;
    let manifest_end = manifest_file_end.checked_add(manifest_length)?;
    let manifest_file = str::from_utf8(data.get(HARNESS_PREFIX_BYTES..manifest_file_end)?).ok()?;
    let manifest_bytes = data.get(manifest_file_end..manifest_end)?;
    let chunk_bytes = data.get(manifest_end..)?;
    Some((manifest_file, manifest_bytes, chunk_bytes))
}

fn decode_hex_seed(data: &[u8]) -> Option<Vec<u8>> {
    let encoded = trim_ascii_whitespace(data.strip_prefix(b"hex:")?);
    if encoded.is_empty()
        || !encoded.len().is_multiple_of(2)
        || encoded.len() / 2 > MAX_DECODED_SEED_BYTES
    {
        return None;
    }
    let mut decoded = Vec::with_capacity(encoded.len() / 2);
    for pair in encoded.chunks_exact(2) {
        decoded.push((hex_nibble(pair[0])? << 4) | hex_nibble(pair[1])?);
    }
    Some(decoded)
}

fn decode_manifest_repeat_seed(data: &[u8]) -> Option<Vec<u8>> {
    let (repeated, count) = parse_repeat_fields(data.strip_prefix(b"manifest-repeat:")?)?;
    if count > MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES + 1 {
        return None;
    }
    build_manifest_harness(DEFAULT_MANIFEST_FILE, &vec![repeated; count], &[])
}

fn decode_compact_case(data: &[u8]) -> Option<Vec<u8>> {
    match data {
        b"fixture:valid-v2" => valid_fixture_harness(),
        b"chunk-prefix:fixed" => Some(chunk_prefix(*b"EEWCHK02", 2, 0, 0, 0)),
        b"chunk-prefix:invalid-magic" => Some(chunk_prefix([0_u8; 8], 2, 0, 0, 0)),
        b"chunk-prefix:uncompressed-over-limit" => Some(chunk_prefix(
            *b"EEWCHK02",
            2,
            0,
            0,
            u64::try_from(eew_capture::MAX_CAPTURE_FORMAT_V2_UNCOMPRESSED_BODY_BYTES)
                .ok()?
                .checked_add(1)?,
        )),
        b"manifest:malformed" => build_manifest_harness(DEFAULT_MANIFEST_FILE, b"{", &[]),
        _ => None,
    }
}

fn valid_fixture_harness() -> Option<Vec<u8>> {
    let registration = CaptureFormatV2Registration::new(
        "format2-fuzz-fixture",
        CaptureRunExecutionContext::injected_local_fixture(EvidenceClass::SyntheticFaultInjection)
            .ok()?,
        ProviderId::new("fixture-provider").ok()?,
        EndpointId::new("fixture://local").ok()?,
        HASH_A,
        HASH_B,
    )
    .ok()?;
    let identity = RecordIdentity::new(
        ProviderId::new("fixture-provider").ok()?,
        EndpointId::new("fixture://local").ok()?,
        TransportSessionId::new("fixture-session-1").ok()?,
        SourceIdentity::new("FDSN:XX_TEST_00_BHZ", "FDSN:XX_TEST_00_BHZ").ok()?,
        RecordSequence::new(1).ok()?,
    );
    let metadata = RawRecordMetadata::new(
        identity,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000).ok()?),
        MonotonicTimestamp::from_nanos(42),
        EvidenceClass::SyntheticFaultInjection,
    );
    let raw = RawTransportRecord::new(metadata, b"project-authored opaque frame".to_vec()).ok()?;
    let clock =
        CaptureClockObservationV2::new(CaptureClockStateV2::Valid, Some(10), Some(20)).ok()?;
    let transport = CaptureTransportObservationV2::new(
        CaptureConnectionObservationV2::new(1, 0).ok()?,
        CaptureResumeObservationV2::new(CaptureResumeDispositionV2::NotRequested, None, None)
            .ok()?,
        CaptureSequenceDispositionV2::First,
        CaptureGapLossDispositionV2::NoneObserved,
        CaptureParserDispositionV2::TransportFrameAcceptedOpaque,
        1,
        CaptureExposureReferenceV2::new(1, HASH_A).ok()?,
    )
    .ok()?;
    let record = CaptureFormatV2Record::new(1, raw, clock, transport).ok()?;
    let prepared = prepare_capture_chunk_v2(&registration, 1, &[record]).ok()?;
    build_manifest_harness(
        prepared.plan().manifest_file(),
        prepared.manifest_bytes(),
        prepared.chunk_bytes(),
    )
}

fn build_manifest_harness(
    manifest_file: &str,
    manifest_bytes: &[u8],
    chunk_bytes: &[u8],
) -> Option<Vec<u8>> {
    let manifest_file_length = u8::try_from(manifest_file.len()).ok()?;
    let manifest_length = u32::try_from(manifest_bytes.len()).ok()?;
    let capacity = HARNESS_PREFIX_BYTES
        .checked_add(manifest_file.len())?
        .checked_add(manifest_bytes.len())?
        .checked_add(chunk_bytes.len())?;
    if capacity > MAX_DECODED_SEED_BYTES {
        return None;
    }
    let mut output = Vec::with_capacity(capacity);
    output.push(manifest_file_length);
    output.extend_from_slice(&manifest_length.to_be_bytes());
    output.extend_from_slice(manifest_file.as_bytes());
    output.extend_from_slice(manifest_bytes);
    output.extend_from_slice(chunk_bytes);
    Some(output)
}

fn chunk_prefix(
    magic: [u8; 8],
    version: u16,
    header_bytes: u32,
    compressed_bytes: u64,
    uncompressed_bytes: u64,
) -> Vec<u8> {
    let mut output = Vec::with_capacity(30);
    output.extend_from_slice(&magic);
    output.extend_from_slice(&version.to_be_bytes());
    output.extend_from_slice(&header_bytes.to_be_bytes());
    output.extend_from_slice(&compressed_bytes.to_be_bytes());
    output.extend_from_slice(&uncompressed_bytes.to_be_bytes());
    output
}

fn parse_repeat_fields(data: &[u8]) -> Option<(u8, usize)> {
    let encoded = trim_ascii_whitespace(data);
    let mut fields = encoded.split(|byte| *byte == b':');
    let byte = fields.next()?;
    let count = fields.next()?;
    if fields.next().is_some() || byte.len() != 2 {
        return None;
    }
    Some((
        (hex_nibble(byte[0])? << 4) | hex_nibble(byte[1])?,
        parse_decimal_count(count)?,
    ))
}

fn parse_decimal_count(bytes: &[u8]) -> Option<usize> {
    if bytes.is_empty() {
        return None;
    }
    let mut value = 0_usize;
    for byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value
            .checked_mul(10)?
            .checked_add(usize::from(byte.checked_sub(b'0')?))?;
    }
    Some(value)
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn trim_one_line_ending(data: &[u8]) -> &[u8] {
    data.strip_suffix(b"\r\n")
        .or_else(|| data.strip_suffix(b"\n"))
        .unwrap_or(data)
}

fn trim_ascii_whitespace(mut bytes: &[u8]) -> &[u8] {
    while bytes.first().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[1..];
    }
    while bytes.last().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

#[cfg(test)]
mod tests {
    use eew_capture::{
        CaptureError, MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES, verify_capture_manifest_bytes_versioned,
    };

    use super::{
        decode_compact_case, decode_manifest_repeat_seed, exercise_fuzz_input, split_manifest_input,
    };

    #[test]
    fn reviewed_valid_fixture_reaches_version_two_success_path() {
        let bytes = decode_compact_case(b"fixture:valid-v2").expect("fixture must build");
        let (file, manifest, chunk) = split_manifest_input(&bytes).expect("harness must split");
        let verified = verify_capture_manifest_bytes_versioned(file, manifest, chunk)
            .expect("reviewed fixture must verify");
        assert!(matches!(
            &verified,
            eew_capture::VerifiedCaptureVersioned::Format2(_)
        ));
        if let eew_capture::VerifiedCaptureVersioned::Format2(value) = &verified {
            assert_eq!(
                verified.chunk_file(),
                format!("{}.eewc", value.receipt().chunk_id)
            );
        }
    }

    #[test]
    fn manifest_repeat_reaches_exact_rejection_boundary() {
        let directive = format!(
            "manifest-repeat:20:{}",
            MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES + 1
        );
        let decoded = decode_manifest_repeat_seed(directive.as_bytes())
            .expect("registered maximum plus one must decode");
        let (file, manifest, chunk) = split_manifest_input(&decoded).expect("harness must split");
        assert_eq!(manifest.len(), MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES + 1);
        assert!(matches!(
            verify_capture_manifest_bytes_versioned(file, manifest, chunk),
            Err(CaptureError::MalformedLength { .. })
        ));
    }

    #[test]
    fn arbitrary_inputs_require_no_harness_preconditions() {
        for input in [&[][..], b"hex:", b"\0\xff\r\n", &[u8::MAX; 30]] {
            exercise_fuzz_input(input);
        }
    }
}
