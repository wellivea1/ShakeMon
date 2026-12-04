//! Bounded causal component assembly and waveform-continuity observations.
//!
//! The assembler consumes already normalized records. It preserves those records
//! unchanged, waits only for a configured processing-clock deadline, and emits
//! explicit component, geometry, continuity, and eligibility states. It does not
//! remove instrument response, filter samples, or estimate station noise.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

use eew_capture::CaptureReceipt;
use eew_domain::{
    ContentHash, EndpointId, MonotonicTimestamp, ProviderId, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{TimingPrecision, TimingPrecisionBasis};
use serde::Serialize;
use thiserror::Error;

use crate::sample_grid::{GridSampleRate, SampleGrid, SampleSpan, WindowIndex};
use crate::{
    MAX_SAMPLE_RATE_RELATIVE_ERROR, NonPhysicalReason, NormalizedWaveformRecord,
    PhysicalSampleState, PhysicalUnit, VerifiedCaptureHandoff, WaveformNormalizationSummary,
    normalization::sample_rates_match,
};

/// Default priority-path wait for components of the same record interval.
pub const DEFAULT_COMPONENT_REORDER_WINDOW_NANOS: u64 = 250_000_000;
/// Conservative ceiling for a configured component wait.
pub const MAX_COMPONENT_REORDER_WINDOW_NANOS: u64 = 5_000_000_000;
/// Maximum number of sample contributions retained for one window.
///
/// Six when a window *was* a record: three components plus a little room. Under
/// ADR-0034 a window is an interval on the sample grid, and a channel reaches it
/// through as many records as the sender chose to split it into, so the bound is
/// now on slices. Sized for three components each delivered in up to sixteen
/// records — far past any real packetization, where a record carries hundreds of
/// samples — while staying finite so a pathological sender cannot allocate
/// without limit (ADR-0034 decision 11).
pub const MAX_COMPONENT_RECORDS_PER_WINDOW: usize = 48;
/// Registered geometry tolerance for vertical, horizontal, and orthogonal axes.
pub const COMPONENT_ORIENTATION_TOLERANCE_DEGREES: f64 = 5.0;

const COMPONENT_ASSEMBLER_IDENTITY: &str = "eew-core/component-assembler/2";
/// Window identity emitted under coverage-watermark release, ADR-0041 decision 1.
///
/// A separate identity rather than a flag on the existing one, because the two
/// kinds of window are decided by different rules and a consumer must not be
/// able to average them together without noticing.
pub const COVERAGE_WATERMARK_COMPONENT_WINDOW_IDENTITY: &str =
    "eew.coverage-watermark-component-window/1";

/// Fixed resource bounds for one assembler instance.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct ComponentAssemblyConfig {
    reorder_window_nanos: u64,
    max_pending_records: usize,
    max_pending_windows: usize,
    max_windows_per_record: usize,
    max_tracked_groups: usize,
    max_tracked_streams: usize,
    max_recent_record_ids: usize,
}

impl ComponentAssemblyConfig {
    /// Validates all memory and causal-wait bounds.
    pub fn new(
        reorder_window_nanos: u64,
        max_pending_records: usize,
        max_pending_windows: usize,
        max_windows_per_record: usize,
        max_tracked_groups: usize,
        max_tracked_streams: usize,
        max_recent_record_ids: usize,
    ) -> Result<Self, ComponentAssemblyError> {
        if reorder_window_nanos > MAX_COMPONENT_REORDER_WINDOW_NANOS {
            return Err(ComponentAssemblyError::InvalidConfig {
                reason: "reorder window exceeds the five-second configured ceiling",
            });
        }
        if !(3..=1_000_000).contains(&max_pending_records) {
            return Err(ComponentAssemblyError::InvalidConfig {
                reason: "pending-record capacity must be between 3 and 1,000,000",
            });
        }
        if !(1..=1_000_000).contains(&max_pending_windows) {
            return Err(ComponentAssemblyError::InvalidConfig {
                reason: "pending-window capacity must be between 1 and 1,000,000",
            });
        }
        if !(1..=100_000).contains(&max_windows_per_record) {
            return Err(ComponentAssemblyError::InvalidConfig {
                reason: "windows-per-record capacity must be between 1 and 100,000",
            });
        }
        if !(1..=100_000).contains(&max_tracked_groups) {
            return Err(ComponentAssemblyError::InvalidConfig {
                reason: "tracked-group capacity must be between 1 and 100,000",
            });
        }
        if !(3..=300_000).contains(&max_tracked_streams) {
            return Err(ComponentAssemblyError::InvalidConfig {
                reason: "tracked-stream capacity must be between 3 and 300,000",
            });
        }
        if !(1..=1_000_000).contains(&max_recent_record_ids) {
            return Err(ComponentAssemblyError::InvalidConfig {
                reason: "recent-record capacity must be between 1 and 1,000,000",
            });
        }
        Ok(Self {
            reorder_window_nanos,
            max_pending_records,
            max_pending_windows,
            max_windows_per_record,
            max_tracked_groups,
            max_tracked_streams,
            max_recent_record_ids,
        })
    }

    /// Keeps the validated capacity limits while selecting a different bounded wait.
    pub fn with_reorder_window_nanos(self, nanos: u64) -> Result<Self, ComponentAssemblyError> {
        Self::new(
            nanos,
            self.max_pending_records,
            self.max_pending_windows,
            self.max_windows_per_record,
            self.max_tracked_groups,
            self.max_tracked_streams,
            self.max_recent_record_ids,
        )
    }

    #[must_use]
    pub const fn reorder_window_nanos(self) -> u64 {
        self.reorder_window_nanos
    }

    #[must_use]
    pub const fn max_pending_records(self) -> usize {
        self.max_pending_records
    }

    #[must_use]
    pub const fn max_pending_windows(self) -> usize {
        self.max_pending_windows
    }

    #[must_use]
    pub const fn max_windows_per_record(self) -> usize {
        self.max_windows_per_record
    }

    #[must_use]
    pub const fn max_tracked_groups(self) -> usize {
        self.max_tracked_groups
    }

    #[must_use]
    pub const fn max_tracked_streams(self) -> usize {
        self.max_tracked_streams
    }

    #[must_use]
    pub const fn max_recent_record_ids(self) -> usize {
        self.max_recent_record_ids
    }
}

impl Default for ComponentAssemblyConfig {
    fn default() -> Self {
        Self {
            reorder_window_nanos: DEFAULT_COMPONENT_REORDER_WINDOW_NANOS,
            max_pending_records: 4_096,
            max_pending_windows: 4_096,
            max_windows_per_record: 64,
            max_tracked_groups: 1_024,
            max_tracked_streams: 3_072,
            max_recent_record_ids: 8_192,
        }
    }
}

/// Stable physical-instrument grouping identity.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct ComponentGroupKey {
    waveform_provider: ProviderId,
    waveform_endpoint: EndpointId,
    network: String,
    station: String,
    location: String,
    channel_family: String,
    metadata_snapshot_sha256: ContentHash,
    metadata_provider: ProviderId,
    metadata_endpoint: EndpointId,
}

// A retirement frontier covers one delivery-bound instrument across metadata
// documents. It does not establish equivalence across providers or responses.
type DeliveryInstrumentKey = (
    ProviderId,
    EndpointId,
    String,
    String,
    String,
    String,
    ProviderId,
    EndpointId,
);

/// Closed sample-window progress retained after a metadata group is retired.
/// The full original group is provenance; its whole-document hash is excluded
/// from the bounded frontier key so a document refresh cannot reopen old time.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ComponentGroupRetirement {
    pub group: ComponentGroupKey,
    pub finalized_through: WindowIndex,
    pub finalized_through_start_utc: UtcTimestamp,
}

impl ComponentGroupRetirement {
    /// A retained raw-input witness for this delivery/metadata group and closed
    /// window. This proves coverage, not that a caller actually finalized it.
    pub fn is_covered_by(
        &self,
        record: &NormalizedWaveformRecord,
    ) -> Result<bool, ComponentAssemblyError> {
        if self.group != ComponentGroupKey::for_record(record)? {
            return Ok(false);
        }
        let (_, coverage) = ComponentAssembler::coverage_for(record)?;
        Ok(coverage
            .iter()
            .any(|part| part.window == self.finalized_through))
    }
}

impl ComponentGroupKey {
    /// Delivery-bound instrument match, excluding metadata document packaging.
    /// This is not a cross-provider physical or response equivalence decision.
    #[must_use]
    pub fn same_delivery_instrument(&self, other: &Self) -> bool {
        self.waveform_provider == other.waveform_provider
            && self.waveform_endpoint == other.waveform_endpoint
            && self.network == other.network
            && self.station == other.station
            && self.location == other.location
            && self.channel_family == other.channel_family
            && self.metadata_provider == other.metadata_provider
            && self.metadata_endpoint == other.metadata_endpoint
    }

    fn delivery_instrument(&self) -> DeliveryInstrumentKey {
        (
            self.waveform_provider.clone(),
            self.waveform_endpoint.clone(),
            self.network.clone(),
            self.station.clone(),
            self.location.clone(),
            self.channel_family.clone(),
            self.metadata_provider.clone(),
            self.metadata_endpoint.clone(),
        )
    }
    /// The group a record belongs to.
    ///
    /// # Errors
    ///
    /// Returns [`ComponentAssemblyError::UnsupportedChannelCode`] when the
    /// channel code is not three alphanumeric characters, because the family
    /// that names the group is its first two.
    pub fn for_record(record: &NormalizedWaveformRecord) -> Result<Self, ComponentAssemblyError> {
        Self::from_record(record)
    }

    fn from_record(record: &NormalizedWaveformRecord) -> Result<Self, ComponentAssemblyError> {
        let waveform = record.admitted_miniseed().source();
        let channel = waveform.channel();
        if channel.len() != 3 || !channel.bytes().all(|value| value.is_ascii_alphanumeric()) {
            return Err(ComponentAssemblyError::UnsupportedChannelCode {
                canonical_source: waveform.source().canonical().to_owned(),
                channel: channel.to_owned(),
            });
        }
        let identity = record.raw_transport().identity();
        let snapshot = record.metadata().snapshot();
        Ok(Self {
            waveform_provider: identity.provider().clone(),
            waveform_endpoint: identity.endpoint().clone(),
            network: waveform.network().to_owned(),
            station: waveform.station().to_owned(),
            location: waveform.location().to_owned(),
            channel_family: channel[..2].to_owned(),
            metadata_snapshot_sha256: snapshot.raw_sha256(),
            metadata_provider: snapshot.provider().clone(),
            metadata_endpoint: snapshot.endpoint().clone(),
        })
    }

    #[must_use]
    pub fn network(&self) -> &str {
        &self.network
    }

    #[must_use]
    pub fn station(&self) -> &str {
        &self.station
    }

    #[must_use]
    pub fn location(&self) -> &str {
        &self.location
    }

    #[must_use]
    pub fn channel_family(&self) -> &str {
        &self.channel_family
    }

    #[must_use]
    pub const fn waveform_provider(&self) -> &ProviderId {
        &self.waveform_provider
    }

    #[must_use]
    pub const fn waveform_endpoint(&self) -> &EndpointId {
        &self.waveform_endpoint
    }

    #[must_use]
    pub const fn metadata_snapshot_sha256(&self) -> ContentHash {
        self.metadata_snapshot_sha256
    }

    #[must_use]
    pub const fn metadata_provider(&self) -> &ProviderId {
        &self.metadata_provider
    }

    #[must_use]
    pub const fn metadata_endpoint(&self) -> &EndpointId {
        &self.metadata_endpoint
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct WindowKey {
    /// Position on the instrument's sample grid, ADR-0034.
    ///
    /// Replaces the record's own boundaries. Keying on those made grouping
    /// depend on packetization, and real Steim2 channels never agree on it:
    /// across 1,200 real records three components shared an exact boundary pair
    /// zero times.
    window: WindowIndex,
    group: ComponentGroupKey,
}

/// One record's contribution of samples to one window.
///
/// A semantic reference into immutable evidence: the record is retained whole
/// and the slice names the range of it that falls inside this window. Nothing
/// rewrites a source record.
#[derive(Clone, Debug, PartialEq)]
pub struct ComponentSampleSlice {
    /// Shared immutable evidence.
    ///
    /// ADR-0034 calls a slice a semantic reference into an immutable record.
    /// It held the record by value instead, so a record covering eight windows
    /// existed eight times, decoded and physical sample buffers included, and
    /// grouping and representative selection cloned it again. Cloning a slice
    /// now copies a pointer and four small fields.
    record: Arc<NormalizedWaveformRecord>,
    observed_grid: SampleGrid,
    source_first_index: u32,
    window_first_index: u32,
    count: u32,
}

impl ComponentSampleSlice {
    /// The immutable record the samples come from.
    #[must_use]
    pub fn record(&self) -> &NormalizedWaveformRecord {
        &self.record
    }

    /// The shared handle, for a consumer that needs to retain the record or
    /// compare backing allocations rather than compare contents.
    #[must_use]
    pub const fn shared_record(&self) -> &Arc<NormalizedWaveformRecord> {
        &self.record
    }

    /// The exact grid implied by this record's encoded first-sample time.
    ///
    /// This is an observation, not the selected processing grid. Real records
    /// can imply phases a few microseconds apart solely because their timestamp
    /// representations have different finite precision.
    #[must_use]
    pub const fn observed_grid(&self) -> SampleGrid {
        self.observed_grid
    }

    /// Index of the first contributed sample within the source record.
    #[must_use]
    pub const fn source_first_index(&self) -> u32 {
        self.source_first_index
    }

    /// Index within the window that the first contributed sample occupies.
    #[must_use]
    pub const fn window_first_index(&self) -> u32 {
        self.window_first_index
    }

    /// How many samples this slice contributes.
    #[must_use]
    pub const fn count(&self) -> u32 {
        self.count
    }

    /// The range of the source record's samples this slice names.
    #[must_use]
    pub fn source_range(&self) -> std::ops::Range<usize> {
        let start = self.source_first_index as usize;
        start..start.saturating_add(self.count as usize)
    }
}

/// One channel's whole contribution to one window.
///
/// A channel may reach a window through several records, because a record
/// boundary can fall inside the window. That is ordinary and is not a duplicate
/// source: ADR-0034 decision 10 separates a continuous record boundary from a
/// reset. Consumers iterate channels rather than records, so a record spanning
/// several windows is processed once per window and never more.
#[derive(Clone, Debug, PartialEq)]
pub struct ComponentChannelWindow {
    canonical_source: String,
    slices: Vec<ComponentSampleSlice>,
    covered_samples: u32,
    expected_samples: u32,
    processing: ComponentChannelProcessingSummary,
}

impl ComponentChannelWindow {
    /// The channel's canonical source identity.
    #[must_use]
    pub fn canonical_source(&self) -> &str {
        &self.canonical_source
    }

    /// The contributions, in window-sample order.
    #[must_use]
    pub fn slices(&self) -> &[ComponentSampleSlice] {
        &self.slices
    }

    /// How many of the window's samples this channel supplies.
    #[must_use]
    pub const fn covered_samples(&self) -> u32 {
        self.covered_samples
    }

    /// How many samples the window holds at this channel's rate.
    #[must_use]
    pub const fn expected_samples(&self) -> u32 {
        self.expected_samples
    }

    /// Timing, internal-boundary, and processing-basis evidence for the channel.
    #[must_use]
    pub const fn processing(&self) -> &ComponentChannelProcessingSummary {
        &self.processing
    }

    /// Whether the channel can be materialized as one continuous DSP interval.
    #[must_use]
    pub const fn continuous_processing_eligible(&self) -> bool {
        self.processing.continuous_processing_eligible
    }

    /// Whether the channel supplies every sample of the window.
    ///
    /// Partial coverage is not coverage (ADR-0034 decision 7): a frame built
    /// from a channel that supplied half an interval would silently mix
    /// intervals of different lengths.
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        self.covered_samples == self.expected_samples && self.expected_samples > 0
    }

    /// The channel's samples for this window, one per sample index, in order.
    ///
    /// Each contributing record's samples are placed at the window indices they
    /// cover, and where two records cover the same index the first to have
    /// supplied it keeps it (ADR-0034 decision 9). Concatenating the slices
    /// instead would emit an overlapped index twice and hand a detector a
    /// window longer than a window.
    ///
    /// Returns `None` when any contributing record has no physical samples or
    /// when the retained timing/boundary evidence rejects one continuous
    /// processing basis. Raw slices remain available through [`Self::slices`].
    /// A partly covered but otherwise continuous window yields the samples it
    /// does have, in window order; consumers that require a full interval must
    /// also check [`Self::is_complete`].
    #[must_use]
    pub fn physical_values(&self) -> Option<Vec<f64>> {
        if !self.continuous_processing_eligible() {
            return None;
        }
        let mut placed = vec![None; self.expected_samples as usize];
        for slice in &self.slices {
            match slice.record().physical() {
                PhysicalSampleState::Available(samples) => {
                    let source = samples.values().get(slice.source_range())?;
                    place_owned(
                        &mut placed,
                        slice.window_first_index(),
                        source.iter().copied(),
                    )?;
                }
                PhysicalSampleState::Unavailable { .. } => return None,
            }
        }
        Some(placed.into_iter().flatten().collect())
    }

    /// The channel's raw counts for this window, one per sample index, in order.
    ///
    /// The digital counterpart of [`Self::physical_values`], for consumers that
    /// assess the signal as the instrument reported it rather than after unit
    /// conversion, and with the same index placement and first-owner ownership.
    /// Returns `None` when contributing records disagree about the sample
    /// encoding or when a timing, metadata, response, rate, session, or encoding
    /// transition requires a processing reset inside the window. As above, a
    /// partly covered but otherwise continuous window yields the samples it has.
    #[must_use]
    pub fn original_values(&self) -> Option<eew_ingest::MiniSeedSamples> {
        use eew_ingest::MiniSeedSamples;

        if !self.continuous_processing_eligible() {
            return None;
        }
        let expected = self.expected_samples as usize;
        let mut integer: Option<Vec<Option<i32>>> = None;
        let mut float32: Option<Vec<Option<f32>>> = None;
        let mut float64: Option<Vec<Option<f64>>> = None;
        for slice in &self.slices {
            let range = slice.source_range();
            let at = slice.window_first_index();
            match slice.record().original_samples() {
                MiniSeedSamples::Integer(values) => {
                    if float32.is_some() || float64.is_some() {
                        return None;
                    }
                    let placed = integer.get_or_insert_with(|| vec![None; expected]);
                    place_owned(placed, at, values.get(range)?.iter().copied())?;
                }
                MiniSeedSamples::Float32(values) => {
                    if integer.is_some() || float64.is_some() {
                        return None;
                    }
                    let placed = float32.get_or_insert_with(|| vec![None; expected]);
                    place_owned(placed, at, values.get(range)?.iter().copied())?;
                }
                MiniSeedSamples::Float64(values) => {
                    if integer.is_some() || float32.is_some() {
                        return None;
                    }
                    let placed = float64.get_or_insert_with(|| vec![None; expected]);
                    place_owned(placed, at, values.get(range)?.iter().copied())?;
                }
            }
        }
        if let Some(placed) = integer {
            return Some(MiniSeedSamples::Integer(
                placed.into_iter().flatten().collect(),
            ));
        }
        if let Some(placed) = float32 {
            return Some(MiniSeedSamples::Float32(
                placed.into_iter().flatten().collect(),
            ));
        }
        float64.map(|placed| MiniSeedSamples::Float64(placed.into_iter().flatten().collect()))
    }

    /// Original capture identifiers in the same retained first-owner order as
    /// the values returned by `original_values`.
    pub(crate) fn original_sample_record_ids(&self) -> Option<Vec<&str>> {
        let mut placed = vec![None; self.expected_samples as usize];
        for slice in &self.slices {
            let ids = std::iter::repeat_n(slice.record().input_record_id(), slice.count() as usize);
            place_owned(&mut placed, slice.window_first_index(), ids)?;
        }
        Some(placed.into_iter().flatten().collect())
    }

    /// The record a consumer should read identity and metadata from.
    ///
    /// The causally first contributing record, with event-time and immutable
    /// capture-id tie-breakers. It supplies channel identity and the initial
    /// basis only; every later transition remains explicit in [`Self::processing`].
    #[must_use]
    pub fn representative(&self) -> Option<&NormalizedWaveformRecord> {
        self.slices
            .iter()
            .find(|slice| {
                slice.record().input_record_id() == self.processing.representative_capture_record_id
            })
            .map(ComponentSampleSlice::record)
    }
}

#[derive(Clone, Debug)]
struct PendingWindow {
    first_observed_at: MonotonicTimestamp,
    /// `None` under coverage-watermark release, where no deadline exists.
    deadline: Option<MonotonicTimestamp>,
    /// The window's contributions. The contributing records are reachable
    /// through these; a parallel vector of records was a second deep copy of
    /// evidence the slices already held.
    slices: Vec<ComponentSampleSlice>,
}

impl PendingWindow {
    fn complete_channel_coverage(&self) -> bool {
        Self::complete_slices(self.slices.iter(), true)
    }

    fn complete_slices<'a>(
        mut slices: impl Iterator<Item = &'a ComponentSampleSlice>,
        exact_phase: bool,
    ) -> bool {
        let Some(first) = slices.next() else {
            return false;
        };
        let grid = first.observed_grid;
        let Some(second) = slices.next() else {
            return first.window_first_index == 0
                && first.count == grid.rate().samples_per_window();
        };
        let mut parts = vec![first, second];
        parts.extend(slices);
        // Only a disjoint tiling establishes unique ownership of every sample.
        parts.sort_unstable_by_key(|slice| slice.window_first_index);
        let mut next = 0;
        for part in parts {
            if part.observed_grid.rate() != grid.rate()
                || exact_phase && part.observed_grid != grid
                || part.window_first_index != next
            {
                return false;
            }
            next += part.count;
        }
        next == grid.rate().samples_per_window()
    }

    fn channel_slices<'a>(
        &'a self,
        source: &'a str,
    ) -> impl Iterator<Item = &'a ComponentSampleSlice> {
        self.slices
            .iter()
            .filter(move |part| canonical_source(&part.record) == source)
    }

    fn covers_triplet(
        &self,
        triplet: &DeclaredComponentTriplet,
        release: TripletRelease,
        window: WindowIndex,
    ) -> Result<bool, ComponentAssemblyError> {
        let exact_phase = release == TripletRelease::CompleteTripletOrDeadline;
        if !triplet
            .sources
            .iter()
            .all(|source| Self::complete_slices(self.channel_slices(source), exact_phase))
        {
            return Ok(false);
        }
        if !exact_phase {
            let basis = select_window_timing_basis(window, &self.slices)?;
            for source in &triplet.sources {
                if !Self::precision_aligned(window, self.channel_slices(source), &basis)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    fn precision_aligned<'a>(
        window: WindowIndex,
        slices: impl Iterator<Item = &'a ComponentSampleSlice>,
        basis: &ComponentWindowTimingBasis,
    ) -> Result<bool, ComponentAssemblyError> {
        let processing = build_channel_processing(window, slices, basis)?;
        Ok(processing.continuous_processing_eligible
            && processing.within_window_boundaries.iter().all(|boundary| {
                matches!(
                    boundary.sample_continuity,
                    SampleContinuity::Contiguous
                        | SampleContinuity::ContiguousWithinPrecision { .. }
                )
            }))
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct ChannelStreamKey {
    waveform_provider: ProviderId,
    waveform_endpoint: EndpointId,
    canonical_source: String,
}

#[derive(Clone, Debug)]
struct StreamContinuityState {
    end_exclusive_utc: UtcTimestamp,
    timing_precision: TimingPrecision,
    metadata_snapshot_sha256: ContentHash,
    metadata_epoch_sha256: ContentHash,
    response_sha256: Option<ContentHash>,
    sample_rate_hz: f64,
    transport_session: TransportSessionId,
    last_verified_capture: Option<Arc<CaptureReceipt>>,
}

struct ChannelContinuity {
    sample_continuity: SampleContinuity,
    metadata_continuity: MetadataContinuity,
    response_continuity: ResponseContinuity,
    rate_continuity: RateContinuity,
    session_continuity: SessionContinuity,
    verified_capture_handoff: Option<VerifiedCaptureHandoff>,
}

#[derive(Clone, Copy, Debug)]
struct FinalizedWindow {
    index: WindowIndex,
    selected_start_utc: UtcTimestamp,
}

/// Why one input record was or was not admitted to pending assembly.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "disposition", rename_all = "snake_case")]
pub enum ComponentInputDisposition {
    /// Verified input outside the three channels explicitly selected for physical processing.
    OutsideDeclaredTriplet,
    AcceptedPending,
    Duplicate,
    Late {
        finalized_through_start_utc: UtcTimestamp,
    },
}

/// Leading source samples in a partially admitted record that belong to
/// already finalized windows. The original capture still owns these samples.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ClosedComponentPrefix {
    pub sample_count: u32,
    pub finalized_through_start_utc: UtcTimestamp,
}

/// Value-free observation returned for every non-error input.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ComponentInputObservation {
    pub capture_record_id: String,
    pub canonical_source: String,
    pub record_start_utc: UtcTimestamp,
    pub disposition: ComponentInputDisposition,
    /// Present only when assembly accepts a suffix of this record. A wholly
    /// late or duplicate record already has its own disposition.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_prefix: Option<ClosedComponentPrefix>,
    /// Prior finalized sample start used in this accepted record's lateness check.
    #[serde(skip)]
    pub prior_finalized_start_utc: Option<UtcTimestamp>,
}

/// Why an assembled interval was emitted.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentEmissionReason {
    /// The named channel fully covered the window on one exact sample grid.
    CompleteChannelCoverage,
    /// Each declared source has a disjoint full native-grid tiling in this group.
    CompleteTripletCoverage,
    /// An older pending window had to close for a later window's expired deadline.
    PrecedingExpiredWindow,
    Deadline,
    FinalFlush,
    /// An external coverage watermark decided the window, ADR-0041 decision 5.
    ///
    /// No deadline was applied and none was passed. ADR-0041 decision 9 keeps
    /// the 250 ms component deadline exactly where it was, so a window emitted
    /// for this reason must never be counted as one that met it.
    CoverageWatermark,
}

/// Which rule releases a pending interval.
///
/// Chosen once, at construction, and never mixed within one assembler. A live
/// feed cannot know when coverage will complete, so it waits a bounded time and
/// emits what it has; a finite archive can know exactly, so waiting a wall-clock
/// interval only discards windows whose components ended at unrelated instants.
/// Both rules are correct for their input and neither is correct for the other's,
/// which is why this is a policy rather than a heuristic.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentReleasePolicy {
    /// The bounded reorder deadline expires. ADR-0040, and the default.
    #[default]
    Deadline,
    /// One explicitly named channel can release its fully covered head windows
    /// immediately. An incomplete window retains its first-observation deadline.
    CompleteChannelOrDeadline { canonical_source: String },
    /// Explicit physical channel set with an independently bounded release choice.
    DeclaredTriplet {
        triplet: DeclaredComponentTriplet,
        release: TripletRelease,
    },
    /// Only [`ComponentAssembler::release_through`] emits, ADR-0041.
    ///
    /// The monotonic clock still orders processing and still refuses to move
    /// backwards; it simply no longer decides. Pending windows carry no
    /// deadline at all under this policy rather than carrying one that is
    /// never applied, because a recorded deadline that nothing enforces is the
    /// kind of field that gets subtracted later.
    CoverageWatermark,
}

/// Three distinct full source identifiers from one station, location and channel family.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DeclaredComponentTriplet {
    sources: [String; 3],
}

impl DeclaredComponentTriplet {
    pub fn new(mut sources: [String; 3]) -> Result<Self, ComponentAssemblyError> {
        sources.sort();
        let mut family = None;
        for source in &sources {
            eew_ingest::WaveformSourceIdentity::from_fdsn_source_id(source).map_err(|_| {
                ComponentAssemblyError::InvalidConfig {
                    reason: "invalid declared triplet source identifier",
                }
            })?;
            let (key, _) =
                source
                    .rsplit_once('_')
                    .ok_or(ComponentAssemblyError::InvalidConfig {
                        reason: "missing component in declared triplet",
                    })?;
            if family.replace(key).is_some_and(|old| old != key) {
                return Err(ComponentAssemblyError::InvalidConfig {
                    reason: "declared triplet crosses an instrument family",
                });
            }
        }
        if sources[0] == sources[1] || sources[1] == sources[2] {
            return Err(ComponentAssemblyError::InvalidConfig {
                reason: "declared triplet repeats a source",
            });
        }
        Ok(Self { sources })
    }

    #[must_use]
    pub const fn sources(&self) -> &[String; 3] {
        &self.sources
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TripletRelease {
    Deadline,
    CompleteTripletOrDeadline,
    /// Unique coverage on the same timing basis used to assemble the window.
    PrecisionAlignedTripletOrDeadline,
}

impl TripletRelease {
    /// Longest wait for a window opened before each declared component has
    /// been admitted since the assembler started or was reset.
    ///
    /// Every station starts when the connection does. Holding those first
    /// windows to the full bound released all stations' held windows together,
    /// about 700 station-motion products in three seconds, and that overfilled
    /// the 16 MiB direct-motion input budget in a live run (2026-12-04). On the
    /// captured runs this cap kept 16,321 of the 16,591 PGA windows modeled
    /// with the full bound everywhere, with the start-up burst of the earlier
    /// eight-second bound.
    pub const STARTUP_WAIT_NANOS: u64 = 8_000_000_000;

    /// Upper bound for the wait selected by a declared physical triplet.
    ///
    /// The precision-aligned release closes a window as soon as all three
    /// components cover it, so there the bound only lengthens the wait for a
    /// window that would otherwise close with a component missing. The
    /// exact-phase release also holds a covered window to its deadline when a
    /// record join differs by representational jitter. Live stations with
    /// 6-7 s records completed windows up to 13.3 s after first observation on
    /// the processing clock (2026-12-04), and each window closed short resets
    /// the station's correction warm-up.
    #[must_use]
    pub const fn maximum_wait_nanos(self) -> u64 {
        match self {
            Self::Deadline => MAX_COMPONENT_REORDER_WINDOW_NANOS,
            Self::CompleteTripletOrDeadline | Self::PrecisionAlignedTripletOrDeadline => {
                15_000_000_000
            }
        }
    }
}

/// Which components a measurement was computed from (ADR-0114).
///
/// Released three-component products carry no basis field, and its absence
/// means [`Self::ThreeComponent`]. Vertical-only products always name their
/// basis, so no consumer can take them for horizontal or triplet evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentBasis {
    ThreeComponent,
    VerticalOnly,
}

/// One explicitly declared vertical-only channel (ADR-0114 stage 0).
///
/// The declaration names one full source identifier and selects the
/// single-channel release. It does not establish direction: vertical-only
/// consumers require admitted StationXML geometry classified as vertical and
/// never read the channel code.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DeclaredVerticalChannel {
    source: String,
}

impl DeclaredVerticalChannel {
    pub fn new(source: String) -> Result<Self, ComponentAssemblyError> {
        eew_ingest::WaveformSourceIdentity::from_fdsn_source_id(&source).map_err(|_| {
            ComponentAssemblyError::InvalidConfig {
                reason: "invalid declared vertical source identifier",
            }
        })?;
        Ok(Self { source })
    }

    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }
}

/// Coverage release for a declared vertical-only channel.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VerticalRelease {
    /// Complete coverage of the declared channel releases at once.
    CompleteChannelOrDeadline,
    /// Early release also requires the channel's unique timing precision.
    PrecisionAlignedChannelOrDeadline,
}

impl ComponentReleasePolicy {
    fn coverage_reason(
        &self,
        key: WindowIndex,
        window: &PendingWindow,
        precision_aligned_single_channel: bool,
    ) -> Result<Option<ComponentEmissionReason>, ComponentAssemblyError> {
        Ok(match self {
            Self::CompleteChannelOrDeadline { .. } => {
                let complete = if precision_aligned_single_channel {
                    PendingWindow::complete_slices(window.slices.iter(), false)
                        && PendingWindow::precision_aligned(
                            key,
                            window.slices.iter(),
                            &select_window_timing_basis(key, &window.slices)?,
                        )?
                } else {
                    window.complete_channel_coverage()
                };
                complete.then_some(ComponentEmissionReason::CompleteChannelCoverage)
            }
            Self::DeclaredTriplet { triplet, release }
                if *release != TripletRelease::Deadline
                    && window.covers_triplet(triplet, *release, key)? =>
            {
                Some(ComponentEmissionReason::CompleteTripletCoverage)
            }
            _ => None,
        })
    }

    fn releases_on_coverage(&self) -> bool {
        matches!(
            self,
            Self::CompleteChannelOrDeadline { .. }
                | Self::DeclaredTriplet {
                    release: TripletRelease::CompleteTripletOrDeadline
                        | TripletRelease::PrecisionAlignedTripletOrDeadline,
                    ..
                }
        )
    }
}

/// Geometry class derived from admitted StationXML azimuth and dip.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentOrientationClass {
    Vertical,
    Horizontal,
    Oblique,
}

/// Exact record-to-record sample-time relation for one canonical channel.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SampleContinuity {
    FirstObserved,
    /// The boundary is exact to the nanosecond.
    Contiguous,
    /// The boundary differs, but by no more than the two records can express.
    ///
    /// The raw signed residual is retained alongside the allowance and the
    /// precision lineage that produced it, so reclassifying a delta as
    /// representational jitter never discards the measurement.
    ContiguousWithinPrecision {
        residual_nanos: i64,
        allowed_nanos: u64,
        previous_basis: TimingPrecisionBasis,
        current_basis: TimingPrecisionBasis,
    },
    Gap {
        duration_nanos: u64,
        allowed_nanos: u64,
    },
    Overlap {
        duration_nanos: u64,
        allowed_nanos: u64,
    },
    ConflictingDuplicateSource,
}

/// Exact metadata relation to the preceding emitted record for one channel.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MetadataContinuity {
    FirstObserved,
    Unchanged,
    EpochChanged { previous: String, current: String },
    SnapshotChanged { previous: String, current: String },
}

/// Exact rate relation to the preceding emitted record for one channel.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RateContinuity {
    FirstObserved,
    Unchanged,
    Changed { previous_hz: f64, current_hz: f64 },
}

/// Exact transport-session relation to the preceding channel record.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionContinuity {
    FirstObserved,
    Unchanged,
    Changed { previous: String, current: String },
}

/// Exact response-model relation to the preceding record for one channel.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ResponseContinuity {
    FirstObserved,
    Unchanged,
    Changed {
        previous: Option<String>,
        current: Option<String>,
    },
}

/// How one encoded timing observation relates to the selected window grid.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentTimingAlignment {
    Exact,
    WithinRepresentationalPrecision,
    RejectedOutsideRepresentationalPrecision,
    RejectedAmbiguousSampleIndex,
    RejectedSampleRateMismatch,
}

/// Deterministically selected timing basis for one channel window.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ComponentWindowTimingBasis {
    pub reference_capture_record_id: String,
    pub window_index: i64,
    pub window_start_utc: UtcTimestamp,
    pub window_end_exclusive_utc: UtcTimestamp,
    pub sample_rate_hz: u32,
    pub sample_period_nanos: u64,
    pub phase_nanos: i64,
    pub timing_precision_basis: TimingPrecisionBasis,
    pub timing_quantum_nanos: u64,
    pub selection_identity: &'static str,
}

/// One raw record-slice timing observation relative to the selected basis.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ComponentSliceTimingObservation {
    pub capture_record_id: String,
    pub source_first_index: u32,
    pub window_first_index: u32,
    pub count: u32,
    pub observed_window_start_utc: UtcTimestamp,
    pub observed_phase_nanos: i64,
    pub timing_precision_basis: TimingPrecisionBasis,
    pub timing_quantum_nanos: u64,
    pub residual_nanos: i64,
    pub allowed_residual_nanos: u64,
    pub alignment: ComponentTimingAlignment,
}

/// Every causal record boundary that occurs inside one channel window.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ComponentSliceBoundarySummary {
    pub previous_capture_record_id: String,
    pub current_capture_record_id: String,
    pub sample_continuity: SampleContinuity,
    pub metadata_continuity: MetadataContinuity,
    pub response_continuity: ResponseContinuity,
    pub rate_continuity: RateContinuity,
    pub session_continuity: SessionContinuity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_capture_handoff: Option<VerifiedCaptureHandoff>,
    pub encoding_changed: bool,
    pub processing_reset_required: bool,
}

/// Why raw retained slices cannot be treated as one continuous DSP interval.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ComponentProcessingResetReason {
    TimingResidualOutsidePrecision {
        capture_record_id: String,
        residual_nanos: i64,
        allowed_nanos: u64,
    },
    TimingResidualAmbiguousSampleIndex {
        capture_record_id: String,
        residual_nanos: i64,
        sample_period_nanos: u64,
    },
    SampleRateMismatch {
        capture_record_id: String,
        reference_hz: u32,
        observed_hz: u32,
    },
    GapInsideWindow {
        previous_capture_record_id: String,
        current_capture_record_id: String,
        duration_nanos: u64,
    },
    MetadataEpochTransitionInsideWindow {
        previous_capture_record_id: String,
        current_capture_record_id: String,
    },
    MetadataSnapshotTransitionInsideWindow {
        previous_capture_record_id: String,
        current_capture_record_id: String,
    },
    ResponseTransitionInsideWindow {
        previous_capture_record_id: String,
        current_capture_record_id: String,
    },
    SampleRateTransitionInsideWindow {
        previous_capture_record_id: String,
        current_capture_record_id: String,
    },
    TransportSessionTransitionInsideWindow {
        previous_capture_record_id: String,
        current_capture_record_id: String,
    },
    EncodingTransitionInsideWindow {
        previous_capture_record_id: String,
        current_capture_record_id: String,
    },
}

/// The complete continuous-processing contract for one assembled channel.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ComponentChannelProcessingSummary {
    pub representative_capture_record_id: String,
    pub timing_basis: ComponentWindowTimingBasis,
    pub slice_timing: Vec<ComponentSliceTimingObservation>,
    pub within_window_boundaries: Vec<ComponentSliceBoundarySummary>,
    pub continuous_processing_eligible: bool,
    pub reset_reasons: Vec<ComponentProcessingResetReason>,
}

/// Eligibility exported to later causal calibration and health stages.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentEligibility {
    Eligible,
    Degraded,
    Ineligible,
}

/// Stable, structured reason for component ineligibility or degradation.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ComponentQualityReason {
    /// A channel did not supply every sample the window holds.
    ///
    /// Replaces the record-boundary era's assumption that a record *was* the
    /// window. A channel now covers a window or it does not, and partial
    /// coverage is reported with what was missing rather than silently
    /// shortening the interval.
    IncompleteSampleCoverage {
        /// The channel that fell short.
        canonical_source: String,
        /// How many samples it supplied.
        covered: u32,
        /// How many the window holds.
        required: u32,
    },
    IncompleteComponentCount {
        observed: usize,
        required: usize,
    },
    MissingVertical {
        observed: usize,
    },
    UnexpectedHorizontalCount {
        observed: usize,
        required: usize,
    },
    ObliqueOrientation {
        canonical_source: String,
        azimuth_degrees: f64,
        dip_degrees: f64,
    },
    ChannelOrientationMismatch {
        canonical_source: String,
        channel: String,
        azimuth_degrees: f64,
        dip_degrees: f64,
    },
    UnsupportedOrientationCode {
        canonical_source: String,
        channel: String,
    },
    NonOrthogonalAxes {
        first_source: String,
        second_source: String,
        deviation_degrees: f64,
    },
    ComponentPositionMismatch {
        canonical_source: String,
    },
    SampleRateMismatch {
        canonical_source: String,
        reference_hz: f64,
        observed_hz: f64,
        maximum_relative_error: f64,
    },
    PhysicalUnavailable {
        canonical_source: String,
        detail: NonPhysicalReason,
    },
    PhysicalUnitMismatch {
        canonical_source: String,
        reference: PhysicalUnit,
        observed: PhysicalUnit,
    },
    GapBeforeRecord {
        canonical_source: String,
        duration_nanos: u64,
    },
    OverlapBeforeRecord {
        canonical_source: String,
        duration_nanos: u64,
    },
    GapInsideWindow {
        canonical_source: String,
        previous_capture_record_id: String,
        current_capture_record_id: String,
        duration_nanos: u64,
    },
    OverlapInsideWindow {
        canonical_source: String,
        previous_capture_record_id: String,
        current_capture_record_id: String,
        duration_nanos: u64,
    },
    MetadataTransition {
        canonical_source: String,
    },
    ResponseTransition {
        canonical_source: String,
    },
    SampleRateTransition {
        canonical_source: String,
        previous_hz: f64,
        current_hz: f64,
    },
    TransportSessionTransition {
        canonical_source: String,
        previous: String,
        current: String,
    },
    ContinuousProcessingUnavailable {
        canonical_source: String,
        reset_count: usize,
    },
}

pub(crate) fn component_grid_rate(
    observed_hz: f64,
) -> Result<GridSampleRate, ComponentAssemblyError> {
    let rounded = observed_hz.round();
    if !observed_hz.is_finite() || (observed_hz - rounded).abs() > 1e-9 || rounded <= 0.0 {
        return Err(ComponentAssemblyError::UnsupportedSampleRate { observed_hz });
    }
    let hertz = integral_hertz(rounded)
        .ok_or(ComponentAssemblyError::UnsupportedSampleRate { observed_hz })?;
    GridSampleRate::new(hertz)
        .map_err(|_| ComponentAssemblyError::UnsupportedSampleRate { observed_hz })
}

/// A whole-number sample rate as an integer, or `None` if it will not fit.
///
/// The caller has already established that the value is finite, positive and
/// integral; this only has to reject rates past the grid's ceiling before
/// narrowing, so no rate is silently truncated into a different rate.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is checked to be integral and within 1..=MAX_SAMPLE_RATE_HZ first"
)]
fn integral_hertz(rounded: f64) -> Option<u32> {
    if rounded < 1.0 || rounded > f64::from(crate::sample_grid::MAX_SAMPLE_RATE_HZ) {
        return None;
    }
    Some(rounded as u32)
}

/// Places one record's samples at their window indices, first owner keeping.
///
/// ADR-0034 decision 9 as tightened by the timing-basis contract. A later record
/// in deterministic causal/evidence order does not replace an index already
/// supplied, so network arrival permutation cannot select a different value. Returns `None` if
/// the slice would run past the window, which the caller reports as no values
/// rather than silently truncating.
fn place_owned<T>(
    placed: &mut [Option<T>],
    at: u32,
    source: impl ExactSizeIterator<Item = T>,
) -> Option<()> {
    let start = at as usize;
    let end = start.checked_add(source.len())?;
    if end > placed.len() {
        return None;
    }
    for (target, value) in placed[start..end].iter_mut().zip(source) {
        target.get_or_insert(value);
    }
    Some(())
}

/// Value-free component-level provenance and continuity summary.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ComponentRecordSummary {
    /// Provenance of the record this channel's samples were represented by.
    ///
    /// ADR-0034: this describes the *record*, so its `record_start_utc`,
    /// `record_end_exclusive_utc` and `original_sample_count` are the record's
    /// and not this window's. A record may cover several windows, and several
    /// records may cover one. Downstream stages consume the window, so they
    /// must read the window extent below rather than these fields.
    pub normalization: WaveformNormalizationSummary,
    /// First sample instant of this channel's window, on the instrument grid.
    pub window_start_utc: UtcTimestamp,
    /// One sample period past this channel's last window sample.
    pub window_end_exclusive_utc: UtcTimestamp,
    /// Samples this window holds for the channel when coverage is complete.
    pub window_sample_count: u32,
    pub channel: String,
    pub azimuth_degrees: f64,
    pub dip_degrees: f64,
    pub orientation_class: ComponentOrientationClass,
    pub sample_continuity: SampleContinuity,
    pub metadata_continuity: MetadataContinuity,
    pub response_continuity: ResponseContinuity,
    pub rate_continuity: RateContinuity,
    pub session_continuity: SessionContinuity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_capture_handoff: Option<VerifiedCaptureHandoff>,
    pub processing: ComponentChannelProcessingSummary,
}

/// Value-free summary of one emitted component interval.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AssembledComponentWindowSummary {
    pub schema_version: &'static str,
    pub assembler_identity: &'static str,
    pub group: ComponentGroupKey,
    pub window_timing_basis: ComponentWindowTimingBasis,
    pub record_start_utc: UtcTimestamp,
    pub record_end_exclusive_utc: UtcTimestamp,
    pub processing_clock_identity: &'static str,
    pub first_observed_at: MonotonicTimestamp,
    /// The instant the bounded reorder wait expired, under deadline release.
    ///
    /// `None` under coverage-watermark release: no deadline governed the
    /// window, and reporting the one that would have applied would let a reader
    /// subtract a wait that was never waited.
    pub deadline: Option<MonotonicTimestamp>,
    pub emission_reason: ComponentEmissionReason,
    pub eligibility: ComponentEligibility,
    pub quality_reasons: Vec<ComponentQualityReason>,
    pub component_count: usize,
    pub components: Vec<ComponentRecordSummary>,
    /// Present only for a declared vertical-only group (ADR-0114). Absence
    /// means the three-component requirement applied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub component_basis: Option<ComponentBasis>,
    pub original_records_retained: bool,
    pub sample_values_displayed: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

impl AssembledComponentWindowSummary {
    /// Whether this window is missing samples the interval requires.
    ///
    /// Deliberately narrower than "the window is unusable". A window whose
    /// geometry is oblique, whose units disagree, or whose rates conflict has
    /// all of its samples: the causal history built from them is intact, and
    /// the next window continues a stream that never stopped. A window missing
    /// samples does not, and any history carried across it bridges a hole its
    /// own contributors never saw.
    ///
    /// Only the first distinction earns a station barrier, and separating them
    /// here is what keeps the barrier from firing on conditions a reset cannot
    /// fix.
    #[must_use]
    pub fn coverage_is_incomplete(&self) -> bool {
        self.quality_reasons.iter().any(|reason| {
            matches!(
                reason,
                ComponentQualityReason::IncompleteSampleCoverage { .. }
                    | ComponentQualityReason::IncompleteComponentCount { .. }
                    | ComponentQualityReason::MissingVertical { .. }
                    | ComponentQualityReason::UnexpectedHorizontalCount { .. }
                    | ComponentQualityReason::GapInsideWindow { .. }
            )
        })
    }

    /// The canonical sources whose causal history a station barrier clears.
    #[must_use]
    pub fn barrier_sources(&self) -> std::collections::BTreeSet<String> {
        self.components
            .iter()
            .map(|component| component.normalization.canonical_source.clone())
            .collect()
    }
}

/// An emitted interval retaining every normalized record unchanged.
#[derive(Clone, Debug, PartialEq)]
pub struct AssembledComponentWindow {
    contributors: Vec<Arc<NormalizedWaveformRecord>>,
    representatives: Vec<Arc<NormalizedWaveformRecord>>,
    slices: Vec<ComponentSampleSlice>,
    channels: Vec<ComponentChannelWindow>,
    summary: AssembledComponentWindowSummary,
}

impl AssembledComponentWindow {
    /// Every record contributing to this window, once each, in a deterministic
    /// order: canonical source, then capture record id.
    ///
    /// This used to promise exactly that and return one representative per
    /// channel instead. A channel reached through two records reported one, so
    /// a consumer counting evidence undercounted it, and the documentation was
    /// the thing that was wrong rather than the caller. Where one record per
    /// channel is genuinely what is wanted, [`Self::representative_records`]
    /// says so in its name.
    #[must_use]
    pub fn records(&self) -> &[Arc<NormalizedWaveformRecord>] {
        &self.contributors
    }

    /// One record per channel: the one whose timing basis the channel's
    /// processing summary was built from.
    ///
    /// Not evidence of what contributed. It names which record's timestamp,
    /// metadata epoch and response the channel's continuity was measured
    /// against, which is a different question from which records supplied the
    /// samples.
    #[must_use]
    pub fn representative_records(&self) -> &[Arc<NormalizedWaveformRecord>] {
        &self.representatives
    }

    /// The window's channels, one per canonical source, in source order.
    ///
    /// This is what a consumer iterates. Each entry is parallel to the matching
    /// entry of `summary().components`.
    #[must_use]
    pub fn channels(&self) -> &[ComponentChannelWindow] {
        &self.channels
    }

    /// The sample contributions, ADR-0034.
    ///
    /// A record spanning several windows appears once per window it covers,
    /// each time naming only the range of its samples that falls inside. This
    /// is what a consumer must iterate to process samples exactly once; a
    /// consumer iterating `records` instead would reprocess a multi-window
    /// record once per window.
    #[must_use]
    pub fn slices(&self) -> &[ComponentSampleSlice] {
        &self.slices
    }

    #[must_use]
    pub const fn summary(&self) -> &AssembledComponentWindowSummary {
        &self.summary
    }
}

/// Bounded assembler counters and current retained-state sizes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ComponentAssemblyStatistics {
    pub schema_version: &'static str,
    pub input_records: u64,
    pub accepted_records: u64,
    pub duplicate_records: u64,
    #[serde(skip_serializing_if = "is_zero_count")]
    pub outside_declared_triplet: u64,
    pub late_records: u64,
    pub overload_rejections: u64,
    pub state_resets: u64,
    pub emitted_windows: u64,
    pub eligible_windows: u64,
    pub degraded_windows: u64,
    pub ineligible_windows: u64,
    /// Unique records still referenced by at least one pending window.
    ///
    /// One backing allocation each. A record covering eight windows counts once
    /// here and eight times in [`Self::pending_slice_references`], and the gap
    /// between the two numbers is the amplification this accounting exists to
    /// make visible.
    pub pending_records: usize,
    pub pending_windows: usize,
    /// Slices held across every pending window: pointer plus four small fields
    /// each, not a record each.
    pub pending_slice_references: usize,
    /// Decoded samples reachable from the retained unique records, counted once
    /// per record rather than once per reference.
    pub retained_record_samples: usize,
    /// Rough retained payload, from those samples at eight bytes each.
    ///
    /// An estimate and labelled one: it counts the decoded sample buffers,
    /// which dominate, and not the per-record metadata and identity strings.
    pub estimated_retained_sample_bytes: usize,
    pub tracked_groups: usize,
    pub tracked_streams: usize,
}

#[derive(Clone, Debug, Default)]
struct Counters {
    input_records: u64,
    accepted_records: u64,
    duplicate_records: u64,
    outside_declared_triplet: u64,
    late_records: u64,
    overload_rejections: u64,
    state_resets: u64,
    emitted_windows: u64,
    eligible_windows: u64,
    degraded_windows: u64,
    ineligible_windows: u64,
}

/// Result of one input, including any windows whose deadlines expired first.
#[derive(Clone, Debug, PartialEq)]
pub struct ComponentIngestResult {
    observation: ComponentInputObservation,
    emitted: Vec<AssembledComponentWindow>,
}

impl ComponentIngestResult {
    #[must_use]
    pub const fn observation(&self) -> &ComponentInputObservation {
        &self.observation
    }

    #[must_use]
    pub fn emitted(&self) -> &[AssembledComponentWindow] {
        &self.emitted
    }

    #[must_use]
    pub fn into_emitted(self) -> Vec<AssembledComponentWindow> {
        self.emitted
    }
}

/// Configuration, clock, identity, or explicit resource failure.
#[derive(Debug, Error, PartialEq)]
pub enum ComponentAssemblyError {
    #[error(
        "raw transport identity {record_id} has conflicting payload hashes {retained} and {observed}"
    )]
    ConflictingPayload {
        record_id: String,
        retained: ContentHash,
        observed: ContentHash,
    },
    #[error("raw input lacks its exact SHA-256 payload digest")]
    InvalidPayloadDigest,
    /// The record's sample rate has no exact position on a window grid.
    ///
    /// Refused rather than rounded: a rate that does not divide the window
    /// leaves a sample straddling the boundary, and rounding it is how two
    /// legal packetizations would come to disagree about which window a sample
    /// belongs to.
    #[error("sample rate {observed_hz} Hz has no exact window grid")]
    UnsupportedSampleRate {
        /// The rate the record declared.
        observed_hz: f64,
    },
    #[error("invalid component-assembly configuration: {reason}")]
    InvalidConfig { reason: &'static str },
    #[error("component processing clock moved backwards from {previous_nanos} to {current_nanos}")]
    ProcessingClockMovedBackwards {
        previous_nanos: u64,
        current_nanos: u64,
    },
    #[error("component deadline overflow for processing time {observed_nanos}")]
    DeadlineOverflow { observed_nanos: u64 },
    #[error("unsupported three-character channel code {channel} for {canonical_source}")]
    UnsupportedChannelCode {
        canonical_source: String,
        channel: String,
    },
    #[error(
        "component pending-record capacity {capacity} is full; rejected capture {capture_record_id}"
    )]
    PendingCapacityExceeded {
        capacity: usize,
        capture_record_id: String,
    },
    #[error(
        "component pending-window capacity {capacity} would be exceeded by capture {capture_record_id}"
    )]
    PendingWindowCapacityExceeded {
        capacity: usize,
        capture_record_id: String,
    },
    #[error(
        "capture {capture_record_id} covers {observed} component windows; configured maximum is {capacity}"
    )]
    RecordWindowCapacityExceeded {
        capacity: usize,
        observed: usize,
        capture_record_id: String,
    },
    #[error(
        "component interval already retains {capacity} records; rejected capture {capture_record_id}"
    )]
    WindowCapacityExceeded {
        capacity: usize,
        capture_record_id: String,
    },
    #[error("tracked component-group capacity {capacity} is full")]
    TrackedGroupCapacityExceeded { capacity: usize },
    #[error("tracked channel-stream capacity {capacity} is full")]
    TrackedStreamCapacityExceeded { capacity: usize },
    #[error("component time arithmetic overflow")]
    TimeArithmeticOverflow,
    #[error(
        "release_through requires coverage-watermark release; this assembler releases by deadline"
    )]
    ReleaseAgainstDeadlinePolicy,
    #[error("component statistics counter overflow")]
    CounterOverflow,
    #[error("component pending-state invariant failed")]
    PendingStateInvariant,
    #[error("closed component progress can only initialize a fresh assembler")]
    RestoreRequiresFreshState,
    #[error("invalid closed component progress: {reason}")]
    InvalidClosedProgress { reason: &'static str },
    #[error("component state cannot reset while {pending_records} record(s) remain pending")]
    ResetWithPendingRecords { pending_records: usize },
}

#[derive(Debug)]
struct PendingRecordReferences {
    windows: usize,
    payload: ContentHash,
}

fn payload_digest(
    record: &NormalizedWaveformRecord,
) -> Result<ContentHash, ComponentAssemblyError> {
    ContentHash::from_hex(record.input_payload_sha256())
        .map_err(|_| ComponentAssemblyError::InvalidPayloadDigest)
}

/// Stateful bounded component assembler.
#[derive(Debug)]
pub struct ComponentAssembler {
    config: ComponentAssemblyConfig,
    release_policy: ComponentReleasePolicy,
    precision_aligned_single_channel: bool,
    /// Declared vertical-only group: one vertical channel is the complete set.
    vertical_only: bool,
    deadline_wait_nanos: u64,
    last_processing_time: Option<MonotonicTimestamp>,
    pending: BTreeMap<WindowKey, PendingWindow>,
    /// Number of pending windows that still retain each unique capture record.
    pending_record_window_refs: BTreeMap<String, PendingRecordReferences>,
    tracked_groups: BTreeSet<ComponentGroupKey>,
    tracked_streams: BTreeSet<ChannelStreamKey>,
    finalized_through: BTreeMap<ComponentGroupKey, FinalizedWindow>,
    closed_progress: BTreeMap<DeliveryInstrumentKey, ComponentGroupRetirement>,
    retired_groups: u64,
    stream_state: BTreeMap<ChannelStreamKey, StreamContinuityState>,
    recent_record_payloads: BTreeMap<String, ContentHash>,
    recent_record_order: VecDeque<String>,
    counters: Counters,
}

impl ComponentAssembler {
    /// Longest supported wait under explicit single-channel coverage release.
    pub const MAX_SINGLE_CHANNEL_COVERAGE_WAIT_NANOS: u64 = 7_000_000_000;

    #[must_use]
    pub fn new(config: ComponentAssemblyConfig) -> Self {
        Self::with_release_policy(config, ComponentReleasePolicy::Deadline)
    }

    /// Constructs an assembler whose pending intervals are released by an
    /// explicit rule.
    #[must_use]
    pub fn with_release_policy(
        config: ComponentAssemblyConfig,
        release_policy: ComponentReleasePolicy,
    ) -> Self {
        Self {
            config,
            release_policy,
            precision_aligned_single_channel: false,
            vertical_only: false,
            deadline_wait_nanos: config.reorder_window_nanos(),
            last_processing_time: None,
            pending: BTreeMap::new(),
            pending_record_window_refs: BTreeMap::new(),
            tracked_groups: BTreeSet::new(),
            tracked_streams: BTreeSet::new(),
            finalized_through: BTreeMap::new(),
            closed_progress: BTreeMap::new(),
            retired_groups: 0,
            stream_state: BTreeMap::new(),
            recent_record_payloads: BTreeMap::new(),
            recent_record_order: VecDeque::new(),
            counters: Counters::default(),
        }
    }

    /// Allows a longer bounded wait for a split window on one pinned channel.
    /// Complete coverage still releases in order as soon as it is admitted.
    pub fn with_single_channel_coverage_wait(
        config: ComponentAssemblyConfig,
        canonical_source: String,
        deadline_wait_nanos: u64,
    ) -> Result<Self, ComponentAssemblyError> {
        Self::with_coverage_wait(
            config,
            ComponentReleasePolicy::CompleteChannelOrDeadline { canonical_source },
            deadline_wait_nanos,
        )
    }

    /// Explicit one-channel development control using the existing channel
    /// processor's timing precision and continuity checks before early release.
    /// The first-observation deadline and source ordering remain in force.
    pub fn with_precision_aligned_single_channel_coverage_wait(
        config: ComponentAssemblyConfig,
        canonical_source: String,
        deadline_wait_nanos: u64,
    ) -> Result<Self, ComponentAssemblyError> {
        let mut assembler =
            Self::with_single_channel_coverage_wait(config, canonical_source, deadline_wait_nanos)?;
        assembler.precision_aligned_single_channel = true;
        Ok(assembler)
    }

    /// Declared vertical-only group (ADR-0114): the same single-channel
    /// release, with one admitted vertical as the complete component set.
    ///
    /// Coverage, continuity, geometry, compatibility and channel-code checks
    /// are unchanged. Only the required count changes, from one vertical and
    /// two horizontals to one vertical and none, and each window names its
    /// basis. Three-component assemblers are unaffected.
    pub fn with_declared_vertical_coverage_wait(
        config: ComponentAssemblyConfig,
        vertical: &DeclaredVerticalChannel,
        release: VerticalRelease,
        deadline_wait_nanos: u64,
    ) -> Result<Self, ComponentAssemblyError> {
        let source = vertical.source().to_owned();
        let mut assembler = match release {
            VerticalRelease::CompleteChannelOrDeadline => {
                Self::with_single_channel_coverage_wait(config, source, deadline_wait_nanos)?
            }
            VerticalRelease::PrecisionAlignedChannelOrDeadline => {
                Self::with_precision_aligned_single_channel_coverage_wait(
                    config,
                    source,
                    deadline_wait_nanos,
                )?
            }
        };
        assembler.vertical_only = true;
        Ok(assembler)
    }

    pub(crate) fn with_coverage_wait(
        config: ComponentAssemblyConfig,
        policy: ComponentReleasePolicy,
        deadline_wait_nanos: u64,
    ) -> Result<Self, ComponentAssemblyError> {
        let max_wait = match &policy {
            ComponentReleasePolicy::CompleteChannelOrDeadline { .. } => {
                Self::MAX_SINGLE_CHANNEL_COVERAGE_WAIT_NANOS
            }
            ComponentReleasePolicy::DeclaredTriplet {
                release:
                    release @ (TripletRelease::CompleteTripletOrDeadline
                    | TripletRelease::PrecisionAlignedTripletOrDeadline),
                ..
            } => release.maximum_wait_nanos(),
            _ => {
                return Err(ComponentAssemblyError::InvalidConfig {
                    reason: "extended wait requires explicit coverage release",
                });
            }
        };
        if deadline_wait_nanos > max_wait {
            return Err(ComponentAssemblyError::InvalidConfig {
                reason: "coverage wait exceeds the selected policy ceiling",
            });
        }
        let mut assembler = Self::with_release_policy(config, policy);
        assembler.deadline_wait_nanos = deadline_wait_nanos;
        Ok(assembler)
    }

    #[must_use]
    pub const fn config(&self) -> ComponentAssemblyConfig {
        self.config
    }

    /// Wait for a window opened by a record from `source`. A declared triplet
    /// waits at most [`TripletRelease::STARTUP_WAIT_NANOS`] until all three of
    /// its components have been admitted since the last reset.
    fn opening_wait_nanos(&self, source: &str) -> u64 {
        match &self.release_policy {
            ComponentReleasePolicy::DeclaredTriplet { triplet, .. }
                if !triplet.sources.iter().all(|declared| {
                    declared == source
                        || self
                            .tracked_streams
                            .iter()
                            .any(|stream| stream.canonical_source == *declared)
                }) =>
            {
                self.deadline_wait_nanos
                    .min(TripletRelease::STARTUP_WAIT_NANOS)
            }
            _ => self.deadline_wait_nanos,
        }
    }

    #[must_use]
    pub fn release_policy(&self) -> ComponentReleasePolicy {
        self.release_policy.clone()
    }

    #[must_use]
    pub fn statistics(&self) -> ComponentAssemblyStatistics {
        // Counted once per unique backing record. Summing over slices instead
        // would report the amplification this refactor removed as if it were
        // still there.
        let mut counted = BTreeSet::new();
        let mut retained_samples = 0_usize;
        for window in self.pending.values() {
            for slice in &window.slices {
                if counted.insert(slice.record.input_record_id()) {
                    retained_samples =
                        retained_samples.saturating_add(slice.record.original_samples().len());
                }
            }
        }
        ComponentAssemblyStatistics {
            schema_version: "eew.component-assembly.statistics/1",
            input_records: self.counters.input_records,
            accepted_records: self.counters.accepted_records,
            duplicate_records: self.counters.duplicate_records,
            outside_declared_triplet: self.counters.outside_declared_triplet,
            late_records: self.counters.late_records,
            overload_rejections: self.counters.overload_rejections,
            state_resets: self.counters.state_resets,
            emitted_windows: self.counters.emitted_windows,
            eligible_windows: self.counters.eligible_windows,
            degraded_windows: self.counters.degraded_windows,
            ineligible_windows: self.counters.ineligible_windows,
            pending_records: self.pending_record_window_refs.len(),
            pending_windows: self.pending.len(),
            pending_slice_references: self
                .pending
                .values()
                .map(|window| window.slices.len())
                .sum(),
            retained_record_samples: retained_samples,
            estimated_retained_sample_bytes: retained_samples.saturating_mul(size_of::<f64>()),
            tracked_groups: self.tracked_groups.len(),
            tracked_streams: self.tracked_streams.len(),
        }
    }

    /// Admits one record at an explicit monotonic processing-clock instant.
    pub fn ingest(
        &mut self,
        record: &Arc<NormalizedWaveformRecord>,
        observed_at: MonotonicTimestamp,
    ) -> Result<ComponentIngestResult, ComponentAssemblyError> {
        // A format-1 record ID binds transport identity; the payload is hashed
        // separately. Check both before releasing deadlines or altering state.
        if let ComponentReleasePolicy::CompleteChannelOrDeadline {
            canonical_source: expected,
        } = &self.release_policy
        {
            if canonical_source(record) != expected {
                return Err(ComponentAssemblyError::InvalidConfig {
                    reason: "single-channel release received a different canonical source",
                });
            }
            let bound = self.tracked_groups.first().or_else(|| {
                self.closed_progress
                    .first_key_value()
                    .map(|(_, cut)| &cut.group)
            });
            if let Some(bound) = bound
                && !bound.same_delivery_instrument(&ComponentGroupKey::from_record(record)?)
            {
                return Err(ComponentAssemblyError::InvalidConfig {
                    reason: "single-channel release received a different delivery route",
                });
            }
        }
        let id = record.input_record_id();
        let payload = payload_digest(record)?;
        let retained = self
            .pending_record_window_refs
            .get(id)
            .map(|pending| &pending.payload)
            .or_else(|| self.recent_record_payloads.get(id));
        if let Some(&retained) = retained
            && retained != payload
        {
            return Err(ComponentAssemblyError::ConflictingPayload {
                record_id: id.to_owned(),
                retained,
                observed: payload,
            });
        }
        bump(&mut self.counters.input_records)?;
        let mut emitted = self.advance_to(observed_at)?;
        let capture_record_id = record.input_record_id().to_owned();
        let canonical_source = record
            .admitted_miniseed()
            .source()
            .source()
            .canonical()
            .to_owned();
        let record_start_utc = record.admitted_miniseed().start_time_utc();
        if let ComponentReleasePolicy::DeclaredTriplet { triplet, .. } = &self.release_policy
            && !triplet.sources.contains(&canonical_source)
        {
            bump(&mut self.counters.outside_declared_triplet)?;
            return Ok(ComponentIngestResult {
                observation: ComponentInputObservation {
                    capture_record_id,
                    canonical_source,
                    record_start_utc,
                    disposition: ComponentInputDisposition::OutsideDeclaredTriplet,
                    closed_prefix: None,
                    prior_finalized_start_utc: None,
                },
                emitted,
            });
        }
        if self
            .pending_record_window_refs
            .contains_key(&capture_record_id)
            || self.recent_record_payloads.contains_key(&capture_record_id)
        {
            bump(&mut self.counters.duplicate_records)?;
            return Ok(ComponentIngestResult {
                observation: ComponentInputObservation {
                    capture_record_id,
                    canonical_source,
                    record_start_utc,
                    disposition: ComponentInputDisposition::Duplicate,
                    closed_prefix: None,
                    prior_finalized_start_utc: None,
                },
                emitted,
            });
        }

        let group = ComponentGroupKey::from_record(record)?;

        // ADR-0034: the record fans out across every window its samples cover,
        // on the grid its own instrument defines.
        let (grid, coverage) = Self::coverage_for(record)?;

        // Lateness is decided per window, not by the record's start. A record
        // starting inside an already-finalized window used to pass this check
        // because its start was after the window's start, and it would then
        // reopen a window that had already been emitted.
        let local = if matches!(
            self.release_policy,
            ComponentReleasePolicy::CompleteChannelOrDeadline { .. }
                | ComponentReleasePolicy::DeclaredTriplet { .. }
        ) {
            // Metadata changes do not rewind the physical cut for this channel.
            self.finalized_through
                .iter()
                .filter(|(prior, _)| prior.same_delivery_instrument(&group))
                .map(|(_, cut)| *cut)
                .max_by_key(|cut| cut.index)
        } else {
            self.finalized_through.get(&group).copied()
        };
        let closed = self
            .closed_progress
            .get(&group.delivery_instrument())
            .map(|progress| FinalizedWindow {
                index: progress.finalized_through,
                selected_start_utc: progress.finalized_through_start_utc,
            });
        let finalized = match (local, closed) {
            (Some(local), Some(closed)) => Some(if local.index > closed.index {
                local
            } else {
                closed
            }),
            (Some(value), None) | (None, Some(value)) => Some(value),
            (None, None) => None,
        };
        let remaining = match finalized {
            Some(finalized) => coverage
                .into_iter()
                .filter(|contribution| contribution.window > finalized.index)
                .collect::<Vec<_>>(),
            None => coverage,
        };
        if remaining.is_empty() {
            bump(&mut self.counters.late_records)?;
            return Ok(ComponentIngestResult {
                observation: ComponentInputObservation {
                    capture_record_id,
                    canonical_source,
                    record_start_utc,
                    closed_prefix: None,
                    prior_finalized_start_utc: None,
                    disposition: ComponentInputDisposition::Late {
                        finalized_through_start_utc: finalized
                            .map(|window| window.selected_start_utc)
                            .unwrap_or(record.admitted_miniseed().start_time_utc()),
                    },
                },
                emitted,
            });
        }
        self.ensure_capacity(record, &group)?;

        let closed_prefix = finalized
            .zip(remaining.first())
            .and_then(|(closed, first)| {
                (first.source_first_index > 0).then_some(ClosedComponentPrefix {
                    sample_count: first.source_first_index,
                    finalized_through_start_utc: closed.selected_start_utc,
                })
            });
        if remaining.len() > self.config.max_windows_per_record {
            bump(&mut self.counters.overload_rejections)?;
            return Err(ComponentAssemblyError::RecordWindowCapacityExceeded {
                capacity: self.config.max_windows_per_record,
                observed: remaining.len(),
                capture_record_id,
            });
        }

        let wait = self.opening_wait_nanos(&canonical_source);
        let deadline = match self.release_policy {
            ComponentReleasePolicy::Deadline
            | ComponentReleasePolicy::DeclaredTriplet { .. }
            | ComponentReleasePolicy::CompleteChannelOrDeadline { .. } => Some(
                MonotonicTimestamp::from_nanos(observed_at.nanos().checked_add(wait).ok_or(
                    ComponentAssemblyError::DeadlineOverflow {
                        observed_nanos: observed_at.nanos(),
                    },
                )?),
            ),
            ComponentReleasePolicy::CoverageWatermark => None,
        };

        // Build and validate the complete mutation plan before changing any
        // pending window. A later full window must not leave earlier target
        // windows holding a partial fan-out of this record.
        let planned = remaining
            .into_iter()
            .map(|contribution| {
                let key = WindowKey {
                    window: contribution.window,
                    group: group.clone(),
                };
                (key, contribution)
            })
            .collect::<Vec<_>>();
        let unique_target_keys = planned
            .iter()
            .map(|(key, _)| key.clone())
            .collect::<BTreeSet<_>>();
        if unique_target_keys.len() != planned.len() {
            return Err(ComponentAssemblyError::PendingStateInvariant);
        }
        let new_windows = unique_target_keys
            .iter()
            .filter(|key| !self.pending.contains_key(*key))
            .count();
        let resulting_windows = self
            .pending
            .len()
            .checked_add(new_windows)
            .ok_or(ComponentAssemblyError::PendingStateInvariant)?;
        if resulting_windows > self.config.max_pending_windows {
            bump(&mut self.counters.overload_rejections)?;
            return Err(ComponentAssemblyError::PendingWindowCapacityExceeded {
                capacity: self.config.max_pending_windows,
                capture_record_id,
            });
        }
        for key in &unique_target_keys {
            if self
                .pending
                .get(key)
                .is_some_and(|window| window.slices.len() >= MAX_COMPONENT_RECORDS_PER_WINDOW)
            {
                bump(&mut self.counters.overload_rejections)?;
                return Err(ComponentAssemblyError::WindowCapacityExceeded {
                    capacity: MAX_COMPONENT_RECORDS_PER_WINDOW,
                    capture_record_id,
                });
            }
        }
        let accepted_records = self
            .counters
            .accepted_records
            .checked_add(1)
            .ok_or(ComponentAssemblyError::CounterOverflow)?;
        let pending_window_refs = planned.len();

        for (key, contribution) in planned {
            let window = self.pending.entry(key).or_insert_with(|| PendingWindow {
                first_observed_at: observed_at,
                deadline,
                slices: Vec::new(),
            });
            window.slices.push(ComponentSampleSlice {
                // A pointer clone. The record itself was allocated once, at
                // admission, and every window it reaches shares that one copy.
                record: Arc::clone(record),
                observed_grid: grid,
                source_first_index: contribution.source_first_index,
                window_first_index: contribution.window_first_index,
                count: contribution.count,
            });
        }
        let previous = self.pending_record_window_refs.insert(
            capture_record_id.clone(),
            PendingRecordReferences {
                windows: pending_window_refs,
                payload,
            },
        );
        debug_assert!(previous.is_none(), "duplicate admission was preflighted");
        self.tracked_groups.insert(group);
        self.tracked_streams.insert(stream_key(record));
        self.counters.accepted_records = accepted_records;

        if self.release_policy.releases_on_coverage()
            || (self.release_policy != ComponentReleasePolicy::CoverageWatermark
                && self.deadline_wait_nanos == 0)
        {
            emitted.append(&mut self.flush_ready(observed_at)?);
        }
        Ok(ComponentIngestResult {
            observation: ComponentInputObservation {
                capture_record_id,
                canonical_source,
                record_start_utc,
                disposition: ComponentInputDisposition::AcceptedPending,
                closed_prefix,
                prior_finalized_start_utc: finalized.map(|window| window.selected_start_utc),
            },
            emitted,
        })
    }

    /// The grid a record belongs to, and the windows its samples cover.
    ///
    /// The grid comes from the record's own first sample instant, so the three
    /// components of one instrument derive the same grid without being told
    /// what it is. A rate the grid cannot represent exactly is a refusal rather
    /// than a rounding.
    fn coverage_for(
        record: &NormalizedWaveformRecord,
    ) -> Result<(SampleGrid, Vec<crate::sample_grid::WindowCoverage>), ComponentAssemblyError> {
        let admitted = record.admitted_miniseed();
        let observed_hz = admitted.effective_sample_rate_hz();
        let rate = component_grid_rate(observed_hz)?;

        let start = admitted.start_time_utc();
        let grid = SampleGrid::anchored_at(start, rate);
        let count = u32::try_from(admitted.samples().len())
            .map_err(|_| ComponentAssemblyError::UnsupportedSampleRate { observed_hz })?;
        let span = SampleSpan::new(start, count, grid)
            .map_err(|_| ComponentAssemblyError::UnsupportedSampleRate { observed_hz })?;
        let coverage = span
            .coverage()
            .map_err(|_| ComponentAssemblyError::UnsupportedSampleRate { observed_hz })?;
        Ok((grid, coverage))
    }

    /// Advances the processing clock and emits every expired interval.
    pub fn advance_to(
        &mut self,
        now: MonotonicTimestamp,
    ) -> Result<Vec<AssembledComponentWindow>, ComponentAssemblyError> {
        if let Some(previous) = self.last_processing_time
            && now < previous
        {
            return Err(ComponentAssemblyError::ProcessingClockMovedBackwards {
                previous_nanos: previous.nanos(),
                current_nanos: now.nanos(),
            });
        }
        self.last_processing_time = Some(now);
        self.flush_ready(now)
    }

    /// Emits all retained intervals in deterministic event-time order.
    pub fn finish(&mut self) -> Result<Vec<AssembledComponentWindow>, ComponentAssemblyError> {
        let keys = self.pending.keys().cloned().collect::<Vec<_>>();
        self.flush_keys(keys, ComponentEmissionReason::FinalFlush)
    }

    /// Emits one group's retained intervals through an externally decided window.
    ///
    /// ADR-0041 decision 5: a station's windows are decided at the minimum
    /// observation watermark of its expected streams, in event-time order, and
    /// exactly once. The caller owns the watermark because only the caller knows
    /// what it is waiting for; this owns the assembly, so the two rules produce
    /// the same window contents from the same records.
    ///
    /// Scoped to one group on purpose. A watermark is a station's property, and
    /// releasing every group at one instant would let a slow station hold a fast
    /// one back — the exact coupling ADR-0041's per-group watermark removes.
    ///
    /// # Errors
    ///
    /// Returns [`ComponentAssemblyError::ReleaseAgainstDeadlinePolicy`] when the
    /// assembler releases by deadline. Mixing the two rules in one assembler
    /// would emit some windows on coverage and some on a wall clock, and nothing
    /// downstream could tell which was which.
    pub fn release_through(
        &mut self,
        group: &ComponentGroupKey,
        through: WindowIndex,
    ) -> Result<Vec<AssembledComponentWindow>, ComponentAssemblyError> {
        if self.release_policy != ComponentReleasePolicy::CoverageWatermark {
            return Err(ComponentAssemblyError::ReleaseAgainstDeadlinePolicy);
        }
        let keys = self
            .pending
            .keys()
            .filter(|key| &key.group == group && key.window <= through)
            .cloned()
            .collect::<Vec<_>>();
        self.flush_keys(keys, ComponentEmissionReason::CoverageWatermark)
    }

    /// Whether any interval of a group is still retained undecided.
    #[must_use]
    pub fn has_pending(&self, group: &ComponentGroupKey) -> bool {
        self.pending.keys().any(|key| &key.group == group)
    }

    /// Retires only finalized, quiescent predecessors of an admitted replacement.
    /// Keeps per-source continuity and the replacement's live state untouched.
    /// Closed progress rejects old windows even after recent record IDs expire.
    /// Callers must separately retire their downstream group-owned state.
    pub fn retire_superseded_metadata(
        &mut self,
        current: &ComponentGroupKey,
    ) -> Result<Vec<ComponentGroupRetirement>, ComponentAssemblyError> {
        if !self.tracked_groups.contains(current) {
            return Ok(Vec::new());
        }
        let retired: Vec<_> = self
            .finalized_through
            .iter()
            .filter(|(group, _)| {
                *group != current
                    && group.same_delivery_instrument(current)
                    && !self.has_pending(group)
            })
            .map(|(group, window)| ComponentGroupRetirement {
                group: group.clone(),
                finalized_through: window.index,
                finalized_through_start_utc: window.selected_start_utc,
            })
            .collect();
        if retired.is_empty() {
            return Ok(retired);
        }
        let key = current.delivery_instrument();
        if !self.closed_progress.contains_key(&key)
            && self.closed_progress.len() >= self.config.max_tracked_groups
        {
            return Err(ComponentAssemblyError::TrackedGroupCapacityExceeded {
                capacity: self.config.max_tracked_groups,
            });
        }
        let count = self
            .retired_groups
            .checked_add(
                u64::try_from(retired.len())
                    .map_err(|_| ComponentAssemblyError::CounterOverflow)?,
            )
            .ok_or(ComponentAssemblyError::CounterOverflow)?;
        for retirement in &retired {
            Self::retain_closed(&mut self.closed_progress, retirement.clone());
            self.tracked_groups.remove(&retirement.group);
            self.finalized_through.remove(&retirement.group);
        }
        self.retired_groups = count;
        Ok(retired)
    }

    /// Compact closed progress for a future replay/restart boundary. Pending
    /// windows are absent: they have not produced finalized scientific evidence.
    pub fn closed_progress(&self) -> Result<Vec<ComponentGroupRetirement>, ComponentAssemblyError> {
        Ok(self.compact_closed_progress()?.into_values().collect())
    }

    /// Initializes a cold process from caller-verified closed progress. No
    /// signal, pending-window, duplicate-cache or old monotonic state is restored.
    /// The durable consumer must verify the original configuration and captures;
    /// this boundary validates capacity, unique instruments and window arithmetic.
    pub fn restore_closed_progress(
        &mut self,
        progress: &[ComponentGroupRetirement],
    ) -> Result<(), ComponentAssemblyError> {
        if self.last_processing_time.is_some()
            || self.counters.input_records != 0
            || self.counters.state_resets != 0
            || !self.closed_progress.is_empty()
        {
            return Err(ComponentAssemblyError::RestoreRequiresFreshState);
        }
        if progress.len() > self.config.max_tracked_groups {
            return Err(ComponentAssemblyError::TrackedGroupCapacityExceeded {
                capacity: self.config.max_tracked_groups,
            });
        }
        if matches!(
            self.release_policy,
            ComponentReleasePolicy::CompleteChannelOrDeadline { .. }
        ) && progress.len() > 1
        {
            return Err(ComponentAssemblyError::InvalidClosedProgress {
                reason: "a single-channel assembler can restore only one delivery route",
            });
        }
        let mut restored = BTreeMap::new();
        for frontier in progress {
            if frontier
                .finalized_through_start_utc
                .unix_nanos()
                .div_euclid(crate::sample_grid::WINDOW_DURATION_NANOS)
                != frontier.finalized_through.get()
            {
                return Err(ComponentAssemblyError::InvalidClosedProgress {
                    reason: "window ordinal and selected UTC start disagree",
                });
            }
            if restored
                .insert(frontier.group.delivery_instrument(), frontier.clone())
                .is_some()
            {
                return Err(ComponentAssemblyError::InvalidClosedProgress {
                    reason: "duplicate delivery-bound instrument",
                });
            }
        }
        self.closed_progress = restored;
        Ok(())
    }

    #[must_use]
    pub fn retirement_statistics(&self) -> (u64, usize) {
        (self.retired_groups, self.closed_progress.len())
    }

    /// Explicit loss reset preserving finalized progress, counters and clock
    /// ordering. Returns the number of discarded pending backing records.
    /// This is not periodic healthy-state retirement or automatic restart.
    pub fn reset_preserving_closed_progress(&mut self) -> Result<usize, ComponentAssemblyError> {
        let progress = self.compact_closed_progress()?;
        let resets = self
            .counters
            .state_resets
            .checked_add(1)
            .ok_or(ComponentAssemblyError::CounterOverflow)?;
        let discarded = self.pending_record_window_refs.len();
        self.closed_progress = progress;
        self.pending.clear();
        self.pending_record_window_refs.clear();
        self.tracked_groups.clear();
        self.tracked_streams.clear();
        self.finalized_through.clear();
        self.stream_state.clear();
        self.recent_record_payloads.clear();
        self.recent_record_order.clear();
        self.counters.state_resets = resets;
        Ok(discarded)
    }

    fn retain_closed(
        progress: &mut BTreeMap<DeliveryInstrumentKey, ComponentGroupRetirement>,
        next: ComponentGroupRetirement,
    ) {
        let key = next.group.delivery_instrument();
        if progress
            .get(&key)
            .is_none_or(|old| next.finalized_through > old.finalized_through)
        {
            progress.insert(key, next);
        }
    }

    fn compact_closed_progress(
        &self,
    ) -> Result<BTreeMap<DeliveryInstrumentKey, ComponentGroupRetirement>, ComponentAssemblyError>
    {
        let mut progress = self.closed_progress.clone();
        for (group, window) in &self.finalized_through {
            Self::retain_closed(
                &mut progress,
                ComponentGroupRetirement {
                    group: group.clone(),
                    finalized_through: window.index,
                    finalized_through_start_utc: window.selected_start_utc,
                },
            );
            if progress.len() > self.config.max_tracked_groups {
                return Err(ComponentAssemblyError::TrackedGroupCapacityExceeded {
                    capacity: self.config.max_tracked_groups,
                });
            }
        }
        Ok(progress)
    }

    /// Explicitly clears all continuity/deduplication state while preserving counters.
    ///
    /// A caller must surface this reset because records seen before it can no longer
    /// be recognized as duplicates or late arrivals.
    pub fn reset_state(&mut self) -> Result<(), ComponentAssemblyError> {
        if !self.pending_record_window_refs.is_empty() {
            return Err(ComponentAssemblyError::ResetWithPendingRecords {
                pending_records: self.pending_record_window_refs.len(),
            });
        }
        self.last_processing_time = None;
        self.pending.clear();
        self.pending_record_window_refs.clear();
        self.tracked_groups.clear();
        self.tracked_streams.clear();
        self.finalized_through.clear();
        self.closed_progress.clear();
        self.stream_state.clear();
        self.recent_record_payloads.clear();
        self.recent_record_order.clear();
        bump(&mut self.counters.state_resets)
    }

    fn ensure_capacity(
        &mut self,
        record: &NormalizedWaveformRecord,
        group: &ComponentGroupKey,
    ) -> Result<(), ComponentAssemblyError> {
        if self.pending_record_window_refs.len() >= self.config.max_pending_records {
            bump(&mut self.counters.overload_rejections)?;
            return Err(ComponentAssemblyError::PendingCapacityExceeded {
                capacity: self.config.max_pending_records,
                capture_record_id: record.input_record_id().to_owned(),
            });
        }
        if !self.tracked_groups.contains(group)
            && self.tracked_groups.len() >= self.config.max_tracked_groups
        {
            bump(&mut self.counters.overload_rejections)?;
            return Err(ComponentAssemblyError::TrackedGroupCapacityExceeded {
                capacity: self.config.max_tracked_groups,
            });
        }
        let stream = stream_key(record);
        if !self.tracked_streams.contains(&stream)
            && self.tracked_streams.len() >= self.config.max_tracked_streams
        {
            bump(&mut self.counters.overload_rejections)?;
            return Err(ComponentAssemblyError::TrackedStreamCapacityExceeded {
                capacity: self.config.max_tracked_streams,
            });
        }
        Ok(())
    }

    fn flush_ready(
        &mut self,
        now: MonotonicTimestamp,
    ) -> Result<Vec<AssembledComponentWindow>, ComponentAssemblyError> {
        if self.release_policy.releases_on_coverage() {
            return self.flush_covered(now);
        }
        if self.release_policy == ComponentReleasePolicy::CoverageWatermark {
            return Ok(Vec::new());
        }
        let keys = self
            .pending
            .iter()
            .filter(|(_, window)| window.deadline.is_some_and(|deadline| deadline <= now))
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        self.flush_keys(keys, ComponentEmissionReason::Deadline)
    }

    fn flush_covered(
        &mut self,
        now: MonotonicTimestamp,
    ) -> Result<Vec<AssembledComponentWindow>, ComponentAssemblyError> {
        // BTreeMap orders source windows chronologically. An out-of-order older
        // partial window must neither let a newer complete window jump the queue
        // nor push an already promised deadline into the future.
        let mut last_due = BTreeMap::new();
        for (key, window) in &self.pending {
            if window.deadline.is_some_and(|deadline| deadline <= now) {
                last_due.insert(key.group.delivery_instrument(), key);
            }
        }
        let mut blocked = BTreeSet::new();
        let mut decisions = Vec::new();
        for (key, window) in &self.pending {
            let route = key.group.delivery_instrument();
            if blocked.contains(&route) {
                continue;
            }
            let reason = if window.deadline.is_some_and(|deadline| deadline <= now) {
                ComponentEmissionReason::Deadline
            } else if let Some(reason) = self.release_policy.coverage_reason(
                key.window,
                window,
                self.precision_aligned_single_channel,
            )? {
                reason
            } else if last_due.get(&route).is_some_and(|due| key < *due) {
                ComponentEmissionReason::PrecedingExpiredWindow
            } else {
                blocked.insert(route);
                continue;
            };
            decisions.push((key.clone(), reason));
        }
        self.flush_decisions(decisions.into_iter())
    }

    fn flush_keys(
        &mut self,
        mut keys: Vec<WindowKey>,
        reason: ComponentEmissionReason,
    ) -> Result<Vec<AssembledComponentWindow>, ComponentAssemblyError> {
        keys.sort();
        self.flush_decisions(keys.into_iter().map(|key| (key, reason)))
    }

    fn flush_decisions(
        &mut self,
        decisions: impl ExactSizeIterator<Item = (WindowKey, ComponentEmissionReason)>,
    ) -> Result<Vec<AssembledComponentWindow>, ComponentAssemblyError> {
        let mut emitted = Vec::with_capacity(decisions.len());
        for (key, reason) in decisions {
            let window = self
                .pending
                .remove(&key)
                .ok_or(ComponentAssemblyError::PendingStateInvariant)?;
            let contributing_ids = window
                .slices
                .iter()
                .map(|slice| slice.record.input_record_id().to_owned())
                .collect::<BTreeSet<_>>();
            for record_id in &contributing_ids {
                let remove = {
                    let references = self
                        .pending_record_window_refs
                        .get_mut(record_id)
                        .ok_or(ComponentAssemblyError::PendingStateInvariant)?;
                    references.windows = references
                        .windows
                        .checked_sub(1)
                        .ok_or(ComponentAssemblyError::PendingStateInvariant)?;
                    references.windows == 0
                };
                if remove {
                    self.pending_record_window_refs.remove(record_id);
                }
            }
            let assembled = self.assemble_window(key.clone(), window, reason)?;
            let selected_start_utc = assembled.summary().record_start_utc;
            self.finalized_through
                .entry(key.group)
                .and_modify(|value| {
                    if key.window > value.index {
                        *value = FinalizedWindow {
                            index: key.window,
                            selected_start_utc,
                        };
                    }
                })
                .or_insert(FinalizedWindow {
                    index: key.window,
                    selected_start_utc,
                });
            self.record_emission(assembled.summary().eligibility)?;
            emitted.push(assembled);
        }
        Ok(emitted)
    }

    fn record_emission(
        &mut self,
        eligibility: ComponentEligibility,
    ) -> Result<(), ComponentAssemblyError> {
        bump(&mut self.counters.emitted_windows)?;
        match eligibility {
            ComponentEligibility::Eligible => bump(&mut self.counters.eligible_windows),
            ComponentEligibility::Degraded => bump(&mut self.counters.degraded_windows),
            ComponentEligibility::Ineligible => bump(&mut self.counters.ineligible_windows),
        }
    }

    fn remember_record_id(&mut self, record_id: String, payload: ContentHash) {
        if self
            .recent_record_payloads
            .insert(record_id.clone(), payload)
            .is_none()
        {
            self.recent_record_order.push_back(record_id);
        }
        while self.recent_record_order.len() > self.config.max_recent_record_ids {
            if let Some(expired) = self.recent_record_order.pop_front() {
                self.recent_record_payloads.remove(&expired);
            }
        }
    }
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes the scalar by reference"
)]
fn is_zero_count(value: &u64) -> bool {
    *value == 0
}

fn bump(value: &mut u64) -> Result<(), ComponentAssemblyError> {
    *value = value
        .checked_add(1)
        .ok_or(ComponentAssemblyError::CounterOverflow)?;
    Ok(())
}

fn stream_key(record: &NormalizedWaveformRecord) -> ChannelStreamKey {
    let identity = record.raw_transport().identity();
    ChannelStreamKey {
        waveform_provider: identity.provider().clone(),
        waveform_endpoint: identity.endpoint().clone(),
        canonical_source: record
            .admitted_miniseed()
            .source()
            .source()
            .canonical()
            .to_owned(),
    }
}

fn select_window_timing_basis(
    window: WindowIndex,
    slices: &[ComponentSampleSlice],
) -> Result<ComponentWindowTimingBasis, ComponentAssemblyError> {
    // One vote per channel, taken from its causally first record. Counting
    // slices would let a sender change the selected rate merely by repacking
    // the same samples into more transport records.
    let mut source_references = BTreeMap::<String, &ComponentSampleSlice>::new();
    for slice in slices {
        let source = canonical_source(slice.record()).to_owned();
        source_references
            .entry(source)
            .and_modify(|current| {
                if causal_slice_order(&slice, current).is_lt() {
                    *current = slice;
                }
            })
            .or_insert(slice);
    }
    let mut rate_counts = BTreeMap::<GridSampleRate, usize>::new();
    for slice in source_references.values() {
        let count = rate_counts.entry(slice.observed_grid.rate()).or_default();
        *count = count
            .checked_add(1)
            .ok_or(ComponentAssemblyError::PendingStateInvariant)?;
    }
    let selected_rate = rate_counts
        .iter()
        .max_by(|(left_rate, left_count), (right_rate, right_count)| {
            left_count
                .cmp(right_count)
                // A tie is already unusable as one component basis. Choosing
                // the lower rate is deterministic and bounds allocation.
                .then_with(|| right_rate.cmp(left_rate))
        })
        .map(|(rate, _)| *rate)
        .ok_or(ComponentAssemblyError::PendingStateInvariant)?;

    let reference = source_references
        .values()
        .copied()
        .filter(|slice| slice.observed_grid.rate() == selected_rate)
        .min_by(|left, right| timing_reference_order(left, right, window))
        .ok_or(ComponentAssemblyError::PendingStateInvariant)?;
    let precision = reference.record().admitted_miniseed().timing_precision();
    let start = reference
        .observed_grid
        .window_start(window)
        .map_err(|_| ComponentAssemblyError::PendingStateInvariant)?;
    let end = reference
        .observed_grid
        .window_start(
            window
                .next()
                .map_err(|_| ComponentAssemblyError::PendingStateInvariant)?,
        )
        .map_err(|_| ComponentAssemblyError::PendingStateInvariant)?;
    Ok(ComponentWindowTimingBasis {
        reference_capture_record_id: reference.record().input_record_id().to_owned(),
        window_index: window.get(),
        window_start_utc: start,
        window_end_exclusive_utc: end,
        sample_rate_hz: selected_rate.hertz(),
        sample_period_nanos: u64::try_from(selected_rate.period_nanos())
            .map_err(|_| ComponentAssemblyError::PendingStateInvariant)?,
        phase_nanos: reference.observed_grid.phase_nanos(),
        timing_precision_basis: precision.basis(),
        timing_quantum_nanos: precision.quantum_nanos(),
        selection_identity: "per_channel_first_record_modal_rate_then_finest_precision_then_earliest_window_start_then_capture_id_v1",
    })
}

fn timing_reference_order(
    left: &ComponentSampleSlice,
    right: &ComponentSampleSlice,
    window: WindowIndex,
) -> std::cmp::Ordering {
    let left_precision = left.record().admitted_miniseed().timing_precision();
    let right_precision = right.record().admitted_miniseed().timing_precision();
    left_precision
        .quantum_nanos()
        .cmp(&right_precision.quantum_nanos())
        .then_with(|| {
            let left_start = left
                .observed_grid
                .window_start(window)
                .map_or(i64::MAX, UtcTimestamp::unix_nanos);
            let right_start = right
                .observed_grid
                .window_start(window)
                .map_or(i64::MAX, UtcTimestamp::unix_nanos);
            left_start.cmp(&right_start)
        })
        .then_with(|| {
            left.record()
                .input_record_id()
                .cmp(right.record().input_record_id())
        })
}

fn causal_slice_order(
    left: &&ComponentSampleSlice,
    right: &&ComponentSampleSlice,
) -> std::cmp::Ordering {
    let left_record = left.record();
    let right_record = right.record();
    left_record
        .admitted_miniseed()
        .start_time_utc()
        .cmp(&right_record.admitted_miniseed().start_time_utc())
        .then_with(|| {
            left_record
                .admitted_miniseed()
                .expected_next_sample_time_utc()
                .cmp(
                    &right_record
                        .admitted_miniseed()
                        .expected_next_sample_time_utc(),
                )
        })
        .then_with(|| {
            left_record
                .input_record_id()
                .cmp(right_record.input_record_id())
        })
}

fn causal_slices(slices: &[ComponentSampleSlice]) -> Vec<&ComponentSampleSlice> {
    let mut ordered = slices.iter().collect::<Vec<_>>();
    ordered.sort_by(causal_slice_order);
    ordered
}

fn causal_last_record(slices: &[ComponentSampleSlice]) -> Option<&NormalizedWaveformRecord> {
    causal_slices(slices).last().map(|slice| slice.record())
}

fn build_channel_processing<'a>(
    window: WindowIndex,
    slices: impl Iterator<Item = &'a ComponentSampleSlice>,
    timing_basis: &ComponentWindowTimingBasis,
) -> Result<ComponentChannelProcessingSummary, ComponentAssemblyError> {
    let mut ordered = slices.collect::<Vec<_>>();
    ordered.sort_by(causal_slice_order);
    let representative = ordered
        .first()
        .ok_or(ComponentAssemblyError::PendingStateInvariant)?
        .record();
    let selected_precision = TimingPrecision::for_basis(timing_basis.timing_precision_basis);
    let selected_rate = GridSampleRate::new(timing_basis.sample_rate_hz)
        .map_err(|_| ComponentAssemblyError::PendingStateInvariant)?;
    let mut slice_timing = Vec::with_capacity(ordered.len());
    let mut reset_reasons = Vec::new();
    for slice in &ordered {
        let record = slice.record();
        let precision = record.admitted_miniseed().timing_precision();
        let observed_start = slice
            .observed_grid
            .window_start(window)
            .map_err(|_| ComponentAssemblyError::PendingStateInvariant)?;
        let residual_nanos = observed_start
            .unix_nanos()
            .checked_sub(timing_basis.window_start_utc.unix_nanos())
            .ok_or(ComponentAssemblyError::TimeArithmeticOverflow)?;
        let allowed_residual_nanos = selected_precision.allowed_boundary_residual_nanos(precision);
        let observed_rate = slice.observed_grid.rate();
        let alignment = classify_timing_alignment(
            observed_rate == selected_rate,
            residual_nanos,
            allowed_residual_nanos,
            timing_basis.sample_period_nanos,
        );
        match alignment {
            ComponentTimingAlignment::RejectedSampleRateMismatch => {
                reset_reasons.push(ComponentProcessingResetReason::SampleRateMismatch {
                    capture_record_id: record.input_record_id().to_owned(),
                    reference_hz: selected_rate.hertz(),
                    observed_hz: observed_rate.hertz(),
                });
            }
            ComponentTimingAlignment::RejectedOutsideRepresentationalPrecision => {
                reset_reasons.push(
                    ComponentProcessingResetReason::TimingResidualOutsidePrecision {
                        capture_record_id: record.input_record_id().to_owned(),
                        residual_nanos,
                        allowed_nanos: allowed_residual_nanos,
                    },
                );
            }
            ComponentTimingAlignment::RejectedAmbiguousSampleIndex => {
                reset_reasons.push(
                    ComponentProcessingResetReason::TimingResidualAmbiguousSampleIndex {
                        capture_record_id: record.input_record_id().to_owned(),
                        residual_nanos,
                        sample_period_nanos: timing_basis.sample_period_nanos,
                    },
                );
            }
            ComponentTimingAlignment::Exact
            | ComponentTimingAlignment::WithinRepresentationalPrecision => {}
        }
        slice_timing.push(ComponentSliceTimingObservation {
            capture_record_id: record.input_record_id().to_owned(),
            source_first_index: slice.source_first_index,
            window_first_index: slice.window_first_index,
            count: slice.count,
            observed_window_start_utc: observed_start,
            observed_phase_nanos: slice.observed_grid.phase_nanos(),
            timing_precision_basis: precision.basis(),
            timing_quantum_nanos: precision.quantum_nanos(),
            residual_nanos,
            allowed_residual_nanos,
            alignment,
        });
    }

    let mut within_window_boundaries = Vec::with_capacity(ordered.len().saturating_sub(1));
    for pair in ordered.windows(2) {
        let previous = pair[0].record();
        let current = pair[1].record();
        let sample_continuity = compare_sample_times(
            previous.admitted_miniseed().expected_next_sample_time_utc(),
            current.admitted_miniseed().start_time_utc(),
            previous.admitted_miniseed().timing_precision(),
            current.admitted_miniseed().timing_precision(),
        )?;
        let metadata_continuity = metadata_relation(previous, current);
        let response_continuity = response_relation(previous, current);
        let rate_continuity = rate_relation(previous, current);
        let session_continuity = session_relation(previous, current);
        let encoding_changed =
            previous.admitted_miniseed().encoding() != current.admitted_miniseed().encoding();
        let previous_id = previous.input_record_id().to_owned();
        let verified_capture_handoff = handoff_for(
            previous.verified_seedlink_capture().map(Arc::as_ref),
            current,
            &sample_continuity,
        );
        let current_id = current.input_record_id().to_owned();

        if let SampleContinuity::Gap { duration_nanos, .. } = sample_continuity {
            reset_reasons.push(ComponentProcessingResetReason::GapInsideWindow {
                previous_capture_record_id: previous_id.clone(),
                current_capture_record_id: current_id.clone(),
                duration_nanos,
            });
        }
        match metadata_continuity {
            MetadataContinuity::EpochChanged { .. } => reset_reasons.push(
                ComponentProcessingResetReason::MetadataEpochTransitionInsideWindow {
                    previous_capture_record_id: previous_id.clone(),
                    current_capture_record_id: current_id.clone(),
                },
            ),
            MetadataContinuity::SnapshotChanged { .. } => reset_reasons.push(
                ComponentProcessingResetReason::MetadataSnapshotTransitionInsideWindow {
                    previous_capture_record_id: previous_id.clone(),
                    current_capture_record_id: current_id.clone(),
                },
            ),
            MetadataContinuity::FirstObserved | MetadataContinuity::Unchanged => {}
        }
        if matches!(response_continuity, ResponseContinuity::Changed { .. }) {
            reset_reasons.push(
                ComponentProcessingResetReason::ResponseTransitionInsideWindow {
                    previous_capture_record_id: previous_id.clone(),
                    current_capture_record_id: current_id.clone(),
                },
            );
        }
        if matches!(rate_continuity, RateContinuity::Changed { .. }) {
            reset_reasons.push(
                ComponentProcessingResetReason::SampleRateTransitionInsideWindow {
                    previous_capture_record_id: previous_id.clone(),
                    current_capture_record_id: current_id.clone(),
                },
            );
        }
        let unresolved_session_change =
            matches!(session_continuity, SessionContinuity::Changed { .. })
                && verified_capture_handoff.is_none();
        if unresolved_session_change {
            reset_reasons.push(
                ComponentProcessingResetReason::TransportSessionTransitionInsideWindow {
                    previous_capture_record_id: previous_id.clone(),
                    current_capture_record_id: current_id.clone(),
                },
            );
        }
        if encoding_changed {
            reset_reasons.push(
                ComponentProcessingResetReason::EncodingTransitionInsideWindow {
                    previous_capture_record_id: previous_id.clone(),
                    current_capture_record_id: current_id.clone(),
                },
            );
        }
        let processing_reset_required = matches!(sample_continuity, SampleContinuity::Gap { .. })
            || !matches!(metadata_continuity, MetadataContinuity::Unchanged)
            || !matches!(response_continuity, ResponseContinuity::Unchanged)
            || !matches!(rate_continuity, RateContinuity::Unchanged)
            || unresolved_session_change
            || encoding_changed;
        within_window_boundaries.push(ComponentSliceBoundarySummary {
            previous_capture_record_id: previous_id,
            current_capture_record_id: current_id,
            sample_continuity,
            metadata_continuity,
            response_continuity,
            rate_continuity,
            session_continuity,
            verified_capture_handoff,
            encoding_changed,
            processing_reset_required,
        });
    }
    Ok(ComponentChannelProcessingSummary {
        representative_capture_record_id: representative.input_record_id().to_owned(),
        timing_basis: timing_basis.clone(),
        slice_timing,
        within_window_boundaries,
        continuous_processing_eligible: reset_reasons.is_empty(),
        reset_reasons,
    })
}

const fn classify_timing_alignment(
    same_rate: bool,
    residual_nanos: i64,
    allowed_residual_nanos: u64,
    sample_period_nanos: u64,
) -> ComponentTimingAlignment {
    if !same_rate {
        ComponentTimingAlignment::RejectedSampleRateMismatch
    } else if residual_nanos == 0 {
        ComponentTimingAlignment::Exact
    } else {
        let magnitude = residual_nanos.unsigned_abs();
        if magnitude > allowed_residual_nanos {
            ComponentTimingAlignment::RejectedOutsideRepresentationalPrecision
        } else if magnitude.saturating_mul(2) >= sample_period_nanos {
            ComponentTimingAlignment::RejectedAmbiguousSampleIndex
        } else {
            ComponentTimingAlignment::WithinRepresentationalPrecision
        }
    }
}

fn metadata_relation(
    previous: &NormalizedWaveformRecord,
    current: &NormalizedWaveformRecord,
) -> MetadataContinuity {
    let previous_snapshot = previous.metadata().snapshot().raw_sha256();
    let current_snapshot = current.metadata().snapshot().raw_sha256();
    if previous_snapshot != current_snapshot {
        MetadataContinuity::SnapshotChanged {
            previous: previous_snapshot.to_hex(),
            current: current_snapshot.to_hex(),
        }
    } else {
        let previous_epoch = previous.metadata().epoch().epoch_sha256();
        let current_epoch = current.metadata().epoch().epoch_sha256();
        if previous_epoch == current_epoch {
            MetadataContinuity::Unchanged
        } else {
            MetadataContinuity::EpochChanged {
                previous: previous_epoch.to_hex(),
                current: current_epoch.to_hex(),
            }
        }
    }
}

fn response_relation(
    previous: &NormalizedWaveformRecord,
    current: &NormalizedWaveformRecord,
) -> ResponseContinuity {
    let previous_hash = previous.metadata().epoch().response_sha256();
    let current_hash = current.metadata().epoch().response_sha256();
    if previous_hash == current_hash {
        ResponseContinuity::Unchanged
    } else {
        ResponseContinuity::Changed {
            previous: previous_hash.map(|hash| hash.to_hex()),
            current: current_hash.map(|hash| hash.to_hex()),
        }
    }
}

fn rate_relation(
    previous: &NormalizedWaveformRecord,
    current: &NormalizedWaveformRecord,
) -> RateContinuity {
    let previous_hz = previous.admitted_miniseed().effective_sample_rate_hz();
    let current_hz = current.admitted_miniseed().effective_sample_rate_hz();
    if sample_rates_match(previous_hz, current_hz) {
        RateContinuity::Unchanged
    } else {
        RateContinuity::Changed {
            previous_hz,
            current_hz,
        }
    }
}

fn session_relation(
    previous: &NormalizedWaveformRecord,
    current: &NormalizedWaveformRecord,
) -> SessionContinuity {
    let previous_session = previous.raw_transport().identity().session();
    let current_session = current.raw_transport().identity().session();
    if previous_session == current_session {
        SessionContinuity::Unchanged
    } else {
        SessionContinuity::Changed {
            previous: previous_session.as_str().to_owned(),
            current: current_session.as_str().to_owned(),
        }
    }
}

fn handoff_for(
    previous_capture: Option<&CaptureReceipt>,
    current: &NormalizedWaveformRecord,
    sample_continuity: &SampleContinuity,
) -> Option<VerifiedCaptureHandoff> {
    if !matches!(
        sample_continuity,
        SampleContinuity::Contiguous | SampleContinuity::ContiguousWithinPrecision { .. }
    ) {
        return None;
    }
    let previous = previous_capture?;
    current
        .verified_capture_handoff()
        .filter(|proof| proof.matches_previous_capture(previous))
        .cloned()
}

impl ComponentAssembler {
    fn assemble_window(
        &mut self,
        key: WindowKey,
        mut window: PendingWindow,
        emission_reason: ComponentEmissionReason,
    ) -> Result<AssembledComponentWindow, ComponentAssemblyError> {
        // Select one timing basis from the complete evidence set, never from
        // whichever record happened to arrive first. The rate is the modal
        // exact grid rate; the timestamp reference is then the finest encoded
        // observation with deterministic event-time/evidence tie-breakers.
        let window_timing_basis = select_window_timing_basis(key.window, &window.slices)?;
        let window_start_utc = window_timing_basis.window_start_utc;
        let window_end_exclusive_utc = window_timing_basis.window_end_exclusive_utc;
        window.slices.sort_by(|left, right| {
            canonical_source(&left.record)
                .cmp(canonical_source(&right.record))
                .then_with(|| left.window_first_index.cmp(&right.window_first_index))
                .then_with(|| {
                    left.record
                        .admitted_miniseed()
                        .start_time_utc()
                        .cmp(&right.record.admitted_miniseed().start_time_utc())
                })
                .then_with(|| {
                    left.record
                        .input_record_id()
                        .cmp(right.record.input_record_id())
                })
        });
        // Every unique contributing record, once each. The slices are already
        // sorted by canonical source and then by window position, so walking
        // them and skipping repeats gives the deterministic contributor order
        // without a second sort or a second deep copy.
        let mut contributors: Vec<Arc<NormalizedWaveformRecord>> = Vec::new();
        let mut seen_contributors = BTreeSet::new();
        for slice in &window.slices {
            if seen_contributors.insert(slice.record.input_record_id().to_owned()) {
                contributors.push(Arc::clone(&slice.record));
            }
        }
        contributors.sort_by(|left, right| {
            canonical_source(left)
                .cmp(canonical_source(right))
                .then_with(|| left.input_record_id().cmp(right.input_record_id()))
        });

        // Group the slices by channel. A channel reaching a window through two
        // records is a record boundary inside the window, not a duplicate
        // source, so it must not be treated as a conflict.
        let expected_samples = window_timing_basis.sample_rate_hz;
        let mut by_source: BTreeMap<String, Vec<ComponentSampleSlice>> = BTreeMap::new();
        for slice in window.slices.iter().cloned() {
            by_source
                .entry(canonical_source(slice.record()).to_owned())
                .or_default()
                .push(slice);
        }

        let mut channels = Vec::with_capacity(by_source.len());
        let mut components = Vec::with_capacity(by_source.len());
        let mut representatives = Vec::with_capacity(by_source.len());
        for (source, slices) in by_source {
            let processing =
                build_channel_processing(key.window, slices.iter(), &window_timing_basis)?;
            // Overlap ownership, ADR-0034 decision 9: the first contribution to
            // claim a window sample in deterministic causal/evidence order owns
            // it, and a later one is retained rather than replacing it.
            let mut claimed = vec![false; expected_samples as usize];
            for slice in &slices {
                let first = slice.window_first_index as usize;
                for offset in 0..slice.count as usize {
                    if let Some(cell) = claimed.get_mut(first + offset) {
                        *cell = true;
                    }
                }
            }
            let covered_samples = u32::try_from(claimed.iter().filter(|claimed| **claimed).count())
                .unwrap_or(u32::MAX);

            let representative = slices
                .iter()
                .find(|slice| {
                    slice.record().input_record_id() == processing.representative_capture_record_id
                })
                .map(|slice| Arc::clone(slice.shared_record()))
                .ok_or(ComponentAssemblyError::PendingStateInvariant)?;
            let last_record =
                causal_last_record(&slices).ok_or(ComponentAssemblyError::PendingStateInvariant)?;

            // The existing fields describe the boundary from the preceding
            // emitted window to this one. Every additional boundary inside this
            // window is retained separately in `processing` above.
            let ChannelContinuity {
                sample_continuity,
                metadata_continuity,
                response_continuity,
                rate_continuity,
                session_continuity,
                verified_capture_handoff,
            } = self.continuity_for(
                &representative,
                last_record,
                window_start_utc,
                window_end_exclusive_utc,
                TimingPrecision::for_basis(window_timing_basis.timing_precision_basis),
                true,
            )?;
            for slice in &slices {
                self.remember_record_id(
                    slice.record().input_record_id().to_owned(),
                    payload_digest(slice.record())?,
                );
            }

            let epoch = representative.metadata().epoch();
            components.push(ComponentRecordSummary {
                normalization: representative.summary(),
                window_start_utc,
                window_end_exclusive_utc,
                window_sample_count: expected_samples,
                channel: representative
                    .admitted_miniseed()
                    .source()
                    .channel()
                    .to_owned(),
                azimuth_degrees: epoch.azimuth_degrees(),
                dip_degrees: epoch.dip_degrees(),
                orientation_class: classify_component_orientation(epoch.dip_degrees()),
                sample_continuity,
                metadata_continuity,
                response_continuity,
                rate_continuity,
                session_continuity,
                verified_capture_handoff,
                processing: processing.clone(),
            });
            channels.push(ComponentChannelWindow {
                canonical_source: source,
                slices,
                covered_samples,
                expected_samples,
                processing,
            });
            representatives.push(representative);
        }

        let (eligibility, quality_reasons) =
            evaluate_quality(&representatives, &components, &channels, self.vertical_only);
        let summary = AssembledComponentWindowSummary {
            schema_version: "eew.component-window.summary/2",
            assembler_identity: match self.release_policy {
                _ if self.vertical_only => "eew-core/bounded-declared-vertical-window/1",
                ComponentReleasePolicy::Deadline => COMPONENT_ASSEMBLER_IDENTITY,
                ComponentReleasePolicy::DeclaredTriplet { .. } => {
                    "eew-core/bounded-declared-triplet-window/1"
                }
                ComponentReleasePolicy::CompleteChannelOrDeadline { .. } => {
                    "eew-core/bounded-complete-channel-window/1"
                }
                ComponentReleasePolicy::CoverageWatermark => {
                    COVERAGE_WATERMARK_COMPONENT_WINDOW_IDENTITY
                }
            },
            group: key.group,
            window_timing_basis,
            record_start_utc: window_start_utc,
            record_end_exclusive_utc: window_end_exclusive_utc,
            processing_clock_identity: "caller_supplied_monotonic",
            first_observed_at: window.first_observed_at,
            deadline: window.deadline,
            emission_reason,
            eligibility,
            quality_reasons,
            component_count: channels.len(),
            components,
            component_basis: self.vertical_only.then_some(ComponentBasis::VerticalOnly),
            original_records_retained: true,
            sample_values_displayed: false,
            experimental: true,
            warning_capability: false,
            qualification: "component assembly and continuity only; not response removal, signal health, scientific accuracy, or operational qualification",
        };
        Ok(AssembledComponentWindow {
            contributors,
            representatives,
            slices: window.slices,
            channels,
            summary,
        })
    }

    fn continuity_for(
        &mut self,
        first_record: &NormalizedWaveformRecord,
        last_record: &NormalizedWaveformRecord,
        window_start: UtcTimestamp,
        window_end_exclusive: UtcTimestamp,
        timing_precision: TimingPrecision,
        update: bool,
    ) -> Result<ChannelContinuity, ComponentAssemblyError> {
        let key = stream_key(first_record);
        let start = window_start;
        let end = window_end_exclusive;
        let first_snapshot = first_record.metadata().snapshot().raw_sha256();
        let first_epoch = first_record.metadata().epoch().epoch_sha256();
        let first_response = first_record.metadata().epoch().response_sha256();
        let first_rate = first_record.admitted_miniseed().effective_sample_rate_hz();
        let first_session = first_record.raw_transport().identity().session().clone();
        let relations = if let Some(previous) = self.stream_state.get(&key) {
            let sample = compare_sample_times(
                previous.end_exclusive_utc,
                start,
                previous.timing_precision,
                timing_precision,
            )?;
            let metadata = if previous.metadata_snapshot_sha256 != first_snapshot {
                MetadataContinuity::SnapshotChanged {
                    previous: previous.metadata_snapshot_sha256.to_hex(),
                    current: first_snapshot.to_hex(),
                }
            } else if previous.metadata_epoch_sha256 != first_epoch {
                MetadataContinuity::EpochChanged {
                    previous: previous.metadata_epoch_sha256.to_hex(),
                    current: first_epoch.to_hex(),
                }
            } else {
                MetadataContinuity::Unchanged
            };
            let response = if previous.response_sha256 == first_response {
                ResponseContinuity::Unchanged
            } else {
                ResponseContinuity::Changed {
                    previous: previous.response_sha256.map(ContentHash::to_hex),
                    current: first_response.map(ContentHash::to_hex),
                }
            };
            let rate_state = if sample_rates_match(previous.sample_rate_hz, first_rate) {
                RateContinuity::Unchanged
            } else {
                RateContinuity::Changed {
                    previous_hz: previous.sample_rate_hz,
                    current_hz: first_rate,
                }
            };
            let session_state = if previous.transport_session == first_session {
                SessionContinuity::Unchanged
            } else {
                SessionContinuity::Changed {
                    previous: previous.transport_session.as_str().to_owned(),
                    current: first_session.as_str().to_owned(),
                }
            };
            let handoff = handoff_for(
                previous.last_verified_capture.as_deref(),
                first_record,
                &sample,
            );
            ChannelContinuity {
                sample_continuity: sample,
                metadata_continuity: metadata,
                response_continuity: response,
                rate_continuity: rate_state,
                session_continuity: session_state,
                verified_capture_handoff: handoff,
            }
        } else {
            ChannelContinuity {
                sample_continuity: SampleContinuity::FirstObserved,
                metadata_continuity: MetadataContinuity::FirstObserved,
                response_continuity: ResponseContinuity::FirstObserved,
                rate_continuity: RateContinuity::FirstObserved,
                session_continuity: SessionContinuity::FirstObserved,
                verified_capture_handoff: None,
            }
        };
        let should_update = update
            && self
                .stream_state
                .get(&key)
                .is_none_or(|previous| end > previous.end_exclusive_utc);
        if should_update {
            let tail_epoch = last_record.metadata().epoch();
            self.stream_state.insert(
                key,
                StreamContinuityState {
                    end_exclusive_utc: end,
                    timing_precision,
                    metadata_snapshot_sha256: last_record.metadata().snapshot().raw_sha256(),
                    metadata_epoch_sha256: tail_epoch.epoch_sha256(),
                    response_sha256: tail_epoch.response_sha256(),
                    sample_rate_hz: last_record.admitted_miniseed().effective_sample_rate_hz(),
                    transport_session: last_record.raw_transport().identity().session().clone(),
                    last_verified_capture: last_record.verified_seedlink_capture().cloned(),
                },
            );
        }
        Ok(relations)
    }
}

fn canonical_source(record: &NormalizedWaveformRecord) -> &str {
    record.admitted_miniseed().source().source().canonical()
}

/// Classifies a record boundary against what the two records can represent.
///
/// The allowance is derived from the miniSEED timestamp quantum of each record
/// plus the rounding in the computed end time. It is deliberately **not** a
/// fraction of the sample interval: a fraction scales with rate, so one rule
/// would permit 5 ms at 100 Hz and 500 ms at 1 Hz, concealing real data loss
/// on low-rate streams while looking strict on fast ones.
pub(crate) fn compare_sample_times(
    previous_end: UtcTimestamp,
    current_start: UtcTimestamp,
    previous_precision: TimingPrecision,
    current_precision: TimingPrecision,
) -> Result<SampleContinuity, ComponentAssemblyError> {
    let previous = previous_end.unix_nanos();
    let current = current_start.unix_nanos();
    if current == previous {
        return Ok(SampleContinuity::Contiguous);
    }

    let allowed_nanos = previous_precision.allowed_boundary_residual_nanos(current_precision);
    let residual_nanos = current
        .checked_sub(previous)
        .ok_or(ComponentAssemblyError::TimeArithmeticOverflow)?;
    let magnitude = residual_nanos.unsigned_abs();

    if magnitude <= allowed_nanos {
        return Ok(SampleContinuity::ContiguousWithinPrecision {
            residual_nanos,
            allowed_nanos,
            previous_basis: previous_precision.basis(),
            current_basis: current_precision.basis(),
        });
    }

    if residual_nanos > 0 {
        Ok(SampleContinuity::Gap {
            duration_nanos: magnitude,
            allowed_nanos,
        })
    } else {
        Ok(SampleContinuity::Overlap {
            duration_nanos: magnitude,
            allowed_nanos,
        })
    }
}

fn evaluate_quality(
    records: &[Arc<NormalizedWaveformRecord>],
    components: &[ComponentRecordSummary],
    channels: &[ComponentChannelWindow],
    vertical_only: bool,
) -> (ComponentEligibility, Vec<ComponentQualityReason>) {
    // A declared vertical-only group requires one vertical and no horizontal.
    let (required_components, required_horizontals) = if vertical_only { (1, 0) } else { (3, 2) };
    let mut reasons = Vec::new();
    let mut ineligible = false;
    let mut degraded = false;

    // ADR-0034 decision 7: a channel that does not supply every sample of the
    // window does not cover it, and a frame must not be built from a partly
    // covered interval.
    for channel in channels {
        if !channel.is_complete() {
            reasons.push(ComponentQualityReason::IncompleteSampleCoverage {
                canonical_source: channel.canonical_source().to_owned(),
                covered: channel.covered_samples(),
                required: channel.expected_samples(),
            });
            ineligible = true;
        }
        if !channel.continuous_processing_eligible() {
            reasons.push(ComponentQualityReason::ContinuousProcessingUnavailable {
                canonical_source: channel.canonical_source().to_owned(),
                reset_count: channel.processing().reset_reasons.len(),
            });
            ineligible = true;
        }
        for boundary in &channel.processing().within_window_boundaries {
            match boundary.sample_continuity {
                SampleContinuity::Gap { duration_nanos, .. } => {
                    reasons.push(ComponentQualityReason::GapInsideWindow {
                        canonical_source: channel.canonical_source().to_owned(),
                        previous_capture_record_id: boundary.previous_capture_record_id.clone(),
                        current_capture_record_id: boundary.current_capture_record_id.clone(),
                        duration_nanos,
                    });
                    ineligible = true;
                }
                SampleContinuity::Overlap { duration_nanos, .. } => {
                    reasons.push(ComponentQualityReason::OverlapInsideWindow {
                        canonical_source: channel.canonical_source().to_owned(),
                        previous_capture_record_id: boundary.previous_capture_record_id.clone(),
                        current_capture_record_id: boundary.current_capture_record_id.clone(),
                        duration_nanos,
                    });
                    degraded = true;
                }
                SampleContinuity::FirstObserved
                | SampleContinuity::Contiguous
                | SampleContinuity::ContiguousWithinPrecision { .. }
                | SampleContinuity::ConflictingDuplicateSource => {}
            }
        }
    }
    if records.len() != required_components {
        reasons.push(ComponentQualityReason::IncompleteComponentCount {
            observed: records.len(),
            required: required_components,
        });
        ineligible = true;
    }

    // No duplicate-source check: under ADR-0034 `assemble_window` groups
    // slices into channels through a map keyed by canonical source, so one
    // source appears exactly once by construction. Two records of the same
    // channel in one window are a record boundary inside the window, which is
    // ordinary, and where they claim the same samples that is an overlap the
    // first record owns. A runtime check for a state the type cannot represent
    // is a claim that something is being verified when nothing is.
    let unique = records
        .iter()
        .map(Arc::as_ref)
        .zip(components)
        .collect::<Vec<_>>();
    let vertical_count = unique
        .iter()
        .filter(|(_, summary)| summary.orientation_class == ComponentOrientationClass::Vertical)
        .count();
    let horizontal_count = unique
        .iter()
        .filter(|(_, summary)| summary.orientation_class == ComponentOrientationClass::Horizontal)
        .count();
    if vertical_count != 1 {
        reasons.push(ComponentQualityReason::MissingVertical {
            observed: vertical_count,
        });
        ineligible = true;
    }
    if horizontal_count != required_horizontals {
        reasons.push(ComponentQualityReason::UnexpectedHorizontalCount {
            observed: horizontal_count,
            required: required_horizontals,
        });
        ineligible = true;
    }

    for (record, summary) in &unique {
        let source = canonical_source(record).to_owned();
        if summary.orientation_class == ComponentOrientationClass::Oblique {
            reasons.push(ComponentQualityReason::ObliqueOrientation {
                canonical_source: source,
                azimuth_degrees: summary.azimuth_degrees,
                dip_degrees: summary.dip_degrees,
            });
            ineligible = true;
            continue;
        }
        let channel = record.admitted_miniseed().source().channel();
        let suffix = channel.as_bytes()[2];
        let mismatch = match suffix {
            b'Z' => summary.orientation_class != ComponentOrientationClass::Vertical,
            b'N' => {
                summary.orientation_class != ComponentOrientationClass::Horizontal
                    || circular_difference(summary.azimuth_degrees, 0.0)
                        > COMPONENT_ORIENTATION_TOLERANCE_DEGREES
            }
            b'E' => {
                summary.orientation_class != ComponentOrientationClass::Horizontal
                    || circular_difference(summary.azimuth_degrees, 90.0)
                        > COMPONENT_ORIENTATION_TOLERANCE_DEGREES
            }
            b'1' | b'2' | b'3' => false,
            _ => {
                reasons.push(ComponentQualityReason::UnsupportedOrientationCode {
                    canonical_source: source,
                    channel: channel.to_owned(),
                });
                ineligible = true;
                continue;
            }
        };
        if mismatch {
            reasons.push(ComponentQualityReason::ChannelOrientationMismatch {
                canonical_source: canonical_source(record).to_owned(),
                channel: channel.to_owned(),
                azimuth_degrees: summary.azimuth_degrees,
                dip_degrees: summary.dip_degrees,
            });
            ineligible = true;
        }
    }

    for first in 0..unique.len() {
        for second in (first + 1)..unique.len() {
            let first_summary = unique[first].1;
            let second_summary = unique[second].1;
            if first_summary.orientation_class == ComponentOrientationClass::Oblique
                || second_summary.orientation_class == ComponentOrientationClass::Oblique
            {
                continue;
            }
            let deviation = orthogonality_deviation_degrees(
                first_summary.azimuth_degrees,
                first_summary.dip_degrees,
                second_summary.azimuth_degrees,
                second_summary.dip_degrees,
            );
            if deviation > COMPONENT_ORIENTATION_TOLERANCE_DEGREES {
                reasons.push(ComponentQualityReason::NonOrthogonalAxes {
                    first_source: canonical_source(unique[first].0).to_owned(),
                    second_source: canonical_source(unique[second].0).to_owned(),
                    deviation_degrees: deviation,
                });
                ineligible = true;
            }
        }
    }

    evaluate_compatibility(&unique, &mut reasons, &mut ineligible);
    evaluate_continuity(components, &mut reasons, &mut degraded);
    let eligibility = if ineligible {
        ComponentEligibility::Ineligible
    } else if degraded {
        ComponentEligibility::Degraded
    } else {
        ComponentEligibility::Eligible
    };
    (eligibility, reasons)
}

fn evaluate_compatibility(
    unique: &[(&NormalizedWaveformRecord, &ComponentRecordSummary)],
    reasons: &mut Vec<ComponentQualityReason>,
    ineligible: &mut bool,
) {
    let Some((reference, _)) = unique.first() else {
        return;
    };
    let reference_rate = reference.admitted_miniseed().effective_sample_rate_hz();
    let reference_epoch = reference.metadata().epoch();
    let mut physical_reference = None;
    for (record, _) in unique {
        let source = canonical_source(record).to_owned();
        let epoch = record.metadata().epoch();
        if !same_position(reference_epoch, epoch) {
            reasons.push(ComponentQualityReason::ComponentPositionMismatch {
                canonical_source: source.clone(),
            });
            *ineligible = true;
        }
        let rate = record.admitted_miniseed().effective_sample_rate_hz();
        if !sample_rates_match(reference_rate, rate) {
            reasons.push(ComponentQualityReason::SampleRateMismatch {
                canonical_source: source.clone(),
                reference_hz: reference_rate,
                observed_hz: rate,
                maximum_relative_error: MAX_SAMPLE_RATE_RELATIVE_ERROR,
            });
            *ineligible = true;
        }
        // Record sample counts are deliberately *not* compared, and there is no
        // quality reason for a mismatch between them. They were a proxy for
        // "these components cover the same interval" back when a record was a
        // window, and real Steim2 channels never agree on them: the first three
        // records of CI.GSC..HN[ZNE] carry 452, 184 and 438 samples of the same
        // ground motion. What must agree is coverage of the window, and
        // `IncompleteSampleCoverage` checks that directly.
        match record.physical() {
            PhysicalSampleState::Available(samples) => {
                if let Some(reference_unit) = physical_reference {
                    if samples.unit() != reference_unit {
                        reasons.push(ComponentQualityReason::PhysicalUnitMismatch {
                            canonical_source: source,
                            reference: reference_unit,
                            observed: samples.unit(),
                        });
                        *ineligible = true;
                    }
                } else {
                    physical_reference = Some(samples.unit());
                }
            }
            PhysicalSampleState::Unavailable { reason } => {
                reasons.push(ComponentQualityReason::PhysicalUnavailable {
                    canonical_source: source,
                    detail: reason.clone(),
                });
                *ineligible = true;
            }
        }
    }
}

fn evaluate_continuity(
    components: &[ComponentRecordSummary],
    reasons: &mut Vec<ComponentQualityReason>,
    degraded: &mut bool,
) {
    for component in components {
        let source = component.normalization.canonical_source.clone();
        match component.sample_continuity {
            SampleContinuity::Gap { duration_nanos, .. } => {
                reasons.push(ComponentQualityReason::GapBeforeRecord {
                    canonical_source: source.clone(),
                    duration_nanos,
                });
                *degraded = true;
            }
            SampleContinuity::Overlap { duration_nanos, .. } => {
                reasons.push(ComponentQualityReason::OverlapBeforeRecord {
                    canonical_source: source.clone(),
                    duration_nanos,
                });
                *degraded = true;
            }
            // Within representable precision the stream is not degraded.
            SampleContinuity::ContiguousWithinPrecision { .. }
            | SampleContinuity::FirstObserved
            | SampleContinuity::Contiguous
            | SampleContinuity::ConflictingDuplicateSource => {}
        }
        if matches!(
            component.metadata_continuity,
            MetadataContinuity::EpochChanged { .. } | MetadataContinuity::SnapshotChanged { .. }
        ) {
            reasons.push(ComponentQualityReason::MetadataTransition {
                canonical_source: source.clone(),
            });
            *degraded = true;
        }
        if matches!(
            component.response_continuity,
            ResponseContinuity::Changed { .. }
        ) {
            reasons.push(ComponentQualityReason::ResponseTransition {
                canonical_source: source.clone(),
            });
            *degraded = true;
        }
        if let RateContinuity::Changed {
            previous_hz,
            current_hz,
        } = component.rate_continuity
        {
            reasons.push(ComponentQualityReason::SampleRateTransition {
                canonical_source: source.clone(),
                previous_hz,
                current_hz,
            });
            *degraded = true;
        }
        if let SessionContinuity::Changed {
            ref previous,
            ref current,
        } = component.session_continuity
            && component.verified_capture_handoff.is_none()
        {
            reasons.push(ComponentQualityReason::TransportSessionTransition {
                canonical_source: source,
                previous: previous.clone(),
                current: current.clone(),
            });
            *degraded = true;
        }
    }
}

/// Classifies one admitted StationXML dip under the component-assembly
/// tolerance used by production eligibility checks.
#[must_use]
pub fn classify_component_orientation(dip_degrees: f64) -> ComponentOrientationClass {
    if (dip_degrees.abs() - 90.0).abs() <= COMPONENT_ORIENTATION_TOLERANCE_DEGREES {
        ComponentOrientationClass::Vertical
    } else if dip_degrees.abs() <= COMPONENT_ORIENTATION_TOLERANCE_DEGREES {
        ComponentOrientationClass::Horizontal
    } else {
        ComponentOrientationClass::Oblique
    }
}

fn circular_difference(first: f64, second: f64) -> f64 {
    let difference = (first - second).abs();
    difference.min(360.0 - difference)
}

fn orthogonality_deviation_degrees(
    first_azimuth: f64,
    first_dip: f64,
    second_azimuth: f64,
    second_dip: f64,
) -> f64 {
    let first = orientation_vector(first_azimuth, first_dip);
    let second = orientation_vector(second_azimuth, second_dip);
    let dot = (first[0] * second[0] + first[1] * second[1] + first[2] * second[2])
        .abs()
        .clamp(0.0, 1.0);
    dot.asin().to_degrees()
}

fn orientation_vector(azimuth_degrees: f64, dip_degrees: f64) -> [f64; 3] {
    let azimuth = azimuth_degrees.to_radians();
    let dip = dip_degrees.to_radians();
    [
        dip.cos() * azimuth.cos(),
        dip.cos() * azimuth.sin(),
        dip.sin(),
    ]
}

fn same_position(
    first: &eew_ingest::AdmittedChannelEpoch,
    second: &eew_ingest::AdmittedChannelEpoch,
) -> bool {
    first.latitude_degrees().to_bits() == second.latitude_degrees().to_bits()
        && first.longitude_degrees().to_bits() == second.longitude_degrees().to_bits()
        && first.elevation_meters().to_bits() == second.elevation_meters().to_bits()
        && first.depth_meters().to_bits() == second.depth_meters().to_bits()
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use eew_capture::CaptureReceipt;
    use eew_domain::{
        EvidenceClass, RawRecordMetadata, RecordIdentity, RecordSequence, ServerReceiptTimestamp,
        SourceIdentity,
    };
    use eew_ingest::{
        MiniSeedLimits, StationXmlLimits, StationXmlSnapshotProvenance, admit_miniseed,
        admit_stationxml,
    };
    use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};

    use super::*;
    use crate::normalization::normalize_admitted_waveform;

    #[derive(Clone, Copy)]
    struct ChannelSpec {
        code: &'static str,
        azimuth: f64,
        dip: f64,
        sample_rate_hz: f64,
        input_unit: &'static str,
    }

    fn snapshot(
        station: &str,
        label: &str,
        channels: &[ChannelSpec],
    ) -> Result<eew_ingest::AdmittedStationXmlSnapshot, Box<dyn Error>> {
        let channel_xml = channels
            .iter()
            .map(|channel| {
                format!(
                    r#"<Channel code="{}" locationCode="00" startDate="2026-08-14T01:02:03Z">
  <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
  <Depth>1</Depth><Azimuth>{}</Azimuth><Dip>{}</Dip>
  <SampleRate>{}</SampleRate>
  <Response><InstrumentSensitivity><Value>2000</Value><Frequency>1</Frequency>
    <InputUnits><Name>{}</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
  </InstrumentSensitivity></Response>
</Channel>"#,
                    channel.code,
                    channel.azimuth,
                    channel.dip,
                    channel.sample_rate_hz,
                    channel.input_unit
                )
            })
            .collect::<Vec<_>>()
            .join("");
        let document = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>{label}</Source><Created>2026-08-14T02:00:00Z</Created>
  <Network code="XF" startDate="2020-01-01T00:00:00Z">
    <Station code="{station}" startDate="2020-01-01T00:00:00Z">
      <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
      <Site><Name>Fixture</Name></Site>{channel_xml}
    </Station>
  </Network>
</FDSNStationXML>"#
        );
        let provenance = StationXmlSnapshotProvenance::new(
            ProviderId::new("metadata-provider")?,
            EndpointId::new("metadata-endpoint")?,
            TransportSessionId::new(format!("metadata-{label}"))?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
            format!("https://metadata.invalid/{label}.xml"),
        )?;
        Ok(admit_stationxml(
            document.as_bytes(),
            provenance,
            StationXmlLimits::default(),
        )?)
    }

    #[allow(clippy::too_many_arguments)]
    fn normalized_record(
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        station: &str,
        channel: &str,
        start_nanosecond: u32,
        sample_rate_hz: f64,
        samples: Vec<i32>,
        sequence: u64,
        session: &str,
    ) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
        normalized_record_in_second(
            metadata,
            station,
            channel,
            3,
            start_nanosecond,
            sample_rate_hz,
            samples,
            sequence,
            session,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn normalized_record_in_second(
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        station: &str,
        channel: &str,
        second: u8,
        start_nanosecond: u32,
        sample_rate_hz: f64,
        samples: Vec<i32>,
        sequence: u64,
        session: &str,
    ) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
        normalized_record_with_samples_in_second(
            metadata,
            station,
            channel,
            second,
            start_nanosecond,
            sample_rate_hz,
            EncodingFormat::Int32,
            Samples::Int(samples),
            sequence,
            session,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn normalized_record_with_samples_in_second(
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        station: &str,
        channel: &str,
        second: u8,
        start_nanosecond: u32,
        sample_rate_hz: f64,
        encoding: EncodingFormat,
        samples: Samples,
        sequence: u64,
        session: &str,
    ) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
        let bytes = encode(
            &MseedRecord::new_v3()
                .with_nslc("XF", station, "00", channel)
                .with_start_time(NanoTime {
                    year: 2026,
                    day: 226,
                    hour: 1,
                    minute: 2,
                    second,
                    nanosecond: start_nanosecond,
                })
                .with_sample_rate(sample_rate_hz)
                .with_encoding(encoding)
                .with_samples(samples),
        )?;
        let admitted = admit_miniseed(&bytes, MiniSeedLimits::default())?;
        let subscription = format!("SEEDLINK:XF_{station}:00HH?.D");
        let raw_transport = RawRecordMetadata::new(
            RecordIdentity::new(
                ProviderId::new("waveform-provider")?,
                EndpointId::new("waveform-endpoint")?,
                TransportSessionId::new(session)?,
                SourceIdentity::new(&subscription, &subscription)?,
                RecordSequence::new(sequence)?,
            ),
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                1_786_669_324_000_000_000 + i64::try_from(sequence)?,
            )?),
            MonotonicTimestamp::from_nanos(sequence),
            EvidenceClass::SyntheticFaultInjection,
        );
        let receipt = CaptureReceipt {
            result_schema_version: "eew.capture.result/1",
            evidence_class: "synthetic_fault_injection",
            record_id: format!("{sequence:064x}"),
            chunk_id: format!("{:064x}", sequence + 10_000),
            payload_sha256: format!("{:064x}", sequence + 20_000),
            manifest_sha256: format!("{:064x}", sequence + 30_000),
            chunk_file: format!("{sequence}.eewc"),
            manifest_file: format!("{sequence}.eewm.json"),
            payload_size_bytes: u64::try_from(bytes.len())?,
        };
        Ok(Arc::new(normalize_admitted_waveform(
            admitted,
            raw_transport,
            receipt,
            &[metadata],
        )?))
    }

    fn zne_specs() -> [ChannelSpec; 3] {
        [
            ChannelSpec {
                code: "HHZ",
                azimuth: 0.0,
                dip: -90.0,
                sample_rate_hz: 100.0,
                input_unit: "M/S",
            },
            ChannelSpec {
                code: "HHN",
                azimuth: 0.0,
                dip: 0.0,
                sample_rate_hz: 100.0,
                input_unit: "M/S",
            },
            ChannelSpec {
                code: "HHE",
                azimuth: 90.0,
                dip: 0.0,
                sample_rate_hz: 100.0,
                input_unit: "M/S",
            },
        ]
    }

    fn epoch_transition_snapshot() -> Result<eew_ingest::AdmittedStationXmlSnapshot, Box<dyn Error>>
    {
        let channel_xml = zne_specs()
            .iter()
            .flat_map(|channel| {
                [
                    // The epoch boundary sits on a window boundary. A record now
                    // spans a whole window, and normalization requires exactly
                    // one epoch per record, so a boundary inside a window would
                    // make every record straddling it unadmittable rather than
                    // showing the transition this test is about.
                    ("2026-08-14T01:02:03Z", Some("2026-08-14T01:02:04Z")),
                    ("2026-08-14T01:02:04Z", None),
                ]
                .into_iter()
                .map(move |(start, end)| {
                    let end =
                        end.map_or_else(String::new, |value| format!(r#" endDate="{value}""#));
                    format!(
                        r#"<Channel code="{}" locationCode="00" startDate="{start}"{end}>
  <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
  <Depth>1</Depth><Azimuth>{}</Azimuth><Dip>{}</Dip>
  <SampleRate>{}</SampleRate>
  <Response><InstrumentSensitivity><Value>2000</Value><Frequency>1</Frequency>
    <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
  </InstrumentSensitivity></Response>
</Channel>"#,
                        channel.code, channel.azimuth, channel.dip, channel.sample_rate_hz
                    )
                })
            })
            .collect::<Vec<_>>()
            .join("");
        let document = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>epoch-transition</Source><Created>2026-08-14T02:00:00Z</Created>
  <Network code="XF" startDate="2020-01-01T00:00:00Z">
    <Station code="DIF01" startDate="2020-01-01T00:00:00Z">
      <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
      <Site><Name>Fixture</Name></Site>{channel_xml}
    </Station>
  </Network>
</FDSNStationXML>"#
        );
        let provenance = StationXmlSnapshotProvenance::new(
            ProviderId::new("metadata-provider")?,
            EndpointId::new("metadata-endpoint")?,
            TransportSessionId::new("metadata-epoch-transition")?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
            "https://metadata.invalid/epoch-transition.xml",
        )?;
        Ok(admit_stationxml(
            document.as_bytes(),
            provenance,
            StationXmlLimits::default(),
        )?)
    }

    fn within_window_transition_snapshot(
        station: &str,
        second_rate_hz: f64,
        second_sensitivity: f64,
    ) -> Result<eew_ingest::AdmittedStationXmlSnapshot, Box<dyn Error>> {
        let channel_xml = zne_specs()
            .iter()
            .flat_map(|channel| {
                [
                    (
                        "2026-08-14T01:02:03Z",
                        Some("2026-08-14T01:02:03.500000000Z"),
                        100.0,
                        2_000.0,
                    ),
                    (
                        "2026-08-14T01:02:03.500000000Z",
                        None,
                        second_rate_hz,
                        second_sensitivity,
                    ),
                ]
                .into_iter()
                .map(move |(start, end, rate, sensitivity)| {
                    let end =
                        end.map_or_else(String::new, |value| format!(r#" endDate="{value}""#));
                    format!(
                        r#"<Channel code="{}" locationCode="00" startDate="{start}"{end}>
  <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
  <Depth>1</Depth><Azimuth>{}</Azimuth><Dip>{}</Dip>
  <SampleRate>{rate}</SampleRate>
  <Response><InstrumentSensitivity><Value>{sensitivity}</Value><Frequency>1</Frequency>
    <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
  </InstrumentSensitivity></Response>
</Channel>"#,
                        channel.code, channel.azimuth, channel.dip
                    )
                })
            })
            .collect::<Vec<_>>()
            .join("");
        let label = format!("within-window-{station}");
        let document = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>{label}</Source><Created>2026-08-14T02:00:00Z</Created>
  <Network code="XF" startDate="2020-01-01T00:00:00Z">
    <Station code="{station}" startDate="2020-01-01T00:00:00Z">
      <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
      <Site><Name>Fixture</Name></Site>{channel_xml}
    </Station>
  </Network>
</FDSNStationXML>"#
        );
        let provenance = StationXmlSnapshotProvenance::new(
            ProviderId::new("metadata-provider")?,
            EndpointId::new("metadata-endpoint")?,
            TransportSessionId::new(format!("metadata-{label}"))?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
            format!("https://metadata.invalid/{label}.xml"),
        )?;
        Ok(admit_stationxml(
            document.as_bytes(),
            provenance,
            StationXmlLimits::default(),
        )?)
    }

    fn standard_config(
        max_pending_records: usize,
    ) -> Result<ComponentAssemblyConfig, ComponentAssemblyError> {
        ComponentAssemblyConfig::new(250, max_pending_records, 64, 16, 8, 24, 32)
    }

    /// Samples that exactly fill one window at 100 Hz.
    ///
    /// A window is one second (ADR-0034 decision 2), so a channel covers it
    /// with exactly `samples_per_window` samples starting on a window
    /// boundary. Fixtures below that size cover part of a window, and partial
    /// coverage is not coverage.
    fn window_samples() -> Vec<i32> {
        (0..100)
            .map(|index| if index % 2 == 0 { index } else { -index })
            .collect()
    }

    /// A three-component group in a chosen second.
    ///
    /// Windows are one second on the sample grid (ADR-0034), so a test that
    /// needs two *windows* must move the second. Varying only the nanosecond
    /// field keeps every record inside one window, which is correct and is what
    /// the record-boundary design could not express.
    fn group_records_in_second(
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        station: &str,
        second: u8,
        start_nanosecond: u32,
        sequence_base: u64,
        session: &str,
    ) -> Result<Vec<Arc<NormalizedWaveformRecord>>, Box<dyn Error>> {
        ["HHZ", "HHN", "HHE"]
            .into_iter()
            .enumerate()
            .map(|(index, channel)| {
                normalized_record_in_second(
                    metadata,
                    station,
                    channel,
                    second,
                    start_nanosecond,
                    100.0,
                    window_samples(),
                    sequence_base + u64::try_from(index)?,
                    session,
                )
            })
            .collect()
    }

    fn group_records(
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        station: &str,
        start_nanosecond: u32,
        sequence_base: u64,
        session: &str,
    ) -> Result<Vec<Arc<NormalizedWaveformRecord>>, Box<dyn Error>> {
        ["HHZ", "HHN", "HHE"]
            .into_iter()
            .enumerate()
            .map(|(index, channel)| {
                normalized_record(
                    metadata,
                    station,
                    channel,
                    start_nanosecond,
                    100.0,
                    window_samples(),
                    sequence_base + u64::try_from(index)?,
                    session,
                )
            })
            .collect()
    }

    fn ingest_all(
        assembler: &mut ComponentAssembler,
        records: &[Arc<NormalizedWaveformRecord>],
        first_observed_nanos: u64,
    ) -> Result<Vec<AssembledComponentWindow>, ComponentAssemblyError> {
        let mut emitted = Vec::new();
        for (index, record) in records.iter().enumerate() {
            let offset =
                u64::try_from(index).map_err(|_| ComponentAssemblyError::PendingStateInvariant)?;
            emitted.extend(
                assembler
                    .ingest(
                        record,
                        MonotonicTimestamp::from_nanos(first_observed_nanos + offset),
                    )?
                    .into_emitted(),
            );
        }
        Ok(emitted)
    }

    #[test]
    fn complete_zne_waits_for_deadline_and_retains_records_without_values_in_summary()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("DIF01", "zne", &zne_specs())?;
        let records = group_records(&metadata, "DIF01", 0, 10, "session-a")?;
        let mut assembler = ComponentAssembler::new(standard_config(12)?);
        let mut emitted = ingest_all(&mut assembler, &records, 1_000)?;
        assert!(emitted.is_empty());
        assert!(
            assembler
                .advance_to(MonotonicTimestamp::from_nanos(1_249))?
                .is_empty()
        );
        emitted = assembler.advance_to(MonotonicTimestamp::from_nanos(1_250))?;
        assert_eq!(emitted.len(), 1);
        let window = &emitted[0];
        assert_eq!(window.records().len(), 3);
        assert_eq!(window.summary().eligibility, ComponentEligibility::Eligible);
        assert!(window.summary().quality_reasons.is_empty());
        assert_eq!(
            window
                .records()
                .iter()
                .map(|record| canonical_source(record))
                .collect::<Vec<_>>(),
            [
                "FDSN:XF_DIF01_00_H_H_E",
                "FDSN:XF_DIF01_00_H_H_N",
                "FDSN:XF_DIF01_00_H_H_Z",
            ]
        );
        assert!(
            window
                .records()
                .iter()
                .all(|record| record.original_samples().len() == 100),
            "a fixture record now fills a whole window"
        );
        let first = serde_json::to_vec(window.summary())?;
        assert_eq!(first, serde_json::to_vec(window.summary())?);
        let text = std::str::from_utf8(&first)?;
        assert!(!text.contains(r#""values""#));
        assert!(!text.contains("[0,-1,2,-3]"));
        assert!(!window.summary().sample_values_displayed);
        Ok(())
    }

    #[test]
    fn rotated_numeric_horizontals_use_metadata_geometry() -> Result<(), Box<dyn Error>> {
        let specs = [
            ChannelSpec {
                code: "HHZ",
                azimuth: 0.0,
                dip: -90.0,
                sample_rate_hz: 100.0,
                input_unit: "M/S",
            },
            ChannelSpec {
                code: "HH1",
                azimuth: 30.0,
                dip: 0.0,
                sample_rate_hz: 100.0,
                input_unit: "M/S",
            },
            ChannelSpec {
                code: "HH2",
                azimuth: 120.0,
                dip: 0.0,
                sample_rate_hz: 100.0,
                input_unit: "M/S",
            },
        ];
        let metadata = snapshot("DIF01", "rotated", &specs)?;
        let mut records = Vec::new();
        for (index, channel) in ["HH2", "HHZ", "HH1"].into_iter().enumerate() {
            records.push(normalized_record(
                &metadata,
                "DIF01",
                channel,
                0,
                100.0,
                // A complete window: the test asserts eligibility, which now
                // requires every component to cover every sample.
                window_samples(),
                30 + u64::try_from(index)?,
                "session-a",
            )?);
        }
        let mut assembler = ComponentAssembler::new(standard_config(12)?);
        assert!(ingest_all(&mut assembler, &records, 0)?.is_empty());
        let emitted = assembler.finish()?;
        assert_eq!(
            emitted[0].summary().eligibility,
            ComponentEligibility::Eligible
        );
        assert!(emitted[0].summary().quality_reasons.is_empty());
        Ok(())
    }

    #[test]
    fn missing_station_does_not_block_an_unrelated_complete_station() -> Result<(), Box<dyn Error>>
    {
        let first_metadata = snapshot("DIF01", "first", &zne_specs())?;
        let second_metadata = snapshot("DIF02", "second", &zne_specs())?;
        let lone = normalized_record(
            &first_metadata,
            "DIF01",
            "HHZ",
            0,
            100.0,
            // Covers its window completely; what makes this station incomplete
            // is that only one component reached it, which is the point.
            window_samples(),
            40,
            "session-a",
        )?;
        let complete = group_records(&second_metadata, "DIF02", 0, 50, "session-a")?;
        let mut assembler = ComponentAssembler::new(standard_config(12)?);
        assert!(
            assembler
                .ingest(&lone, MonotonicTimestamp::from_nanos(0))?
                .emitted()
                .is_empty()
        );
        assert!(ingest_all(&mut assembler, &complete, 1)?.is_empty());
        let emitted = assembler.advance_to(MonotonicTimestamp::from_nanos(251))?;
        assert_eq!(emitted.len(), 2);
        let incomplete = emitted
            .iter()
            .find(|window| window.summary().group.station() == "DIF01")
            .ok_or("missing incomplete station")?;
        let complete = emitted
            .iter()
            .find(|window| window.summary().group.station() == "DIF02")
            .ok_or("missing complete station")?;
        assert_eq!(
            incomplete.summary().eligibility,
            ComponentEligibility::Ineligible
        );
        assert_eq!(
            complete.summary().eligibility,
            ComponentEligibility::Eligible
        );
        Ok(())
    }

    #[test]
    fn declared_triplet_requires_three_separate_exact_tilings_before_early_release()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("TRIPL", "triplet", &zne_specs())?;
        let group = group_records_in_second(&metadata, "TRIPL", 3, 0, 10, "a")?;
        let sources: [String; 3] = std::array::from_fn(|i| canonical_source(&group[i]).to_owned());
        let triplet = DeclaredComponentTriplet::new(sources.clone())?;
        assert!(
            DeclaredComponentTriplet::new([
                sources[0].clone(),
                sources[1].clone(),
                sources[0].clone()
            ])
            .is_err()
        );
        assert!(
            DeclaredComponentTriplet::new([
                sources[0].clone(),
                sources[1].clone(),
                sources[2].replace("TRIPL", "WRONG")
            ])
            .is_err()
        );
        let mut assembler = ComponentAssembler::with_release_policy(
            standard_config(16)?,
            ComponentReleasePolicy::DeclaredTriplet {
                triplet,
                release: TripletRelease::CompleteTripletOrDeadline,
            },
        );
        let t = MonotonicTimestamp::from_nanos;
        for (record, time) in group.iter().take(2).zip([0, 1]) {
            assert!(assembler.ingest(record, t(time))?.into_emitted().is_empty());
        }
        let last_channel = group[2].admitted_miniseed().source().channel();
        let half = |ns, n, seq| {
            normalized_record(
                &metadata,
                "TRIPL",
                last_channel,
                ns,
                100.0,
                vec![1; n],
                seq,
                "a",
            )
        };
        assert!(
            assembler
                .ingest(&half(0, 50, 14)?, t(2))?
                .into_emitted()
                .is_empty()
        );
        let windows = assembler
            .ingest(&half(500_000_000, 50, 15)?, t(3))?
            .into_emitted();
        assert_eq!(windows.len(), 1);
        assert_eq!(
            windows[0].summary().emission_reason,
            ComponentEmissionReason::CompleteTripletCoverage
        );
        assert!(
            windows[0]
                .channels()
                .iter()
                .all(|channel| channel.covered_samples() == 100)
        );
        let other_meta = snapshot("OTHER", "other", &zne_specs())?;
        let other = group_records_in_second(&other_meta, "OTHER", 4, 0, 20, "a")?;
        assert_eq!(
            assembler.ingest(&other[0], t(4))?.observation().disposition,
            ComponentInputDisposition::OutsideDeclaredTriplet
        );
        assert_eq!(assembler.statistics().outside_declared_triplet, 1);
        let next = group_records_in_second(&metadata, "TRIPL", 4, 0, 30, "a")?;
        assembler.ingest(&next[0], t(5))?;
        assembler.ingest(&next[1], t(6))?;
        assert!(assembler.advance_to(t(254))?.is_empty());
        assert_eq!(
            assembler.advance_to(t(255))?[0].summary().emission_reason,
            ComponentEmissionReason::Deadline
        );
        assert!(matches!(
            assembler
                .ingest(&next[2], t(256))?
                .observation()
                .disposition,
            ComponentInputDisposition::Late { .. }
        ));
        Ok(())
    }

    #[test]
    fn long_declared_triplet_releases_on_coverage_and_expires_at_its_bound()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("LONG", "long-triplet", &zne_specs())?;
        let records = group_records_in_second(&metadata, "LONG", 3, 0, 1, "a")?;
        let triplet = DeclaredComponentTriplet::new(std::array::from_fn(|index| {
            canonical_source(&records[index]).to_owned()
        }))?;
        let release = TripletRelease::CompleteTripletOrDeadline;
        let policy = ComponentReleasePolicy::DeclaredTriplet {
            triplet: triplet.clone(),
            release,
        };
        let base = standard_config(16)?;
        let wait = release.maximum_wait_nanos();
        assert!(ComponentAssembler::with_coverage_wait(base, policy.clone(), wait + 1).is_err());
        assert!(
            ComponentAssembler::with_coverage_wait(
                base,
                ComponentReleasePolicy::DeclaredTriplet {
                    triplet,
                    release: TripletRelease::Deadline,
                },
                wait
            )
            .is_err()
        );
        let startup = TripletRelease::STARTUP_WAIT_NANOS;
        assert!(startup < wait);
        let t = MonotonicTimestamp::from_nanos;
        // A window opened before the third component has been admitted waits
        // only for the start-up bound.
        let mut starting = ComponentAssembler::with_coverage_wait(base, policy.clone(), wait)?;
        starting.ingest(&records[0], t(0))?;
        starting.ingest(&records[1], t(10))?;
        assert!(starting.advance_to(t(startup - 1))?.is_empty());
        let short = starting.advance_to(t(startup))?;
        assert_eq!(short.len(), 1);
        assert_eq!(
            short[0].summary().emission_reason,
            ComponentEmissionReason::Deadline
        );
        assert_eq!(short[0].summary().deadline, Some(t(startup)));

        let mut assembler = ComponentAssembler::with_coverage_wait(base, policy, wait)?;
        assembler.ingest(&records[0], t(0))?;
        assembler.ingest(&records[1], t(10))?;
        assert!(assembler.advance_to(t(7_000_000_000))?.is_empty());
        let complete = assembler
            .ingest(&records[2], t(7_430_000_000))?
            .into_emitted();
        assert_eq!(complete.len(), 1);
        assert_eq!(
            complete[0].summary().emission_reason,
            ComponentEmissionReason::CompleteTripletCoverage
        );
        assert_eq!(complete[0].summary().deadline, Some(t(startup)));
        // Once all three components have been admitted, a new window waits
        // for the full bound.
        assert!(
            complete[0]
                .channels()
                .iter()
                .all(|channel| channel.covered_samples() == 100)
        );
        let next = group_records_in_second(&metadata, "LONG", 4, 0, 4, "a")?;
        assembler.ingest(&next[0], t(wait))?;
        assert!(assembler.advance_to(t(2 * wait - 1))?.is_empty());
        let expired = assembler.advance_to(t(2 * wait))?;
        assert_eq!(expired.len(), 1);
        assert_eq!(
            expired[0].summary().emission_reason,
            ComponentEmissionReason::Deadline
        );
        assert!(matches!(
            assembler
                .ingest(&next[1], t(2 * wait))?
                .observation()
                .disposition,
            ComponentInputDisposition::Late { .. }
        ));
        Ok(())
    }

    #[test]
    fn precision_aligned_release_requires_unique_continuous_triplet_coverage()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("PREC1", "precision-aligned-triplet", &zne_specs())?;
        let record = |channel, phase, samples, sequence| {
            normalized_record(
                &metadata,
                "PREC1",
                channel,
                phase,
                100.0,
                (0..samples).collect(),
                sequence,
                "a",
            )
        };
        let records = [
            record("HHZ", 0, 100, 1)?,
            record("HHE", 0, 100, 2)?,
            record("HHN", 0, 50, 3)?,
        ];
        let triplet = DeclaredComponentTriplet::new(std::array::from_fn(|i| {
            canonical_source(&records[i]).to_owned()
        }))?;
        let t = MonotonicTimestamp::from_nanos;
        let cases = [
            (
                TripletRelease::CompleteTripletOrDeadline,
                500_000_002,
                50,
                false,
            ),
            (
                TripletRelease::PrecisionAlignedTripletOrDeadline,
                500_000_002,
                50,
                true,
            ),
            (
                TripletRelease::PrecisionAlignedTripletOrDeadline,
                500_000_004,
                50,
                false,
            ),
            (
                TripletRelease::PrecisionAlignedTripletOrDeadline,
                510_000_002,
                49,
                false,
            ),
            (
                TripletRelease::PrecisionAlignedTripletOrDeadline,
                490_000_002,
                51,
                false,
            ),
        ];
        let mut exact_result = None;
        for (release, second_start, count, early) in cases {
            let mut assembler = ComponentAssembler::with_coverage_wait(
                standard_config(16)?,
                ComponentReleasePolicy::DeclaredTriplet {
                    triplet: triplet.clone(),
                    release,
                },
                5_000_000_000,
            )?;
            for (sequence, record) in [2, 0, 1].into_iter().map(|i| &records[i]).enumerate() {
                assert!(
                    assembler
                        .ingest(record, t(u64::try_from(sequence)?))?
                        .emitted()
                        .is_empty()
                );
            }
            let complete = assembler
                .ingest(&record("HHN", second_start, count, 4)?, t(3))?
                .into_emitted();
            let windows = if early {
                complete
            } else {
                assert!(complete.is_empty());
                assembler.advance_to(t(5_000_000_000))?
            };
            assert_eq!(windows.len(), 1);
            let observed = &windows[0];
            assert_eq!(
                observed.summary().emission_reason,
                if early {
                    ComponentEmissionReason::CompleteTripletCoverage
                } else {
                    ComponentEmissionReason::Deadline
                }
            );
            let science = observed
                .channels()
                .iter()
                .map(|channel| (channel.processing().clone(), channel.original_values()))
                .collect::<Vec<_>>();
            if release == TripletRelease::CompleteTripletOrDeadline {
                exact_result = Some(science);
            } else if early {
                assert_eq!(
                    science,
                    *exact_result.as_ref().ok_or("original deadline baseline")?
                );
                assert!(
                    observed
                        .channels()
                        .iter()
                        .all(|c| c.continuous_processing_eligible())
                );
            }
        }
        Ok(())
    }

    #[test]
    fn precision_aligned_single_channel_releases_only_unique_continuous_coverage()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("PRECV", "precision-aligned-vertical", &zne_specs())?;
        let record = |start, values, sequence| {
            normalized_record(
                &metadata, "PRECV", "HHZ", start, 100.0, values, sequence, "a",
            )
        };
        let first = record(0, (0..50).collect(), 1)?;
        let source = canonical_source(&first).to_owned();
        let config = standard_config(16)?;
        let wait = ComponentAssembler::MAX_SINGLE_CHANNEL_COVERAGE_WAIT_NANOS;
        let t = MonotonicTimestamp::from_nanos;
        let second = record(500_000_002, (50..100).collect(), 2)?;
        let mut exact =
            ComponentAssembler::with_single_channel_coverage_wait(config, source.clone(), wait)?;
        assert!(exact.ingest(&first, t(0))?.emitted().is_empty());
        assert!(exact.ingest(&second, t(1))?.emitted().is_empty());
        let baseline = exact.advance_to(t(wait))?;
        assert_eq!(baseline.len(), 1);

        for (second_start, count, early) in [
            (500_000_002, 50, true),
            (500_000_004, 50, false),
            (510_000_002, 49, false),
            (490_000_002, 51, false),
        ] {
            let mut control =
                ComponentAssembler::with_precision_aligned_single_channel_coverage_wait(
                    config,
                    source.clone(),
                    wait,
                )?;
            assert!(control.ingest(&first, t(0))?.emitted().is_empty());
            assert!(control.advance_to(t(1))?.is_empty());
            let second = record(second_start, (50..50 + count).collect(), 2)?;
            let windows = control.ingest(&second, t(2))?.into_emitted();
            if early {
                assert_eq!(windows.len(), 1);
                let window = &windows[0];
                assert_eq!(window.summary().deadline, Some(t(wait)));
                assert_eq!(
                    window.summary().emission_reason,
                    ComponentEmissionReason::CompleteChannelCoverage
                );
                assert_eq!(window.channels(), baseline[0].channels());
                assert_eq!(
                    window.channels()[0].original_values(),
                    baseline[0].channels()[0].original_values()
                );
                assert!(control.advance_to(t(wait))?.is_empty());
            } else {
                assert!(windows.is_empty());
                let expired = control.advance_to(t(wait))?;
                assert_eq!(expired.len(), 1);
                assert_eq!(
                    expired[0].summary().emission_reason,
                    ComponentEmissionReason::Deadline
                );
            }
        }
        Ok(())
    }

    #[test]
    fn precision_aligned_single_channel_keeps_earlier_partial_window_in_order()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("PRGAP", "precision-aligned-ordered", &zne_specs())?;
        let record = |second, nanos, count, sequence| {
            normalized_record_in_second(
                &metadata,
                "PRGAP",
                "HHZ",
                second,
                nanos,
                100.0,
                vec![1; count],
                sequence,
                "a",
            )
        };
        let first = record(3, 0, 50, 1)?;
        let wait = ComponentAssembler::MAX_SINGLE_CHANNEL_COVERAGE_WAIT_NANOS;
        let t = MonotonicTimestamp::from_nanos;
        let mut control = ComponentAssembler::with_precision_aligned_single_channel_coverage_wait(
            standard_config(16)?,
            canonical_source(&first).to_owned(),
            wait,
        )?;
        assert!(control.ingest(&first, t(0))?.emitted().is_empty());
        assert!(
            control
                .ingest(&record(4, 0, 50, 2)?, t(1))?
                .emitted()
                .is_empty()
        );
        assert!(
            control
                .ingest(&record(4, 500_000_002, 50, 3)?, t(2))?
                .emitted()
                .is_empty()
        );
        assert!(control.advance_to(t(wait - 1))?.is_empty());
        let windows = control.advance_to(t(wait))?;
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].channels()[0].covered_samples(), 50);
        assert_eq!(
            windows[0].summary().emission_reason,
            ComponentEmissionReason::Deadline
        );
        assert_eq!(windows[1].channels()[0].covered_samples(), 100);
        assert_eq!(
            windows[1].summary().emission_reason,
            ComponentEmissionReason::CompleteChannelCoverage
        );
        let late = control.ingest(&record(3, 500_000_000, 50, 4)?, t(wait + 1))?;
        assert!(matches!(
            late.observation().disposition,
            ComponentInputDisposition::Late { .. }
        ));
        assert!(late.emitted().is_empty());
        Ok(())
    }

    #[test]
    fn extended_single_channel_wait_keeps_split_packet_samples_until_coverage_or_deadline()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("LONG", "long-channel", &zne_specs())?;
        let record = |second, nanos, samples, sequence| {
            normalized_record_in_second(
                &metadata,
                "LONG",
                "HHZ",
                second,
                nanos,
                100.0,
                vec![1; samples],
                sequence,
                "a",
            )
        };
        let first = record(3, 0, 50, 1)?;
        let source = canonical_source(&first).to_owned();
        let base = standard_config(16)?;
        let wait = ComponentAssembler::MAX_SINGLE_CHANNEL_COVERAGE_WAIT_NANOS;
        assert!(base.with_reorder_window_nanos(wait).is_err());
        assert!(
            ComponentAssembler::with_single_channel_coverage_wait(base, source.clone(), wait + 1)
                .is_err()
        );
        let mut assembler =
            ComponentAssembler::with_single_channel_coverage_wait(base, source, wait)?;
        let t = MonotonicTimestamp::from_nanos;
        assert!(assembler.ingest(&first, t(0))?.into_emitted().is_empty());
        assert!(assembler.advance_to(t(5_000_000_000))?.is_empty());
        let last_arrival = 6_160_000_000;
        let joined = assembler.ingest(&record(3, 500_000_000, 150, 2)?, t(last_arrival))?;
        assert!(joined.observation().closed_prefix.is_none());
        let complete = joined.into_emitted();
        assert_eq!(complete.len(), 2);
        for (window, first_observation) in complete.iter().zip([0, last_arrival]) {
            assert_eq!(window.channels()[0].covered_samples(), 100);
            assert_eq!(
                window.summary().emission_reason,
                ComponentEmissionReason::CompleteChannelCoverage
            );
            assert_eq!(window.summary().deadline, Some(t(first_observation + wait)));
        }

        let pending_at = last_arrival + 1;
        assembler.ingest(&record(5, 0, 50, 3)?, t(pending_at))?;
        assert!(assembler.advance_to(t(pending_at + wait - 1))?.is_empty());
        let expired = assembler.advance_to(t(pending_at + wait))?;
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].channels()[0].covered_samples(), 50);
        assert_eq!(
            expired[0].summary().emission_reason,
            ComponentEmissionReason::Deadline
        );
        let late = assembler.ingest(&record(5, 500_000_000, 50, 4)?, t(pending_at + wait))?;
        assert!(matches!(
            late.observation().disposition,
            ComponentInputDisposition::Late { .. }
        ));
        assert!(late.into_emitted().is_empty());
        Ok(())
    }

    #[test]
    fn complete_channel_releases_exact_tiles_and_preserves_deadlines_and_closed_time()
    -> Result<(), Box<dyn Error>> {
        let meta = snapshot("TILE", "tile", &zne_specs())?;
        let record = |sec, ns, n, seq| {
            normalized_record_in_second(&meta, "TILE", "HHZ", sec, ns, 100.0, vec![1; n], seq, "a")
        };
        let lower = record(3, 0, 50, 1)?;
        let source = canonical_source(&lower).to_owned();
        let policy = ComponentReleasePolicy::CompleteChannelOrDeadline {
            canonical_source: source.clone(),
        };
        let mut assembler =
            ComponentAssembler::with_release_policy(standard_config(16)?, policy.clone());
        let t = MonotonicTimestamp::from_nanos;
        assert!(assembler.ingest(&lower, t(0))?.into_emitted().is_empty());
        // Complete newer coverage must wait for the known older incomplete head.
        assert!(
            assembler
                .ingest(&record(4, 0, 100, 2)?, t(1))?
                .into_emitted()
                .is_empty()
        );
        let early = assembler
            .ingest(&record(3, 500_000_000, 50, 3)?, t(2))?
            .into_emitted();
        assert_eq!(early.len(), 2);
        for (window, first_at) in early.iter().zip([0, 1]) {
            assert_eq!(
                window.summary().emission_reason,
                ComponentEmissionReason::CompleteChannelCoverage
            );
            assert_eq!(window.summary().deadline, Some(t(first_at + 250)));
            assert_eq!(window.channels()[0].covered_samples(), 100);
        }
        assert!(early[0].summary().record_start_utc < early[1].summary().record_start_utc);
        let other_meta = snapshot("TILE", "tile-new-metadata", &zne_specs())?;
        let old = normalized_record_in_second(
            &other_meta,
            "TILE",
            "HHZ",
            3,
            0,
            100.0,
            window_samples(),
            4,
            "a",
        )?;
        assert!(matches!(
            assembler.ingest(&old, t(3))?.observation().disposition,
            ComponentInputDisposition::Late { .. }
        ));
        let wrong = normalized_record(&meta, "TILE", "HHN", 0, 100.0, window_samples(), 5, "a")?;
        assert!(matches!(
            assembler.ingest(&wrong, t(999)),
            Err(ComponentAssemblyError::InvalidConfig { .. })
        ));
        // The wrong source did not advance the owner clock.
        assert!(assembler.advance_to(t(4))?.is_empty());

        // The newer window expires first. Close its older blocker with its actual reason.
        let mut other =
            ComponentAssembler::with_release_policy(standard_config(16)?, policy.clone());
        other.ingest(&record(5, 0, 50, 6)?, t(0))?;
        other.ingest(&record(4, 0, 50, 7)?, t(100))?;
        assert!(other.advance_to(t(249))?.is_empty());
        let expired = other.advance_to(t(250))?;
        assert_eq!(expired.len(), 2);
        assert_eq!(
            expired[0].summary().emission_reason,
            ComponentEmissionReason::PrecedingExpiredWindow
        );
        assert_eq!(expired[0].summary().deadline, Some(t(350)));
        assert_eq!(
            expired[1].summary().emission_reason,
            ComponentEmissionReason::Deadline
        );
        assert!(matches!(
            other
                .ingest(&record(5, 500_000_000, 50, 8)?, t(250))?
                .observation()
                .disposition,
            ComponentInputDisposition::Late { .. }
        ));

        // Equal counts cannot establish complete coverage across overlaps or a grid change.
        for (ns, samples) in [(490_000_000, 51), (500_002_000, 50)] {
            let mut mixed =
                ComponentAssembler::with_release_policy(standard_config(16)?, policy.clone());
            mixed.ingest(&lower, t(0))?;
            assert!(
                mixed
                    .ingest(&record(3, ns, samples, 9)?, t(10))?
                    .into_emitted()
                    .is_empty()
            );
            let final_window = mixed.finish()?;
            assert_eq!(final_window.len(), 1);
            assert_eq!(
                final_window[0].summary().emission_reason,
                ComponentEmissionReason::FinalFlush
            );
        }
        Ok(())
    }

    #[test]
    fn duplicates_are_idempotent_and_new_records_for_finalized_windows_are_late()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("DIF01", "dedupe", &zne_specs())?;
        let records = group_records(&metadata, "DIF01", 0, 60, "session-a")?;
        let mut assembler = ComponentAssembler::new(standard_config(12)?);
        let first = assembler.ingest(&records[0], MonotonicTimestamp::from_nanos(0))?;
        assert_eq!(
            first.observation().disposition,
            ComponentInputDisposition::AcceptedPending
        );
        let duplicate = assembler.ingest(&records[0], MonotonicTimestamp::from_nanos(1))?;
        assert_eq!(
            duplicate.observation().disposition,
            ComponentInputDisposition::Duplicate
        );
        assembler.ingest(&records[1], MonotonicTimestamp::from_nanos(2))?;
        assembler.ingest(&records[2], MonotonicTimestamp::from_nanos(3))?;
        assert_eq!(assembler.finish()?.len(), 1);

        let new_copy = normalized_record(
            &metadata,
            "DIF01",
            "HHZ",
            400_000_000,
            100.0,
            vec![9, 9, 9, 9],
            70,
            "session-a",
        )?;
        let late = assembler.ingest(&new_copy, MonotonicTimestamp::from_nanos(4))?;
        assert!(matches!(
            late.observation().disposition,
            ComponentInputDisposition::Late {
                finalized_through_start_utc
            } if finalized_through_start_utc.unix_nanos()
                == records[0].summary().record_start_utc.unix_nanos()
        ));
        assert!(first.observation().closed_prefix.is_none());
        assert!(duplicate.observation().closed_prefix.is_none());
        assert!(late.observation().closed_prefix.is_none());
        let spanning = normalized_record(
            &metadata,
            "DIF01",
            "HHZ",
            750_000_000,
            100.0,
            window_samples(),
            71,
            "session-a",
        )?;
        let partial = assembler.ingest(&spanning, MonotonicTimestamp::from_nanos(5))?;
        let observation = partial.observation();
        assert_eq!(
            observation.disposition,
            ComponentInputDisposition::AcceptedPending
        );
        assert_eq!(observation.capture_record_id, spanning.input_record_id());
        let prefix = observation
            .closed_prefix
            .as_ref()
            .ok_or("missing partial late prefix")?;
        assert_eq!(prefix.sample_count, 25);
        assert_eq!(
            prefix.finalized_through_start_utc,
            records[0].summary().record_start_utc
        );
        let tail = assembler.finish()?;
        assert_eq!(tail.len(), 1);
        let channel = &tail[0].channels()[0];
        assert_eq!(channel.slices().len(), 1);
        assert_eq!(channel.slices()[0].source_range(), 25..100);
        let stats = assembler.statistics();
        assert_eq!(stats.duplicate_records, 1);
        assert_eq!(stats.late_records, 1);
        assert_eq!(stats.emitted_windows, 2);
        Ok(())
    }

    #[test]
    fn gap_overlap_snapshot_and_session_transitions_are_explicit() -> Result<(), Box<dyn Error>> {
        let first_metadata = snapshot("DIF01", "continuity-a", &zne_specs())?;
        let second_metadata = snapshot("DIF01", "continuity-b", &zne_specs())?;
        // One window each. The gap skips a window; the metadata and session
        // change on the window after it.
        let first = group_records(&first_metadata, "DIF01", 0, 80, "session-a")?;
        let gap = group_records_in_second(&first_metadata, "DIF01", 5, 0, 90, "session-a")?;
        let changed = group_records_in_second(&second_metadata, "DIF01", 6, 0, 100, "session-b")?;
        let mut assembler = ComponentAssembler::new(standard_config(18)?);
        ingest_all(&mut assembler, &first, 0)?;
        let first_emission = assembler.finish()?;
        assert_eq!(
            first_emission[0].summary().eligibility,
            ComponentEligibility::Eligible
        );
        ingest_all(&mut assembler, &gap, 300)?;
        let gap_emission = assembler.finish()?;
        assert_eq!(
            gap_emission[0].summary().eligibility,
            ComponentEligibility::Degraded
        );
        assert_eq!(
            gap_emission[0]
                .summary()
                .quality_reasons
                .iter()
                .filter(|reason| matches!(
                    reason,
                    ComponentQualityReason::GapBeforeRecord {
                        duration_nanos: 1_000_000_000,
                        ..
                    }
                ))
                .count(),
            3
        );

        // An overlap *between* windows is no longer representable: consecutive
        // windows tile the sample grid exactly, and a window that has already
        // been emitted is refused as late rather than accepted as overlapping.
        // Overlap survives as a fact inside a window, where two records claim
        // the same sample, and
        // `an_overlap_inside_a_window_is_owned_by_the_first_record` holds it.
        ingest_all(&mut assembler, &changed, 600)?;
        let overlap_emission = assembler.finish()?;
        let reasons = &overlap_emission[0].summary().quality_reasons;
        assert_eq!(
            reasons
                .iter()
                .filter(|reason| matches!(
                    reason,
                    ComponentQualityReason::MetadataTransition { .. }
                ))
                .count(),
            3
        );
        assert_eq!(
            reasons
                .iter()
                .filter(|reason| matches!(
                    reason,
                    ComponentQualityReason::TransportSessionTransition { .. }
                ))
                .count(),
            3
        );
        Ok(())
    }

    #[test]
    fn exact_stationxml_epoch_transition_is_degraded_and_identified() -> Result<(), Box<dyn Error>>
    {
        let metadata = epoch_transition_snapshot()?;
        let first = group_records(&metadata, "DIF01", 0, 105, "session-a")?;
        let second = group_records_in_second(&metadata, "DIF01", 4, 0, 108, "session-a")?;
        let mut assembler = ComponentAssembler::new(standard_config(12)?);
        ingest_all(&mut assembler, &first, 0)?;
        assert_eq!(
            assembler.finish()?[0].summary().eligibility,
            ComponentEligibility::Eligible
        );
        ingest_all(&mut assembler, &second, 300)?;
        let emitted = assembler.finish()?;
        assert_eq!(
            emitted[0].summary().eligibility,
            ComponentEligibility::Degraded
        );
        assert!(emitted[0].summary().components.iter().all(|component| {
            matches!(
                component.metadata_continuity,
                MetadataContinuity::EpochChanged { .. }
            )
        }));
        assert_eq!(
            emitted[0]
                .summary()
                .quality_reasons
                .iter()
                .filter(|reason| matches!(
                    reason,
                    ComponentQualityReason::MetadataTransition { .. }
                ))
                .count(),
            3
        );
        Ok(())
    }

    #[test]
    fn pending_windows_are_emitted_in_event_time_after_bounded_reorder()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("DIF01", "reorder", &zne_specs())?;
        // Different seconds, because a window is one second on the grid. Two
        // groups 40 ms apart are one window now, which is the point of
        // ADR-0034 rather than a regression.
        let later = group_records_in_second(&metadata, "DIF01", 4, 0, 110, "session-a")?;
        let earlier = group_records_in_second(&metadata, "DIF01", 3, 0, 120, "session-a")?;
        let mut assembler = ComponentAssembler::new(standard_config(12)?);
        ingest_all(&mut assembler, &later, 0)?;
        ingest_all(&mut assembler, &earlier, 10)?;
        let emitted = assembler.finish()?;
        assert_eq!(emitted.len(), 2);
        assert!(emitted[0].summary().record_start_utc < emitted[1].summary().record_start_utc);
        assert_eq!(
            emitted[0].summary().eligibility,
            ComponentEligibility::Eligible
        );
        assert_eq!(
            emitted[1].summary().eligibility,
            ComponentEligibility::Eligible
        );
        assert!(
            emitted[1]
                .summary()
                .components
                .iter()
                .all(|component| { component.sample_continuity == SampleContinuity::Contiguous })
        );
        Ok(())
    }

    #[test]
    fn geometry_rate_count_and_unit_disagreements_are_ineligible() -> Result<(), Box<dyn Error>> {
        let specs = [
            ChannelSpec {
                code: "HHZ",
                azimuth: 0.0,
                dip: -90.0,
                sample_rate_hz: 100.0,
                input_unit: "M/S",
            },
            ChannelSpec {
                code: "HHN",
                azimuth: 30.0,
                dip: 0.0,
                sample_rate_hz: 100.0,
                input_unit: "M/S",
            },
            ChannelSpec {
                code: "HHE",
                azimuth: 90.0,
                dip: 0.0,
                sample_rate_hz: 50.0,
                input_unit: "M",
            },
        ];
        let metadata = snapshot("DIF01", "mismatch", &specs)?;
        let records = vec![
            normalized_record(
                &metadata,
                "DIF01",
                "HHZ",
                400_000_000,
                100.0,
                vec![1, 2, 3, 4],
                130,
                "session-a",
            )?,
            normalized_record(
                &metadata,
                "DIF01",
                "HHN",
                400_000_000,
                100.0,
                vec![1, 2, 3, 4],
                131,
                "session-a",
            )?,
            normalized_record(
                &metadata,
                "DIF01",
                "HHE",
                400_000_000,
                50.0,
                vec![1, 2],
                132,
                "session-a",
            )?,
        ];
        let mut assembler = ComponentAssembler::new(standard_config(12)?);
        ingest_all(&mut assembler, &records, 0)?;
        let emitted = assembler.finish()?;
        let summary = emitted[0].summary();
        assert_eq!(summary.eligibility, ComponentEligibility::Ineligible);
        assert!(summary.quality_reasons.iter().any(|reason| matches!(
            reason,
            ComponentQualityReason::ChannelOrientationMismatch { .. }
        )));
        assert!(
            summary
                .quality_reasons
                .iter()
                .any(|reason| matches!(reason, ComponentQualityReason::NonOrthogonalAxes { .. }))
        );
        assert!(
            summary
                .quality_reasons
                .iter()
                .any(|reason| matches!(reason, ComponentQualityReason::SampleRateMismatch { .. }))
        );
        // Record sample counts are no longer compared across components: they
        // were a proxy for "these cover the same interval" when a record was a
        // window, and real channels never agree on them. Coverage of the window
        // is checked directly, and a component that falls short says so.
        assert!(summary.quality_reasons.iter().any(|reason| matches!(
            reason,
            ComponentQualityReason::IncompleteSampleCoverage { .. }
        )));
        assert!(
            summary.quality_reasons.iter().any(|reason| matches!(
                reason,
                ComponentQualityReason::PhysicalUnitMismatch { .. }
            ))
        );
        Ok(())
    }

    #[test]
    fn overload_and_clock_regression_fail_without_loss_and_reset_recovers()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("DIF01", "overload", &zne_specs())?;
        let first = group_records(&metadata, "DIF01", 0, 140, "session-a")?;
        let next = normalized_record(
            &metadata,
            "DIF01",
            "HHZ",
            440_000_000,
            100.0,
            vec![1, 2, 3, 4],
            150,
            "session-a",
        )?;
        let mut assembler = ComponentAssembler::new(standard_config(3)?);
        ingest_all(&mut assembler, &first, 0)?;
        assert!(matches!(
            assembler.ingest(&next, MonotonicTimestamp::from_nanos(3)),
            Err(ComponentAssemblyError::PendingCapacityExceeded { capacity: 3, .. })
        ));
        assert!(matches!(
            assembler.advance_to(MonotonicTimestamp::from_nanos(2)),
            Err(ComponentAssemblyError::ProcessingClockMovedBackwards { .. })
        ));
        assert!(matches!(
            assembler.reset_state(),
            Err(ComponentAssemblyError::ResetWithPendingRecords { pending_records: 3 })
        ));
        let retained = assembler.finish()?;
        assert_eq!(retained.len(), 1);
        assert_eq!(retained[0].records().len(), 3);
        assembler.reset_state()?;
        assert!(
            assembler
                .ingest(&next, MonotonicTimestamp::from_nanos(0))?
                .emitted()
                .is_empty()
        );
        let stats = assembler.statistics();
        assert_eq!(stats.overload_rejections, 1);
        assert_eq!(stats.state_resets, 1);
        assert_eq!(stats.pending_records, 1);
        Ok(())
    }

    #[test]
    fn one_record_cannot_exceed_its_configured_window_fanout() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("FAN01", "fanout-bound", &zne_specs())?;
        let record = normalized_record_in_second(
            &metadata,
            "FAN01",
            "HHZ",
            3,
            0,
            100.0,
            vec![1; 300],
            1_000,
            "session-a",
        )?;
        let mut assembler =
            ComponentAssembler::new(ComponentAssemblyConfig::new(1_000, 8, 8, 2, 8, 24, 32)?);

        assert!(matches!(
            assembler.ingest(&record, MonotonicTimestamp::from_nanos(0)),
            Err(ComponentAssemblyError::RecordWindowCapacityExceeded {
                capacity: 2,
                observed: 3,
                ..
            })
        ));
        let stats = assembler.statistics();
        assert_eq!(stats.pending_records, 0);
        assert_eq!(stats.pending_windows, 0);
        assert_eq!(stats.accepted_records, 0);
        assert_eq!(stats.overload_rejections, 1);
        assert!(assembler.finish()?.is_empty());
        Ok(())
    }

    #[test]
    fn pending_window_capacity_rejects_a_fanout_atomically() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("FAN02", "pending-window-bound", &zne_specs())?;
        let record = normalized_record_in_second(
            &metadata,
            "FAN02",
            "HHZ",
            3,
            0,
            100.0,
            vec![1; 300],
            1_001,
            "session-a",
        )?;
        let mut assembler =
            ComponentAssembler::new(ComponentAssemblyConfig::new(1_000, 8, 2, 4, 8, 24, 32)?);

        assert!(matches!(
            assembler.ingest(&record, MonotonicTimestamp::from_nanos(0)),
            Err(ComponentAssemblyError::PendingWindowCapacityExceeded { capacity: 2, .. })
        ));
        let stats = assembler.statistics();
        assert_eq!(stats.pending_records, 0);
        assert_eq!(stats.pending_windows, 0);
        assert_eq!(stats.accepted_records, 0);
        assert_eq!(stats.overload_rejections, 1);
        assert!(assembler.finish()?.is_empty());
        Ok(())
    }

    #[test]
    fn full_later_window_does_not_partially_mutate_an_earlier_window() -> Result<(), Box<dyn Error>>
    {
        let metadata = snapshot("ATM01", "atomic-window-preflight", &zne_specs())?;
        let mut assembler =
            ComponentAssembler::new(ComponentAssemblyConfig::new(1_000, 64, 64, 4, 8, 24, 128)?);

        for sequence in 0..MAX_COMPONENT_RECORDS_PER_WINDOW {
            let record = normalized_record_in_second(
                &metadata,
                "ATM01",
                "HHZ",
                4,
                0,
                100.0,
                vec![1],
                2_000 + u64::try_from(sequence)?,
                "session-a",
            )?;
            assert!(
                assembler
                    .ingest(
                        &record,
                        MonotonicTimestamp::from_nanos(u64::try_from(sequence)?),
                    )?
                    .emitted()
                    .is_empty()
            );
        }
        let spanning = normalized_record_in_second(
            &metadata,
            "ATM01",
            "HHZ",
            3,
            0,
            100.0,
            vec![2; 200],
            3_000,
            "session-a",
        )?;
        assert!(matches!(
            assembler.ingest(&spanning, MonotonicTimestamp::from_nanos(48)),
            Err(ComponentAssemblyError::WindowCapacityExceeded {
                capacity: MAX_COMPONENT_RECORDS_PER_WINDOW,
                ..
            })
        ));

        let stats = assembler.statistics();
        assert_eq!(stats.pending_windows, 1, "window zero was never inserted");
        assert_eq!(stats.pending_records, MAX_COMPONENT_RECORDS_PER_WINDOW);
        assert_eq!(
            stats.accepted_records,
            MAX_COMPONENT_RECORDS_PER_WINDOW as u64
        );
        let emitted = assembler.finish()?;
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].slices().len(), MAX_COMPONENT_RECORDS_PER_WINDOW);
        Ok(())
    }

    #[test]
    fn multi_window_record_remains_pending_until_its_last_window_releases()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("REF01", "pending-reference-count", &zne_specs())?;
        let early = normalized_record_in_second(
            &metadata,
            "REF01",
            "HHZ",
            3,
            0,
            100.0,
            vec![1],
            4_000,
            "session-a",
        )?;
        let spanning = normalized_record_in_second(
            &metadata,
            "REF01",
            "HHZ",
            3,
            0,
            100.0,
            vec![2; 200],
            4_001,
            "session-a",
        )?;
        let mut assembler =
            ComponentAssembler::new(ComponentAssemblyConfig::new(100, 8, 8, 4, 8, 24, 32)?);

        assembler.ingest(&early, MonotonicTimestamp::from_nanos(0))?;
        assembler.ingest(&spanning, MonotonicTimestamp::from_nanos(50))?;
        assert_eq!(assembler.statistics().pending_records, 2);
        assert_eq!(assembler.statistics().pending_windows, 2);

        let emitted = assembler.advance_to(MonotonicTimestamp::from_nanos(100))?;
        assert_eq!(emitted.len(), 1);
        assert_eq!(assembler.statistics().pending_windows, 1);
        assert_eq!(
            assembler.statistics().pending_records,
            1,
            "the spanning record is still retained by its later-deadline window"
        );
        assert!(matches!(
            assembler.reset_state(),
            Err(ComponentAssemblyError::ResetWithPendingRecords { pending_records: 1 })
        ));

        assert_eq!(assembler.finish()?.len(), 1);
        assert_eq!(assembler.statistics().pending_records, 0);
        assert_eq!(assembler.statistics().pending_windows, 0);
        Ok(())
    }

    #[test]
    fn configuration_bounds_are_fail_closed() {
        assert!(ComponentAssemblyConfig::new(5_000_000_001, 3, 1, 1, 1, 3, 1).is_err());
        assert!(ComponentAssemblyConfig::new(250, 2, 1, 1, 1, 3, 1).is_err());
        assert!(ComponentAssemblyConfig::new(250, 3, 0, 1, 1, 3, 1).is_err());
        assert!(ComponentAssemblyConfig::new(250, 3, 1, 0, 1, 3, 1).is_err());
        assert!(ComponentAssemblyConfig::new(250, 3, 1, 1, 0, 3, 1).is_err());
        assert!(ComponentAssemblyConfig::new(250, 3, 1, 1, 1, 2, 1).is_err());
        assert!(ComponentAssemblyConfig::new(250, 3, 1, 1, 1, 3, 0).is_err());
    }
    /// One record covers every window its samples reach.
    ///
    /// ADR-0034 decision 3. A record is a transport artifact and a window is a
    /// second of signal; a long record is not one window's worth of data, it is
    /// several windows' worth delivered together. The old design keyed windows
    /// by record bounds and so could only ever emit one window per record,
    /// which is why a three-second SCEDC record produced nothing usable.
    #[test]
    fn one_record_covers_every_window_its_samples_reach() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("SPAN", "span", &zne_specs())?;

        // Three seconds per channel, delivered as one record each.
        let mut records = Vec::new();
        for (index, channel) in ["HHZ", "HHN", "HHE"].into_iter().enumerate() {
            let samples = (0..300)
                .map(|value| if value % 2 == 0 { value } else { -value })
                .collect::<Vec<_>>();
            records.push(normalized_record(
                &metadata,
                "SPAN",
                channel,
                0,
                100.0,
                samples,
                700 + u64::try_from(index)?,
                "session-a",
            )?);
        }

        let mut assembler = ComponentAssembler::new(standard_config(64)?);
        ingest_all(&mut assembler, &records, 0)?;
        let emitted = assembler.finish()?;
        assert_eq!(emitted.len(), 3, "three seconds are three windows");

        for (index, window) in emitted.iter().enumerate() {
            assert_eq!(
                window.summary().eligibility,
                ComponentEligibility::Eligible,
                "window {index} was not eligible: {:?}",
                window.summary().quality_reasons
            );
            for channel in window.channels() {
                assert!(channel.is_complete());
                assert_eq!(channel.slices().len(), 1, "one record supplied the window");
                // Each window reads its own hundred samples out of the record,
                // in order, without overlap between windows.
                assert_eq!(
                    channel.slices()[0].source_range().start,
                    index * 100,
                    "window {index} read the wrong part of the record"
                );
            }
        }

        // Consecutive and contiguous: window n ends exactly where n+1 starts.
        for pair in emitted.windows(2) {
            assert_eq!(
                pair[0].summary().record_end_exclusive_utc,
                pair[1].summary().record_start_utc
            );
        }
        Ok(())
    }

    /// A record boundary inside a window is not a discontinuity.
    ///
    /// ADR-0034 decision 4. Two records tiling one window exactly is the
    /// ordinary case for any provider that packetizes on a size rather than a
    /// clock, and there is nothing wrong with the second: no gap, no overlap,
    /// no reset. Continuity is measured on the window's bounds, so what
    /// happens inside it is a fact about delivery and not about the signal.
    #[test]
    fn a_record_boundary_inside_a_window_is_not_a_discontinuity() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("BNDY", "boundary", &zne_specs())?;

        let mut records = Vec::new();
        for (index, channel) in ["HHZ", "HHN", "HHE"].into_iter().enumerate() {
            let sequence = 800 + u64::try_from(index)? * 2;
            records.push(normalized_record(
                &metadata,
                "BNDY",
                channel,
                0,
                100.0,
                (0..37).collect(),
                sequence,
                "session-a",
            )?);
            records.push(normalized_record(
                &metadata,
                "BNDY",
                channel,
                370_000_000,
                100.0,
                (0..63).collect(),
                sequence + 1,
                "session-a",
            )?);
        }

        let mut assembler = ComponentAssembler::new(standard_config(64)?);
        ingest_all(&mut assembler, &records, 0)?;
        let emitted = assembler.finish()?;
        assert_eq!(emitted.len(), 1);
        let window = &emitted[0];

        assert_eq!(
            window.summary().eligibility,
            ComponentEligibility::Eligible,
            "a tiled window was not eligible: {:?}",
            window.summary().quality_reasons
        );
        for channel in window.channels() {
            assert_eq!(channel.slices().len(), 2);
            assert!(channel.is_complete());
            // The two records tile the window: nothing claimed twice, and the
            // contributions sum to the window exactly.
            let claimed: u32 = channel.slices().iter().map(|slice| slice.count()).sum();
            assert_eq!(claimed, channel.expected_samples());
        }
        for component in &window.summary().components {
            assert_eq!(component.sample_continuity, SampleContinuity::FirstObserved);
        }
        Ok(())
    }

    /// A gap inside a window leaves it uncovered and it says so.
    ///
    /// ADR-0034 decision 7. A hole between two records of one channel is not a
    /// gap *between* windows -- the windows either side are contiguous by
    /// construction -- it is a window that was never filled. Reporting it as a
    /// continuity gap would misplace it in time; reporting the window as
    /// complete would hand a detector a second of signal with a hole in it.
    #[test]
    fn a_gap_inside_a_window_is_incomplete_coverage_not_a_continuity_gap()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("HOLE", "hole", &zne_specs())?;

        // Samples 0..40 and 60..100 arrive; 40..60 never does.
        let mut records = Vec::new();
        for (index, channel) in ["HHZ", "HHN", "HHE"].into_iter().enumerate() {
            let sequence = 900 + u64::try_from(index)? * 2;
            records.push(normalized_record(
                &metadata,
                "HOLE",
                channel,
                0,
                100.0,
                (0..40).collect(),
                sequence,
                "session-a",
            )?);
            records.push(normalized_record(
                &metadata,
                "HOLE",
                channel,
                600_000_000,
                100.0,
                (0..40).collect(),
                sequence + 1,
                "session-a",
            )?);
        }

        let mut assembler = ComponentAssembler::new(standard_config(64)?);
        ingest_all(&mut assembler, &records, 0)?;
        let emitted = assembler.finish()?;
        assert_eq!(emitted.len(), 1);
        let window = &emitted[0];

        assert_eq!(
            window.summary().eligibility,
            ComponentEligibility::Ineligible
        );
        for channel in window.channels() {
            assert!(!channel.is_complete());
            assert_eq!(channel.covered_samples(), 80);
            assert_eq!(channel.expected_samples(), 100);
        }
        assert_eq!(
            window
                .summary()
                .quality_reasons
                .iter()
                .filter(|reason| matches!(
                    reason,
                    ComponentQualityReason::IncompleteSampleCoverage {
                        covered: 80,
                        required: 100,
                        ..
                    }
                ))
                .count(),
            3,
            "every channel should name its own shortfall: {:?}",
            window.summary().quality_reasons
        );
        Ok(())
    }

    /// One partly covered component withholds the whole window.
    ///
    /// ADR-0034 decision 7 again, from the other side: two complete components
    /// and one short one is not two thirds of a frame, it is no frame. The
    /// reason names the component that fell short, so an operator can tell a
    /// dead channel from a late one without reading sample counts.
    #[test]
    fn a_partly_covered_third_component_withholds_the_window() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("PART", "partial", &zne_specs())?;

        let mut records = Vec::new();
        for (index, channel) in ["HHZ", "HHN"].into_iter().enumerate() {
            records.push(normalized_record(
                &metadata,
                "PART",
                channel,
                0,
                100.0,
                window_samples(),
                1_000 + u64::try_from(index)?,
                "session-a",
            )?);
        }
        // The east component delivers the first three quarters of the window.
        records.push(normalized_record(
            &metadata,
            "PART",
            "HHE",
            0,
            100.0,
            (0..75).collect(),
            1_002,
            "session-a",
        )?);

        let mut assembler = ComponentAssembler::new(standard_config(64)?);
        ingest_all(&mut assembler, &records, 0)?;
        let emitted = assembler.finish()?;
        assert_eq!(emitted.len(), 1);
        let window = &emitted[0];

        assert_eq!(
            window.summary().eligibility,
            ComponentEligibility::Ineligible
        );
        assert_eq!(window.channels().len(), 3, "all three were assembled");
        let incomplete = window
            .summary()
            .quality_reasons
            .iter()
            .filter_map(|reason| match reason {
                ComponentQualityReason::IncompleteSampleCoverage {
                    canonical_source,
                    covered,
                    required,
                } => Some((canonical_source.clone(), *covered, *required)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(incomplete.len(), 1, "only the east component fell short");
        assert!(
            incomplete[0].0.ends_with("_H_H_E"),
            "the reason should name the east component, got {}",
            incomplete[0].0
        );
        assert_eq!((incomplete[0].1, incomplete[0].2), (75, 100));

        // The two complete components are still assembled and still complete;
        // withholding the frame is a decision about the window, not damage to
        // the components that did arrive.
        let complete = window
            .channels()
            .iter()
            .filter(|channel| channel.is_complete())
            .count();
        assert_eq!(complete, 2);
        Ok(())
    }

    /// An overlap inside a window is owned by the first record to claim it.
    ///
    /// ADR-0034 decision 9. Overlap used to be a relation between records, and
    /// under coverage windows it is a relation between *samples*: consecutive
    /// windows tile the grid exactly, so two windows cannot overlap, but two
    /// records can both claim a sample of one window. The causally first record,
    /// with immutable capture identity as the tie-breaker, owns it so network
    /// arrival permutation cannot select a different value.
    #[test]
    fn an_overlap_inside_a_window_is_owned_by_the_first_record() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("OVLP", "overlap", &zne_specs())?;

        // Two records per channel, each covering half the window, but the
        // second starts ten samples early and so re-claims ten the first
        // already supplied.
        let mut records = Vec::new();
        for (index, channel) in ["HHZ", "HHN", "HHE"].into_iter().enumerate() {
            let sequence = 400 + u64::try_from(index)? * 2;
            records.push(normalized_record(
                &metadata,
                "OVLP",
                channel,
                0,
                100.0,
                (0..60).collect(),
                sequence,
                "session-a",
            )?);
            records.push(normalized_record(
                &metadata,
                "OVLP",
                channel,
                500_000_000,
                100.0,
                (0..50).collect(),
                sequence + 1,
                "session-a",
            )?);
        }

        let mut assembler = ComponentAssembler::new(standard_config(64)?);
        ingest_all(&mut assembler, &records, 0)?;
        let emitted = assembler.finish()?;
        let window = emitted.first().ok_or("one window")?;

        for channel in window.channels() {
            // Two contributions, and between them they cover the window once.
            assert_eq!(channel.slices().len(), 2);
            assert_eq!(
                channel.covered_samples(),
                channel.expected_samples(),
                "{} covered {} of {}",
                channel.canonical_source(),
                channel.covered_samples(),
                channel.expected_samples()
            );
            assert!(channel.is_complete());

            // The claimed samples sum to more than the window holds, which is
            // exactly what an overlap is: the ten re-claimed samples are
            // counted once in coverage and twice in the contributions.
            let claimed: u32 = channel.slices().iter().map(|slice| slice.count()).sum();
            assert_eq!(claimed, 110);
            assert_eq!(channel.expected_samples(), 100);
            assert!(channel.continuous_processing_eligible());
            assert!(!channel.processing().within_window_boundaries[0].processing_reset_required);
        }
        assert_eq!(window.summary().eligibility, ComponentEligibility::Degraded);
        assert!(
            window
                .summary()
                .quality_reasons
                .iter()
                .any(|reason| matches!(reason, ComponentQualityReason::OverlapInsideWindow { .. }))
        );
        Ok(())
    }

    /// Real packetization no longer prevents assembly, ADR-0034.
    ///
    /// This replaces the diagnostic test that documented the record-boundary
    /// failure. That test held three simultaneous components with different
    /// record lengths and asserted they formed three separate windows of one
    /// component each, because `WindowKey` required both record boundaries to
    /// match. Its own documentation said the fix would make it fail, and it did.
    ///
    /// The property that replaces it is the one the old design could not have:
    /// components packetized differently, as real Steim2 channels always are,
    /// cover the same window and assemble.
    #[test]
    fn real_packetization_no_longer_prevents_assembly() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("PKT01", "packetization", &zne_specs())?;

        // One shared start on a window boundary, three different lengths --
        // the geometry of the first three records of CI.GSC..HN[ZNE] on
        // 2017-010, which carried 452, 184 and 438 samples.
        let mut records = Vec::new();
        for (index, (channel, samples)) in [("HHZ", 250), ("HHN", 100), ("HHE", 180)]
            .into_iter()
            .enumerate()
        {
            records.push(normalized_record(
                &metadata,
                "PKT01",
                channel,
                0,
                100.0,
                (0..samples).collect(),
                200 + u64::try_from(index)?,
                "session-a",
            )?);
        }

        let mut assembler = ComponentAssembler::new(standard_config(64)?);
        ingest_all(&mut assembler, &records, 0)?;
        let emitted = assembler.finish()?;

        // The first window is covered completely by all three, however
        // differently they were packetized.
        let first = emitted
            .first()
            .ok_or("differently packetized components must still assemble")?;
        assert_eq!(first.channels().len(), 3, "three components in one window");
        for channel in first.channels() {
            assert!(
                channel.is_complete(),
                "{} covered {} of {} samples",
                channel.canonical_source(),
                channel.covered_samples(),
                channel.expected_samples()
            );
        }
        assert_eq!(
            first.summary().eligibility,
            ComponentEligibility::Eligible,
            "a completely covered three-component window is eligible; reasons: {:?}",
            first.summary().quality_reasons
        );

        // And the longer channels keep going into later windows, which the
        // shorter ones do not cover -- reported as incomplete rather than
        // silently shortening the interval.
        let second = emitted.get(1).ok_or("the 250-sample channel spans on")?;
        assert!(
            second
                .channels()
                .iter()
                .any(|channel| !channel.is_complete()),
            "a window only one channel reaches is not complete"
        );
        assert_ne!(second.summary().eligibility, ComponentEligibility::Eligible);
        Ok(())
    }

    #[test]
    fn timing_basis_and_slice_residuals_ignore_arrival_permutation() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("GRID1", "grid-permutation", &zne_specs())?;
        let records = [
            ("HHZ", 0_u32, 500_u64),
            ("HHN", 1_u32, 501_u64),
            ("HHE", 2_u32, 502_u64),
        ]
        .into_iter()
        .map(|(channel, phase, sequence)| {
            normalized_record(
                &metadata,
                "GRID1",
                channel,
                phase,
                100.0,
                window_samples(),
                sequence,
                "session-a",
            )
        })
        .collect::<Result<Vec<_>, _>>()?;

        let assemble = |order: [usize; 3]| -> Result<AssembledComponentWindow, Box<dyn Error>> {
            let mut assembler = ComponentAssembler::new(standard_config(16)?);
            for index in order {
                let result =
                    assembler.ingest(&records[index], MonotonicTimestamp::from_nanos(10))?;
                assert!(result.emitted().is_empty());
            }
            let mut emitted = assembler.finish()?;
            if emitted.len() != 1 {
                return Err(format!("expected one window, got {}", emitted.len()).into());
            }
            Ok(emitted.remove(0))
        };

        let first = assemble([0, 1, 2])?;
        let permuted = assemble([2, 0, 1])?;
        assert_eq!(
            serde_json::to_vec(first.summary())?,
            serde_json::to_vec(permuted.summary())?,
        );
        assert_eq!(first.summary().window_timing_basis.phase_nanos, 0);
        assert_eq!(first.summary().eligibility, ComponentEligibility::Eligible);
        let residuals = first
            .channels()
            .iter()
            .flat_map(|channel| channel.processing().slice_timing.iter())
            .map(|timing| (timing.residual_nanos, timing.alignment))
            .collect::<Vec<_>>();
        assert_eq!(
            residuals,
            vec![
                (2, ComponentTimingAlignment::WithinRepresentationalPrecision),
                (1, ComponentTimingAlignment::WithinRepresentationalPrecision),
                (0, ComponentTimingAlignment::Exact),
            ]
        );
        Ok(())
    }

    #[test]
    fn over_precision_grid_residual_is_retained_and_refuses_materialization()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("GRID2", "grid-rejection", &zne_specs())?;
        let records = vec![
            normalized_record(
                &metadata,
                "GRID2",
                "HHZ",
                0,
                100.0,
                (0..50).collect(),
                510,
                "session-a",
            )?,
            normalized_record(
                &metadata,
                "GRID2",
                "HHZ",
                500_000_004,
                100.0,
                (50..100).collect(),
                511,
                "session-a",
            )?,
        ];
        let mut assembler = ComponentAssembler::new(standard_config(16)?);
        ingest_all(&mut assembler, &records, 0)?;
        let mut emitted = assembler.finish()?;
        let window = emitted.remove(0);
        let channel = &window.channels()[0];
        assert!(channel.is_complete());
        assert!(!channel.continuous_processing_eligible());
        assert!(channel.original_values().is_none());
        assert!(channel.physical_values().is_none());
        assert!(matches!(
            channel.processing().slice_timing[1].alignment,
            ComponentTimingAlignment::RejectedOutsideRepresentationalPrecision
        ));
        assert_eq!(channel.processing().slice_timing[1].residual_nanos, 4);
        assert_eq!(
            channel.processing().slice_timing[1].allowed_residual_nanos,
            3
        );
        assert!(
            channel
                .processing()
                .reset_reasons
                .iter()
                .any(|reason| matches!(
                    reason,
                    ComponentProcessingResetReason::TimingResidualOutsidePrecision {
                        residual_nanos: 4,
                        allowed_nanos: 3,
                        ..
                    }
                ))
        );
        Ok(())
    }

    #[test]
    fn finalized_window_ordinal_cannot_reopen_under_a_different_recorded_phase()
    -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("GRID3", "finalized-grid", &zne_specs())?;
        let first = normalized_record(
            &metadata,
            "GRID3",
            "HHZ",
            0,
            100.0,
            window_samples(),
            520,
            "session-a",
        )?;
        let shifted = normalized_record(
            &metadata,
            "GRID3",
            "HHZ",
            1,
            100.0,
            window_samples(),
            521,
            "session-a",
        )?;
        let mut assembler = ComponentAssembler::new(standard_config(16)?);
        let _ = assembler.ingest(&first, MonotonicTimestamp::from_nanos(0))?;
        assert_eq!(assembler.finish()?.len(), 1);
        let late = assembler.ingest(&shifted, MonotonicTimestamp::from_nanos(1))?;
        assert!(matches!(
            late.observation().disposition,
            ComponentInputDisposition::Late {
                finalized_through_start_utc
            } if finalized_through_start_utc.unix_nanos()
                == first.summary().record_start_utc.unix_nanos()
        ));
        assert!(late.emitted().is_empty());
        Ok(())
    }

    #[test]
    fn epoch_and_response_transition_inside_window_is_typed_and_non_poisoning()
    -> Result<(), Box<dyn Error>> {
        let metadata = within_window_transition_snapshot("EPOCH1", 100.0, 3_000.0)?;
        let mut records = Vec::new();
        for (index, channel) in ["HHZ", "HHN", "HHE"].into_iter().enumerate() {
            let sequence = 530 + u64::try_from(index)? * 2;
            records.push(normalized_record(
                &metadata,
                "EPOCH1",
                channel,
                0,
                100.0,
                (0..50).collect(),
                sequence,
                "session-a",
            )?);
            records.push(normalized_record(
                &metadata,
                "EPOCH1",
                channel,
                500_000_000,
                100.0,
                (50..100).collect(),
                sequence + 1,
                "session-a",
            )?);
        }
        let mut assembler = ComponentAssembler::new(standard_config(32)?);
        ingest_all(&mut assembler, &records, 0)?;
        let mut emitted = assembler.finish()?;
        let window = emitted.remove(0);
        assert_eq!(window.channels().len(), 3);
        for channel in window.channels() {
            assert!(channel.is_complete());
            assert!(!channel.continuous_processing_eligible());
            let boundary = &channel.processing().within_window_boundaries[0];
            assert!(matches!(
                boundary.metadata_continuity,
                MetadataContinuity::EpochChanged { .. }
            ));
            assert!(matches!(
                boundary.response_continuity,
                ResponseContinuity::Changed { .. }
            ));
            assert!(boundary.processing_reset_required);
        }

        let mut health = crate::WaveformHealthAnalyzer::new(crate::WaveformHealthConfig::default());
        let summary = health.assess_window(&window)?;
        assert!(summary.channels.iter().all(|channel| matches!(
            channel.availability,
            crate::WaveformHealthAvailability::Unavailable { .. }
        )));
        assert_eq!(health.statistics().ineligible_records, 3);

        let config = crate::CausalPassbandConfig::bounded(0.5, 20.0, 1_000_000_000)?;
        let mut correction = crate::CausalResponseCorrectionAnalyzer::new(config);
        let corrected = correction.process_window(&window, &summary)?;
        assert!(corrected.channels().iter().all(|channel| matches!(
            channel.summary().availability,
            crate::CausalResponseCorrectionAvailability::Unavailable {
                reason: crate::ResponseCorrectionUnavailableReason::ComponentProcessingBasisUnavailable { .. }
            }
        )));
        assert!(corrected.channels().iter().all(|channel| matches!(
            &channel.summary().continuity,
            crate::ResponseCorrectionContinuity::Reset { reasons }
                if reasons.contains(
                    &crate::ResponseCorrectionResetReason::ComponentProcessingBasisReset
                )
        )));
        assert_eq!(correction.statistics().unavailable_records, 3);

        let pipeline_config = crate::DetectorInputPipelineConfig::new(
            standard_config(32)?,
            crate::WaveformHealthConfig::default(),
            crate::CausalPassbandConfig::bounded(0.5, 20.0, 1_000_000_000)?,
            crate::CausalResamplingConfig::new(50, 64, 32, 4_096, 4_096)?,
            crate::CanonicalOrientationConfig::new(0.1, 10.0, 4_096)?,
            crate::ComponentCoherenceConfig::new(2, 32, 32, 4_096)?,
        );
        let clock = crate::ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_669_324_000_000_000)?),
            MonotonicTimestamp::from_nanos(0),
        );
        let mut pipeline = crate::DetectorInputPipeline::new(pipeline_config);
        for record in &records {
            assert!(pipeline.ingest(record, &clock)?.frames().is_empty());
        }
        let frames = pipeline.finish(&clock)?;
        assert_eq!(frames.len(), 1);
        assert!(frames[0].canonical().is_none());
        assert!(!pipeline.statistics().poisoned);
        assert_eq!(pipeline.statistics().hard_failures, 0);
        assert_eq!(pipeline.statistics().unavailable_frames, 1);
        Ok(())
    }

    #[test]
    fn rate_and_session_transitions_inside_window_are_explicit_resets() -> Result<(), Box<dyn Error>>
    {
        let rate_metadata = within_window_transition_snapshot("RATE1", 50.0, 2_000.0)?;
        let rate_records = vec![
            normalized_record(
                &rate_metadata,
                "RATE1",
                "HHZ",
                0,
                100.0,
                (0..50).collect(),
                550,
                "session-a",
            )?,
            normalized_record(
                &rate_metadata,
                "RATE1",
                "HHZ",
                500_000_000,
                50.0,
                (50..75).collect(),
                551,
                "session-a",
            )?,
        ];
        let mut rate_assembler = ComponentAssembler::new(standard_config(16)?);
        ingest_all(&mut rate_assembler, &rate_records, 0)?;
        let rate_window = rate_assembler.finish()?.remove(0);
        let rate_channel = &rate_window.channels()[0];
        assert!(matches!(
            rate_channel.processing().within_window_boundaries[0].rate_continuity,
            RateContinuity::Changed { .. }
        ));
        assert!(
            rate_channel
                .processing()
                .reset_reasons
                .iter()
                .any(|reason| matches!(
                    reason,
                    ComponentProcessingResetReason::SampleRateTransitionInsideWindow { .. }
                ))
        );

        let session_metadata = snapshot("SESS1", "session-transition", &zne_specs())?;
        let session_records = vec![
            normalized_record(
                &session_metadata,
                "SESS1",
                "HHZ",
                0,
                100.0,
                (0..50).collect(),
                560,
                "session-a",
            )?,
            normalized_record(
                &session_metadata,
                "SESS1",
                "HHZ",
                500_000_000,
                100.0,
                (50..100).collect(),
                561,
                "session-b",
            )?,
        ];
        let mut session_assembler = ComponentAssembler::new(standard_config(16)?);
        ingest_all(&mut session_assembler, &session_records, 0)?;
        let session_window = session_assembler.finish()?.remove(0);
        let session_channel = &session_window.channels()[0];
        assert!(session_channel.is_complete());
        assert!(matches!(
            session_channel.processing().within_window_boundaries[0].session_continuity,
            SessionContinuity::Changed { .. }
        ));
        assert!(!session_channel.continuous_processing_eligible());
        assert!(session_channel.original_values().is_none());
        Ok(())
    }

    #[test]
    fn encoding_transition_inside_window_is_an_explicit_reset() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("ENC1", "encoding-transition", &zne_specs())?;
        let records = vec![
            normalized_record(
                &metadata,
                "ENC1",
                "HHZ",
                0,
                100.0,
                (0..50).collect(),
                565,
                "session-a",
            )?,
            normalized_record_with_samples_in_second(
                &metadata,
                "ENC1",
                "HHZ",
                3,
                500_000_000,
                100.0,
                EncodingFormat::Float32,
                Samples::Float((50_u8..100).map(f32::from).collect()),
                566,
                "session-a",
            )?,
        ];
        let mut assembler = ComponentAssembler::new(standard_config(16)?);
        ingest_all(&mut assembler, &records, 0)?;
        let window = assembler.finish()?.remove(0);
        let channel = &window.channels()[0];
        assert!(channel.is_complete());
        assert!(channel.processing().within_window_boundaries[0].encoding_changed);
        assert!(
            channel
                .processing()
                .reset_reasons
                .iter()
                .any(|reason| matches!(
                    reason,
                    ComponentProcessingResetReason::EncodingTransitionInsideWindow { .. }
                ))
        );
        assert!(!channel.continuous_processing_eligible());
        assert!(channel.original_values().is_none());
        assert!(channel.physical_values().is_none());
        Ok(())
    }

    #[test]
    fn working_retirement_reuses_capacity_but_never_reopens_evicted_record_time()
    -> Result<(), Box<dyn Error>> {
        let config = ComponentAssemblyConfig::new(250_000_000, 16, 16, 8, 2, 3, 1)?;
        let mut finite = ComponentAssembler::new(config);
        let mut working = ComponentAssembler::new(config);
        let mut original = None;
        let mut finite_failed = false;
        for second in 3..11_u8 {
            let metadata = snapshot("RET01", &format!("document-{second}"), &zne_specs())?;
            let record = normalized_record_in_second(
                &metadata,
                "RET01",
                "HHZ",
                second,
                0,
                100.0,
                (0..100).collect(),
                u64::from(second),
                "retirement-test",
            )?;
            original.get_or_insert_with(|| record.clone());
            let now = MonotonicTimestamp::from_nanos(u64::from(second) * 1_000_000_000);
            if !finite_failed {
                match finite.ingest(&record, now) {
                    Ok(_) => {
                        finite.finish()?;
                    }
                    Err(ComponentAssemblyError::TrackedGroupCapacityExceeded { capacity: 2 }) => {
                        finite_failed = true
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            working.ingest(&record, now)?;
            working.finish()?;
            let current = ComponentGroupKey::for_record(&record)?;
            working.retire_superseded_metadata(&current)?;
            assert_eq!(working.statistics().tracked_groups, 1);
            assert!(working.retirement_statistics().1 <= 1);
        }
        assert!(finite_failed, "the original lifetime cap must be exercised");
        assert_eq!(working.retirement_statistics(), (7, 1));
        let original = original.ok_or("original record")?;
        assert!(
            !working
                .recent_record_payloads
                .contains_key(original.input_record_id())
        );
        let replay = working.ingest(&original, MonotonicTimestamp::from_nanos(20_000_000_000))?;
        assert!(matches!(
            replay.observation().disposition,
            ComponentInputDisposition::Late { .. }
        ));
        assert!(replay.emitted().is_empty());
        assert_eq!(working.statistics().tracked_groups, 1);
        // A different metadata document and fresh transport identity cannot make
        // the same retired sample window fresh evidence either.
        let metadata = snapshot("RET01", "fresh-document-old-time", &zne_specs())?;
        let old_time = normalized_record_in_second(
            &metadata,
            "RET01",
            "HHZ",
            3,
            0,
            100.0,
            (0..100).collect(),
            900,
            "new-session",
        )?;
        let replay = working.ingest(&old_time, MonotonicTimestamp::from_nanos(21_000_000_000))?;
        assert!(matches!(
            replay.observation().disposition,
            ComponentInputDisposition::Late { .. }
        ));
        assert_eq!(working.statistics().tracked_groups, 1);
        let other_metadata = snapshot("OTHER", "independent-old-time", &zne_specs())?;
        let other = normalized_record_in_second(
            &other_metadata,
            "OTHER",
            "HHZ",
            3,
            0,
            100.0,
            (0..100).collect(),
            901,
            "new-session",
        )?;
        let independent = working.ingest(&other, MonotonicTimestamp::from_nanos(22_000_000_000))?;
        assert_eq!(
            independent.observation().disposition,
            ComponentInputDisposition::AcceptedPending
        );
        assert_eq!(working.statistics().tracked_groups, 2);
        Ok(())
    }

    #[test]
    fn cold_frontier_restore_keeps_old_time_late_and_future_windows_fresh()
    -> Result<(), Box<dyn Error>> {
        let config = ComponentAssemblyConfig::new(0, 16, 16, 8, 1, 6, 1)?;
        let metadata = snapshot("RST01", "original", &zne_specs())?;
        let original = normalized_record_in_second(
            &metadata,
            "RST01",
            "HHZ",
            3,
            0,
            100.0,
            (0..100).collect(),
            1,
            "before-restart",
        )?;
        let mut previous = ComponentAssembler::new(config);
        previous.ingest(&original, MonotonicTimestamp::from_nanos(9_000_000_000))?;
        previous.finish()?;
        let progress = previous.closed_progress()?;
        assert_eq!(progress.len(), 1);
        assert!(progress[0].is_covered_by(&original)?);
        let mut unwitnessed = progress[0].clone();
        unwitnessed.finalized_through = unwitnessed.finalized_through.next()?;
        unwitnessed.finalized_through_start_utc = UtcTimestamp::from_unix_nanos(
            unwitnessed.finalized_through_start_utc.unix_nanos() + 1_000_000_000,
        )?;
        assert!(!unwitnessed.is_covered_by(&original)?);
        let mut restarted = ComponentAssembler::new(config);
        restarted.restore_closed_progress(&progress)?;
        assert_eq!(restarted.retirement_statistics(), (0, 1));
        assert_eq!(
            restarted.restore_closed_progress(&progress),
            Err(ComponentAssemblyError::RestoreRequiresFreshState)
        );
        let changed_metadata = snapshot("RST01", "new-document", &zne_specs())?;
        let replay = normalized_record_in_second(
            &changed_metadata,
            "RST01",
            "HHZ",
            3,
            0,
            100.0,
            (0..100).collect(),
            2,
            "after-restart",
        )?;
        // The new process has a new monotonic origin. No old monotonic reading
        // is restored or compared across processes.
        let old = restarted.ingest(&replay, MonotonicTimestamp::from_nanos(0))?;
        assert!(matches!(
            old.observation().disposition,
            ComponentInputDisposition::Late { .. }
        ));
        assert!(old.emitted().is_empty());
        let future = normalized_record_in_second(
            &changed_metadata,
            "RST01",
            "HHZ",
            4,
            0,
            100.0,
            (100..200).collect(),
            3,
            "after-restart",
        )?;
        let actual = restarted.ingest(&future, MonotonicTimestamp::from_nanos(1))?;
        let mut fresh = ComponentAssembler::new(config);
        let expected = fresh.ingest(&future, MonotonicTimestamp::from_nanos(1))?;
        assert_eq!(actual.emitted(), expected.emitted());
        assert_eq!(
            serde_json::to_value(actual.observation())?,
            serde_json::to_value(expected.observation())?
        );
        assert_eq!(
            actual.observation().prior_finalized_start_utc,
            Some(progress[0].finalized_through_start_utc)
        );
        assert_eq!(expected.observation().prior_finalized_start_utc, None);
        assert!(!actual.emitted().is_empty());
        assert_eq!(restarted.statistics().late_records, 1);
        Ok(())
    }

    #[test]
    fn cold_frontier_validation_is_bounded_atomic_and_rejects_used_state()
    -> Result<(), Box<dyn Error>> {
        let config = ComponentAssemblyConfig::new(0, 16, 16, 8, 2, 6, 1)?;
        let metadata = snapshot("RST02", "original", &zne_specs())?;
        let record = normalized_record_in_second(
            &metadata,
            "RST02",
            "HHZ",
            3,
            0,
            100.0,
            (0..100).collect(),
            1,
            "original",
        )?;
        let mut previous = ComponentAssembler::new(config);
        previous.ingest(&record, MonotonicTimestamp::from_nanos(1))?;
        previous.finish()?;
        let progress = previous.closed_progress()?.remove(0);
        let mut cold = ComponentAssembler::new(config);
        let before = cold.statistics();
        let mut wrong_time = progress.clone();
        wrong_time.finalized_through_start_utc = UtcTimestamp::from_unix_nanos(
            wrong_time.finalized_through_start_utc.unix_nanos() + 1_000_000_000,
        )?;
        assert!(matches!(
            cold.restore_closed_progress(&[wrong_time]),
            Err(ComponentAssemblyError::InvalidClosedProgress { .. })
        ));
        assert!(matches!(
            cold.restore_closed_progress(&[progress.clone(), progress.clone()]),
            Err(ComponentAssemblyError::InvalidClosedProgress { .. })
        ));
        assert_eq!(
            cold.restore_closed_progress(&[progress.clone(), progress.clone(), progress.clone()]),
            Err(ComponentAssemblyError::TrackedGroupCapacityExceeded { capacity: 2 })
        );
        assert_eq!(cold.statistics(), before);
        assert!(cold.closed_progress()?.is_empty());
        previous.reset_state()?;
        assert_eq!(
            previous.restore_closed_progress(&[progress]),
            Err(ComponentAssemblyError::RestoreRequiresFreshState)
        );
        Ok(())
    }

    #[test]
    fn retirement_waits_for_pending_windows_and_loss_reset_preserves_only_closed_time()
    -> Result<(), Box<dyn Error>> {
        let config = ComponentAssemblyConfig::new(250_000_000, 16, 16, 8, 2, 6, 1)?;
        let first_metadata = snapshot("RET02", "first", &zne_specs())?;
        let next_metadata = snapshot("RET02", "next", &zne_specs())?;
        let first = normalized_record_in_second(
            &first_metadata,
            "RET02",
            "HHZ",
            3,
            0,
            100.0,
            (0..100).collect(),
            1,
            "retirement",
        )?;
        let next = normalized_record_in_second(
            &next_metadata,
            "RET02",
            "HHZ",
            4,
            0,
            100.0,
            (0..100).collect(),
            2,
            "retirement",
        )?;
        let mut assembler = ComponentAssembler::new(config);
        assembler.ingest(&first, MonotonicTimestamp::from_nanos(0))?;
        assembler.ingest(&next, MonotonicTimestamp::from_nanos(0))?;
        let current = ComponentGroupKey::for_record(&next)?;
        assert!(assembler.retire_superseded_metadata(&current)?.is_empty());
        assert_eq!(assembler.statistics().pending_windows, 2);
        assembler.advance_to(MonotonicTimestamp::from_nanos(250_000_000))?;
        assert_eq!(assembler.retire_superseded_metadata(&current)?.len(), 1);
        let pending = normalized_record_in_second(
            &next_metadata,
            "RET02",
            "HHZ",
            5,
            0,
            100.0,
            (0..100).collect(),
            3,
            "retirement",
        )?;
        assembler.ingest(&pending, MonotonicTimestamp::from_nanos(300_000_000))?;
        assert_eq!(assembler.reset_preserving_closed_progress()?, 1);
        assert_eq!(assembler.statistics().tracked_groups, 0);
        let progress = assembler.closed_progress()?;
        assert_eq!(progress.len(), 1);
        assert_eq!(
            progress[0].finalized_through_start_utc,
            next.admitted_miniseed().start_time_utc()
        );
        let replay = assembler.ingest(&first, MonotonicTimestamp::from_nanos(400_000_000))?;
        assert!(matches!(
            replay.observation().disposition,
            ComponentInputDisposition::Late { .. }
        ));
        let not_closed = assembler.ingest(&pending, MonotonicTimestamp::from_nanos(500_000_000))?;
        assert_eq!(
            not_closed.observation().disposition,
            ComponentInputDisposition::AcceptedPending
        );
        assert!(matches!(
            assembler.advance_to(MonotonicTimestamp::from_nanos(499_000_000)),
            Err(ComponentAssemblyError::ProcessingClockMovedBackwards { .. })
        ));
        Ok(())
    }

    #[test]
    fn snapshot_change_is_isolated_by_group_and_still_visible_in_continuity()
    -> Result<(), Box<dyn Error>> {
        let first_metadata = snapshot("SNAP1", "snapshot-a", &zne_specs())?;
        let second_metadata = snapshot("SNAP1", "snapshot-b", &zne_specs())?;
        let records = vec![
            normalized_record(
                &first_metadata,
                "SNAP1",
                "HHZ",
                0,
                100.0,
                (0..50).collect(),
                570,
                "session-a",
            )?,
            normalized_record(
                &second_metadata,
                "SNAP1",
                "HHZ",
                500_000_000,
                100.0,
                (50..100).collect(),
                571,
                "session-a",
            )?,
        ];
        let mut assembler = ComponentAssembler::new(standard_config(16)?);
        ingest_all(&mut assembler, &records, 0)?;
        let emitted = assembler.finish()?;
        assert_eq!(emitted.len(), 2, "different snapshots cannot share a group");
        assert!(emitted.iter().all(|window| {
            window.channels().len() == 1 && window.channels()[0].slices().len() == 1
        }));
        assert!(emitted.iter().any(|window| matches!(
            window.summary().components[0].metadata_continuity,
            MetadataContinuity::SnapshotChanged { .. }
        )));
        Ok(())
    }
}

#[cfg(test)]
mod precision_continuity_tests {
    use eew_ingest::{TimingPrecision, TimingPrecisionBasis};

    use super::{
        ComponentTimingAlignment, SampleContinuity, classify_timing_alignment, compare_sample_times,
    };
    use eew_domain::UtcTimestamp;

    const BASE_NANOS: i64 = 1_700_000_000_000_000_000;

    fn precision(basis: TimingPrecisionBasis) -> TimingPrecision {
        // Reconstructed through the public admitted-record path in integration
        // use; here the basis is exercised directly.
        TimingPrecision::for_basis(basis)
    }

    fn classify(offset_nanos: i64, basis: TimingPrecisionBasis) -> SampleContinuity {
        let previous = UtcTimestamp::from_unix_nanos(BASE_NANOS).expect("base time");
        let current =
            UtcTimestamp::from_unix_nanos(BASE_NANOS + offset_nanos).expect("offset time");
        compare_sample_times(previous, current, precision(basis), precision(basis))
            .expect("comparison must not overflow")
    }

    #[test]
    fn quanta_follow_the_wire_format() {
        assert_eq!(
            TimingPrecisionBasis::MiniSeed2FixedHeader.quantum_nanos(),
            100_000
        );
        assert_eq!(
            TimingPrecisionBasis::MiniSeed2Blockette1001.quantum_nanos(),
            1_000
        );
        assert_eq!(TimingPrecisionBasis::MiniSeed3Nanosecond.quantum_nanos(), 1);
    }

    #[test]
    fn an_exact_boundary_is_contiguous() {
        assert_eq!(
            classify(0, TimingPrecisionBasis::MiniSeed2Blockette1001),
            SampleContinuity::Contiguous
        );
    }

    /// The observed SCEDC residual is about 1.4 microseconds. With Blockette
    /// 1001 the allowance is 2001 ns, so it is representational jitter.
    #[test]
    fn the_observed_scedc_residual_is_within_microsecond_precision() {
        let result = classify(1_400, TimingPrecisionBasis::MiniSeed2Blockette1001);
        assert!(matches!(
            result,
            SampleContinuity::ContiguousWithinPrecision {
                residual_nanos: 1_400,
                allowed_nanos: 2_001,
                ..
            }
        ));
    }

    #[test]
    fn boundaries_immediately_below_and_above_the_bound_are_classified_apart() {
        for basis in [
            TimingPrecisionBasis::MiniSeed2FixedHeader,
            TimingPrecisionBasis::MiniSeed2Blockette1001,
            TimingPrecisionBasis::MiniSeed3Nanosecond,
        ] {
            let allowed =
                i64::try_from(precision(basis).allowed_boundary_residual_nanos(precision(basis)))
                    .expect("allowance fits i64");

            assert!(matches!(
                classify(allowed, basis),
                SampleContinuity::ContiguousWithinPrecision { .. }
            ));
            assert!(matches!(
                classify(-allowed, basis),
                SampleContinuity::ContiguousWithinPrecision { .. }
            ));
            assert!(matches!(
                classify(allowed + 1, basis),
                SampleContinuity::Gap { .. }
            ));
            assert!(matches!(
                classify(-(allowed + 1), basis),
                SampleContinuity::Overlap { .. }
            ));
        }
    }

    /// The defect that motivated this work: a 5 ms delta at 100 Hz is less than
    /// half a sample and was therefore concealed by the fraction-of-sample rule.
    #[test]
    fn a_millisecond_fault_at_100_hz_is_not_hidden() {
        let five_ms = 5_000_000;
        for basis in [
            TimingPrecisionBasis::MiniSeed2FixedHeader,
            TimingPrecisionBasis::MiniSeed2Blockette1001,
            TimingPrecisionBasis::MiniSeed3Nanosecond,
        ] {
            assert!(matches!(
                classify(five_ms, basis),
                SampleContinuity::Gap { .. }
            ));
        }
    }

    /// At 1 Hz a half-sample rule would have permitted 500 ms. The allowance
    /// here does not depend on rate at all.
    #[test]
    fn a_half_second_fault_on_a_low_rate_stream_is_not_hidden() {
        assert!(matches!(
            classify(500_000_000, TimingPrecisionBasis::MiniSeed2FixedHeader),
            SampleContinuity::Gap { .. }
        ));
        assert!(matches!(
            classify(-500_000_000, TimingPrecisionBasis::MiniSeed2FixedHeader),
            SampleContinuity::Overlap { .. }
        ));
    }

    /// A record pair without Blockette 1001 cannot express a microsecond, so a
    /// 1.4 microsecond residual is jitter there too, but a coarse record paired
    /// with a fine one must use the coarser allowance.
    #[test]
    fn mixed_precision_uses_the_sum_of_both_quanta() {
        let coarse = precision(TimingPrecisionBasis::MiniSeed2FixedHeader);
        let fine = precision(TimingPrecisionBasis::MiniSeed3Nanosecond);
        assert_eq!(coarse.allowed_boundary_residual_nanos(fine), 100_002);
        assert_eq!(fine.allowed_boundary_residual_nanos(coarse), 100_002);
    }

    #[test]
    fn measured_scedc_phases_are_accepted_only_with_their_encoded_precision() {
        let selected = precision(TimingPrecisionBasis::MiniSeed2Blockette1001);
        let fine_allowed = selected.allowed_boundary_residual_nanos(selected);
        let coarse_allowed = selected
            .allowed_boundary_residual_nanos(precision(TimingPrecisionBasis::MiniSeed2FixedHeader));
        let period = 10_000_000;

        for (phase, allowed) in [
            (8_300_000_i64, coarse_allowed),
            (8_391_000, fine_allowed),
            (8_393_000, fine_allowed),
            (8_394_000, fine_allowed),
        ] {
            let alignment = classify_timing_alignment(true, phase - 8_393_000, allowed, period);
            assert!(
                matches!(
                    alignment,
                    ComponentTimingAlignment::Exact
                        | ComponentTimingAlignment::WithinRepresentationalPrecision
                ),
                "phase {phase} with allowance {allowed} was {alignment:?}"
            );
        }
        assert_eq!(
            classify_timing_alignment(true, 3_000, fine_allowed, period),
            ComponentTimingAlignment::RejectedOutsideRepresentationalPrecision
        );
    }

    #[test]
    fn precision_wider_than_half_a_sample_never_guesses_an_index() {
        assert_eq!(
            classify_timing_alignment(true, 10_000, 100_001, 20_000),
            ComponentTimingAlignment::RejectedAmbiguousSampleIndex
        );
    }

    #[test]
    fn the_classification_retains_the_raw_signed_residual_and_lineage() {
        assert_eq!(
            classify(-900, TimingPrecisionBasis::MiniSeed2Blockette1001),
            SampleContinuity::ContiguousWithinPrecision {
                residual_nanos: -900,
                allowed_nanos: 2_001,
                previous_basis: TimingPrecisionBasis::MiniSeed2Blockette1001,
                current_basis: TimingPrecisionBasis::MiniSeed2Blockette1001,
            }
        );
    }

    #[test]
    fn a_gap_reports_the_allowance_it_exceeded() {
        assert_eq!(
            classify(5_000_000, TimingPrecisionBasis::MiniSeed2Blockette1001),
            SampleContinuity::Gap {
                duration_nanos: 5_000_000,
                allowed_nanos: 2_001,
            }
        );
    }
}
