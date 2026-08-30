use std::str;

use eew_capture::{
    CAPTURE_ENVELOPE_PREFIX_BYTES, CAPTURE_FORMAT_VERSION, MAX_CAPTURE_HEADER_BYTES,
    MAX_CAPTURE_MANIFEST_BYTES, MAX_CAPTURE_PAYLOAD_BYTES, decode_envelope, verify_manifest_bytes,
};

const MANIFEST_HARNESS_PREFIX_BYTES: usize = 1 + 4;
const MAX_DECODED_SEED_BYTES: usize = 256 * 1024;
const REGISTERED_CAPTURE_ENVELOPE_MAX_LEN: usize =
    CAPTURE_ENVELOPE_PREFIX_BYTES + MAX_CAPTURE_HEADER_BYTES + MAX_CAPTURE_PAYLOAD_BYTES + 1;
const DEFAULT_MANIFEST_FILE: &str =
    "0000000000000000000000000000000000000000000000000000000000000000.manifest.json";

pub(crate) fn exercise_fuzz_input(data: &[u8], manifest_boundary: bool) {
    if manifest_boundary {
        exercise_manifest_case(data);
        if let Some(decoded) = decode_basic_seed(data).or_else(|| decode_manifest_repeat_seed(data))
        {
            exercise_manifest_case(&decoded);
        }
    } else {
        exercise_envelope_case(data);
        if let Some(decoded) =
            decode_basic_seed(data).or_else(|| decode_envelope_payload_repeat_seed(data))
        {
            exercise_envelope_case(&decoded);
        }
    }
}

fn exercise_envelope_case(data: &[u8]) {
    let _result = decode_envelope(data);
}

fn exercise_manifest_case(data: &[u8]) {
    if let Some((manifest_file, manifest_bytes, chunk_bytes)) = split_manifest_input(data) {
        let _result = verify_manifest_bytes(manifest_file, manifest_bytes, chunk_bytes);
    }
}

fn split_manifest_input(data: &[u8]) -> Option<(&str, &[u8], &[u8])> {
    let prefix = data.get(..MANIFEST_HARNESS_PREFIX_BYTES)?;
    let manifest_file_length = usize::from(prefix[0]);
    let manifest_length =
        usize::try_from(u32::from_be_bytes(prefix.get(1..5)?.try_into().ok()?)).ok()?;
    let manifest_file_end = MANIFEST_HARNESS_PREFIX_BYTES.checked_add(manifest_file_length)?;
    let manifest_end = manifest_file_end.checked_add(manifest_length)?;
    let manifest_file =
        str::from_utf8(data.get(MANIFEST_HARNESS_PREFIX_BYTES..manifest_file_end)?).ok()?;
    let manifest_bytes = data.get(manifest_file_end..manifest_end)?;
    let chunk_bytes = data.get(manifest_end..)?;
    Some((manifest_file, manifest_bytes, chunk_bytes))
}

fn decode_basic_seed(data: &[u8]) -> Option<Vec<u8>> {
    decode_hex_seed(data).or_else(|| decode_repeat_seed(data))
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
        let high = hex_nibble(pair[0])?;
        let low = hex_nibble(pair[1])?;
        decoded.push((high << 4) | low);
    }
    Some(decoded)
}

fn decode_repeat_seed(data: &[u8]) -> Option<Vec<u8>> {
    let (repeated, count) = parse_repeat_fields(data.strip_prefix(b"repeat:")?)?;
    if count > MAX_DECODED_SEED_BYTES {
        return None;
    }
    Some(vec![repeated; count])
}

fn decode_envelope_payload_repeat_seed(data: &[u8]) -> Option<Vec<u8>> {
    let (repeated, count) = parse_repeat_fields(data.strip_prefix(b"envelope-payload-repeat:")?)?;
    if count != MAX_CAPTURE_PAYLOAD_BYTES + 1 {
        return None;
    }
    let payload_length = u64::try_from(count).ok()?;
    let capacity = CAPTURE_ENVELOPE_PREFIX_BYTES.checked_add(count)?;
    if capacity > REGISTERED_CAPTURE_ENVELOPE_MAX_LEN {
        return None;
    }
    let mut decoded = Vec::new();
    decoded.try_reserve_exact(capacity).ok()?;
    decoded.extend_from_slice(b"EEWCAP01");
    decoded.extend_from_slice(&CAPTURE_FORMAT_VERSION.to_be_bytes());
    decoded.extend_from_slice(&0_u32.to_be_bytes());
    decoded.extend_from_slice(&payload_length.to_be_bytes());
    decoded.resize(capacity, repeated);
    Some(decoded)
}

fn decode_manifest_repeat_seed(data: &[u8]) -> Option<Vec<u8>> {
    let (repeated, count) = parse_repeat_fields(data.strip_prefix(b"manifest-repeat:")?)?;
    if count > MAX_CAPTURE_MANIFEST_BYTES + 1 {
        return None;
    }
    let manifest_file_length = u8::try_from(DEFAULT_MANIFEST_FILE.len()).ok()?;
    let manifest_length = u32::try_from(count).ok()?;
    let capacity = MANIFEST_HARNESS_PREFIX_BYTES
        .checked_add(DEFAULT_MANIFEST_FILE.len())?
        .checked_add(count)?;
    if capacity > MAX_DECODED_SEED_BYTES {
        return None;
    }
    let mut decoded = Vec::with_capacity(capacity);
    decoded.push(manifest_file_length);
    decoded.extend_from_slice(&manifest_length.to_be_bytes());
    decoded.extend_from_slice(DEFAULT_MANIFEST_FILE.as_bytes());
    decoded.resize(capacity, repeated);
    Some(decoded)
}

fn parse_repeat_fields(data: &[u8]) -> Option<(u8, usize)> {
    let encoded = trim_ascii_whitespace(data);
    let mut fields = encoded.split(|byte| *byte == b':');
    let byte = fields.next()?;
    let count = fields.next()?;
    if fields.next().is_some() || byte.len() != 2 {
        return None;
    }
    let repeated = (hex_nibble(byte[0])? << 4) | hex_nibble(byte[1])?;
    Some((repeated, parse_decimal_count(count)?))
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
            .checked_add(usize::from(*byte - b'0'))?;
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
        CAPTURE_ENVELOPE_PREFIX_BYTES, CaptureError, MAX_CAPTURE_MANIFEST_BYTES,
        MAX_CAPTURE_PAYLOAD_BYTES, decode_envelope, verify_manifest_bytes,
    };

    use super::{
        MAX_DECODED_SEED_BYTES, REGISTERED_CAPTURE_ENVELOPE_MAX_LEN, decode_basic_seed,
        decode_envelope_payload_repeat_seed, decode_manifest_repeat_seed, exercise_fuzz_input,
        split_manifest_input,
    };

    #[test]
    fn compact_seed_directives_are_bounded() {
        assert_eq!(decode_basic_seed(b"hex:414243\n"), Some(b"ABC".to_vec()));
        assert_eq!(decode_basic_seed(b"repeat:41:3\n"), Some(b"AAA".to_vec()));
        let maximum = format!("repeat:00:{MAX_DECODED_SEED_BYTES}");
        assert_eq!(
            decode_basic_seed(maximum.as_bytes()).map(|decoded| decoded.len()),
            Some(MAX_DECODED_SEED_BYTES)
        );
        let oversized = format!("repeat:00:{}", MAX_DECODED_SEED_BYTES + 1);
        assert!(decode_basic_seed(oversized.as_bytes()).is_none());
    }

    #[test]
    fn manifest_repeat_reaches_exact_rejection_boundary() {
        let directive = format!("manifest-repeat:20:{}", MAX_CAPTURE_MANIFEST_BYTES + 1);
        let decoded = decode_manifest_repeat_seed(directive.as_bytes())
            .expect("registered boundary directive must decode");
        let (manifest_file, manifest_bytes, chunk_bytes) =
            split_manifest_input(&decoded).expect("decoded harness input must split");
        assert_eq!(manifest_bytes.len(), MAX_CAPTURE_MANIFEST_BYTES + 1);
        let error = verify_manifest_bytes(manifest_file, manifest_bytes, chunk_bytes)
            .expect_err("maximum plus one manifest must fail");
        assert!(matches!(error, CaptureError::MalformedLength { .. }));

        let oversized = format!("manifest-repeat:20:{}", MAX_CAPTURE_MANIFEST_BYTES + 2);
        assert!(decode_manifest_repeat_seed(oversized.as_bytes()).is_none());
    }

    #[test]
    fn envelope_repeat_reaches_exact_payload_maximum_plus_one_refusal() {
        let decoded = decode_envelope_payload_repeat_seed(include_bytes!(
            "../../fuzz/corpus/capture_envelope/payload-maximum-plus-one"
        ))
        .expect("registered payload maximum-plus-one directive must decode");
        assert_eq!(
            decoded.len(),
            CAPTURE_ENVELOPE_PREFIX_BYTES + MAX_CAPTURE_PAYLOAD_BYTES + 1
        );
        assert!(decoded.len() < REGISTERED_CAPTURE_ENVELOPE_MAX_LEN);
        assert!(matches!(
            decode_envelope(&decoded),
            Err(CaptureError::MalformedLength { .. })
        ));
    }

    #[test]
    fn envelope_repeat_decodes_only_the_registered_overbound_case() {
        for input in [
            b"envelope-payload-repeat:00:16777216".as_slice(),
            b"envelope-payload-repeat:00:16777218".as_slice(),
            b"envelope-payload-repeat:0g:16777217".as_slice(),
            b"envelope-payload-repeat:00:16777217:extra".as_slice(),
        ] {
            assert!(decode_envelope_payload_repeat_seed(input).is_none());
        }
    }

    #[test]
    fn arbitrary_inputs_require_no_harness_preconditions() {
        for input in [
            &[][..],
            b"hex:",
            b"\0\xff\r\n",
            &[u8::MAX; 22],
            b"envelope-payload-repeat:",
        ] {
            exercise_fuzz_input(input, false);
            exercise_fuzz_input(input, true);
        }
    }

    #[test]
    fn reviewed_valid_seeds_reach_production_success_paths() {
        let envelope = decode_basic_seed(include_bytes!(
            "../../fuzz/corpus/capture_envelope/valid-envelope"
        ))
        .expect("reviewed envelope seed must decode");
        let decoded = decode_envelope(&envelope).expect("reviewed envelope must verify");
        assert_eq!(decoded.record().payload().len(), 191);

        let manifest_harness = decode_basic_seed(include_bytes!(
            "../../fuzz/corpus/capture_manifest/valid-manifest"
        ))
        .expect("reviewed manifest seed must decode");
        let (manifest_file, manifest_bytes, chunk_bytes) =
            split_manifest_input(&manifest_harness).expect("reviewed harness input must split");
        let verified = verify_manifest_bytes(manifest_file, manifest_bytes, chunk_bytes)
            .expect("reviewed manifest and chunk must verify");
        assert_eq!(verified.record().payload().len(), 191);
    }
}
