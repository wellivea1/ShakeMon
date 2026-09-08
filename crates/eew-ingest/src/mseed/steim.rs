//! Bounded Steim-1/2 sample decoding, following SEED 2.4 Appendix B.
//! Header, CRC, record size, sample capacity and allocation limits are checked
//! by the parent admission boundary. Original record bytes are never modified.

use super::{MiniSeedByteOrder, MiniSeedEncoding, MiniSeedError, invalid_field};

pub(super) fn decode(
    data: &[u8],
    sample_count: usize,
    encoding: MiniSeedEncoding,
    order: MiniSeedByteOrder,
) -> Result<Vec<i32>, MiniSeedError> {
    if data.is_empty() || !data.len().is_multiple_of(64) || sample_count == 0 {
        return Err(invalid_field(
            "steim",
            "complete frames and a positive sample count are required",
        ));
    }
    let x0 = word(&data[4..8], order).cast_signed();
    let xn = word(&data[8..12], order).cast_signed();
    let mut samples = Vec::with_capacity(sample_count);
    let mut accumulator = x0;
    for (frame_index, frame) in data.chunks_exact(64).enumerate() {
        if samples.len() == sample_count {
            break;
        }
        let control = word(&frame[..4], order);
        let reserved_mask = if frame_index == 0 {
            0xfc00_0000
        } else {
            0xc000_0000
        };
        if control & reserved_mask != 0 {
            return Err(invalid_field(
                "steim_control",
                "control and integration words must use special flags",
            ));
        }
        let start = if frame_index == 0 { 3 } else { 1 };
        for index in start..16 {
            if samples.len() == sample_count {
                break;
            }
            let flag = (control >> (30 - 2 * index)) & 3;
            let bytes = &frame[index * 4..index * 4 + 4];
            let mut differences = [0_i32; 7];
            let count = unpack(bytes, flag, encoding, order, &mut differences)?;
            for &difference in &differences[..count] {
                if samples.len() == sample_count {
                    break;
                }
                if !samples.is_empty() {
                    // SEED's 32-bit two's-complement integration, also used by
                    // pinned libmseed. Wrapping is explicit in every build mode.
                    accumulator = accumulator.wrapping_add(difference);
                }
                // D0 links to the preceding record, not to a second copy of X0.
                // The first output is exactly X0 even when D0 is nonzero.
                samples.push(accumulator);
            }
        }
        if frame_index == 0 && samples.is_empty() {
            return Err(invalid_field(
                "steim_initial_difference",
                "first frame contains no D0",
            ));
        }
    }
    if samples.len() != sample_count {
        return Err(invalid_field(
            "steim_sample_count",
            "too few packed differences for the declared sample count",
        ));
    }
    if samples.last() != Some(&xn) {
        return Err(invalid_field(
            "steim_reverse_constant",
            "last decoded sample disagrees with Xn",
        ));
    }
    Ok(samples)
}

fn word(bytes: &[u8], order: MiniSeedByteOrder) -> u32 {
    let bytes = [bytes[0], bytes[1], bytes[2], bytes[3]];
    match order {
        MiniSeedByteOrder::Big => u32::from_be_bytes(bytes),
        MiniSeedByteOrder::Little => u32::from_le_bytes(bytes),
    }
}

fn unpack(
    bytes: &[u8],
    flag: u32,
    encoding: MiniSeedEncoding,
    order: MiniSeedByteOrder,
    differences: &mut [i32; 7],
) -> Result<usize, MiniSeedError> {
    match flag {
        0 => return Ok(0),
        1 => {
            // Four independent bytes retain wire order, including in little-endian
            // records. Swapping this whole word reverses the time sequence.
            for (output, byte) in differences.iter_mut().zip(bytes) {
                *output = i32::from(byte.cast_signed());
            }
            return Ok(4);
        }
        2 if encoding == MiniSeedEncoding::Steim1 => {
            for (output, pair) in differences.iter_mut().zip(bytes.chunks_exact(2)) {
                *output = i32::from(match order {
                    MiniSeedByteOrder::Big => i16::from_be_bytes([pair[0], pair[1]]),
                    MiniSeedByteOrder::Little => i16::from_le_bytes([pair[0], pair[1]]),
                });
            }
            return Ok(2);
        }
        3 if encoding == MiniSeedEncoding::Steim1 => {
            differences[0] = word(bytes, order).cast_signed();
            return Ok(1);
        }
        _ => {}
    }
    let packed = word(bytes, order);
    let (count, width) = match (flag, packed >> 30) {
        (2, 1) => (1, 30),
        (2, 2) => (2, 15),
        (2, 3) => (3, 10),
        (3, 0) => (5, 6),
        (3, 1) => (6, 5),
        (3, 2) => (7, 4),
        _ => {
            return Err(invalid_field(
                "steim2_dnib",
                "undefined difference packing code",
            ));
        }
    };
    for (index, output) in differences[..count].iter_mut().enumerate() {
        let shifted = packed >> ((count - index - 1) * width);
        *output = (shifted << (32 - width)).cast_signed() >> (32 - width);
    }
    Ok(count)
}

#[cfg(test)]
mod tests;
