use eew_domain::{
    EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    StationXmlLimitConfig, StationXmlLimits, StationXmlSnapshotProvenance, admit_stationxml,
};

pub(crate) const DEFAULT_MAX_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const REGISTERED_STATIONXML_MAX_LEN: usize = DEFAULT_MAX_DOCUMENT_BYTES + 1;

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    exercise_case(data);
    if let Some(decoded) = decode_repeat_seed(data) {
        exercise_case(&decoded);
    }
}

fn exercise_case(data: &[u8]) {
    let Some(provenance) = fuzz_provenance() else {
        return;
    };
    let _result = admit_stationxml(data, provenance, StationXmlLimits::default());
}

fn fuzz_provenance() -> Option<StationXmlSnapshotProvenance> {
    let (Ok(provider), Ok(endpoint), Ok(session), Ok(retrieved)) = (
        ProviderId::new("fuzz-provider"),
        EndpointId::new("fuzz-endpoint"),
        TransportSessionId::new("fuzz-session"),
        UtcTimestamp::from_unix_nanos(1),
    ) else {
        return None;
    };
    StationXmlSnapshotProvenance::new(
        provider,
        endpoint,
        session,
        ServerReceiptTimestamp::new(retrieved),
        "https://fuzz.invalid/station.xml",
    )
    .ok()
}

fn decode_repeat_seed(data: &[u8]) -> Option<Vec<u8>> {
    let registered_limit = StationXmlLimitConfig::default()
        .max_document_bytes
        .checked_add(1)?;
    if registered_limit != REGISTERED_STATIONXML_MAX_LEN {
        return None;
    }

    let encoded = trim_ascii_whitespace(data.strip_prefix(b"stationxml-repeat:")?);
    let mut fields = encoded.split(|byte| *byte == b':');
    let byte = fields.next()?;
    let count = fields.next()?;
    if fields.next().is_some() || byte.len() != 2 {
        return None;
    }
    let repeated = (hex_nibble(byte[0])? << 4) | hex_nibble(byte[1])?;
    let count = parse_decimal_count(count)?;
    if count != registered_limit {
        return None;
    }

    let mut decoded = Vec::new();
    decoded.try_reserve_exact(count).ok()?;
    decoded.resize(count, repeated);
    Some(decoded)
}

fn parse_decimal_count(bytes: &[u8]) -> Option<usize> {
    if bytes.is_empty() {
        return None;
    }
    bytes.iter().try_fold(0_usize, |value, byte| {
        if !byte.is_ascii_digit() {
            return None;
        }
        value
            .checked_mul(10)?
            .checked_add(usize::from(*byte - b'0'))
    })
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
    use eew_ingest::{StationXmlError, StationXmlLimitConfig, StationXmlLimits, admit_stationxml};

    use super::{
        REGISTERED_STATIONXML_MAX_LEN, decode_repeat_seed, exercise_fuzz_input, fuzz_provenance,
    };

    #[test]
    fn arbitrary_inputs_require_no_harness_preconditions() {
        for input in [&[][..], b"<", b"\0\xff", b"stationxml-repeat:"] {
            exercise_fuzz_input(input);
        }
    }

    #[test]
    fn compact_seed_reaches_the_default_maximum_plus_one_refusal() {
        let limits = StationXmlLimits::default();
        let maximum = limits.config().max_document_bytes;
        assert_eq!(maximum, StationXmlLimitConfig::default().max_document_bytes);
        assert_eq!(REGISTERED_STATIONXML_MAX_LEN, maximum + 1);

        let decoded = decode_repeat_seed(include_bytes!(
            "../../fuzz/corpus/stationxml/default-document-over-limit"
        ))
        .expect("reviewed maximum-plus-one directive must decode");
        assert_eq!(decoded.len(), REGISTERED_STATIONXML_MAX_LEN);

        let result = admit_stationxml(
            &decoded,
            fuzz_provenance().expect("fixed fuzz provenance must be valid"),
            limits,
        );
        assert!(matches!(
            result,
            Err(StationXmlError::DocumentTooLarge {
                actual,
                maximum: observed_maximum,
            }) if actual == REGISTERED_STATIONXML_MAX_LEN && observed_maximum == maximum
        ));
    }

    #[test]
    fn compact_directive_decodes_only_the_registered_overbound_case() {
        for input in [
            b"stationxml-repeat:20:16777216".as_slice(),
            b"stationxml-repeat:20:16777218".as_slice(),
            b"stationxml-repeat:2g:16777217".as_slice(),
            b"stationxml-repeat:20:16777217:extra".as_slice(),
        ] {
            assert!(decode_repeat_seed(input).is_none());
        }
    }
}
