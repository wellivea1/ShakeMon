//! Private, lossless retained replay bodies. This is not a released file format.
//!
//! Preparation consumes the scientific schedule off the service owner. Playback
//! decodes one original body at a time inside the existing publication transaction.

use std::{
    borrow::Cow,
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
// Whole-body accounting found level 3 fits the combined development history
// without changing the gzip reader, original bodies or independent byte guard.
pub(crate) const RETAINED_GZIP_LEVEL: u32 = 3;

#[derive(Debug)]
pub(crate) struct RetainedProduct {
    pub(crate) at_ns: u64,
    pub(crate) operation: Operation,
    pub(crate) post_event: bool,
    station_motion: bool,
    site_review: bool,
    raw_len: usize,
    encoded: Box<[u8]>,
}

fn error(reason: impl std::fmt::Display) -> BackendError {
    BackendError::Publication {
        reason: format!("retained replay schedule: {reason}"),
    }
}

#[cfg(test)]
pub(crate) fn retain(
    scheduled: Vec<ScheduledProduct>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Arc<[RetainedProduct]>, BackendError> {
    retain_with_budget(scheduled, cancelled, MAX_SCHEDULE_BYTES)
}

#[cfg(test)]
fn retain_with_budget(
    scheduled: Vec<ScheduledProduct>,
    cancelled: &dyn Fn() -> bool,
    budget: usize,
) -> Result<Arc<[RetainedProduct]>, BackendError> {
    let mut retained = RetainedSchedule::with_budget(budget);
    if retained.bytes > budget {
        return Err(error("complete schedule exceeds retained-byte capacity"));
    }
    for product in scheduled {
        crate::preparation::checkpoint(cancelled)?;
        retained.push_product(product)?;
    }
    crate::preparation::checkpoint(cancelled)?;
    Ok(retained.finish())
}

/// Incremental station-product preparation. Derived stages still return vectors.
/// Original candidates/picks are held only until source consumers finish.
pub(crate) struct RetainedSchedule {
    products: Vec<RetainedProduct>,
    sources: Vec<ScheduledProduct>,
    bytes: usize,
    source_bytes: usize,
    budget: usize,
    retain_sources: bool,
}

impl Default for RetainedSchedule {
    fn default() -> Self {
        Self {
            retain_sources: true,
            ..Self::with_budget(MAX_SCHEDULE_BYTES)
        }
    }
}

impl RetainedSchedule {
    fn with_budget(budget: usize) -> Self {
        Self {
            products: Vec::new(),
            sources: Vec::new(),
            bytes: 2 * size_of::<usize>(),
            source_bytes: 0,
            budget,
            retain_sources: false,
        }
    }

    pub(crate) fn source_products(&self) -> &[ScheduledProduct] {
        &self.sources
    }

    pub(crate) fn release_source_inputs(&mut self) {
        self.sources = Vec::new();
        self.source_bytes = 0;
        self.retain_sources = false;
    }

    pub(crate) fn finish(self) -> Arc<[RetainedProduct]> {
        self.products.into()
    }
}

pub(crate) trait PreparationSchedule: Default {
    fn push_product(&mut self, product: ScheduledProduct) -> Result<(), BackendError>;
    fn sort_products(&mut self);
    fn view(&self) -> ScheduleView<'_>;
    fn extend_products(
        &mut self,
        products: impl IntoIterator<Item = ScheduledProduct>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), BackendError> {
        for product in products {
            crate::preparation::checkpoint(cancelled)?;
            self.push_product(product)?;
        }
        crate::preparation::checkpoint(cancelled)?;
        Ok(())
    }
}

impl PreparationSchedule for RetainedSchedule {
    fn push_product(&mut self, product: ScheduledProduct) -> Result<(), BackendError> {
        let raw = serde_json::to_vec(&product.envelope).map_err(error)?;
        if raw.len() > MAX_PRODUCT_BYTES {
            return Err(error("product exceeds 16 MiB decoded-body capacity"));
        }
        let mut encoder = GzEncoder::new(Vec::new(), Compression::new(RETAINED_GZIP_LEVEL));
        encoder.write_all(&raw).map_err(error)?;
        let encoded = encoder.finish().map_err(error)?.into_boxed_slice();
        let source_input = self.retain_sources
            && matches!(
                product.envelope.product_kind,
                eew_protocol::ProductKind::DetectionObservation
                    | eew_protocol::ProductKind::PhasePick
            );
        // Serialized size is a capacity proxy, not a bound on DOM allocations.
        let source_bytes = if source_input {
            raw.len()
                .checked_add(size_of::<ScheduledProduct>())
                .ok_or_else(|| error("source byte count overflow"))?
        } else {
            0
        };
        let bytes = self
            .bytes
            .checked_add(size_of::<RetainedProduct>())
            .and_then(|n| n.checked_add(encoded.len()))
            .ok_or_else(|| error("byte count overflow"))?;
        let source_bytes = self
            .source_bytes
            .checked_add(source_bytes)
            .ok_or_else(|| error("source byte count overflow"))?;
        let total = bytes
            .checked_add(source_bytes)
            .ok_or_else(|| error("combined byte count overflow"))?;
        if total > self.budget {
            return Err(error(format!(
                "complete schedule exceeds {} byte capacity (retained {bytes}, source proxy {source_bytes}, combined {total})",
                self.budget,
            )));
        }
        self.products.push(RetainedProduct {
            at_ns: product.at_ns,
            operation: product.operation,
            post_event: product.envelope.payload_schema_version == eew_products::post_event::SCHEMA,
            station_motion: product.envelope.payload_schema_version
                == eew_products::ground_motion_v2::STATION_MOTION_SCHEMA,
            site_review: product.operation == Operation::Upsert
                && product.envelope.lifecycle.is_current()
                && crate::site::review::native(&product.envelope),
            raw_len: raw.len(),
            encoded,
        });
        // Move the original source body, preserving its exact numeric values.
        if source_input {
            self.sources.push(product);
        }
        self.bytes = bytes;
        self.source_bytes = source_bytes;
        Ok(())
    }

    fn sort_products(&mut self) {
        self.products.sort_by_key(|p| p.at_ns);
        self.sources.sort_by_key(|p| p.at_ns);
    }

    fn view(&self) -> ScheduleView<'_> {
        ScheduleView::Retained(&self.products)
    }
}

impl PreparationSchedule for Vec<ScheduledProduct> {
    fn push_product(&mut self, product: ScheduledProduct) -> Result<(), BackendError> {
        self.push(product);
        Ok(())
    }
    fn sort_products(&mut self) {
        self.sort_by_key(|p| p.at_ns);
    }
    fn view(&self) -> ScheduleView<'_> {
        ScheduleView::Original(self)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ScheduleView<'a> {
    Original(&'a [ScheduledProduct]),
    Retained(&'a [RetainedProduct]),
}

impl<'a> ScheduleView<'a> {
    pub(crate) fn motion_operation(self, index: usize) -> Result<Option<Operation>, BackendError> {
        match self {
            Self::Original(p) => p.get(index).map(|p| {
                (p.envelope.payload_schema_version
                    == eew_products::ground_motion_v2::STATION_MOTION_SCHEMA)
                    .then_some(p.operation)
            }),
            Self::Retained(p) => p
                .get(index)
                .map(|p| p.station_motion.then_some(p.operation)),
        }
        .ok_or_else(|| error("schedule index missing"))
    }
    pub(crate) fn len(self) -> usize {
        match self {
            Self::Original(p) => p.len(),
            Self::Retained(p) => p.len(),
        }
    }
    pub(crate) fn read(self, index: usize) -> Result<Cow<'a, ScheduledProduct>, BackendError> {
        match self {
            Self::Original(p) => p
                .get(index)
                .map(Cow::Borrowed)
                .ok_or_else(|| error("schedule index missing")),
            Self::Retained(p) => {
                let p = p
                    .get(index)
                    .ok_or_else(|| error("schedule index missing"))?;
                let (operation, envelope) = p.decode()?;
                Ok(Cow::Owned(ScheduledProduct {
                    at_ns: p.at_ns,
                    operation,
                    envelope,
                }))
            }
        }
    }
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

    #[test]
    fn source_working_inputs_are_charged_before_admission() -> Result<(), Box<dyn std::error::Error>>
    {
        let original = schedule()?
            .into_iter()
            .find(|p| {
                matches!(
                    p.envelope.product_kind,
                    eew_protocol::ProductKind::DetectionObservation
                        | eew_protocol::ProductKind::PhasePick
                )
            })
            .ok_or("authored source input missing")?;
        let encoded = retain(vec![original.clone()], &|| false)?;
        let source_bytes =
            serde_json::to_vec(&original.envelope)?.len() + size_of::<ScheduledProduct>();
        let mut builder = RetainedSchedule::with_budget(
            2 * size_of::<usize>() + encoded[0].retained_bytes() + source_bytes - 1,
        );
        builder.retain_sources = true;
        assert!(builder.push_product(original).is_err());
        assert!(builder.products.is_empty() && builder.sources.is_empty());
        assert_eq!(builder.bytes, 2 * size_of::<usize>());
        assert_eq!(builder.source_bytes, 0);
        let original = schedule()?
            .into_iter()
            .find(|p| {
                matches!(
                    p.envelope.product_kind,
                    eew_protocol::ProductKind::DetectionObservation
                        | eew_protocol::ProductKind::PhasePick
                )
            })
            .ok_or("authored source input missing")?;
        builder.budget += 1;
        builder.push_product(original.clone())?;
        assert_eq!(builder.source_bytes, source_bytes);
        assert_eq!(
            builder.bytes,
            2 * size_of::<usize>() + encoded[0].retained_bytes()
        );
        assert_eq!(
            serde_json::to_vec(&builder.sources[0].envelope)?,
            serde_json::to_vec(&original.envelope)?
        );
        let retained_bytes = builder.bytes;
        builder.release_source_inputs();
        assert!(builder.sources.is_empty());
        assert_eq!(builder.source_bytes, 0);
        assert_eq!(builder.bytes, retained_bytes);
        assert_eq!(builder.products.len(), 1);
        assert!(!builder.retain_sources);
        Ok(())
    }

    #[test]
    fn compact_numbers_preserve_finite_binary_values() -> Result<(), Box<dyn std::error::Error>> {
        let mut bits = 0x1a2b_3c4d_5e6f_7081_u64;
        let mut values = vec![0.0, -0.0, f64::MIN_POSITIVE, f64::MAX, f64::MIN];
        for _ in 0..4096 {
            bits ^= bits << 13;
            bits ^= bits >> 7;
            bits ^= bits << 17;
            let value = f64::from_bits(bits);
            if value.is_finite() {
                values.push(value);
            }
        }
        let mut original = schedule()?;
        original.truncate(1);
        original[0].envelope.payload["finite_values"] = serde_json::to_value(&values)?;
        let retained = retain(original, &|| false)?;
        let (_, decoded) = retained[0].decode()?;
        let actual: Vec<f64> = serde_json::from_value(decoded.payload["finite_values"].clone())?;
        assert_eq!(
            actual.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
            values.iter().map(|v| v.to_bits()).collect::<Vec<_>>()
        );
        Ok(())
    }

    #[test]
    fn motion_metadata_does_not_decode_unrelated_bodies() -> Result<(), Box<dyn std::error::Error>>
    {
        let original = schedule()?;
        let mut retained = retain(original.clone(), &|| false)?;
        for (index, p) in original.iter().enumerate() {
            assert_eq!(
                ScheduleView::Original(&original).motion_operation(index)?,
                ScheduleView::Retained(&retained).motion_operation(index)?
            );
            if p.envelope.payload_schema_version
                != eew_products::ground_motion_v2::STATION_MOTION_SCHEMA
            {
                Arc::get_mut(&mut retained).ok_or("unexpected sharing")?[index].corrupt_for_test();
                let view = ScheduleView::Retained(&retained);
                assert!(view.motion_operation(index)?.is_none());
                assert!(view.read(index).is_err());
            }
        }
        assert!(
            ScheduleView::Retained(&retained)
                .motion_operation(retained.len())
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn extension_checks_cancellation_before_adopting_each_product()
    -> Result<(), Box<dyn std::error::Error>> {
        let products = schedule()?;
        assert!(products.len() > 1);
        let mut retained = RetainedSchedule::default();
        let calls = std::cell::Cell::new(0);
        assert!(matches!(
            retained.extend_products(products, &|| {
                calls.set(calls.get() + 1);
                calls.get() > 1
            }),
            Err(BackendError::PreparationCancelled)
        ));
        assert_eq!(retained.products.len(), 1);
        Ok(())
    }
}
