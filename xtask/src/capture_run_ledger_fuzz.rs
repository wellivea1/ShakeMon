use std::str;

use eew_capture::{
    MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES, verify_capture_run_ledger_object_bytes_versioned,
};

const DEFAULT_FILE_NAME: &str =
    "0000000000000000000000000000000000000000000000000000000000000000.capture-run-start.json";
const MAX_HARNESS_BYTES: usize = MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES + 512;

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    exercise_case(data);
    if let Some(decoded) = decode_repeat_seed(data) {
        exercise_case(&decoded);
    }
}

fn exercise_case(data: &[u8]) {
    let Some(separator) = data.iter().position(|byte| *byte == b'\n') else {
        return;
    };
    let Some(file_name_bytes) = data.get(..separator) else {
        return;
    };
    if file_name_bytes.is_empty() || file_name_bytes.len() > 255 {
        return;
    }
    let Ok(file_name) = str::from_utf8(file_name_bytes) else {
        return;
    };
    let Some(object_bytes) = data.get(separator + 1..) else {
        return;
    };
    let object_bytes = trim_one_line_ending(object_bytes);
    let _result = verify_capture_run_ledger_object_bytes_versioned(file_name, object_bytes);
}

fn decode_repeat_seed(data: &[u8]) -> Option<Vec<u8>> {
    let encoded = trim_ascii_whitespace(data.strip_prefix(b"ledger-repeat:")?);
    let mut fields = encoded.split(|byte| *byte == b':');
    let byte = fields.next()?;
    let count = fields.next()?;
    if fields.next().is_some() || byte.len() != 2 {
        return None;
    }
    let repeated = (hex_nibble(byte[0])? << 4) | hex_nibble(byte[1])?;
    let count = parse_decimal_count(count)?;
    let capacity = DEFAULT_FILE_NAME.len().checked_add(1)?.checked_add(count)?;
    if capacity > MAX_HARNESS_BYTES {
        return None;
    }
    let mut decoded = Vec::with_capacity(capacity);
    decoded.extend_from_slice(DEFAULT_FILE_NAME.as_bytes());
    decoded.push(b'\n');
    decoded.resize(capacity, repeated);
    Some(decoded)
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

fn trim_one_line_ending(bytes: &[u8]) -> &[u8] {
    bytes
        .strip_suffix(b"\r\n")
        .or_else(|| bytes.strip_suffix(b"\n"))
        .unwrap_or(bytes)
}

#[cfg(test)]
mod tests {
    use eew_capture::{
        CaptureRunLedgerObjectKind, CaptureRunLedgerVersion, MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES,
        verify_capture_run_ledger_object_bytes_versioned,
    };

    use super::{decode_repeat_seed, exercise_fuzz_input};

    #[test]
    fn arbitrary_inputs_require_no_harness_preconditions() {
        for input in [&[][..], b"\n", b"invalid\n{", b"\0\xff\r\n"] {
            exercise_fuzz_input(input);
        }
    }

    #[test]
    fn repeat_directive_reaches_the_exact_size_boundary() {
        let directive = format!(
            "ledger-repeat:20:{}",
            MAX_CAPTURE_RUN_LEDGER_OBJECT_BYTES + 1
        );
        let decoded = decode_repeat_seed(directive.as_bytes())
            .expect("registered maximum-plus-one directive must decode");
        let separator = decoded
            .iter()
            .position(|byte| *byte == b'\n')
            .expect("decoded harness must contain its separator");
        let file_name =
            std::str::from_utf8(&decoded[..separator]).expect("default file name must be UTF-8");
        let error =
            verify_capture_run_ledger_object_bytes_versioned(file_name, &decoded[separator + 1..])
                .expect_err("maximum-plus-one object must fail");
        assert!(matches!(
            error,
            eew_capture::CaptureRunLedgerError::ObjectTooLarge { .. }
        ));
    }

    #[test]
    fn reviewed_valid_seeds_reach_every_object_success_path() {
        for (bytes, expected) in [
            (
                include_bytes!("../../fuzz/corpus/capture_run_ledger/valid-start").as_slice(),
                CaptureRunLedgerObjectKind::Start,
            ),
            (
                include_bytes!("../../fuzz/corpus/capture_run_ledger/valid-admission").as_slice(),
                CaptureRunLedgerObjectKind::Admission,
            ),
            (
                include_bytes!("../../fuzz/corpus/capture_run_ledger/valid-resolution").as_slice(),
                CaptureRunLedgerObjectKind::Resolution,
            ),
            (
                include_bytes!("../../fuzz/corpus/capture_run_ledger/valid-final").as_slice(),
                CaptureRunLedgerObjectKind::Final,
            ),
        ] {
            let separator = bytes
                .iter()
                .position(|byte| *byte == b'\n')
                .expect("reviewed seed must contain its separator");
            let file_name =
                std::str::from_utf8(&bytes[..separator]).expect("reviewed file name must be UTF-8");
            let observed = verify_capture_run_ledger_object_bytes_versioned(
                file_name,
                super::trim_one_line_ending(&bytes[separator + 1..]),
            )
            .expect("reviewed ledger object must verify");
            assert_eq!(observed.version, CaptureRunLedgerVersion::V1);
            assert_eq!(observed.kind, expected);
        }
    }

    #[test]
    fn reviewed_v2_seeds_reach_every_successor_object_success_path() {
        for (bytes, expected) in [
            (
                include_bytes!("../../fuzz/corpus/capture_run_ledger/valid-v2-start").as_slice(),
                CaptureRunLedgerObjectKind::Start,
            ),
            (
                include_bytes!("../../fuzz/corpus/capture_run_ledger/valid-v2-admission")
                    .as_slice(),
                CaptureRunLedgerObjectKind::Admission,
            ),
            (
                include_bytes!("../../fuzz/corpus/capture_run_ledger/valid-v2-resolution")
                    .as_slice(),
                CaptureRunLedgerObjectKind::Resolution,
            ),
            (
                include_bytes!("../../fuzz/corpus/capture_run_ledger/valid-v2-final").as_slice(),
                CaptureRunLedgerObjectKind::Final,
            ),
        ] {
            let separator = bytes
                .iter()
                .position(|byte| *byte == b'\n')
                .expect("reviewed seed must contain its separator");
            let file_name =
                std::str::from_utf8(&bytes[..separator]).expect("reviewed file name must be UTF-8");
            let observed = verify_capture_run_ledger_object_bytes_versioned(
                file_name,
                super::trim_one_line_ending(&bytes[separator + 1..]),
            )
            .expect("reviewed successor ledger object must verify");
            assert_eq!(observed.version, CaptureRunLedgerVersion::V2);
            assert_eq!(observed.kind, expected);
        }
    }
}
