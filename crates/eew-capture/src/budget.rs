use crate::{
    CAPTURE_ENVELOPE_PREFIX_BYTES, CaptureError, MAX_CAPTURE_HEADER_BYTES,
    MAX_CAPTURE_MANIFEST_BYTES, MAX_CAPTURE_PAYLOAD_BYTES,
};

/// Conservative logical-byte and file budget for one format-1 capture.
///
/// The writer creates one chunk followed by one manifest. Only one temporary
/// object exists at a time, so the worst temporary allocation is the larger of
/// the maximum chunk and manifest lengths. Filesystem allocation overhead is an
/// operator-registered reserve outside this logical format bound.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CaptureFormatV1StorageBudget {
    original_payload_bytes: u64,
    worst_case_chunk_bytes: u64,
    worst_case_finalized_bytes: u64,
    worst_case_temporary_bytes: u64,
    finalized_file_count: u64,
    temporary_file_count: u64,
}

impl CaptureFormatV1StorageBudget {
    /// Computes the conservative format-1 budget for a validated payload bound.
    pub fn for_payload_bytes(payload_bytes: usize) -> Result<Self, CaptureError> {
        if payload_bytes > MAX_CAPTURE_PAYLOAD_BYTES {
            return Err(CaptureError::MalformedLength {
                reason: "payload exceeds the format-1 16 MiB limit",
            });
        }
        let chunk_bytes = CAPTURE_ENVELOPE_PREFIX_BYTES
            .checked_add(MAX_CAPTURE_HEADER_BYTES)
            .and_then(|value| value.checked_add(payload_bytes))
            .ok_or(CaptureError::MalformedLength {
                reason: "format-1 worst-case chunk length overflowed platform limits",
            })?;
        let finalized_bytes = chunk_bytes.checked_add(MAX_CAPTURE_MANIFEST_BYTES).ok_or(
            CaptureError::MalformedLength {
                reason: "format-1 worst-case finalized length overflowed platform limits",
            },
        )?;
        let original_payload_bytes =
            u64::try_from(payload_bytes).map_err(|_| CaptureError::MalformedLength {
                reason: "payload length does not fit an unsigned 64-bit budget",
            })?;
        let worst_case_chunk_bytes =
            u64::try_from(chunk_bytes).map_err(|_| CaptureError::MalformedLength {
                reason: "chunk length does not fit an unsigned 64-bit budget",
            })?;
        let worst_case_finalized_bytes =
            u64::try_from(finalized_bytes).map_err(|_| CaptureError::MalformedLength {
                reason: "finalized length does not fit an unsigned 64-bit budget",
            })?;
        let manifest_bytes = u64::try_from(MAX_CAPTURE_MANIFEST_BYTES).map_err(|_| {
            CaptureError::MalformedLength {
                reason: "manifest length does not fit an unsigned 64-bit budget",
            }
        })?;
        Ok(Self {
            original_payload_bytes,
            worst_case_chunk_bytes,
            worst_case_finalized_bytes,
            worst_case_temporary_bytes: worst_case_chunk_bytes.max(manifest_bytes),
            finalized_file_count: 2,
            temporary_file_count: 1,
        })
    }

    /// Original transport bytes admitted by this calculation.
    #[must_use]
    pub const fn original_payload_bytes(self) -> u64 {
        self.original_payload_bytes
    }

    /// Maximum logical chunk bytes, including prefix and metadata header.
    #[must_use]
    pub const fn worst_case_chunk_bytes(self) -> u64 {
        self.worst_case_chunk_bytes
    }

    /// Maximum combined logical bytes for the finalized chunk and manifest.
    #[must_use]
    pub const fn worst_case_finalized_bytes(self) -> u64 {
        self.worst_case_finalized_bytes
    }

    /// Maximum logical bytes held in a single temporary object.
    #[must_use]
    pub const fn worst_case_temporary_bytes(self) -> u64 {
        self.worst_case_temporary_bytes
    }

    /// Finalized objects created per accepted format-1 record.
    #[must_use]
    pub const fn finalized_file_count(self) -> u64 {
        self.finalized_file_count
    }

    /// Maximum simultaneous temporary objects created by the serial writer.
    #[must_use]
    pub const fn temporary_file_count(self) -> u64 {
        self.temporary_file_count
    }
}

#[cfg(test)]
mod tests {
    use super::CaptureFormatV1StorageBudget;
    use crate::{
        CAPTURE_ENVELOPE_PREFIX_BYTES, MAX_CAPTURE_HEADER_BYTES, MAX_CAPTURE_MANIFEST_BYTES,
        MAX_CAPTURE_PAYLOAD_BYTES,
    };

    #[test]
    fn format_one_budget_is_checked_and_conservative() -> Result<(), Box<dyn std::error::Error>> {
        let budget = CaptureFormatV1StorageBudget::for_payload_bytes(1_024)?;
        let chunk = CAPTURE_ENVELOPE_PREFIX_BYTES + MAX_CAPTURE_HEADER_BYTES + 1_024;
        assert_eq!(budget.original_payload_bytes(), 1_024);
        assert_eq!(budget.worst_case_chunk_bytes(), u64::try_from(chunk)?);
        assert_eq!(
            budget.worst_case_finalized_bytes(),
            u64::try_from(chunk + MAX_CAPTURE_MANIFEST_BYTES)?
        );
        assert_eq!(budget.finalized_file_count(), 2);
        assert_eq!(budget.temporary_file_count(), 1);
        assert!(
            CaptureFormatV1StorageBudget::for_payload_bytes(MAX_CAPTURE_PAYLOAD_BYTES + 1).is_err()
        );
        Ok(())
    }
}
