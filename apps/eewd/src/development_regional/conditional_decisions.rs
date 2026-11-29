//! Acknowledged experimental decisions for the original admitted conditional pairs.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use anyhow::{Result, ensure};
use eew_backend::{
    decision::{
        BackendDecision, BackendDecisionSettings, CONDITIONAL_SOURCE_CONTROL_SCHEMA as CONTROL,
        CONDITIONAL_SOURCE_EVENT_CUT_SCHEMA as CUT,
        CONDITIONAL_SOURCE_EVENT_DECLARATION_SCHEMA as DECLARATION,
    },
    site::policy::{
        ConditionUnavailable, HostSourceAssessment, HostSourcePolicy, PolicyProfile,
        source_inspection::{CutPin, Readback, scoreless_reason},
    },
};
use eew_core::{
    Clock, ClockReading, DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT, DecisionAction, DecisionBasis,
    DecisionLifecycleCommand, DecisionLifecycleProducer, DecisionLifecycleRecord,
    DecisionTargetRef, LifecycleDecisionId,
};
use eew_domain::{ContentHash, EvidenceClass};
use eew_protocol::{BackendMode, OpaqueId, ProductEnvelope, ProductKind};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{
    AuthorityClock, derived,
    observed_policy::{
        MAX_CONTENT, MAX_CUTS, MAX_OBJECT, MAX_PUBLICATION, Publication, acknowledged, digest,
        policy_command,
    },
};

use crate::source_event;

const DIRECTORY: &str = "regional-conditional-source-decisions";
const FINISH_PENDING: u8 = 0;
const FINISH_CLOSED: u8 = 1;
const FINISH_LOST: u8 = 2;

#[derive(Clone)]
pub(super) struct Parents {
    pub(super) forecast: ProductEnvelope,
    pub(super) arrivals: ProductEnvelope,
    pub(super) event: Arc<source_event::Emission>,
}

#[derive(Clone)]
pub(super) struct Change {
    pub(super) forecast_id: OpaqueId,
    pub(super) assessment: ProductEnvelope,
    pub(super) parents: Option<Box<Parents>>,
}

#[derive(Clone)]
pub(super) enum Work {
    Changes(Vec<Change>),
    End,
}

impl derived::Input for Work {
    fn accounted_bytes(&self) -> Result<usize> {
        let Self::Changes(changes) = self else {
            return Ok(0);
        };
        changes.iter().try_fold(0_usize, |bytes, change| {
            let mut bytes = bytes.saturating_add(serde_json::to_vec(&change.assessment)?.len());
            if let Some(parents) = &change.parents {
                bytes = bytes.saturating_add(serde_json::to_vec(&parents.forecast)?.len());
                bytes = bytes.saturating_add(serde_json::to_vec(&parents.arrivals)?.len());
                bytes = bytes.saturating_add(serde_json::to_vec(&parents.event.source)?.len());
                bytes = bytes.saturating_add(serde_json::to_vec(&parents.event.hypothesis)?.len());
            }
            Ok(bytes)
        })
    }
}

pub(super) type Dispatch = derived::Dispatch<Work>;

pub(super) struct Run {
    pub(super) dispatch: Dispatch,
    pub(super) declaration: Value,
    end: Arc<AtomicU8>,
    done: oneshot::Receiver<Value>,
}

impl Run {
    #[expect(
        clippy::too_many_arguments,
        reason = "the existing ledger inputs and optional inspection"
    )]
    pub(super) fn start(
        root: &Path,
        minimum_free: u64,
        authority: &str,
        config: &[u8],
        policy: &HostSourcePolicy,
        started: ClockReading,
        clock: Arc<AuthorityClock>,
        inspection: Option<tokio::sync::watch::Sender<Option<Readback>>>,
    ) -> Result<Self> {
        let (dispatch, inputs) = Dispatch::channel("conditional source decisions", clock.clone());
        let end = Arc::new(AtomicU8::new(FINISH_PENDING));
        let (mut worker, declaration) = Worker::open(
            root,
            minimum_free,
            authority,
            config,
            policy,
            started,
            clock,
        )?;
        worker.inspection = inspection;
        worker.control("started", Control::Idle, None)?;
        let (send, done) = oneshot::channel();
        let stop = end.clone();
        let status = dispatch.status.clone();
        thread::Builder::new()
            .name("eew-regional-conditional-decisions".to_owned())
            .spawn(move || {
                let outcome = worker.process(&inputs, &stop, &status);
                let (terminal, failure) = match outcome {
                    Ok(reason) => (reason, status.failure()),
                    Err(error) => ("unconfirmed", Some(error.to_string())),
                };
                drop(send.send(json!({
                    "terminal":terminal,"failure":failure,"cuts":worker.ordinal,
                    "decision_revisions":worker.revisions,"last_cut_sha256":worker.previous,
                    "publication_bytes":worker.publication.bytes,"warning_capability":false,
                })));
            })?;
        Ok(Self {
            dispatch,
            declaration,
            end,
            done,
        })
    }

    pub(super) async fn finish(self, upstream_closed: bool) -> Value {
        self.end.store(
            if upstream_closed {
                FINISH_CLOSED
            } else {
                FINISH_LOST
            },
            Ordering::Release,
        );
        let (accepted, refused) = self.dispatch.counts();
        drop(self.dispatch);
        match tokio::time::timeout(DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT, self.done).await {
            Ok(Ok(mut summary)) => {
                summary["accepted_batches"] = json!(accepted);
                summary["refused_batches"] = json!(refused);
                summary
            }
            _ => {
                json!({"terminal":"unconfirmed","failure":"conditional decision outcome unknown","warning_capability":false})
            }
        }
    }
}

struct Worker {
    publication: Publication,
    owner: BackendDecision,
    clock: Arc<AuthorityClock>,
    authority: String,
    profile: PolicyProfile,
    policy_sha256: ContentHash,
    target: DecisionTargetRef,
    active: BTreeMap<OpaqueId, LifecycleDecisionId>,
    ordinal: usize,
    previous: Option<String>,
    revisions: usize,
    inspection: Option<tokio::sync::watch::Sender<Option<Readback>>>,
}

struct PublishedCut {
    revisions: Vec<DecisionLifecycleRecord>,
    ordinal: u64,
    sha256: ContentHash,
    registration_sha256: ContentHash,
    acknowledged_head: eew_core::DecisionLifecycleLedgerHead,
}

struct Cut<'a> {
    trigger: &'a str,
    admission: Option<ClockReading>,
    reading: ClockReading,
    evaluation: ContentHash,
    assessment: Option<ContentHash>,
}

enum Control {
    Idle,
    Expire,
    Cancel(Box<DecisionLifecycleRecord>),
}

impl Worker {
    fn open(
        root: &Path,
        minimum_free: u64,
        authority: &str,
        config: &[u8],
        policy: &HostSourcePolicy,
        started: ClockReading,
        clock: Arc<AuthorityClock>,
    ) -> Result<(Self, Value)> {
        let mut publication = Publication::new(root, DIRECTORY, minimum_free)?;
        let original = publication.retain(config)?;
        let policy_sha256 = publication.retain(&serde_json::to_vec(policy.profile())?)?;
        let target = policy.target();
        ensure!(
            policy_sha256 == policy.policy_sha256()
                && publication.retain(&serde_json::to_vec(policy.site())?)?
                    == target.snapshot_sha256,
            "conditional policy configuration identity differs"
        );
        let epoch = digest(&serde_json::to_vec(&(
            DECLARATION,
            authority,
            original,
            started,
        ))?);
        let owner = BackendDecision::open_or_create(
            publication.root.join("decisions"),
            BackendDecisionSettings {
                evidence_class: EvidenceClass::ComponentOnly,
                producer: DecisionLifecycleProducer {
                    software_sha256: crate::current_binary_hash()?,
                    configuration_sha256: original,
                },
                max_decisions: 64,
                max_targets: 1,
                max_evidence_refs: 2,
                max_event_refs: 1,
                max_commits: 1024,
                max_storage_bytes: 32 * 1024 * 1024,
            },
            digest(&serde_json::to_vec(&(
                "finite-regional-conditional-owner/1",
                authority,
                epoch,
            ))?),
            epoch,
            clock.clone(),
        )?;
        let declaration = json!({
            "schema_version":DECLARATION,"authority":authority,"original_config_sha256":original.to_hex(),
            "registration_sha256":owner.registration_sha256().to_hex(),"started_at":started,
            "warning_capability":false,"maximum_cuts":MAX_CUTS,"maximum_object_bytes":MAX_OBJECT,
            "maximum_content_objects":MAX_CONTENT,"maximum_publication_bytes":MAX_PUBLICATION,
        });
        let bytes = serde_json::to_vec(&declaration)?;
        publication.write("declaration.json", &bytes, false)?;
        Ok((
            Self {
                publication,
                owner,
                clock,
                authority: authority.to_owned(),
                profile: policy.profile().clone(),
                policy_sha256,
                target,
                active: BTreeMap::new(),
                ordinal: 0,
                previous: None,
                revisions: 0,
                inspection: None,
            },
            json!({"directory":DIRECTORY,"declaration_sha256":digest(&bytes).to_hex()}),
        ))
    }

    fn publish(
        &mut self,
        cut: &Cut<'_>,
        command: impl FnOnce(ClockReading) -> Option<DecisionLifecycleCommand>,
    ) -> Result<PublishedCut> {
        ensure!(
            self.ordinal < MAX_CUTS,
            "conditional decision cut capacity reached"
        );
        let (checked, ack, revisions) =
            acknowledged(&mut self.owner, self.clock.as_ref(), command)?;
        let view = self.owner.view(BackendMode::LiveShadow)?;
        ensure!(
            view.data.is_some(),
            "conditional decision checkpoint unavailable"
        );
        let next = self.ordinal + 1;
        let bytes = serde_json::to_vec(&json!({
            "schema_version":CUT,"authority":self.authority,"ordinal":next,
            "previous_cut_sha256":self.previous,"trigger":cut.trigger,
            "assessment_admission_clock":cut.admission,"evaluation_clock":cut.reading,
            "policy_sha256":self.policy_sha256.to_hex(),"evaluation_sha256":cut.evaluation.to_hex(),
            "reference_payload_sha256":cut.assessment.map(ContentHash::to_hex),
            "decision_check_clock":checked,"acknowledgement_observed_clock":ack,
            "decision_view":view,"decision_revisions":revisions,"warning_capability":false,
        }))?;
        self.publication
            .write(&format!("cut-{next:08}.json"), &bytes, false)?;
        let cut_sha256 = digest(&bytes);
        self.previous = Some(cut_sha256.to_hex());
        self.ordinal = next;
        self.revisions += revisions.len();
        self.active.retain(|_, id| {
            self.owner
                .owner()
                .record(*id)
                .is_some_and(|r| !r.state.is_terminal())
        });
        Ok(PublishedCut {
            revisions,
            ordinal: u64::try_from(next)?,
            sha256: cut_sha256,
            acknowledged_head: view.acknowledged_head,
            registration_sha256: view.registration_sha256,
        })
    }

    fn control(
        &mut self,
        trigger: &str,
        control: Control,
        withdrawal: Option<(ClockReading, ContentHash)>,
    ) -> Result<()> {
        let reading = self.clock.now()?;
        let evaluation = self.publication.retain(&serde_json::to_vec(&json!({
            "schema_version":CONTROL,"evaluated_at":reading,"trigger":trigger,"warning_capability":false,
        }))?)?;
        self.publish(
            &Cut {
                trigger,
                reading,
                admission: withdrawal.map(|(at, _)| at),
                evaluation,
                assessment: withdrawal.map(|(_, hash)| hash),
            },
            move |at| match control {
                Control::Idle => None,
                Control::Expire => Some(DecisionLifecycleCommand::ExpireDue),
                Control::Cancel(record) if record.expires_at_monotonic <= at.monotonic => {
                    Some(DecisionLifecycleCommand::ExpireDue)
                }
                Control::Cancel(record) => Some(DecisionLifecycleCommand::Cancel {
                    expected: record.identity,
                    basis: record.basis,
                }),
            },
        )?;
        Ok(())
    }

    fn pair(&mut self, change: &Change, admitted: ClockReading) -> Result<()> {
        let reading = self.clock.now()?;
        ensure!(
            admitted.monotonic <= reading.monotonic,
            "conditional decision admission precedes clock"
        );
        let evaluation: HostSourceAssessment =
            serde_json::from_value(change.assessment.payload.clone())?;
        let live = self
            .active
            .get(&change.forecast_id)
            .and_then(|id| self.owner.owner().record(*id))
            .cloned();
        let Some(parents) = &change.parents else {
            if let Some(live) = live {
                ensure!(
                    change.assessment.revision.get() == 2
                        && !change.assessment.lifecycle.is_current()
                        && digest(&serde_json::to_vec(&change.assessment.payload)?)
                            == live.basis.evaluation_sha256,
                    "conditional decision withdrawal differs from its acknowledged basis"
                );
                let retired = self
                    .publication
                    .retain(&serde_json::to_vec(&change.assessment)?)?;
                self.control(
                    "assessment_removed",
                    Control::Cancel(Box::new(live)),
                    Some((admitted, retired)),
                )?;
            }
            if let Some(inspection) = &self.inspection {
                inspection.send_if_modified(|latest| {
                    if latest.as_ref().is_some_and(|readback| {
                        readback.original.product_id == change.assessment.product_id
                    }) {
                        *latest = None;
                        return true;
                    }
                    false
                });
            }
            return Ok(());
        };
        ensure!(
            change.assessment.product_kind == ProductKind::DiagnosticEvent
                && evaluation.target == self.target
                && evaluation.policy_sha256 == self.policy_sha256
                && !evaluation.warning_capability
                && evaluation.evaluated_at.monotonic <= admitted.monotonic
                && evaluation.source_envelope_sha256.is_some()
                && change.forecast_id == parents.forecast.product_id,
            "conditional decision assessment identity differs"
        );
        let forecast = self
            .publication
            .retain(&serde_json::to_vec(&parents.forecast)?)?;
        let arrival = self
            .publication
            .retain(&serde_json::to_vec(&parents.arrivals)?)?;
        ensure!(
            forecast == evaluation.forecast_envelope_sha256.content_hash()
                && arrival == evaluation.arrival_envelope_sha256.content_hash(),
            "conditional decision original parent differs"
        );
        let source_pin = source_event::envelope_pin(&parents.event.source)?;
        let hypothesis_pin = source_event::envelope_pin(&parents.event.hypothesis)?;
        ensure!(
            source_pin.sha256 == evaluation.source_envelope_sha256
                && change.assessment.lineage.get(2) == Some(&source_pin)
                && change.assessment.lineage.get(3) == Some(&hypothesis_pin),
            "conditional decision original source event differs"
        );
        self.publication
            .retain(&serde_json::to_vec(&parents.event.source)?)?;
        self.publication
            .retain(&serde_json::to_vec(&parents.event.hypothesis)?)?;
        let assessment = self
            .publication
            .retain(&serde_json::to_vec(&change.assessment)?)?;
        let evaluation_hash = self
            .publication
            .retain(&serde_json::to_vec(&change.assessment.payload)?)?;
        let mut evidence = vec![forecast, arrival];
        evidence.sort_unstable();
        let basis = DecisionBasis {
            policy_class: self.profile.policy_class,
            policy_sha256: self.policy_sha256,
            evaluation_sha256: evaluation_hash,
            targets: vec![self.target],
            evidence_refs: evidence,
            event_refs: vec![parents.event.identity],
        };
        let cut = Cut {
            trigger: "assessment",
            admission: Some(admitted),
            reading,
            evaluation: evaluation_hash,
            assessment: Some(assessment),
        };
        for _ in 0..2 {
            let live = self
                .active
                .get(&change.forecast_id)
                .and_then(|id| self.owner.owner().record(*id))
                .cloned();
            ensure!(
                live.as_ref().is_none_or(|record| record
                    .basis
                    .event_refs
                    .as_slice()
                    .first()
                    .is_some_and(|event| event.event_id == parents.event.identity.event_id
                        && event.revision <= parents.event.identity.revision,)),
                "conditional decision event changed identity or regressed"
            );
            let level = self
                .profile
                .level_for(evaluation.score.value, live.as_ref().map(|r| r.level));
            let changed = live
                .as_ref()
                .is_none_or(|r| r.basis.evaluation_sha256 != evaluation_hash);
            let bounds = evaluation
                .valid_until_monotonic
                .zip(evaluation.valid_until_utc_nanos)
                .filter(|_| change.assessment.lifecycle.is_current());
            let published = self.publish(
                &Cut {
                    reading: self.clock.now()?,
                    ..cut
                },
                |at| {
                    policy_command(
                        at,
                        evaluation.evaluated_at,
                        bounds,
                        live.as_ref(),
                        basis.clone(),
                        level,
                        changed,
                    )
                },
            )?;
            if let Some(current) = published.revisions.iter().find(|r| !r.state.is_terminal()) {
                self.active
                    .insert(change.forecast_id.clone(), current.identity.decision_id);
            }
            if !published
                .revisions
                .iter()
                .any(|r| r.action == DecisionAction::Expire)
            {
                if let Some(inspection) = &self.inspection {
                    let scored = bounds.is_some() && evaluation.score.value.is_some();
                    let scoreless = match scoreless_reason(&evaluation) {
                        Some(ConditionUnavailable::SourcePredictionUnavailable) => {
                            published.revisions.is_empty()
                        }
                        Some(ConditionUnavailable::NominalLeadRequirementNotMet) => published
                            .revisions
                            .iter()
                            .all(|record| record.state.is_terminal()),
                        _ => false,
                    };
                    drop(
                        inspection.send_replace((scored || scoreless).then(|| Readback {
                            original: change.assessment.clone(),
                            cut: CutPin {
                                ordinal: published.ordinal,
                                sha256: published.sha256,
                                registration_sha256: published.registration_sha256,
                                acknowledged_head: published.acknowledged_head,
                                assessment_sha256: assessment,
                                evaluation_sha256: evaluation_hash,
                            },
                            event: parents.event.identity,
                        })),
                    );
                }
                break;
            }
        }
        Ok(())
    }

    fn withdraw_all(&mut self) -> Result<()> {
        loop {
            let Some(live) = self
                .owner
                .records()
                .find(|r| !r.state.is_terminal())
                .cloned()
            else {
                return Ok(());
            };
            self.control("assessment_end", Control::Cancel(Box::new(live)), None)?;
        }
    }

    fn process(
        &mut self,
        inputs: &mpsc::Receiver<derived::Batch<Work>>,
        end: &AtomicU8,
        status: &derived::Status,
    ) -> Result<&'static str> {
        let mut ended = false;
        let terminal = loop {
            let at = self.clock.now()?;
            if self.owner.records().any(|record| {
                !record.state.is_terminal() && record.expires_at_monotonic <= at.monotonic
            }) {
                self.control("lease_expiry", Control::Expire, None)?;
            }
            if status.failure().is_some() || self.clock.authority.failure().is_some() {
                break "upstream_lost";
            }
            match inputs.recv_timeout(Duration::from_millis(10)) {
                Ok(batch) => match batch.work {
                    Work::Changes(changes) if !ended => {
                        for change in changes {
                            self.pair(&change, batch.offered_at)?;
                        }
                    }
                    Work::Changes(_) => {}
                    Work::End => {
                        if let Some(inspection) = &self.inspection {
                            drop(inspection.send_replace(None));
                        }
                        ended = true;
                        self.withdraw_all()?;
                    }
                },
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break if end.load(Ordering::Acquire) == FINISH_CLOSED {
                        "upstream_closed"
                    } else {
                        "upstream_lost"
                    };
                }
            }
        };
        self.withdraw_all()?;
        self.control(terminal, Control::Idle, None)?;
        Ok(terminal)
    }
}
