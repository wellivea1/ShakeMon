use std::str;

use eew_capture::{
    CaptureClockObservationV2, CaptureClockStateV2, CaptureConnectionObservationV2,
    CaptureExposureReferenceV2, CaptureFormatV2Record, CaptureFormatV2Registration,
    CaptureGapLossDispositionV2, CaptureParserDispositionV2, CaptureResumeDispositionV2,
    CaptureResumeObservationV2, CaptureRunExecutionContext, CaptureSequenceDispositionV2,
    CaptureTransportObservationV2, MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES, decode_capture_chunk_v2,
    decode_capture_format_v2_record_frame, encode_capture_format_v2_record_frame,
    inspect_capture_format_v2_provisional_bytes, prepare_capture_chunk_v2,
    verify_capture_format_v2_owner_object_bytes, verify_capture_manifest_bytes_versioned,
};
use eew_domain::{
    EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
    RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
    TransportSessionId, UtcTimestamp,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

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
    if let Some(registration) = fixture_registration() {
        let _result = decode_capture_format_v2_record_frame(&registration, 1, data);
    }
    if let Some((manifest_file, manifest_bytes, chunk_bytes)) = split_manifest_input(data) {
        let _result =
            verify_capture_manifest_bytes_versioned(manifest_file, manifest_bytes, chunk_bytes);
    }
    if let Some((file_name, provisional_bytes)) = split_provisional_input(data) {
        let _result = inspect_capture_format_v2_provisional_bytes(
            file_name,
            provisional_bytes,
            u64::try_from(MAX_DECODED_SEED_BYTES).unwrap_or(u64::MAX),
        );
        let _result = verify_capture_format_v2_owner_object_bytes(file_name, provisional_bytes);
    }
}

fn split_provisional_input(data: &[u8]) -> Option<(&str, &[u8])> {
    let file_name_length = usize::from(*data.first()?);
    let file_name_end = 1_usize.checked_add(file_name_length)?;
    let file_name = str::from_utf8(data.get(1..file_name_end)?).ok()?;
    Some((file_name, data.get(file_name_end..)?))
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
        b"fixture:valid-owner" => valid_owner_harness(),
        b"fixture:valid-owner-start" => valid_owner_start_harness(),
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
        b"provisional-prefix:fixed" => {
            build_provisional_harness(".eew-capture-fixture.tmp", b"EEWOPN01\0\x01\0\0\0\0")
        }
        _ => None,
    }
}

fn fixture_registration() -> Option<CaptureFormatV2Registration> {
    CaptureFormatV2Registration::new(
        "format2-fuzz-fixture",
        CaptureRunExecutionContext::injected_local_fixture(EvidenceClass::SyntheticFaultInjection)
            .ok()?,
        ProviderId::new("fixture-provider").ok()?,
        EndpointId::new("fixture://local").ok()?,
        HASH_A,
        HASH_B,
    )
    .ok()
}

fn fixture_record() -> Option<CaptureFormatV2Record> {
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
    CaptureFormatV2Record::new(1, raw, clock, transport).ok()
}

fn valid_fixture_harness() -> Option<Vec<u8>> {
    let registration = fixture_registration()?;
    let record = fixture_record()?;
    let prepared = prepare_capture_chunk_v2(&registration, 1, &[record]).ok()?;
    build_manifest_harness(
        prepared.plan().manifest_file(),
        prepared.manifest_bytes(),
        prepared.chunk_bytes(),
    )
}

#[derive(Serialize)]
struct FuzzStoredExecutionContext {
    mode: eew_capture::CaptureRunExecutionMode,
    evidence_class: EvidenceClass,
    activation_registration_id: Option<String>,
    activation_registration_sha256: Option<String>,
    provider_contacted: bool,
}

#[derive(Serialize)]
struct FuzzStoredCaptureRegistration {
    run_id: String,
    run_id_sha256: String,
    execution_context: FuzzStoredExecutionContext,
    provider: String,
    endpoint: String,
    clock_profile_sha256: String,
    parser_profile_sha256: String,
}

#[derive(Serialize)]
struct FuzzOwnerClaims {
    experimental: bool,
    complete_exposure: bool,
    scientific_processing: bool,
    warning_capability: bool,
    provider_qualified: bool,
    latency_or_throughput_claim: bool,
    availability_claim: bool,
    operationally_qualified: bool,
}

#[derive(Serialize)]
struct FuzzProvisionalHeader {
    schema_version: String,
    owner_start_sha256: String,
    registration: FuzzStoredCaptureRegistration,
    staging_file_name: String,
    target_name: String,
    chunk_ordinal: u64,
    first_ingress_ordinal: u64,
    opened_monotonic_nanos: u64,
    flush_interval_millis: u64,
    maximum_records: u64,
    maximum_original_payload_bytes: u64,
    claims: FuzzOwnerClaims,
}

#[derive(Serialize)]
struct FuzzOwnerLimits {
    maximum_records: u64,
    maximum_original_payload_bytes: u64,
    maximum_payload_bytes: u64,
    maximum_finalized_bytes: u64,
    maximum_temporary_bytes: u64,
    maximum_file_count: u64,
    maximum_staging_bytes: u64,
    stop_free_bytes: u64,
    reserved_operator_bytes: u64,
    flush_interval_millis: u64,
    maximum_chunks: u64,
    worst_case_finalized_bytes: u64,
    worst_case_concurrent_temporary_bytes: u64,
}

#[derive(Serialize)]
struct FuzzOwnerStart {
    schema_version: String,
    registration: FuzzStoredCaptureRegistration,
    control_registration_id: Option<String>,
    control_registration_sha256: Option<String>,
    raw_storage_identity_sha256: String,
    ledger_storage_identity_sha256: String,
    limits: FuzzOwnerLimits,
    provisional_schema: String,
    chunk_commit_schema: String,
    final_schema: String,
    max_original_bytes_per_chunk: u64,
    provider_contacted: bool,
    claims: FuzzOwnerClaims,
    qualification: String,
}

fn stored_registration(
    registration: &CaptureFormatV2Registration,
) -> FuzzStoredCaptureRegistration {
    FuzzStoredCaptureRegistration {
        run_id: registration.run_id().to_owned(),
        run_id_sha256: registration.run_id_sha256().to_owned(),
        execution_context: FuzzStoredExecutionContext {
            mode: registration.execution_context().mode(),
            evidence_class: registration.execution_context().evidence_class(),
            activation_registration_id: registration
                .execution_context()
                .activation_registration_id()
                .map(str::to_owned),
            activation_registration_sha256: registration
                .execution_context()
                .activation_registration_sha256()
                .map(str::to_owned),
            provider_contacted: registration.execution_context().provider_contacted(),
        },
        provider: registration.provider().as_str().to_owned(),
        endpoint: registration.endpoint().as_str().to_owned(),
        clock_profile_sha256: registration.clock_profile_sha256().to_owned(),
        parser_profile_sha256: registration.parser_profile_sha256().to_owned(),
    }
}

const fn conservative_claims() -> FuzzOwnerClaims {
    FuzzOwnerClaims {
        experimental: true,
        complete_exposure: false,
        scientific_processing: false,
        warning_capability: false,
        provider_qualified: false,
        latency_or_throughput_claim: false,
        availability_claim: false,
        operationally_qualified: false,
    }
}

fn valid_owner_harness() -> Option<Vec<u8>> {
    let registration = fixture_registration()?;
    let record = fixture_record()?;
    let encoded = encode_capture_format_v2_record_frame(&registration, &record).ok()?;
    let target_name = format!(
        "{}-{:020}.capture-v2-provisional.eewc",
        registration.run_id_sha256(),
        1
    );
    let file_name = format!(
        "{}fixture.tmp",
        eew_capture::capture_temporary_file_prefix(&target_name).ok()?
    );
    let header = FuzzProvisionalHeader {
        schema_version: eew_capture::CAPTURE_FORMAT_V2_PROVISIONAL_SCHEMA.to_owned(),
        owner_start_sha256: HASH_A.to_owned(),
        registration: stored_registration(&registration),
        staging_file_name: file_name.clone(),
        target_name,
        chunk_ordinal: 1,
        first_ingress_ordinal: 1,
        opened_monotonic_nanos: 1,
        flush_interval_millis: 1_000,
        maximum_records: 256,
        maximum_original_payload_bytes: 8 * 1024 * 1024,
        claims: conservative_claims(),
    };
    let header_bytes = serde_json::to_vec(&header).ok()?;
    let mut provisional = Vec::new();
    provisional.extend_from_slice(b"EEWOPN01");
    provisional.extend_from_slice(&1_u16.to_be_bytes());
    provisional.extend_from_slice(&u32::try_from(header_bytes.len()).ok()?.to_be_bytes());
    provisional.extend_from_slice(&header_bytes);
    let initial_head = Sha256::digest(&provisional);
    let mut hasher = Sha256::new();
    hasher.update(initial_head);
    hasher.update(encoded.bytes());
    let record_head = hasher.finalize();
    provisional.extend_from_slice(encoded.bytes());
    provisional.extend_from_slice(&record_head);
    build_provisional_harness(&file_name, &provisional)
}

fn valid_owner_start_harness() -> Option<Vec<u8>> {
    let registration = fixture_registration()?;
    let start = FuzzOwnerStart {
        schema_version: eew_capture::CAPTURE_FORMAT_V2_OWNER_START_SCHEMA.to_owned(),
        registration: stored_registration(&registration),
        control_registration_id: None,
        control_registration_sha256: None,
        raw_storage_identity_sha256: HASH_B.to_owned(),
        ledger_storage_identity_sha256: "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
            .to_owned(),
        limits: FuzzOwnerLimits {
            maximum_records: 4_096,
            maximum_original_payload_bytes: 64 * 1024 * 1024,
            maximum_payload_bytes: 1024 * 1024,
            maximum_finalized_bytes: 96 * 1024 * 1024,
            maximum_temporary_bytes: 32 * 1024 * 1024,
            maximum_file_count: 64,
            maximum_staging_bytes: 32 * 1024 * 1024,
            stop_free_bytes: 1,
            reserved_operator_bytes: 64 * 1024 * 1024,
            flush_interval_millis: 1_000,
            maximum_chunks: 24,
            worst_case_finalized_bytes: 99_539_664,
            worst_case_concurrent_temporary_bytes: 20_167_084,
        },
        provisional_schema: eew_capture::CAPTURE_FORMAT_V2_PROVISIONAL_SCHEMA.to_owned(),
        chunk_commit_schema: eew_capture::CAPTURE_FORMAT_V2_OWNER_CHUNK_COMMIT_SCHEMA.to_owned(),
        final_schema: eew_capture::CAPTURE_FORMAT_V2_OWNER_FINAL_SCHEMA.to_owned(),
        max_original_bytes_per_chunk: 8 * 1024 * 1024,
        provider_contacted: false,
        claims: conservative_claims(),
        qualification: "bounded format-2 incremental ownership component; not provider, latency, scientific, warning, recovery, or operational qualification".to_owned(),
    };
    let bytes = serde_json::to_vec(&start).ok()?;
    let file_name = format!(
        "{}.capture-v2-owner-start.json",
        registration.run_id_sha256()
    );
    build_provisional_harness(&file_name, &bytes)
}

fn build_provisional_harness(file_name: &str, bytes: &[u8]) -> Option<Vec<u8>> {
    let file_name_length = u8::try_from(file_name.len()).ok()?;
    let capacity = 1_usize
        .checked_add(file_name.len())?
        .checked_add(bytes.len())?;
    if capacity > MAX_DECODED_SEED_BYTES {
        return None;
    }
    let mut output = Vec::with_capacity(capacity);
    output.push(file_name_length);
    output.extend_from_slice(file_name.as_bytes());
    output.extend_from_slice(bytes);
    Some(output)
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
        CaptureError, CaptureFormatV2OwnerObjectKind, MAX_CAPTURE_FORMAT_V2_MANIFEST_BYTES,
        inspect_capture_format_v2_provisional_bytes, verify_capture_format_v2_owner_object_bytes,
        verify_capture_manifest_bytes_versioned,
    };

    use super::{
        decode_compact_case, decode_manifest_repeat_seed, exercise_fuzz_input,
        split_manifest_input, split_provisional_input,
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
    fn reviewed_owner_fixture_reaches_provisional_success_path() {
        let bytes = decode_compact_case(b"fixture:valid-owner").expect("fixture must build");
        let (file_name, provisional) =
            split_provisional_input(&bytes).expect("owner harness must split");
        let inspected = inspect_capture_format_v2_provisional_bytes(
            file_name,
            provisional,
            u64::try_from(super::MAX_DECODED_SEED_BYTES).expect("bound fits u64"),
        )
        .expect("reviewed provisional fixture must verify");
        assert_eq!(inspected.complete_record_count, 1);
        assert_eq!(inspected.partial_tail_bytes, 0);
    }

    #[test]
    fn reviewed_owner_start_fixture_reaches_standalone_reader() {
        let bytes = decode_compact_case(b"fixture:valid-owner-start").expect("fixture must build");
        let (file_name, start) =
            split_provisional_input(&bytes).expect("owner start harness must split");
        assert_eq!(
            verify_capture_format_v2_owner_object_bytes(file_name, start)
                .expect("reviewed owner start must verify"),
            CaptureFormatV2OwnerObjectKind::Start
        );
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
