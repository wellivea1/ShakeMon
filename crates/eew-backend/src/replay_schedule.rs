//! Private, lossless retained replay bodies. This is not a released file format.
//!
//! Preparation consumes the scientific schedule off the service owner. Playback
//! decodes one original body at a time inside the existing publication transaction.

use std::{
    io::{Read, Write},
    sync::Arc,
};

use eew_protocol::{Operation, ProductEnvelope};
use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};

use crate::{BackendError, scenario::ScheduledProduct};

// Engineering capacity limits, not scientific selection criteria. Refuse the
// complete preparation; never evict or truncate scientific replay products.
// A complete timeline has a different lifetime from the 64 MiB catch-up journal.
// The initial matching budget refused the retained 15-minute development input.
const MAX_SCHEDULE_BYTES: usize = 256 * 1024 * 1024;
const MAX_PRODUCT_BYTES: usize = crate::DEFAULT_MAX_FRAME_BYTES as usize;

#[derive(Debug)]
pub(crate) struct RetainedProduct {
    pub(crate) at_ns: u64,
    pub(crate) operation: Operation,
    pub(crate) post_event: bool,
    site_review: bool,
    raw_len: usize,
    encoded: Box<[u8]>,
}

fn error(reason: impl std::fmt::Display) -> BackendError {
    BackendError::Publication {
        reason: format!("retained replay schedule: {reason}"),
    }
}

pub(crate) fn retain(
    scheduled: Vec<ScheduledProduct>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Arc<[RetainedProduct]>, BackendError> {
    retain_with_budget(scheduled, cancelled, MAX_SCHEDULE_BYTES)
}

fn retain_with_budget(
    scheduled: Vec<ScheduledProduct>,
    cancelled: &dyn Fn() -> bool,
    budget: usize,
) -> Result<Arc<[RetainedProduct]>, BackendError> {
    let mut bytes = 2 * size_of::<usize>(); // Arc counters; entry metadata below.
    if bytes > budget {
        return Err(error("complete schedule exceeds retained-byte capacity"));
    }
    let mut retained = Vec::new();
    for product in scheduled {
        crate::preparation::checkpoint(cancelled)?;
        let raw = serde_json::to_vec(&product.envelope).map_err(error)?;
        if raw.len() > MAX_PRODUCT_BYTES {
            return Err(error("product exceeds 16 MiB decoded-body capacity"));
        }
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&raw).map_err(error)?;
        let encoded = encoder.finish().map_err(error)?.into_boxed_slice();
        bytes = bytes
            .checked_add(size_of::<RetainedProduct>())
            .and_then(|n| n.checked_add(encoded.len()))
            .ok_or_else(|| error("byte count overflow"))?;
        if bytes > budget {
            return Err(error(format!(
                "complete schedule exceeds {budget} retained bytes (observed {bytes})"
            )));
        }
        retained.push(RetainedProduct {
            at_ns: product.at_ns,
            operation: product.operation,
            post_event: product.envelope.payload_schema_version == eew_products::post_event::SCHEMA,
            site_review: product.operation == Operation::Upsert
                && product.envelope.lifecycle.is_current()
                && crate::site::review::native(&product.envelope),
            raw_len: raw.len(),
            encoded,
        });
    }
    crate::preparation::checkpoint(cancelled)?;
    Ok(retained.into())
}

impl RetainedProduct {
    pub(crate) fn decode(&self) -> Result<(Operation, ProductEnvelope), BackendError> {
        if self.raw_len > MAX_PRODUCT_BYTES {
            return Err(error("decoded-body capacity exceeded"));
        }
        let mut decoder = GzDecoder::new(self.encoded.as_ref());
        let mut raw = Vec::with_capacity(self.raw_len);
        decoder
            .by_ref()
            .take((self.raw_len + 1) as u64)
            .read_to_end(&mut raw)
            .map_err(error)?;
        // The private immutable buffer is produced here, not imported. Gzip
        // verifies its CRC and length; original product/provenance hashes remain
        // inside the unchanged envelope. No additional private hash is needed.
        if raw.len() != self.raw_len || !decoder.get_ref().is_empty() {
            return Err(error("body length or compression boundary mismatch"));
        }
        Ok((self.operation, serde_json::from_slice(&raw).map_err(error)?))
    }

    #[cfg(test)]
    pub(crate) fn corrupt_for_test(&mut self) {
        let checksum = self.encoded.len() - 8;
        self.encoded[checksum] ^= 1;
    }

    #[cfg(test)]
    pub(crate) fn retained_bytes(&self) -> usize {
        size_of::<Self>() + self.encoded.len()
    }
}

pub(crate) fn site_review_products(
    schedule: &[RetainedProduct],
) -> Result<Vec<ScheduledProduct>, BackendError> {
    schedule
        .iter()
        .filter(|p| p.site_review)
        .map(|p| {
            let (operation, envelope) = p.decode()?;
            Ok(ScheduledProduct {
                at_ns: p.at_ns,
                operation,
                envelope,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{origin, producer};

    fn schedule() -> Result<Vec<ScheduledProduct>, BackendError> {
        Ok(crate::BundledScenario::build(&producer(), origin())?
            .due_through(u64::MAX)
            .into_iter()
            .cloned()
            .collect())
    }

    #[test]
    fn retains_every_original_body_operation_and_equal_time_order()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut original = schedule()?;
        original[1].at_ns = original[0].at_ns;
        // Exercise JSON round-trip values whose last binary bits are easy to lose.
        original[0].envelope.payload["round_trip_values"] = serde_json::json!([
            0.8455124082255701_f64,
            f64::MIN_POSITIVE,
            f64::MAX,
            -0.0_f64,
            u64::MAX,
            i64::MIN
        ]);
        let retained = retain(original.clone(), &|| false)?;
        for (before, after) in original.iter().zip(retained.iter()) {
            let (operation, body) = after.decode()?;
            assert_eq!(before.at_ns, after.at_ns);
            assert_eq!(before.operation, operation);
            assert_eq!(
                serde_json::to_vec(&before.envelope)?,
                serde_json::to_vec(&body)?
            );
        }
        let expected: Vec<_> = original
            .iter()
            .filter(|p| {
                p.operation == Operation::Upsert
                    && p.envelope.lifecycle.is_current()
                    && crate::site::review::native(&p.envelope)
            })
            .map(|p| serde_json::to_vec(&p.envelope))
            .collect::<Result<_, _>>()?;
        let actual: Vec<_> = site_review_products(&retained)?
            .iter()
            .map(|p| serde_json::to_vec(&p.envelope))
            .collect::<Result<_, _>>()?;
        assert_eq!(expected, actual);
        Ok(())
    }

    #[test]
    fn refuses_complete_schedule_over_budget_and_honors_cancellation()
    -> Result<(), Box<dyn std::error::Error>> {
        let original = schedule()?;
        let retained = retain(original.clone(), &|| false)?;
        let bytes = 2 * size_of::<usize>()
            + retained
                .iter()
                .map(|p| size_of::<RetainedProduct>() + p.encoded.len())
                .sum::<usize>();
        assert!(retain_with_budget(original.clone(), &|| false, bytes).is_ok());
        assert!(retain_with_budget(original.clone(), &|| false, bytes - 1).is_err());
        let calls = std::cell::Cell::new(0);
        assert!(matches!(
            retain(original, &|| {
                calls.set(calls.get() + 1);
                calls.get() > 1
            }),
            Err(BackendError::PreparationCancelled)
        ));
        Ok(())
    }

    #[test]
    fn refuses_corrupt_truncated_trailing_and_excess_decoded_bodies()
    -> Result<(), Box<dyn std::error::Error>> {
        for fault in 0..5 {
            let mut retained = retain(schedule()?, &|| false)?;
            let body = &mut Arc::get_mut(&mut retained).ok_or("schedule unexpectedly shared")?[0];
            match fault {
                0 => body.corrupt_for_test(),
                1 => body.encoded = body.encoded[..body.encoded.len() / 2].into(),
                2 => body.encoded = [body.encoded.as_ref(), &[0]].concat().into(),
                3 => body.raw_len -= 1,
                _ => body.raw_len = MAX_PRODUCT_BYTES + 1,
            }
            assert!(body.decode().is_err(), "fault {fault} accepted");
        }
        Ok(())
    }

    #[test]
    fn refuses_an_oversized_original_body() -> Result<(), Box<dyn std::error::Error>> {
        let mut original = schedule()?;
        original.truncate(1);
        original[0].envelope.payload = serde_json::Value::String("x".repeat(MAX_PRODUCT_BYTES));
        assert!(retain(original, &|| false).is_err());
        Ok(())
    }
}
