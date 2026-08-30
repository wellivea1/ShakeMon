pub(crate) fn decode_exact_repeat_seed(
    data: &[u8],
    prefix: &[u8],
    registered_length: usize,
) -> Option<Vec<u8>> {
    let encoded = trim_ascii_whitespace(data.strip_prefix(prefix)?);
    let mut fields = encoded.split(|byte| *byte == b':');
    let byte = fields.next()?;
    let count = fields.next()?;
    if fields.next().is_some() || byte.len() != 2 {
        return None;
    }
    let repeated = (hex_nibble(byte[0])? << 4) | hex_nibble(byte[1])?;
    let count = parse_decimal_count(count)?;
    if count != registered_length {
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
