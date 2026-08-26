//! Detection records reaching the product store the console already reads.
//!
//! Section 8.1's chain ends `→ backend product envelope → existing console
//! product ledger`. These check the hop this crate owns: that a candidate and a
//! pick become envelopes the protocol accepts, that the store holds them, and
//! that a second observation of the same crossing revises the product rather
//! than accumulating beside it.
//!
//! What they deliberately do not check is whether the console *draws* them.
//! That is the console's own contract, tested where the console is.

use std::error::Error;

use eew_detect::{
    ThresholdBasis,
    candidate::{
        CandidateLatency, DETECTION_CANDIDATE_SCHEMA, DetectionCandidate, DetectorIdentity,
        Eligibility, InputCondition, InputLineage, StreamIdentity,
    },
    pick::{
        ComponentEvidence, OnsetQuality, OnsetUncertainty, PHASE_PICK_SCHEMA, PhaseFamily,
        PhasePick, PickConfidence, PickState, PickerIdentity, Polarity, RefinerIdentity,
    },
    timing::{
        PickProcessingTiming, StationMonotonicBoundaries, StationProcessingTiming,
        StationUtcBoundaries,
    },
};
use eew_domain::{DurationNanos, MonotonicTimestamp, UtcTimestamp};
use eew_protocol::{
    BuildIdentity, Lifecycle, LineageKind, OpaqueId, Operation, ProducerIdentity, ProductKind,
    ProtocolTimestamp, Revision, RevisionJournal, Sha256Hex, store::ProductStore,
};
use eew_station::envelope::{
    candidate_envelope, candidate_product_id, pick_envelope, pick_product_id,
};

fn producer() -> Result<ProducerIdentity, Box<dyn Error>> {
    Ok(ProducerIdentity {
        component: "eew-station".to_owned(),
        build: BuildIdentity {
            build_id: OpaqueId::new("build_id", "station-test")?,
            commit_sha: "0".repeat(40),
            version: "0.1.0".to_owned(),
            target: "x86_64-pc-windows-msvc".to_owned(),
            dirty: false,
        },
        configuration_sha256: Sha256Hex::parse(&"a".repeat(64))?,
    })
}

fn origin() -> Result<ProtocolTimestamp, Box<dyn Error>> {
    Ok(ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(
        1_786_672_800_000_000_000,
    )?))
}

fn candidate() -> Result<DetectionCandidate, Box<dyn Error>> {
    let utc = UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?;
    let timing = StationProcessingTiming::from_boundaries(
        StationUtcBoundaries {
            preprocessing_started_at: utc,
            preprocessing_completed_at: utc,
            product_created_at: utc,
        },
        StationMonotonicBoundaries {
            first_observed_at: MonotonicTimestamp::from_nanos(0),
            preprocessing_started_at: MonotonicTimestamp::from_nanos(0),
            preprocessing_completed_at: MonotonicTimestamp::from_nanos(0),
            adapter_started_at: MonotonicTimestamp::from_nanos(0),
            product_created_at: MonotonicTimestamp::from_nanos(0),
        },
    )?;
    Ok(DetectionCandidate {
        schema_version: DETECTION_CANDIDATE_SCHEMA.to_owned(),
        candidate_id: "c".repeat(64),
        stream: StreamIdentity {
            canonical_source: "FDSN:XF_ADP01_00_H_H_Z".to_owned(),
            network: "XF".to_owned(),
            station: "ADP01".to_owned(),
            provider: "test-archive".to_owned(),
            metadata_epoch: "e".repeat(64),
            component: None,
            contributing_sources: vec![
                "FDSN:XF_ADP01_00_H_H_Z".to_owned(),
                "FDSN:XF_ADP01_00_H_H_N".to_owned(),
                "FDSN:XF_ADP01_00_H_H_E".to_owned(),
            ],
        },
        detector: DetectorIdentity {
            detector: "recursive-sta-lta".to_owned(),
            detector_version: "eew-detect/recursive-sta-lta/1".to_owned(),
            configuration_sha256: "b".repeat(64),
            threshold_version: "unselected/1".to_owned(),
            threshold_basis: Some(ThresholdBasis::Unselected),
        },
        first_sample_utc: utc,
        latest_sample_utc: utc,
        created_at_utc: utc,
        created_at_monotonic: MonotonicTimestamp::from_nanos(0),
        first_crossing_utc: utc,
        characteristic_value: 9.0,
        threshold: 4.0,
        peak_characteristic_value: 12.0,
        eligibility: Eligibility::Eligible,
        eligibility_reasons: Vec::new(),
        condition: InputCondition {
            gap: false,
            overlap: false,
            clipped: false,
            saturated: false,
            warming_up: false,
            degraded: false,
        },
        lineage: InputLineage {
            pipeline_identity: "eew-core/causal-detector-input-pipeline/1".to_owned(),
            unit: "M/S".to_owned(),
            response_corrected: true,
            sample_rate_hz: 50.0,
            canonical_orientation: true,
            reset_reasons: vec!["first_frame".to_owned()],
            source_reference: Some("d".repeat(64)),
        },
        latency: CandidateLatency {
            observation_wait_nanos: Some(0),
            preprocessing_nanos: Some(0),
            queue_nanos: Some(0),
            compute_nanos: Some(0),
        },
        timing: Some(timing),
        declares_event: false,
        experimental: true,
        warning_capability: false,
    })
}

fn pick(candidate: &DetectionCandidate) -> Result<PhasePick, Box<dyn Error>> {
    let refinement_wait = DurationNanos::from_nanos(1_000_000);
    Ok(PhasePick {
        schema_version: PHASE_PICK_SCHEMA.to_owned(),
        pick_id: format!("{}::three-component-p", candidate.candidate_id),
        candidate_id: candidate.candidate_id.clone(),
        picker: PickerIdentity {
            algorithm: "three-component-p".to_owned(),
            algorithm_version: "eew-detect/three-component-p/1".to_owned(),
            model_id: None,
            training_provenance: None,
            matching_version: "unselected/1".to_owned(),
            debounce_version: "unselected/1".to_owned(),
            threshold_version: "unselected/1".to_owned(),
            threshold_basis: Some(ThresholdBasis::Unselected),
            refiner: Some(RefinerIdentity {
                algorithm: eew_detect::refine::METHOD.to_owned(),
                algorithm_version: eew_detect::refine::METHOD_VERSION.to_owned(),
                configuration_version: "unselected/1".to_owned(),
                threshold_basis: Some(ThresholdBasis::Unselected),
            }),
        },
        family: PhaseFamily::P,
        detailed_phase: None,
        onset_utc: candidate.first_crossing_utc,
        uncertainty: OnsetUncertainty::Categorical {
            quality: OnsetQuality::Impulsive,
        },
        confidence: PickConfidence {
            score: 0.0,
            calibration_version: None,
        },
        polarity: Polarity::Up,
        evidence: ComponentEvidence {
            vertical_available: true,
            horizontal_available: true,
            polarization_used: true,
            amplitude_evolution_used: true,
        },
        state: PickState::Refined,
        state_reason: None,
        refinement_wait_nanos: Some(refinement_wait.nanos()),
        timing: Some(PickProcessingTiming::new(
            candidate.timing.clone().ok_or("candidate timing")?,
            refinement_wait,
        )),
        experimental: true,
        warning_capability: false,
    })
}

#[test]
fn a_candidate_becomes_an_envelope_the_protocol_accepts() -> Result<(), Box<dyn Error>> {
    let candidate = candidate()?;
    let envelope = candidate_envelope(&producer()?, origin()?, Revision::new(1)?, &candidate)?;

    envelope.validate()?;
    assert_eq!(envelope.product_kind, ProductKind::DetectionObservation);
    assert_eq!(envelope.payload_schema_version, candidate.schema_version);
    assert_eq!(envelope.lifecycle, Lifecycle::Active);
    assert_eq!(envelope.expiry_utc, None);

    // The stream and the capture it came from are both reachable without
    // parsing the payload, which this layer treats as opaque.
    assert_eq!(envelope.lineage.len(), 2);
    assert!(
        envelope
            .lineage
            .iter()
            .all(|reference| reference.kind == LineageKind::InputLedger)
    );
    Ok(())
}

#[test]
fn product_creation_does_not_relabel_the_earlier_observation_time() -> Result<(), Box<dyn Error>> {
    let candidate = candidate()?;
    let created =
        ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(1_786_672_801_000_000_000)?);
    let envelope = candidate_envelope(&producer()?, created, Revision::new(1)?, &candidate)?;

    assert_eq!(envelope.created_utc, created);
    assert_eq!(
        envelope.effective_utc,
        ProtocolTimestamp::from_utc(candidate.first_crossing_utc)
    );
    assert!(envelope.created_utc >= envelope.effective_utc);
    Ok(())
}

#[test]
fn a_pick_names_its_candidate_in_lineage_not_only_in_its_payload() -> Result<(), Box<dyn Error>> {
    // A consumer walking the product graph has to reach the detection without
    // opening the pick, or the graph is not a graph.
    let candidate = candidate()?;
    let pick = pick(&candidate)?;
    let envelope = pick_envelope(&producer()?, origin()?, Revision::new(1)?, &pick)?;

    envelope.validate()?;
    assert_eq!(envelope.product_kind, ProductKind::PhasePick);
    let reference = envelope.lineage.first().ok_or("a pick with no lineage")?;
    assert_eq!(reference.kind, LineageKind::Product);
    assert_eq!(
        reference.id.as_str(),
        candidate_product_id(&candidate),
        "the pick's lineage does not name the candidate's product"
    );
    Ok(())
}

#[test]
fn the_store_holds_both_and_a_second_observation_revises_rather_than_accumulates()
-> Result<(), Box<dyn Error>> {
    // Product identity is derived from the record's own identity, so the same
    // crossing observed twice is one product at two revisions. Deriving it from
    // a counter instead would leave the console drawing the same detection
    // several times.
    let candidate = candidate()?;
    let pick = pick(&candidate)?;
    let producer = producer()?;
    let origin = origin()?;
    let mut store = ProductStore::new(RevisionJournal::new(
        OpaqueId::new("service_instance_id", "station-test")?,
        OpaqueId::new("stream_epoch", "epoch-1")?,
        1_024,
    )?);

    store.apply(
        Operation::Upsert,
        candidate_envelope(&producer, origin, Revision::new(1)?, &candidate)?,
    )?;
    store.apply(
        Operation::Upsert,
        pick_envelope(&producer, origin, Revision::new(1)?, &pick)?,
    )?;

    let detection_id = OpaqueId::new("product_id", candidate_product_id(&candidate))?;
    let pick_id = OpaqueId::new("product_id", pick_product_id(&pick))?;
    assert!(store.get(&detection_id).is_some());
    assert!(store.get(&pick_id).is_some());
    let after_first = store.sequence();

    // The same crossing again, at a higher revision.
    store.apply(
        Operation::Upsert,
        candidate_envelope(&producer, origin, Revision::new(2)?, &candidate)?,
    )?;
    let held = store
        .get(&detection_id)
        .ok_or("the detection vanished on revision")?;
    assert_eq!(held.revision.get(), 2);
    assert!(
        store.sequence() > after_first,
        "a revision did not advance the store"
    );

    // And two products, not three.
    assert!(store.get(&detection_id).is_some());
    assert!(store.get(&pick_id).is_some());
    Ok(())
}

#[test]
fn nothing_in_an_envelope_claims_an_event_or_a_warning() -> Result<(), Box<dyn Error>> {
    // The claim boundary, checked on the serialized form rather than on the
    // Rust value, because the serialized form is what leaves the process.
    let candidate = candidate()?;
    let pick = pick(&candidate)?;
    let producer = producer()?;
    let origin = origin()?;

    for envelope in [
        candidate_envelope(&producer, origin, Revision::new(1)?, &candidate)?,
        pick_envelope(&producer, origin, Revision::new(1)?, &pick)?,
    ] {
        let rendered = serde_json::to_string(&envelope)?;
        assert!(rendered.contains("\"warning_capability\":false"));
        assert!(rendered.contains("\"experimental\":true"));
        assert!(
            !rendered.contains("\"declares_event\":true"),
            "an envelope declared an event"
        );
        // Unselected thresholds travel with the product rather than being
        // dropped at the protocol boundary.
        assert!(rendered.contains("unselected/1"));
    }
    Ok(())
}
