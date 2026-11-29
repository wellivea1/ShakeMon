//! Verify the bounded immutable prefix before a cut can enter signed transport.

use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use eew_backend::{
    decision::{
        BackendDecision, CONDITIONAL_SOURCE_CONTROL_SCHEMA as CONTROL,
        CONDITIONAL_SOURCE_CUT_SCHEMA as CUT, CONDITIONAL_SOURCE_DECLARATION_SCHEMA as DECLARATION,
        CONDITIONAL_SOURCE_EVENT_CUT_SCHEMA as EVENT_CUT,
        CONDITIONAL_SOURCE_EVENT_DECLARATION_SCHEMA as EVENT_DECLARATION, DECISION_VIEW_SCHEMA,
        DecisionView, REGIONAL_CLOCK_RECOVERY_LINEAGE, REGIONAL_CLOCK_RECOVERY_REASON,
        REGIONAL_SUCCESSOR_LINEAGE,
    },
    site::policy::{HostObservedPolicy, HostSourceAssessment, HostSourcePolicy},
};
use eew_core::{
    ClockReading, DecisionLifecycleCommand, DecisionLifecycleOwner, DecisionLifecycleRecord,
    DecisionLifecycleRef,
};
use eew_domain::{ContentHash, EvidenceClass};
use eew_protocol::{
    BackendMode, Lifecycle, LineageKind, LineageReference, OpaqueId, PRODUCT_ENVELOPE_SCHEMA,
    ProducerIdentity, ProductEnvelope, ProductKind, ProtocolTimestamp, Revision, Sequence,
    Sha256Hex,
};
use eewd::regional_policy_publication::{
    EPOCHED_OBSERVED_POLICY, GRID_INPUT_GAP_TRIGGER, GridInputGap, LEDGER_CONTINUATION_TRIGGER,
    LEGACY_OBSERVED_POLICY, MAX_CUTS_PER_EPOCH, MAX_LIVE_LEDGER_GENERATION, PublicationEpochs,
    TERMINAL_PRUNE_TRIGGER, decision_ledger_root,
    recovery::{Pin, Predecessor, Retirement},
    validate_publication_epochs,
};
use eewd::source_event;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const DECLARATION_BYTES: u64 = 16 * 1024;
const MAX_CUTS: u64 = MAX_CUTS_PER_EPOCH as u64;
const MAX_OBJECT_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CONTENT_OBJECTS: usize = 4_096;
const MAX_PUBLICATION_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DIRECTORY_ENTRIES: usize = 528;
const GAP_SCAN_INTERVAL: Duration = Duration::from_secs(1);

#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declaration {
    schema_version: String,
    authority: String,
    original_config_sha256: Sha256Hex,
    registration_sha256: Sha256Hex,
    started_at: ClockReading,
    maximum_cuts: u64,
    maximum_object_bytes: u64,
    maximum_content_objects: usize,
    maximum_publication_bytes: u64,
    publication_epochs: Option<PublicationEpochs>,
    warning_capability: bool,
}

/// An absent /1 field and an explicit /2 no-submit observation have different meanings.
#[derive(Clone, Copy, Default)]
enum CutClock {
    #[default]
    Missing,
    NoReading,
    At(ClockReading),
}
impl<'de> Deserialize<'de> for CutClock {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        Ok(Option::<ClockReading>::deserialize(deserializer)?.map_or(Self::NoReading, Self::At))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cut {
    schema_version: String,
    ordinal: u64,
    authority: String,
    previous_cut_sha256: Option<Sha256Hex>,
    trigger: String,
    grid_admission_clock: Option<ClockReading>,
    grid_input_gap: Option<GridInputGap>,
    terminal_prune: Option<DecisionLifecycleRef>,
    ledger_continuation: Option<u8>,
    #[serde(default)]
    assessment_admission_clock: Option<ClockReading>,
    evaluation_clock: ClockReading,
    #[serde(default)]
    decision_check_clock: CutClock,
    #[serde(default)]
    acknowledgement_observed_clock: CutClock,
    policy_sha256: Sha256Hex,
    evaluation_sha256: Sha256Hex,
    reference_payload_sha256: Option<Sha256Hex>,
    decision_view: DecisionView,
    decision_revisions: Vec<DecisionLifecycleRecord>,
    warning_capability: bool,
}

impl Cut {
    fn last_service_clock(&self) -> Result<ClockReading> {
        if self.schema_version == "eew.development-regional.observed-policy-cut/1" {
            ensure!(
                matches!(
                    (
                        self.decision_check_clock,
                        self.acknowledgement_observed_clock
                    ),
                    (CutClock::Missing, CutClock::Missing)
                ),
                "legacy regional decision cut carries unknown service clocks"
            );
            return Ok(self.evaluation_clock);
        }
        ensure!(
            matches!(
                self.schema_version.as_str(),
                "eew.development-regional.observed-policy-cut/2" | CUT | EVENT_CUT
            ),
            "regional decision cut schema differs"
        );
        let CutClock::At(checked) = self.decision_check_clock else {
            anyhow::bail!("regional decision check clock missing");
        };
        ensure!(
            checked.monotonic >= self.evaluation_clock.monotonic,
            "regional decision check precedes evaluation"
        );
        match self.acknowledgement_observed_clock {
            CutClock::At(ack) => {
                ensure!(
                    (!self.decision_revisions.is_empty()
                        || self.terminal_prune.is_some()
                        || self.ledger_continuation.is_some())
                        && ack.monotonic >= checked.monotonic
                        && self
                            .decision_revisions
                            .iter()
                            .all(|r| r.generated_at_monotonic == checked.monotonic
                                && r.generated_at_utc == checked.utc),
                    "regional decision acknowledgement or original submission stamp differs"
                );
                Ok(ack)
            }
            CutClock::NoReading
                if self.decision_revisions.is_empty()
                    && self.terminal_prune.is_none()
                    && self.ledger_continuation.is_none() =>
            {
                Ok(checked)
            }
            _ => anyhow::bail!("regional decision acknowledgement clock missing"),
        }
    }
}

pub(super) struct Publication {
    pub sequence: Sequence,
    pub envelope: ProductEnvelope,
}

struct Acknowledged {
    last_service_clock: ClockReading,
    grid_gap_end: Option<u64>,
    cut_schema: String,
    file_sha256: ContentHash,
    ledger_generation: u8,
    view: DecisionView,
    owner: DecisionLifecycleOwner,
    created_utc: ProtocolTimestamp,
    finalized: bool,
}

#[derive(Default)]
struct EpochReader {
    active: Option<ActiveEpoch>,
    verified_prefix: BTreeSet<ContentHash>,
}

struct ActiveEpoch {
    index: u64,
    directory: PathBuf,
    bytes: u64,
    content: BTreeSet<ContentHash>,
}

impl EpochReader {
    fn enter(&mut self, index: u64, directory: PathBuf) {
        if self
            .active
            .as_ref()
            .is_some_and(|epoch| epoch.index == index)
        {
            return;
        }
        let next = ActiveEpoch {
            index,
            directory,
            bytes: 0,
            content: BTreeSet::new(),
        };
        if let Some(old) = self.active.replace(next) {
            self.verified_prefix.extend(old.content);
        }
    }
}

pub(super) struct Chain {
    root: PathBuf,
    declaration: Declaration,
    next_ordinal: u64,
    bytes: u64,
    content: BTreeSet<ContentHash>,
    previous: Option<Acknowledged>,
    last_gap_scan: Option<Instant>,
    source_policy: Option<HostSourcePolicy>,
    epochs: Option<EpochReader>,
}

impl Chain {
    pub(super) async fn open(root: &Path, expected: ContentHash) -> Result<Self> {
        ensure!(
            root.is_absolute(),
            "regional decision directory must be absolute"
        );
        let root = root.to_path_buf();
        let root = tokio::task::spawn_blocking(move || fs::canonicalize(root)).await??;
        let bytes = read(&root.join("declaration.json"), DECLARATION_BYTES)
            .await?
            .context("missing regional decision declaration")?;
        ensure!(
            digest(&bytes) == expected,
            "regional decision declaration hash mismatch"
        );
        let declaration: Declaration = serde_json::from_slice(&bytes)?;
        let layout = declaration.publication_epochs;
        validate_publication_epochs(&declaration.schema_version, layout)?;
        ensure!(
            matches!(
                declaration.schema_version.as_str(),
                LEGACY_OBSERVED_POLICY | EPOCHED_OBSERVED_POLICY | DECLARATION | EVENT_DECLARATION
            ) && !declaration.warning_capability
                && !declaration.authority.is_empty()
                && declaration.authority.len() <= 256
                && layout.map_or_else(
                    || (1..=MAX_CUTS).contains(&declaration.maximum_cuts),
                    |epochs| epochs.maximum_cuts() == declaration.maximum_cuts,
                )
                && (1..=MAX_OBJECT_BYTES).contains(&declaration.maximum_object_bytes)
                && (1..=MAX_CONTENT_OBJECTS).contains(&declaration.maximum_content_objects)
                && (1..=MAX_PUBLICATION_BYTES).contains(&declaration.maximum_publication_bytes),
            "regional decision declaration exceeds its supported bounds"
        );
        let config = declaration.original_config_sha256.content_hash();
        let mut chain = Self {
            root,
            declaration,
            next_ordinal: 1,
            bytes: bytes.len() as u64,
            content: BTreeSet::new(),
            previous: None,
            last_gap_scan: None,
            source_policy: None,
            epochs: layout.map(|_| EpochReader::default()),
        };
        if matches!(
            chain.declaration.schema_version.as_str(),
            DECLARATION | EVENT_DECLARATION
        ) {
            let bytes = chain.read_content(config).await?;
            chain.source_policy =
                Some(HostSourcePolicy::new(&bytes, chain.declaration.started_at)?);
        } else if layout.is_some() {
            let bytes = chain.read_content(config).await?;
            let policy = HostObservedPolicy::new(&bytes, chain.declaration.started_at)?;
            chain.read_content(policy.policy_sha256()).await?;
            chain.read_content(policy.target().snapshot_sha256).await?;
        } else {
            chain.verify_content(config).await?;
        }
        Ok(chain)
    }

    pub(super) fn require_unretired(&self, declaration: ContentHash) -> Result<()> {
        if self.declaration.schema_version == EPOCHED_OBSERVED_POLICY {
            eewd::regional_policy_publication::recovery::require_unretired(
                &self.root,
                declaration,
            )?;
        }
        Ok(())
    }

    pub(super) async fn predecessor(
        &mut self,
        pin: Pin,
        producer: &ProducerIdentity,
    ) -> Result<(Predecessor, Publication)> {
        ensure!(
            self.declaration.schema_version == EPOCHED_OBSERVED_POLICY
                && (1..=self.declaration.maximum_cuts).contains(&pin.cut),
            "policy predecessor requires scoped observed-policy cuts"
        );
        let mut last = None;
        while let Some(publication) = self.next(producer).await? {
            ensure!(
                publication.sequence.get() <= pin.cut,
                "policy predecessor is behind a later published cut"
            );
            last = Some(publication);
        }
        let last = last.context("policy predecessor has no published cut")?;
        let previous = self
            .previous
            .as_ref()
            .context("policy predecessor state missing")?;
        ensure!(
            last.sequence.get() == pin.cut
                && previous.file_sha256 == pin.cut_sha256
                && !previous.finalized,
            "policy predecessor is not the pinned unclosed published cut"
        );
        let predecessor = Predecessor {
            root: self.root.clone(),
            pin,
            view: previous.view.clone(),
            ledger_generation: previous.ledger_generation,
        };
        Ok((predecessor, last))
    }

    async fn verify_content(&mut self, hash: ContentHash) -> Result<()> {
        if self.content.contains(&hash) {
            return Ok(());
        }
        let Some(reader) = &mut self.epochs else {
            self.read_content(hash).await?;
            return Ok(());
        };
        let active = reader
            .active
            .as_mut()
            .context("regional policy epoch is unavailable")?;
        if active.content.contains(&hash) {
            return Ok(());
        }
        let name = format!("{hash}.bin");
        let bytes = read_epoch_object(
            &active.directory,
            Path::new("content"),
            &name,
            self.declaration.maximum_object_bytes,
        )
        .await?;
        if let Some(bytes) = bytes {
            ensure!(
                digest(&bytes) == hash,
                "regional decision content hash mismatch"
            );
            ensure!(
                active.content.len() < self.declaration.maximum_content_objects,
                "regional decision epoch content count exceeded"
            );
            charge(
                &mut active.bytes,
                bytes.len(),
                self.declaration.maximum_publication_bytes,
            )?;
            active.content.insert(hash);
        } else {
            // Expiry can repeat the basis of an issue from a previous epoch.
            ensure!(
                reader.verified_prefix.contains(&hash),
                "missing regional decision epoch content"
            );
        }
        Ok(())
    }

    async fn read_content(&mut self, hash: ContentHash) -> Result<Vec<u8>> {
        let path = self
            .root
            .join("content")
            .join(format!("{}.bin", hash.to_hex()));
        let bytes = read(&path, self.declaration.maximum_object_bytes)
            .await?
            .context("missing regional decision content")?;
        ensure!(
            digest(&bytes) == hash,
            "regional decision content hash mismatch"
        );
        if !self.content.contains(&hash) {
            ensure!(
                self.content.len() < self.declaration.maximum_content_objects,
                "regional decision content count exceeded"
            );
            charge(
                &mut self.bytes,
                bytes.len(),
                self.declaration.maximum_publication_bytes,
            )?;
            self.content.insert(hash);
        }
        Ok(bytes)
    }

    pub(super) async fn next(
        &mut self,
        producer: &ProducerIdentity,
    ) -> Result<Option<Publication>> {
        let name = format!("cut-{:08}.json", self.next_ordinal);
        let layout = self.declaration.publication_epochs;
        let scope = layout.map(|epochs| epochs.cut_root(&self.root, self.next_ordinal));
        let bytes = if let Some(directory) = &scope {
            read_epoch_object(
                directory,
                Path::new(""),
                &name,
                self.declaration.maximum_object_bytes,
            )
            .await?
        } else {
            read(
                &self.root.join(&name),
                self.declaration.maximum_object_bytes,
            )
            .await?
        };
        let Some(bytes) = bytes else {
            if self
                .last_gap_scan
                .is_none_or(|last| last.elapsed() >= GAP_SCAN_INTERVAL)
            {
                let root = self.root.clone();
                let expected = self.next_ordinal;
                tokio::task::spawn_blocking(move || {
                    if let Some(layout) = layout {
                        check_epoch_gap(&root, layout, expected)
                    } else {
                        check_gap(&root, expected)
                    }
                })
                .await??;
                self.last_gap_scan = Some(Instant::now());
            }
            return Ok(None);
        };
        ensure!(
            self.next_ordinal <= self.declaration.maximum_cuts,
            "regional decision cut capacity exceeded"
        );
        let file_sha256 = digest(&bytes);
        let cut: Cut = serde_json::from_slice(&bytes)?;
        let conditional = self.source_policy.is_some();
        let expected_conditional_schema = match self.declaration.schema_version.as_str() {
            EVENT_DECLARATION => Some(EVENT_CUT),
            DECLARATION => Some(CUT),
            _ => None,
        };
        ensure!(
            expected_conditional_schema.map_or_else(
                || !matches!(cut.schema_version.as_str(), CUT | EVENT_CUT),
                |expected| cut.schema_version == expected,
            ) && (layout.is_none()
                || cut.schema_version == "eew.development-regional.observed-policy-cut/2")
                && if conditional {
                    cut.grid_admission_clock.is_none()
                        && matches!(cut.trigger.as_str(), "assessment" | "assessment_removed")
                            == cut.assessment_admission_clock.is_some()
                } else {
                    cut.assessment_admission_clock.is_none()
                },
            "regional decision declaration and cut scopes differ"
        );
        let previous = self.previous.as_ref();
        let previous_generation = previous.map_or(0, |prior| prior.ledger_generation);
        let continued = cut.ledger_continuation.is_some();
        let generation = cut.ledger_continuation.unwrap_or(previous_generation);
        ensure!(
            (cut.trigger == LEDGER_CONTINUATION_TRIGGER) == continued
                && (!continued
                    || (layout.is_some()
                        && !conditional
                        && previous.is_some()
                        && generation == previous_generation + 1
                        && generation <= MAX_LIVE_LEDGER_GENERATION
                        && cut.grid_admission_clock.is_none()
                        && cut.grid_input_gap.is_none()
                        && cut.terminal_prune.is_none()
                        && cut.decision_revisions.is_empty())),
            "regional decision ledger continuation scope differs"
        );
        let prior_gap_end = previous.and_then(|prior| prior.grid_gap_end);
        let gap_end = cut.grid_input_gap.map(GridInputGap::end).transpose()?;
        ensure!(
            (cut.trigger == GRID_INPUT_GAP_TRIGGER) == gap_end.is_some()
                && cut.grid_input_gap.is_none_or(|gap| {
                    !conditional
                        && cut.schema_version == "eew.development-regional.observed-policy-cut/2"
                        && cut.grid_admission_clock.is_none()
                        && previous.is_some()
                        && prior_gap_end.is_none_or(|prior| prior <= gap.first_grid)
                }),
            "regional observed-policy grid gap differs from cut scope"
        );
        ensure!(
            (cut.trigger == TERMINAL_PRUNE_TRIGGER) == cut.terminal_prune.is_some(),
            "regional terminal prune marker differs from cut trigger"
        );
        let retirement = if let Some(expected) = cut.terminal_prune {
            let prior = previous.context("terminal prune cannot start a publication")?;
            let CutClock::At(checked) = cut.decision_check_clock else {
                anyhow::bail!("terminal prune requires its decision check clock");
            };
            ensure!(
                !conditional
                    && cut.schema_version == "eew.development-regional.observed-policy-cut/2"
                    && cut.grid_admission_clock.is_none()
                    && cut.grid_input_gap.is_none()
                    && cut.decision_revisions.is_empty()
                    && prior.owner.records().len() == prior.view.current_writer.max_decisions
                    && prior
                        .owner
                        .records()
                        .find(|record| record.state.is_terminal())
                        .map(|record| record.identity)
                        == Some(expected),
                "regional terminal prune differs from the oldest terminal decision at capacity"
            );
            Some((expected, checked, prior.view.acknowledged_head))
        } else {
            None
        };
        ensure!(
            previous.is_none_or(|previous| !previous.finalized),
            "regional decision cut follows confirmed upstream termination"
        );
        let last_service_clock = cut.last_service_clock()?;
        let clock_floor = previous.map_or(self.declaration.started_at, |p| p.last_service_clock);
        ensure!(
            previous.is_none_or(|p| p.cut_schema == cut.schema_version)
                && cut.ordinal == self.next_ordinal
                && cut.authority == self.declaration.authority
                && cut.previous_cut_sha256.map(Sha256Hex::content_hash)
                    == previous.map(|previous| previous.file_sha256)
                && !cut.warning_capability
                && !cut.trigger.is_empty()
                && cut.trigger.len() <= 128
                && cut.evaluation_clock.monotonic >= clock_floor.monotonic
                && cut.grid_admission_clock.is_none_or(|grid| {
                    grid.monotonic >= self.declaration.started_at.monotonic
                        && grid.monotonic <= cut.evaluation_clock.monotonic
                })
                && cut.assessment_admission_clock.is_none_or(|admission| {
                    admission.monotonic >= self.declaration.started_at.monotonic
                        && admission.monotonic <= cut.evaluation_clock.monotonic
                }),
            "regional decision cut chain or evaluation clock differs"
        );
        let view = &cut.decision_view;
        let ordinary_registration = previous.map_or(
            self.declaration.registration_sha256.content_hash(),
            |prior| prior.view.registration_sha256,
        );
        ensure!(
            view.mode == BackendMode::LiveShadow
                && (continued || view.registration_sha256 == ordinary_registration)
                && view.current_writer.producer.configuration_sha256
                    == self.declaration.original_config_sha256.content_hash()
                && !view.storage_faulted
                && !view.lease_clock_faulted
                && previous.is_none_or(|previous| {
                    let prior = &previous.view;
                    view.authority_sha256 == prior.authority_sha256
                        && view.current_writer == prior.current_writer
                        && (continued
                            || view.acknowledged_head.sequence > prior.acknowledged_head.sequence
                            || (view.acknowledged_head == prior.acknowledged_head
                                && view.checkpoint_sha256 == prior.checkpoint_sha256
                                && cut.decision_revisions.is_empty()))
                }),
            "regional decision acknowledgement differs or is faulted"
        );
        if matches!(cut.decision_check_clock, CutClock::At(_)) {
            let consistent = match (previous, cut.acknowledgement_observed_clock) {
                (None, CutClock::NoReading) => cut.trigger == "started",
                (Some(prior), CutClock::NoReading) => {
                    view.acknowledged_head == prior.view.acknowledged_head
                        && view.checkpoint_sha256 == prior.view.checkpoint_sha256
                }
                (Some(prior), CutClock::At(_)) if continued => {
                    view.acknowledged_head.sequence == 1
                        && view.checkpoint_sha256 == prior.view.checkpoint_sha256
                }
                (Some(prior), CutClock::At(_)) => {
                    prior.view.acknowledged_head.sequence.checked_add(1)
                        == Some(view.acknowledged_head.sequence)
                }
                _ => false,
            };
            ensure!(
                consistent,
                "regional decision service clocks differ from ledger head progression"
            );
        }
        let previous_head = previous.map(|prior| prior.view.acknowledged_head);
        let decisions = decision_ledger_root(&self.root, generation);
        if continued {
            let old = decision_ledger_root(&self.root, previous_generation);
            let previous = previous
                .context("missing decision ledger predecessor")?
                .view
                .clone();
            let view = view.clone();
            tokio::task::spawn_blocking(move || {
                BackendDecision::verify_live_publication_continuation(
                    &old, &previous, &decisions, &view,
                )
            })
            .await?
            .context("verify signed decision ledger continuation")?;
        } else if let Some((expected, checked, previous_head)) = retirement {
            let view = view.clone();
            tokio::task::spawn_blocking(move || {
                BackendDecision::verify_fresh_terminal_prune(
                    &decisions,
                    &view,
                    previous_head,
                    expected,
                    checked,
                )
            })
            .await?
            .context("verify durable terminal-prune acknowledgement and command")?;
        } else if self.epochs.is_some() && previous_head != Some(view.acknowledged_head) {
            let view = view.clone();
            let revisions = cut.decision_revisions.clone();
            tokio::task::spawn_blocking(move || {
                BackendDecision::verify_fresh_publication(
                    &decisions,
                    &view,
                    previous_head,
                    &revisions,
                )
            })
            .await?
            .context("verify durable decision acknowledgement and commit")?;
        }
        let owner = view
            .recorded_owner()?
            .context("regional decision checkpoint unavailable")?;
        if let Some(prior) = previous {
            ensure!(
                owner.next_decision_sequence() >= prior.owner.next_decision_sequence(),
                "regional decision allocation moved backwards"
            );
            if let Some((expected, checked, _)) = retirement {
                let mut reconstructed = prior.owner.clone();
                reconstructed.apply_at(
                    DecisionLifecycleCommand::PruneTerminal { expected },
                    checked,
                )?;
                ensure!(
                    reconstructed.checkpoint_bytes()? == owner.checkpoint_bytes()?,
                    "regional terminal prune changed other decision state"
                );
            }
        }
        let final_reason = match cut.trigger.as_str() {
            reason @ ("upstream_closed" | "upstream_lost") => Some(reason),
            _ => None,
        };
        ensure!(
            final_reason.is_none() || owner.records().all(|record| record.state.is_terminal()),
            "regional decision terminal cut retains a recorded active decision"
        );
        if gap_end.is_some() {
            ensure!(
                owner.records().all(|record| record.state.is_terminal())
                    && cut.decision_revisions.iter().all(|record| {
                        matches!(
                            record.action,
                            eew_core::DecisionAction::Cancel | eew_core::DecisionAction::Expire
                        )
                    }),
                "regional observed-policy grid gap retains an active decision"
            );
        }
        let mut revised = BTreeSet::new();
        for revision in &cut.decision_revisions {
            let id = revision.identity.decision_id;
            let old = previous.and_then(|previous| previous.owner.record(id));
            ensure!(
                revised.insert(id)
                    && owner.record(id) == Some(revision)
                    && old.map_or_else(
                        || {
                            revision.identity.revision == 1
                                && previous.is_none_or(|prior| {
                                    revision.identity.decision_id.sequence
                                        >= prior.owner.next_decision_sequence()
                                })
                        },
                        |old| {
                            !old.state.is_terminal()
                                && revision.supersedes_revision == Some(old.identity.revision)
                                && revision.clock_epoch_sha256 == old.clock_epoch_sha256
                                && revision.generated_at_monotonic >= old.generated_at_monotonic
                        }
                    ),
                "regional decision revision differs from acknowledged checkpoint"
            );
        }
        for record in owner.records() {
            let id = record.identity.decision_id;
            ensure!(
                revised.contains(&id)
                    || previous.is_some_and(|previous| previous.owner.record(id) == Some(record)),
                "regional decision cut omits an acknowledged revision"
            );
        }
        if let Some(previous) = previous {
            ensure!(
                previous.owner.records().all(|old| {
                    owner.record(old.identity.decision_id).is_some()
                        || (old.state.is_terminal()
                            && (conditional
                                || cut.schema_version
                                    == "eew.development-regional.observed-policy-cut/1"
                                || cut.terminal_prune == Some(old.identity)))
                }),
                "regional decision cut removed a record without terminal-prune acknowledgement"
            );
        }
        let at = ProtocolTimestamp::from_utc(cut.evaluation_clock.utc.utc());
        let created_utc = previous.map_or(at, |previous| previous.created_utc);

        let charged = if let (Some(reader), Some(layout), Some(directory)) =
            (&mut self.epochs, layout, scope)
        {
            reader.enter(layout.epoch_index(self.next_ordinal), directory);
            &mut reader
                .active
                .as_mut()
                .context("regional policy epoch is unavailable")?
                .bytes
        } else {
            &mut self.bytes
        };
        charge(
            charged,
            bytes.len(),
            self.declaration.maximum_publication_bytes,
        )?;
        if conditional {
            self.verify_source_cut(&cut).await?;
        }
        self.verify_content(cut.policy_sha256.content_hash())
            .await?;
        self.verify_content(cut.evaluation_sha256.content_hash())
            .await?;
        if gap_end.is_some() || retirement.is_some() || continued {
            let hash = cut.evaluation_sha256.content_hash();
            let evidence = if let Some(reader) = &self.epochs {
                let epoch = reader.active.as_ref().context("missing grid gap epoch")?;
                read_epoch_object(
                    &epoch.directory,
                    Path::new("content"),
                    &format!("{hash}.bin"),
                    self.declaration.maximum_object_bytes,
                )
                .await?
                .context("missing grid gap evaluation")?
            } else {
                self.read_content(hash).await?
            };
            let assessment: Value = serde_json::from_slice(&evidence)?;
            ensure!(
                digest(&evidence) == hash
                    && assessment["schema_version"] == "eew.regional-observed-policy-evaluation/1"
                    && assessment["evaluated_at"] == serde_json::to_value(cut.evaluation_clock)?
                    && assessment["warning_capability"] == false
                    && assessment["score"].get("value") == Some(&Value::Null)
                    && assessment.get("parent_payload_sha256") == Some(&Value::Null),
                "regional observed-policy control carries a scored grid"
            );
        }
        if let Some(reference) = cut.reference_payload_sha256 {
            self.verify_content(reference.content_hash()).await?;
        }
        for revision in &cut.decision_revisions {
            ensure!(
                revision.basis.policy_sha256 == cut.policy_sha256.content_hash()
                    && revision.basis.policy_class == eew_core::DecisionPolicyClass::Human
                    && revision.basis.event_refs.len()
                        == usize::from(cut.schema_version == EVENT_CUT),
                "regional decision revision exceeds the human policy scope"
            );
            self.verify_content(revision.basis.evaluation_sha256)
                .await?;
            for target in &revision.basis.targets {
                self.verify_content(target.snapshot_sha256).await?;
            }
            for hash in &revision.basis.evidence_refs {
                self.verify_content(*hash).await?;
            }
        }
        let mut lineage = vec![
            pin(
                LineageKind::Diagnostic,
                &name,
                Sha256Hex::from_content_hash(file_sha256),
            )?,
            pin(
                LineageKind::Configuration,
                if conditional {
                    "conditional-source-policy-config"
                } else {
                    "observed-policy-config"
                },
                self.declaration.original_config_sha256,
            )?,
            pin(
                LineageKind::Configuration,
                if conditional {
                    "conditional-source-policy-profile"
                } else {
                    "observed-policy-profile"
                },
                cut.policy_sha256,
            )?,
            pin(
                LineageKind::Diagnostic,
                "policy-evaluation",
                cut.evaluation_sha256,
            )?,
        ];
        if let Some(reference) = cut.reference_payload_sha256 {
            lineage.push(pin(
                LineageKind::Product,
                if conditional {
                    "source-policy-assessment"
                } else {
                    "nominal-site-motion"
                },
                reference,
            )?);
        }
        let envelope = ProductEnvelope {
            schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
            product_id: OpaqueId::new("product_id", "decision.owner")?,
            product_kind: ProductKind::DiagnosticEvent,
            payload_schema_version: DECISION_VIEW_SCHEMA.to_owned(),
            revision: Revision::new(cut.ordinal)?,
            lifecycle: if final_reason.is_some() {
                Lifecycle::Final
            } else {
                Lifecycle::Active
            },
            created_utc,
            effective_utc: at,
            expiry_utc: None,
            producer: producer.clone(),
            lineage,
            status_reason: final_reason
                .or(gap_end.map(|_| GRID_INPUT_GAP_TRIGGER))
                .or(retirement.map(|_| TERMINAL_PRUNE_TRIGGER))
                .or(cut.ledger_continuation.map(|_| LEDGER_CONTINUATION_TRIGGER))
                .map(str::to_owned),
            canonical_content: None,
            payload: serde_json::to_value(view)?,
        };
        envelope.validate()?;
        self.previous = Some(Acknowledged {
            last_service_clock,
            grid_gap_end: gap_end.or(prior_gap_end),
            cut_schema: cut.schema_version,
            file_sha256,
            ledger_generation: generation,
            view: view.clone(),
            owner,
            created_utc,
            finalized: final_reason.is_some(),
        });
        self.next_ordinal += 1;
        Ok(Some(Publication {
            sequence: Sequence::new(cut.ordinal),
            envelope,
        }))
    }

    async fn verify_source_cut(&mut self, cut: &Cut) -> Result<()> {
        let profile = self
            .source_policy
            .as_ref()
            .context("missing conditional policy")?;
        ensure!(
            cut.policy_sha256.content_hash() == profile.policy_sha256(),
            "conditional cut profile differs from original configuration"
        );
        let target = profile.target();
        for revision in &cut.decision_revisions {
            ensure!(
                revision.evidence_class == EvidenceClass::ComponentOnly
                    && revision.basis.targets == [target],
                "conditional decision target or evidence class differs"
            );
        }
        let evaluated = self
            .read_content(cut.evaluation_sha256.content_hash())
            .await?;
        if cut.trigger != "assessment" {
            let withdrawal = if let Some(reference) = cut.reference_payload_sha256 {
                Some(serde_json::from_slice::<ProductEnvelope>(
                    &self.read_content(reference.content_hash()).await?,
                )?)
            } else {
                None
            };
            return verify_source_control(
                cut,
                &evaluated,
                self.previous.as_ref(),
                withdrawal.as_ref(),
            );
        }
        let evaluation: HostSourceAssessment = serde_json::from_slice(&evaluated)?;
        let admission = cut
            .assessment_admission_clock
            .context("missing assessment admission")?;
        let reference = cut
            .reference_payload_sha256
            .context("missing original assessment")?;
        let assessment: ProductEnvelope =
            serde_json::from_slice(&self.read_content(reference.content_hash()).await?)?;
        let forecast: ProductEnvelope = serde_json::from_slice(
            &self
                .read_content(evaluation.forecast_envelope_sha256.content_hash())
                .await?,
        )?;
        let arrivals: ProductEnvelope = serde_json::from_slice(
            &self
                .read_content(evaluation.arrival_envelope_sha256.content_hash())
                .await?,
        )?;
        assessment.validate()?;
        let original_event = if cut.schema_version == EVENT_CUT {
            let [_, _, source_pin, hypothesis_pin] = assessment.lineage.as_slice() else {
                anyhow::bail!("conditional assessment lacks its original source event");
            };
            let source_digest = source_pin.sha256.context("missing source envelope pin")?;
            let hypothesis_digest = hypothesis_pin
                .sha256
                .context("missing hypothesis envelope pin")?;
            let source: ProductEnvelope =
                serde_json::from_slice(&self.read_content(source_digest.content_hash()).await?)?;
            let hypothesis: ProductEnvelope = serde_json::from_slice(
                &self.read_content(hypothesis_digest.content_hash()).await?,
            )?;
            ensure!(
                Some(source_digest) == evaluation.source_envelope_sha256
                    && *source_pin == source_event::envelope_pin(&source)?
                    && *hypothesis_pin == source_event::envelope_pin(&hypothesis)?,
                "conditional source or hypothesis envelope identity differs"
            );
            Some(source_event::match_revision(&source, &hypothesis)?)
        } else {
            None
        };
        let profile = self
            .source_policy
            .as_ref()
            .context("missing conditional policy")?;
        let reproduced = profile.assess(&forecast, &arrivals, evaluation.evaluated_at)?;
        let deadline_utc = evaluation.valid_until_utc_nanos;
        ensure!(
            evaluation.target == target
                && evaluation.policy_sha256 == profile.policy_sha256()
                && evaluation.source_envelope_sha256.is_some()
                && !evaluation.warning_capability
                && evaluation.evaluated_at.monotonic <= admission.monotonic
                && assessment.product_kind == ProductKind::DiagnosticEvent
                && assessment.revision == Revision::FIRST
                && assessment.producer.configuration_sha256
                    == self.declaration.original_config_sha256
                && assessment.payload_schema_version == evaluation.schema_version
                && assessment.created_utc.utc() == evaluation.evaluated_at.utc.utc()
                && assessment.effective_utc == assessment.created_utc
                && assessment.lifecycle.is_current() == deadline_utc.is_some()
                && assessment.expiry_utc.map(ProtocolTimestamp::unix_nanos)
                    == Some(deadline_utc.unwrap_or(assessment.created_utc.unix_nanos()))
                && assessment.lineage.len() == if original_event.is_some() { 4 } else { 2 }
                && assessment
                    .lineage
                    .iter()
                    .zip([
                        (&forecast, evaluation.forecast_envelope_sha256),
                        (&arrivals, evaluation.arrival_envelope_sha256)
                    ])
                    .all(|(line, (parent, hash))| line.kind == LineageKind::Product
                        && line.id == parent.product_id
                        && line.sha256 == Some(hash))
                && assessment.payload == serde_json::to_value(reproduced)?
                && serde_json::to_vec(&assessment.payload)? == evaluated,
            "original conditional assessment, parents or clocks differ"
        );
        let mut evidence = [
            evaluation.forecast_envelope_sha256.content_hash(),
            evaluation.arrival_envelope_sha256.content_hash(),
        ];
        evidence.sort_unstable();
        let profile = profile.profile().clone();
        for revision in &cut.decision_revisions {
            let previous = self
                .previous
                .as_ref()
                .and_then(|prior| prior.owner.record(revision.identity.decision_id))
                .cloned();
            if revision.action == eew_core::DecisionAction::Expire {
                ensure!(
                    previous.is_some_and(|old| old.basis == revision.basis),
                    "conditional expiry replaced its recorded basis"
                );
                continue;
            }
            ensure!(
                revision.basis.evaluation_sha256 == cut.evaluation_sha256.content_hash()
                    && revision.basis.evidence_refs == evidence
                    && revision.basis.event_refs == original_event.as_slice(),
                "conditional decision lacks both exact original parents"
            );
            if let Some(old) = &previous {
                let previous_eval: HostSourceAssessment =
                    serde_json::from_slice(&self.read_content(old.basis.evaluation_sha256).await?)?;
                let previous_forecast: ProductEnvelope = serde_json::from_slice(
                    &self
                        .read_content(previous_eval.forecast_envelope_sha256.content_hash())
                        .await?,
                )?;
                ensure!(
                    previous_forecast.product_id == forecast.product_id
                        && old
                            .basis
                            .event_refs
                            .iter()
                            .zip(&revision.basis.event_refs)
                            .all(|(before, after)| {
                                before.event_id == after.event_id
                                    && before.revision <= after.revision
                            }),
                    "conditional decision revision crosses source identities or regresses the event revision"
                );
            }
            if !revision.state.is_terminal() {
                ensure!(
                    profile.level_for(
                        evaluation.score.value,
                        previous.as_ref().map(|old| old.level)
                    ) == Some(revision.level)
                        && evaluation
                            .valid_until_monotonic
                            .is_some_and(|deadline| revision.expires_at_monotonic <= deadline),
                    "conditional decision level or monotonic lease differs"
                );
                let lease = revision
                    .expires_at_monotonic
                    .nanos()
                    .checked_sub(revision.generated_at_monotonic.nanos())
                    .and_then(|n| i64::try_from(n).ok())
                    .context("conditional decision lease missing")?;
                let expiry = revision
                    .generated_at_utc
                    .utc()
                    .unix_nanos()
                    .checked_add(lease)
                    .context("conditional decision UTC lease overflow")?;
                ensure!(
                    deadline_utc.is_some_and(|deadline| expiry <= deadline)
                        && revision.generated_at_utc >= evaluation.evaluated_at.utc,
                    "conditional decision exceeds assessed UTC lease"
                );
            }
        }
        Ok(())
    }
}

pub(super) async fn retired_cut(
    old: &mut Chain,
    root: &Path,
    expected_declaration: ContentHash,
    expected_recovery: ContentHash,
    producer: &ProducerIdentity,
) -> Result<Publication> {
    use eewd::regional_policy_publication::recovery::{FILE, MAX_BYTES, verify_registration};

    ensure!(
        root.is_absolute(),
        "policy retirement directory must be absolute"
    );
    let root = root.to_owned();
    let bytes = read(&root.join(FILE), MAX_BYTES)
        .await?
        .context("missing regional policy recovery")?;
    ensure!(
        digest(&bytes) == expected_recovery,
        "regional policy recovery hash differs"
    );
    let retirement: Retirement = serde_json::from_slice(&bytes)?;
    ensure!(
        retirement.predecessor.declaration_sha256 == expected_declaration,
        "regional policy recovery belongs to a different predecessor declaration"
    );
    let (predecessor, last) = old.predecessor(retirement.predecessor, producer).await?;
    let mut new = Chain::open(&root, retirement.new_declaration_sha256).await?;
    ensure!(
        new.declaration.schema_version == EPOCHED_OBSERVED_POLICY,
        "regional policy retirement requires a scoped successor publication"
    );
    let startup = new
        .next(producer)
        .await?
        .context("new policy publication has no startup cut")?;
    let startup_view: DecisionView = serde_json::from_value(startup.envelope.payload)?;
    ensure!(
        startup_view.authority_sha256 != predecessor.view.authority_sha256,
        "regional policy retirement requires a distinct new decision authority"
    );
    let (retirement, acknowledged_at) = tokio::task::spawn_blocking(move || -> Result<_> {
        verify_registration(&predecessor.root, predecessor.pin, expected_recovery)?;
        retirement.verify(
            &root,
            predecessor.pin,
            &predecessor.view,
            predecessor.ledger_generation,
        )?;
        let acknowledged_at = retirement.acknowledged_at;
        Ok((retirement, acknowledged_at))
    })
    .await??;
    let sequence = last
        .sequence
        .next()
        .context("regional policy retirement sequence overflow")?;
    let mut envelope = last.envelope;
    let at = ProtocolTimestamp::from_utc(acknowledged_at.utc.utc());
    envelope.revision = Revision::new(sequence.get())?;
    envelope.lifecycle = Lifecycle::Final;
    envelope.created_utc = envelope.created_utc.min(at);
    envelope.effective_utc = at;
    envelope.status_reason = Some(REGIONAL_CLOCK_RECOVERY_REASON.to_owned());
    envelope.lineage.push(pin(
        LineageKind::Diagnostic,
        REGIONAL_CLOCK_RECOVERY_LINEAGE,
        Sha256Hex::from_content_hash(expected_recovery),
    )?);
    if let Some(successor) = retirement.signed_successor_declaration() {
        envelope.lineage.push(pin(
            LineageKind::Configuration,
            REGIONAL_SUCCESSOR_LINEAGE,
            Sha256Hex::from_content_hash(successor),
        )?);
    }
    envelope.payload = serde_json::to_value(retirement.decision_view)?;
    envelope.validate()?;
    Ok(Publication { sequence, envelope })
}

fn verify_source_control(
    cut: &Cut,
    bytes: &[u8],
    previous: Option<&Acknowledged>,
    withdrawal: Option<&ProductEnvelope>,
) -> Result<()> {
    let body: Value = serde_json::from_slice(bytes)?;
    use eew_core::DecisionAction::{Cancel, Expire};
    ensure!(
        matches!(
            cut.trigger.as_str(),
            "started"
                | "lease_expiry"
                | "assessment_removed"
                | "assessment_end"
                | "upstream_lost"
                | "upstream_closed"
        ) && (cut.trigger == "assessment_removed") == withdrawal.is_some()
            && body
                == json!({"schema_version":CONTROL,"evaluated_at":cut.evaluation_clock,
                "trigger":cut.trigger,"warning_capability":false})
            && cut
                .decision_revisions
                .iter()
                .all(|r| match cut.trigger.as_str() {
                    "lease_expiry" => r.action == Expire,
                    "assessment_removed" | "assessment_end" => matches!(r.action, Cancel | Expire),
                    _ => false,
                } && r.state.is_terminal()
                    && previous
                        .and_then(|p| p.owner.record(r.identity.decision_id))
                        .is_some_and(|old| old.basis == r.basis)),
        "conditional decision control or terminal basis differs"
    );
    if let Some(withdrawal) = withdrawal {
        withdrawal.validate()?;
        let original = digest(&serde_json::to_vec(&withdrawal.payload)?);
        ensure!(
            withdrawal.revision.get() == 2
                && withdrawal.lifecycle == Lifecycle::Expired
                && withdrawal.product_kind == ProductKind::DiagnosticEvent
                && withdrawal.expiry_utc == Some(withdrawal.created_utc)
                && previous.is_some_and(|prior| prior
                    .owner
                    .records()
                    .any(|r| !r.state.is_terminal() && r.basis.evaluation_sha256 == original))
                && cut
                    .decision_revisions
                    .iter()
                    .all(|r| r.action != Cancel || r.basis.evaluation_sha256 == original),
            "conditional assessment withdrawal differs from its acknowledged source"
        );
    }
    Ok(())
}

async fn read(path: &Path, maximum: u64) -> Result<Option<Vec<u8>>> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || read_file(&path, maximum)).await?
}

fn read_file(path: &Path, maximum: u64) -> Result<Option<Vec<u8>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.file_type().is_file() && metadata.len() <= maximum,
        "regional decision artifact is not a bounded regular file"
    );
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(maximum + 1).read_to_end(&mut bytes)?;
    ensure!(
        !bytes.is_empty() && bytes.len() as u64 == metadata.len(),
        "regional decision artifact length changed"
    );
    Ok(Some(bytes))
}

fn charge(counter: &mut u64, bytes: usize, maximum: u64) -> Result<()> {
    let next = counter
        .checked_add(u64::try_from(bytes)?)
        .context("regional decision byte count overflow")?;
    ensure!(next <= maximum, "regional decision publication byte bound");
    *counter = next;
    Ok(())
}

fn directory_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.file_type().is_dir(),
                "regional decision epoch is not a directory"
            );
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

async fn read_epoch_object(
    root: &Path,
    relative: &Path,
    name: &str,
    maximum: u64,
) -> Result<Option<Vec<u8>>> {
    let root = root.to_path_buf();
    let directory = root.join(relative);
    let path = directory.join(name);
    tokio::task::spawn_blocking(move || {
        if !directory_exists(&root)? || (directory != root && !directory_exists(&directory)?) {
            return Ok(None);
        }
        read_file(&path, maximum)
    })
    .await?
}

fn check_epoch_gap(root: &Path, layout: PublicationEpochs, expected: u64) -> Result<()> {
    let wanted = layout.epoch_index(expected);
    let active = layout.cut_root(root, expected);
    if directory_exists(&active)? {
        check_gap(&active, expected)?;
    }
    for (index, entry) in fs::read_dir(root)?.enumerate() {
        ensure!(
            index < usize::from(layout.maximum_epochs()) + 16,
            "regional decision publication directory entry bound"
        );
        let entry = entry?;
        let name = entry.file_name();
        let Some(ordinal) = name
            .to_str()
            .and_then(|name| name.strip_prefix("epoch-"))
            .filter(|digits| digits.len() == 4 && digits.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|digits| digits.parse::<u64>().ok())
        else {
            continue;
        };
        ensure!(
            ordinal < u64::from(layout.maximum_epochs()) && entry.file_type()?.is_dir(),
            "regional decision epoch is outside the declared bounds"
        );
        if ordinal > wanted {
            ensure!(
                active
                    .join(format!("cut-{expected:08}.json"))
                    .try_exists()?,
                "regional decision cut {expected} is missing before observed epoch {ordinal}"
            );
        }
    }
    Ok(())
}

fn check_gap(root: &Path, expected: u64) -> Result<()> {
    for (index, entry) in fs::read_dir(root)?.enumerate() {
        ensure!(
            index < MAX_DIRECTORY_ENTRIES,
            "regional decision directory entry bound"
        );
        let name = entry?.file_name();
        let Some(ordinal) = name
            .to_str()
            .and_then(|name| name.strip_prefix("cut-"))
            .and_then(|rest| rest.strip_suffix(".json"))
            .filter(|digits| digits.len() == 8 && digits.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|digits| digits.parse::<u64>().ok())
        else {
            continue;
        };
        if ordinal > expected {
            // The writer may have promoted the expected cut since the read.
            ensure!(
                root.join(format!("cut-{expected:08}.json")).try_exists()?,
                "regional decision cut {expected} is missing before observed cut {ordinal}"
            );
            break;
        }
    }
    Ok(())
}

fn digest(bytes: &[u8]) -> ContentHash {
    ContentHash::from_bytes(Sha256::digest(bytes).into())
}

fn pin(kind: LineageKind, id: &str, hash: Sha256Hex) -> Result<LineageReference> {
    Ok(LineageReference {
        kind,
        id: OpaqueId::new("lineage", id)?,
        sha256: Some(hash),
    })
}
