use eew_core::{MAX_RAW_CAPTURE_ACTIVATION_BYTES, verify_raw_capture_activation_bytes};

const MAX_HARNESS_BYTES: usize = MAX_RAW_CAPTURE_ACTIVATION_BYTES + 512;

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    let _result = verify_raw_capture_activation_bytes(trim_one_line_ending(data));
    if let Some(decoded) = decode_repeat_seed(data) {
        let _result = verify_raw_capture_activation_bytes(&decoded);
    }
}

fn decode_repeat_seed(data: &[u8]) -> Option<Vec<u8>> {
    let encoded = trim_ascii_whitespace(data.strip_prefix(b"activation-repeat:")?);
    let mut fields = encoded.split(|byte| *byte == b':');
    let byte = fields.next()?;
    let count = fields.next()?;
    if fields.next().is_some() || byte.len() != 2 {
        return None;
    }
    let repeated = (hex_nibble(byte[0])? << 4) | hex_nibble(byte[1])?;
    let count = parse_decimal_count(count)?;
    if count > MAX_HARNESS_BYTES {
        return None;
    }
    Some(vec![repeated; count])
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

fn trim_one_line_ending(bytes: &[u8]) -> &[u8] {
    bytes
        .strip_suffix(b"\r\n")
        .or_else(|| bytes.strip_suffix(b"\n"))
        .unwrap_or(bytes)
}

#[cfg(test)]
mod tests {
    use eew_core::{MAX_RAW_CAPTURE_ACTIVATION_BYTES, verify_raw_capture_activation_bytes};

    use super::{decode_repeat_seed, exercise_fuzz_input, trim_one_line_ending};

    #[test]
    fn arbitrary_inputs_require_no_harness_preconditions() {
        for input in [&[][..], b"{", b"null", b"\0\xff\r\n"] {
            exercise_fuzz_input(input);
        }
    }

    #[test]
    fn repeat_directive_reaches_the_exact_size_boundary() {
        let directive = format!(
            "activation-repeat:20:{}",
            MAX_RAW_CAPTURE_ACTIVATION_BYTES + 1
        );
        let decoded = decode_repeat_seed(directive.as_bytes())
            .expect("registered maximum-plus-one directive must decode");
        assert!(matches!(
            verify_raw_capture_activation_bytes(&decoded),
            Err(eew_core::RawCaptureActivationError::TooLarge { .. })
        ));
    }

    #[test]
    fn reviewed_valid_seed_reaches_the_success_path() {
        let bytes = include_bytes!("../../fuzz/corpus/raw_capture_activation/valid-activation");
        verify_raw_capture_activation_bytes(trim_one_line_ending(bytes))
            .expect("reviewed activation seed must verify");
    }
}
