use std::error::Error;

use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use proptest::prelude::*;

use super::super::{
    MiniSeedAdmissionProfile, MiniSeedByteOrder, MiniSeedEncoding, MiniSeedLimits, MiniSeedSamples,
    admit_miniseed, admit_miniseed_with_profile, inspect_miniseed_profile,
};

type TestResult = Result<(), Box<dyn Error>>;

fn bytes(value: u32, order: MiniSeedByteOrder) -> [u8; 4] {
    match order {
        MiniSeedByteOrder::Big => value.to_be_bytes(),
        MiniSeedByteOrder::Little => value.to_le_bytes(),
    }
}

fn frame(order: MiniSeedByteOrder, x0: i32, xn: i32, words: &[(usize, u32, [u8; 4])]) -> [u8; 64] {
    let mut frame = [0; 64];
    frame[4..8].copy_from_slice(&bytes(x0.cast_unsigned(), order));
    frame[8..12].copy_from_slice(&bytes(xn.cast_unsigned(), order));
    let mut control = 0_u32;
    for &(index, flag, value) in words {
        control |= flag << (30 - 2 * index);
        frame[index * 4..index * 4 + 4].copy_from_slice(&value);
    }
    frame[..4].copy_from_slice(&bytes(control, order));
    frame
}

// The dependency supplies only a header template. Every compressed payload
// below is independently authored; its encoder's forced-zero D0 is discarded.
fn record(
    payload: &[u8],
    count: usize,
    encoding: MiniSeedEncoding,
    order: MiniSeedByteOrder,
    v3: bool,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut model = if v3 {
        MseedRecord::new_v3()
    } else {
        MseedRecord::new()
    }
    .with_nslc("XF", "TEST", "00", "HHZ")
    .with_start_time(NanoTime {
        year: 2024,
        day: 1,
        hour: 0,
        minute: 0,
        second: 0,
        nanosecond: 0,
    })
    .with_sample_rate(100.0)
    .with_encoding(if encoding == MiniSeedEncoding::Steim1 {
        EncodingFormat::Steim1
    } else {
        EncodingFormat::Steim2
    })
    .with_samples(Samples::Int(vec![0; 4]));
    model.byte_order = if order == MiniSeedByteOrder::Big {
        miniseed_rs::ByteOrder::Big
    } else {
        miniseed_rs::ByteOrder::Little
    };
    let mut result = encode(&model)?;
    if v3 {
        let offset = 40
            + usize::from(result[33])
            + usize::from(u16::from_le_bytes([result[34], result[35]]));
        result.truncate(offset);
        result.extend_from_slice(payload);
        result[24..28].copy_from_slice(&u32::try_from(count)?.to_le_bytes());
        result[36..40].copy_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
        miniseed_rs::crc::compute_v3_crc(&mut result);
    } else {
        let offset = usize::from(u16::from_be_bytes([result[44], result[45]]));
        result[offset..].fill(0);
        result[offset..offset + payload.len()].copy_from_slice(payload);
        result[30..32].copy_from_slice(&u16::try_from(count)?.to_be_bytes());
    }
    Ok(result)
}

#[test]
fn nonzero_d0_and_byte_lanes_match_the_authored_samples_in_v2_and_v3() -> TestResult {
    for encoding in [MiniSeedEncoding::Steim1, MiniSeedEncoding::Steim2] {
        for (order, v3) in [
            (MiniSeedByteOrder::Big, false),
            (MiniSeedByteOrder::Little, false),
            (MiniSeedByteOrder::Big, true),
        ] {
            let payload = frame(order, 100, 102, &[(3, 1, [17, 1, 254, 3])]);
            let input = record(&payload, 4, encoding, order, v3)?;
            let admitted = admit_miniseed(&input, MiniSeedLimits::default())?;
            assert_eq!(
                admitted.samples(),
                &MiniSeedSamples::Integer(vec![100, 101, 99, 102])
            );
            assert_eq!(admitted.raw_record(), input);
            assert_eq!(
                admitted.parser_identity(),
                MiniSeedAdmissionProfile::CurrentV2.parser_identity()
            );
            let profile = inspect_miniseed_profile(&input, MiniSeedLimits::default())?;
            assert_eq!(admitted.start_time_utc(), profile.start_time_utc);
            assert_eq!(
                admitted.expected_next_sample_time_utc(),
                profile.expected_next_sample_time_utc
            );
        }
    }
    Ok(())
}

#[test]
fn every_steim2_packing_preserves_sign_and_nonzero_d0() -> TestResult {
    // Literal SEED word patterns; expected samples are independent of decoding.
    let cases: &[(u32, &[u32], &[i32])] = &[
        (2, &[0x4001_e240, 0x7fff_ffef], &[100, 83]),
        (2, &[0x803d_fed4], &[100, -200]),
        (2, &[0xffb7_fe00], &[100, 611, 99]),
        (3, &[0x0b81_ffc2], &[100, 68, 99, 98, 100]),
        (3, &[0x7d07_fc43], &[100, 84, 99, 98, 100, 103]),
        (3, &[0x8687_f23c], &[100, 92, 99, 98, 100, 103, 99]),
    ];
    for &(flag, packed, expected) in cases {
        for (order, v3) in [
            (MiniSeedByteOrder::Big, false),
            (MiniSeedByteOrder::Little, false),
            (MiniSeedByteOrder::Big, true),
        ] {
            let words: Vec<_> = packed
                .iter()
                .enumerate()
                .map(|(i, v)| (i + 3, flag, bytes(*v, order)))
                .collect();
            let payload = frame(order, 100, *expected.last().ok_or("empty fixture")?, &words);
            let input = record(
                &payload,
                expected.len(),
                MiniSeedEncoding::Steim2,
                order,
                v3,
            )?;
            assert_eq!(
                admit_miniseed(&input, MiniSeedLimits::default())?.samples(),
                &MiniSeedSamples::Integer(expected.to_vec())
            );
        }
    }
    Ok(())
}

#[test]
fn steim1_halfwords_and_twos_complement_wrap_are_explicit() -> TestResult {
    for (order, v3) in [
        (MiniSeedByteOrder::Big, false),
        (MiniSeedByteOrder::Little, false),
        (MiniSeedByteOrder::Big, true),
    ] {
        let pair = if order == MiniSeedByteOrder::Big {
            [0x04, 0xd2, 0xfe, 0xd4]
        } else {
            [0xd2, 0x04, 0xd4, 0xfe]
        };
        let halfwords = frame(order, 100, -200, &[(3, 2, pair)]);
        let input = record(&halfwords, 2, MiniSeedEncoding::Steim1, order, v3)?;
        assert_eq!(
            admit_miniseed(&input, MiniSeedLimits::default())?.samples(),
            &MiniSeedSamples::Integer(vec![100, -200])
        );
        let payload = frame(
            order,
            i32::MAX,
            i32::MAX,
            &[
                (3, 3, bytes(0x8000_0000, order)),
                (4, 3, bytes(1, order)),
                (5, 3, bytes(u32::MAX, order)),
            ],
        );
        let input = record(&payload, 3, MiniSeedEncoding::Steim1, order, v3)?;
        assert_eq!(
            admit_miniseed(&input, MiniSeedLimits::default())?.samples(),
            &MiniSeedSamples::Integer(vec![i32::MAX, i32::MIN, i32::MAX])
        );
    }
    Ok(())
}

#[test]
fn frame_boundaries_skip_d0_once_and_stop_at_declared_count() -> TestResult {
    let order = MiniSeedByteOrder::Big;
    let mut payload = frame(
        order,
        100,
        102,
        &[(3, 3, bytes(99, order)), (4, 3, bytes(1, order))],
    )
    .to_vec();
    let second = frame(
        order,
        0,
        0,
        &[(1, 3, bytes(1, order)), (2, 3, bytes(1234, order))],
    );
    payload.extend_from_slice(&second);
    let input = record(&payload, 3, MiniSeedEncoding::Steim1, order, false)?;
    assert_eq!(
        admit_miniseed(&input, MiniSeedLimits::default())?.samples(),
        &MiniSeedSamples::Integer(vec![100, 101, 102])
    );
    let single = frame(order, -1, -1, &[(3, 1, [255, 127, 127, 127])]);
    let input = record(&single, 1, MiniSeedEncoding::Steim2, order, true)?;
    assert_eq!(
        admit_miniseed(&input, MiniSeedLimits::default())?.samples(),
        &MiniSeedSamples::Integer(vec![-1])
    );
    Ok(())
}

#[test]
fn corrupt_constants_controls_counts_and_packing_fail_closed() -> TestResult {
    let order = MiniSeedByteOrder::Big;
    let good = frame(order, 100, 101, &[(3, 1, [17, 1, 0, 0])]);
    let mut wrong_xn = good;
    wrong_xn[8..12].copy_from_slice(&999_i32.to_be_bytes());
    let mut wrong_control = good;
    wrong_control[0] |= 0x10;
    for payload in [
        wrong_xn,
        wrong_control,
        frame(order, 100, 101, &[(3, 2, [0; 4])]),
        frame(order, 100, 101, &[(3, 3, [255; 4])]),
        frame(order, 100, 101, &[]),
    ] {
        let input = record(&payload, 2, MiniSeedEncoding::Steim2, order, true)?;
        assert!(admit_miniseed(&input, MiniSeedLimits::default()).is_err());
    }
    let input = record(&good, 5, MiniSeedEncoding::Steim1, order, false)?;
    assert!(admit_miniseed(&input, MiniSeedLimits::default()).is_err());
    let input = record(&good[..63], 2, MiniSeedEncoding::Steim1, order, true)?;
    assert!(admit_miniseed(&input, MiniSeedLimits::default()).is_err());
    Ok(())
}

#[test]
fn legacy_reproduction_keeps_its_identity_and_known_negative_result() -> TestResult {
    let order = MiniSeedByteOrder::Big;
    let input = record(
        &frame(order, 100, 102, &[(3, 1, [17, 1, 254, 3])]),
        4,
        MiniSeedEncoding::Steim1,
        order,
        false,
    )?;
    let old = admit_miniseed_with_profile(
        &input,
        MiniSeedLimits::default(),
        MiniSeedAdmissionProfile::LegacyV1,
    )?;
    let current = admit_miniseed(&input, MiniSeedLimits::default())?;
    assert_eq!(
        old.samples(),
        &MiniSeedSamples::Integer(vec![117, 118, 116, 119])
    );
    assert_eq!(old.parser_identity(), "miniseed-rs/0.2.1+eew-preflight/1");
    assert_ne!(old.parser_identity(), current.parser_identity());
    assert_eq!(old.raw_record(), current.raw_record());
    assert_eq!(old.raw_sha256(), current.raw_sha256());
    Ok(())
}

proptest! {
    #[test]
    fn bounded_untrusted_packing_does_not_panic(mut payload in any::<[u8;64]>(), count in 1_usize..53) {
        payload[0] &= 3; // Reach the difference parser with valid reserved flags.
        for encoding in [MiniSeedEncoding::Steim1, MiniSeedEncoding::Steim2] {
            let input = record(&payload, count, encoding, MiniSeedByteOrder::Big, true);
            prop_assert!(input.is_ok());
            if let Ok(input) = input
                && let Ok(admitted) = admit_miniseed(&input, MiniSeedLimits::default()) {
                prop_assert_eq!(admitted.samples().len(), count);
                prop_assert_eq!(admitted.raw_record(), input);
            }
        }
    }
}
