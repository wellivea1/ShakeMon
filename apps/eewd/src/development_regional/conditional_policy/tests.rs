use std::{
    fs,
    path::Path,
    process::{Child, Command, Stdio},
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context, Result};
use eew_backend::{
    lifecycle::{BackendLifecycle, BackendLifecycleSettings},
    source::live::Publisher,
};
use eew_core::{
    EventBirth, EventLifecycleCommand, EventLifecycleLimits, EventLifecycleOwner,
    EventLifecycleProducer, EventLifecycleRecord, ManualClock, RELEASE_STAGE_ID,
};
use eew_domain::{ContentHash, DurationNanos, EvidenceClass, ServerReceiptTimestamp};
use eew_products::{
    arrival::{ArrivalField, ArrivalFieldRequest, Phase, point_source_arrival_field},
    geometry::GeoPoint,
    source_v2::SourceRevisionV2,
};
use eew_protocol::{BuildIdentity, MONITORED_SITE_STATE_SCHEMA};
use tokio::{sync::watch, time::timeout};

use super::*;
use crate::development_regional::{Authority, site_arrivals, source_prediction};

fn producer() -> Result<ProducerIdentity> {
    Ok(ProducerIdentity {
        component: "authored.source.policy".to_owned(),
        build: BuildIdentity {
            build_id: OpaqueId::new("build_id", "authored.source.policy")?,
            version: "0.1.0".to_owned(),
            commit_sha: "0".repeat(40),
            target: "authored-test".to_owned(),
            dirty: false,
        },
        configuration_sha256: Sha256Hex::parse(&"0".repeat(64)).map_err(anyhow::Error::msg)?,
    })
}

fn original_config() -> Value {
    json!({
        "source":{"fitting":{
            "model":{"model_id":"authored-km-s","p_velocity_km_s":6.0,"s_velocity_km_s":3.5,"fractional_uncertainty":0.1},
            "grid":{"grid_id":"authored","crs":"EPSG:4326","min_latitude_deg":33.0,"max_latitude_deg":35.0,
                    "min_longitude_deg":-119.0,"max_longitude_deg":-117.0,"rows":2,"columns":2},
            "fixed_depth_km":10.0,"residual_tolerance_s":0.3,"minimum_stations":4,
            "maximum_hypotheses":4,"maximum_observations":64,"maximum_distance_km":200.0,
            "refinement_rounds":1,"maximum_evaluations":200000},
            "availability_delay_nanos":0,"observation_window_nanos":30_000_000_000_u64,
            "event_lease_nanos":15_000_000_000_u64,"maximum_updates":64,"maximum_total_evaluations":2000000
        },
        "indeterminate_phase":"exclude",
    })
}

fn authored_policy(stamp: ProtocolTimestamp, selection: &Value) -> Result<(Value, Vec<u8>)> {
    let site = json!({
        "schema_version":MONITORED_SITE_STATE_SCHEMA,"site_id":"authored.local","revision":1,"label":"private test",
        "latitude_degrees":34.45,"longitude_degrees":-118.0,"horizontal_uncertainty_metres":50.0,"location_source":"manual",
        "acquired_utc":stamp,"created_utc":stamp,"updated_utc":stamp,"persistence":"local_file","privacy":"private_local_exact","active":true,
    });
    let policy = serde_json::to_vec(&json!({
        "site":site,"evidence_class":"component_only","policy":{"profiles":[{
            "policy_id":"authored-condition","policy_class":"human","measure":"pga",
            "rule":{"kind":"conditional_source","exceedance_threshold_si":0.000001,"minimum_nominal_lead_s":0.25,
                "velocity_model":selection["source"]["fitting"]["model"]},
            "levels":[{"ordinal":1,"issue_score":0.5,"retain_score":0.3}],"maximum_lease_nanos":3_000_000_000_u64
        }]}
    }))?;
    Ok((site, policy))
}

fn authored_forecast_request(selection: &Value) -> Value {
    json!({
        "model_id":eew_products::source_prediction::MODEL_ID,"grid":selection["source"]["fitting"]["grid"],
        "region":"western_north_america_active_shallow_crust","fault_style":"unspecified","distance_basis":"point_surface_projection_scenario",
        "reference_site":{"vs30_mps":760.0,"label":"authored uniform reference rock"},"selected_sa_periods_s":[]
    })
}

fn authored_birth(label: &str) -> Result<EventLifecycleCommand> {
    Ok(EventLifecycleCommand::Birth(EventBirth {
        evidence_refs: vec![ContentHash::from_hex(&hash(label.as_bytes()))?],
        lease: DurationNanos::from_nanos(10_000_000_000),
    }))
}

fn independent_event(label: &str, clock: &dyn Clock) -> Result<EventLifecycleRecord> {
    let mut owner = EventLifecycleOwner::new(
        ContentHash::from_hex(&hash(label.as_bytes()))?,
        ContentHash::from_hex(&hash(b"authored-conditional-clock"))?,
        EvidenceClass::ComponentOnly,
        EventLifecycleLimits::new(2, 4, 4)?,
    );
    owner
        .apply(authored_birth(label)?, clock)?
        .into_iter()
        .next()
        .context("authored event birth")
}

fn native_parents(
    label: &str,
    latitude: f64,
    source: &eew_backend::source::live::Summary,
    started: ClockReading,
    published: ClockReading,
    event: &EventLifecycleRecord,
) -> Result<Vec<ProductEnvelope>> {
    let cfg = &source.config.source.fitting;
    let point = GeoPoint::new(latitude, -118.0, 10.0)?;
    let deadline = event.expires_at_monotonic.nanos();
    let stem = format!(
        "event.{}.{}",
        event.identity.event_id.authority_sha256.to_hex(),
        event.identity.event_id.sequence
    );
    let source_id = format!("{stem}.source");
    let timing = json!({
        "fitting_performed":true,"session_start_utc":started.utc.utc(),"fitting_started_utc":published.utc.utc(),
        "fitting_started_monotonic":published.monotonic,"fitting_completed_utc":published.utc.utc(),
        "fitting_completed_monotonic":published.monotonic,"published_utc":published.utc.utc(),
        "published_monotonic":published.monotonic,"expiry_monotonic":deadline,
        "clock_basis":eew_products::source_v2::LIVE_CLOCK_BASIS,"data_age_qualified":false
    });
    let mut producer = producer()?;
    producer.configuration_sha256 =
        Sha256Hex::parse(&source.configuration_sha256).map_err(anyhow::Error::msg)?;
    let at = ProtocolTimestamp::from_utc(published.utc.utc());
    let expires = ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(
        started.utc.utc().unix_nanos() + i64::try_from(deadline)?,
    )?);
    let published_s = Duration::from_nanos(published.monotonic.nanos()).as_secs_f64();
    let expires_s = Duration::from_nanos(deadline).as_secs_f64();
    let envelope = |id: &str, kind, schema: &str, payload| -> Result<ProductEnvelope> {
        Ok(ProductEnvelope {
            schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
            product_id: OpaqueId::new("product_id", id)?,
            product_kind: kind,
            payload_schema_version: schema.to_owned(),
            revision: Revision::FIRST,
            lifecycle: Lifecycle::Active,
            created_utc: at,
            effective_utc: at,
            expiry_utc: Some(expires),
            producer: producer.clone(),
            lineage: Vec::new(),
            status_reason: None,
            canonical_content: None,
            payload,
        })
    };
    let body = json!({
        "schema_version":SourceRevisionV2::LIVE_SCHEMA,"product_id":source_id,"revision":1,
        "geometry":{"representation":"point_source","hypocenter":point},
        "effective_time_s":published_s,"generated_time_s":published_s,"origin_time":{"nominal_s":1.25},
        "magnitude":{"state":"provisional_uncalibrated","value":6.0,"scale":"Mw"},
        "lifecycle":"growing","evidence_class":"component_only","expiry_time_s":expires_s,
        "model_hashes":[["development-consumed-config/1",source.configuration_sha256]],
        "input_observation_ids":[format!("authored.{label}.pick")],
        "qualification":"authored source geometry and Mw for engineering conformance","live_timing":timing,
    });
    let checked: SourceRevisionV2 = serde_json::from_value(body.clone())?;
    checked.validate()?;
    let hypothesis = envelope(
        &format!("{stem}.hypothesis"),
        ProductKind::EventHypothesis,
        source_event::HYPOTHESIS_SCHEMA,
        json!({
            "schema_version":source_event::HYPOTHESIS_SCHEMA,"hypothesis_id":stem,
            "lifecycle":"growing","revisions":[1],
            "assigned_pick_ids":checked.input_observation_ids,
            "live_timing":timing,"experimental":true,"warning_capability":false,
            "event_lifecycle":event,
        }),
    )?;
    let original = envelope(
        &source_id,
        ProductKind::SourceRevision,
        SourceRevisionV2::LIVE_SCHEMA,
        serde_json::to_value(&checked)?,
    )?;
    assert_eq!(
        source_event::match_revision(&original, &hypothesis)?,
        event.identity
    );
    let mut products = vec![original, hypothesis];
    for phase in [Phase::P, Phase::S] {
        let id = format!("authored.{label}.{}", phase.label());
        let field = point_source_arrival_field(
            ArrivalFieldRequest {
                product_id: id.clone(),
                source_revision_id: format!("{source_id}:1"),
                phase,
                origin_time_s: 1.25,
                model: &cfg.model,
                grid: &cfg.grid,
                evidence_class: "component_only".to_owned(),
            },
            &point,
        )?;
        let mut payload = serde_json::to_value(field)?;
        payload["live_timing"] = timing.clone();
        products.push(envelope(
            &id,
            ProductKind::ArrivalField,
            ArrivalField::SCHEMA,
            payload,
        )?);
    }
    Ok(products)
}

#[test]
fn original_source_event_match_refuses_foreign_revisions_and_assignments() -> Result<()> {
    let manual = ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_795_000_000_000_000_000)?),
        MonotonicTimestamp::from_nanos(0),
    );
    let start = manual.now()?;
    let publisher = Publisher::new_regional(
        &producer()?,
        &serde_json::to_vec(&original_config())?,
        "authored-source-event-originals",
        start.utc.utc(),
    )?;
    manual.advance(DurationNanos::from_nanos(10_000_000_000))?;
    let a = native_parents(
        "a",
        34.0,
        &publisher.summary,
        start,
        manual.now()?,
        &independent_event("a", &manual)?,
    )?;
    let b = native_parents(
        "b",
        33.99,
        &publisher.summary,
        start,
        manual.now()?,
        &independent_event("b", &manual)?,
    )?;
    let [original, hypothesis, ..] = a.as_slice() else {
        anyhow::bail!("missing authored source event");
    };
    assert!(source_event::match_revision(original, &b[1]).is_err());
    let mut wrong_revision = hypothesis.clone();
    wrong_revision.payload["event_lifecycle"]["identity"]["revision"] = json!(2);
    assert!(source_event::match_revision(original, &wrong_revision).is_err());
    let mut wrong_assignment = hypothesis.clone();
    wrong_assignment.payload["assigned_pick_ids"] = json!(["unrelated-pick"]);
    assert!(source_event::match_revision(original, &wrong_assignment).is_err());
    Ok(())
}

fn file_selection<T: serde::de::DeserializeOwned>(
    root: &Path,
    name: &str,
    value: &Value,
) -> Result<T> {
    let bytes = serde_json::to_vec(value)?;
    let path = root.join(name);
    fs::write(&path, &bytes)?;
    Ok(serde_json::from_value(
        json!({"path":path,"sha256":hash(&bytes)}),
    )?)
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _killed = self.0.kill();
        let _waited = self.0.wait();
    }
}

fn process(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

fn regional_relay(
    daemon: &Path,
    endpoint: &str,
    key: &Path,
    directory: &Path,
    declaration_sha256: &str,
) -> Command {
    let mut command = process(daemon);
    command
        .args([
            "--serve",
            "--endpoint",
            endpoint,
            "--development-signing-key",
        ])
        .arg(key)
        .arg("--regional-policy")
        .arg(directory)
        .arg(declaration_sha256);
    command
}

fn cuts(directory: &Path) -> Result<Vec<Value>> {
    let mut files: Vec<_> = fs::read_dir(directory)?.collect::<std::io::Result<Vec<_>>>()?;
    files.sort_by_key(fs::DirEntry::file_name);
    files
        .into_iter()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("cut-") && name.ends_with(".json")
        })
        .map(|entry| Ok(serde_json::from_slice(&fs::read(entry.path())?)?))
        .collect()
}

async fn wait_for(directory: &Path, needed: usize) -> Result<Vec<Value>> {
    timeout(Duration::from_secs(10), async {
        loop {
            let current = cuts(directory)?;
            if current.len() >= needed {
                return Ok(current);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .with_context(|| format!("conditional policy cut {needed} did not arrive"))?
}

#[tokio::test]
async fn late_conditional_evaluation_retains_exact_site_refusal_without_a_decision() -> Result<()> {
    use eew_backend::{
        decision::DecisionView,
        site::{
            arrival,
            policy::{ConditionUnavailable, source_inspection},
        },
        source::prediction::RegionalPredictionRequest,
    };
    use eew_products::source_prediction::Measure;

    let root = tempfile::tempdir()?;
    let manual = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_795_000_000_000_000_000)?),
        MonotonicTimestamp::from_nanos(0),
    ));
    let started = manual.now()?;
    let clock = Arc::new(AuthorityClock {
        inner: manual.clone(),
        last: Mutex::new(None),
        authority: Arc::new(Authority {
            failure: Mutex::new(None),
            stop: watch::channel(false).0,
            leases: Mutex::new(Vec::new()),
        }),
    });
    let selection = original_config();
    let origin_config = serde_json::to_vec(&selection)?;
    let publisher = Publisher::new_regional(
        &producer()?,
        &origin_config,
        "authored.source.policy",
        started.utc.utc(),
    )?;
    let (_, original) =
        authored_policy(ProtocolTimestamp::from_utc(started.utc.utc()), &selection)?;
    let policy = HostSourcePolicy::new(&original, started)?;
    let site = policy.site().clone();
    let (inspection, _) = source_inspection::channel(&policy);
    let mut latest = inspection.subscribe();
    let mut wrapper = source_inspection::Inspection {
        schema_version: source_inspection::SCHEMA.to_owned(),
        site_id: site.site_id.clone(),
        site_revision: site.revision,
        profile_id: policy.profile().policy_id.clone(),
        policy_sha256: policy.policy_sha256(),
        readback: None,
        service_instance_id: OpaqueId::new("service_instance_id", "authored-conditional")?,
        stream_epoch: OpaqueId::new("stream_epoch", "authored-epoch")?,
    };
    let (run, parents) = start(
        root.path(),
        0,
        producer()?,
        Configuration {
            original,
            policy,
            authority: "authored-conditional-late".to_owned(),
        },
        started,
        clock.clone(),
        Some(inspection),
    )?;

    manual.advance(DurationNanos::from_nanos(19_000_000_000))?;
    let now = clock.now()?;
    let event = independent_event("late", clock.as_ref())?;
    let originals = native_parents("late", 34.0, &publisher.summary, started, now, &event)?;
    let source = &originals[0];
    let pga = serde_json::to_value(Measure::Pga)?;
    let forecast = RegionalPredictionRequest::from_bytes(&serde_json::to_vec(
        &authored_forecast_request(&selection),
    )?)?
    .bind(&publisher.summary)
    .products(source, clock.as_ref())?
    .into_iter()
    .find(|product| product.payload["measure"] == pga)
    .context("original PGA forecast")?;
    let arrivals = arrival::regional_products(
        &originals,
        &BTreeMap::new(),
        &[&site],
        &producer()?,
        &publisher.summary,
        clock.as_ref(),
        65_536,
    )?
    .pop()
    .context("original site arrival")?;
    let original_events = BTreeMap::from([(
        forecast.product_id.clone(),
        (
            forecast.revision,
            Arc::new(source_event::Emission {
                identity: event.identity,
                source: source.clone(),
                hypothesis: originals[1].clone(),
            }),
        ),
    )]);
    parents.forecasts(
        &BTreeMap::from([(forecast.product_id.clone(), forecast.clone())]),
        &original_events,
    );
    parents.arrivals(&BTreeMap::from([(
        arrivals.product_id.clone(),
        arrivals.clone(),
    )]));

    timeout(Duration::from_secs(5), latest.changed()).await??;
    let readback = latest
        .borrow_and_update()
        .clone()
        .context("late readback")?;
    assert_eq!(readback.event, event.identity);
    assert_eq!(readback.original.lifecycle, Lifecycle::Expired);
    let cut_number = readback.cut.ordinal;
    let directory = run.decisions.declaration["directory"]
        .as_str()
        .context("decision directory")?;
    let cut = fs::read(
        root.path()
            .join(directory)
            .join(format!("cut-{cut_number:08}.json")),
    )?;
    assert_eq!(hash(&cut), readback.cut.sha256.to_hex());
    let cut: Value = serde_json::from_slice(&cut)?;
    assert_eq!(cut["decision_revisions"], json!([]));
    let view: DecisionView = serde_json::from_value(cut["decision_view"].clone())?;
    assert_eq!(view.acknowledged_head, readback.cut.acknowledged_head);
    assert_eq!(
        cut["reference_payload_sha256"],
        readback.cut.assessment_sha256.to_hex()
    );
    assert_eq!(
        view.recorded_owner()?
            .context("acknowledged owner")?
            .records()
            .count(),
        0
    );

    let hypothesis = &originals[1];
    wrapper.readback = Some(readback);
    let product = |id: &OpaqueId| {
        [&forecast, &arrivals, source, hypothesis]
            .into_iter()
            .find(|parent| parent.product_id == *id)
    };
    let bound = wrapper
        .bind(&site, product)
        .context("late refusal bound to its original parents")?;
    let assessment = &bound.assessment;
    assert_eq!(assessment.evaluated_at, now);
    assert_eq!(
        assessment.score.unavailable,
        Some(ConditionUnavailable::NominalLeadRequirementNotMet)
    );
    assert!(
        assessment
            .score
            .nominal_s_lead_s
            .is_some_and(|lead| lead < 0.0)
    );
    assert!(
        assessment
            .score
            .source_model_median_si
            .is_some_and(|value| value > 0.0)
    );
    assert!(assessment.score.value.is_none() && bound.assessment_cutoff.is_none());
    assert!(
        assessment.valid_until_monotonic.is_none() && assessment.valid_until_utc_nanos.is_none()
    );
    let utc = ProtocolTimestamp::from_utc(now.utc.utc());
    assert!(bound.current_at(now.monotonic, utc));
    assert!(!bound.current_at(bound.parent_cutoff_monotonic, utc));
    assert!(!bound.current_at(now.monotonic, bound.parent_cutoff_utc));
    assert!(
        wrapper
            .bind(&site, |id| if id == &source.product_id {
                None
            } else {
                product(id)
            })
            .is_none()
    );

    parents.closed();
    drop(parents);
    let summary = run.finish(true).await;
    assert_eq!(
        summary["signed_decisions"]["terminal"], "upstream_closed",
        "{summary:#}"
    );
    Ok(())
}

async fn wait_child(child: &mut ChildGuard) -> Result<std::process::ExitStatus> {
    timeout(Duration::from_secs(10), async {
        loop {
            if let Some(status) = child.0.try_wait()? {
                return Ok::<_, anyhow::Error>(status);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?
}

fn retain_control(
    output: &Path,
    publication: &Path,
    transcript: &Path,
    public: &str,
    declaration: &str,
) -> Result<()> {
    fs::create_dir(output)?;
    let content = output.join("content");
    fs::create_dir(&content)?;
    for entry in fs::read_dir(publication)? {
        let entry = entry?;
        let name = entry.file_name();
        let label = name.to_string_lossy();
        if label == "declaration.json" || label.starts_with("cut-") && label.ends_with(".json") {
            fs::copy(entry.path(), output.join(name))?;
        }
    }
    for entry in fs::read_dir(publication.join("content"))? {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.path().extension().is_some_and(|ext| ext == "bin")
        {
            fs::copy(entry.path(), content.join(entry.file_name()))?;
        }
    }
    fs::copy(transcript, output.join("independent-receiver.jsonl"))?;
    fs::write(
        output.join("control.json"),
        serde_json::to_vec_pretty(&json!({
            "evidence_class":"component_only",
            "clock_boundary":"authored source and processing clocks; independent local IPC receiver",
            "public_key_hex":public,"declaration_sha256":declaration,"warning_capability":false,
            "independent_receiver_sha256":hash(&fs::read(transcript)?),
        }))?,
    )?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires separate eewd and eewctl binaries via EEW_TEST_DAEMON and EEW_TEST_SHADOW_RECEIVER"]
#[expect(
    clippy::print_stdout,
    reason = "opt-in check retains counted signed evidence"
)]
async fn independent_receiver_authenticates_scoped_source_decisions() -> Result<()> {
    use eew_backend::{decision::DecisionView, site::policy::source_inspection};
    use eew_core::{DecisionAction, DecisionLifecycleRecord};

    let daemon = std::env::var_os("EEW_TEST_DAEMON").context("eewd binary")?;
    let receiver = std::env::var_os("EEW_TEST_SHADOW_RECEIVER").context("eewctl binary")?;
    let root = tempfile::tempdir()?;
    let path = root.path();
    let manual = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_795_000_000_000_000_000)?),
        MonotonicTimestamp::from_nanos(0),
    ));
    let started = manual.now()?;
    let clock = Arc::new(AuthorityClock {
        inner: manual.clone(),
        last: Mutex::new(None),
        authority: Arc::new(Authority {
            failure: Mutex::new(None),
            stop: watch::channel(false).0,
            leases: Mutex::new(Vec::new()),
        }),
    });
    let selection = original_config();
    let publisher = Publisher::new_regional(
        &producer()?,
        &serde_json::to_vec(&selection)?,
        "authored.source.policy",
        started.utc.utc(),
    )?;
    let stamp = ProtocolTimestamp::from_utc(started.utc.utc());
    let (site, config) = authored_policy(stamp, &selection)?;
    let policy = HostSourcePolicy::new(&config, started)?;
    let site_snapshot = policy.site().clone();
    let (inspection_sender, _) = source_inspection::channel(&policy);
    let mut inspection_receiver = inspection_sender.subscribe();
    let inspection = source_inspection::Inspection {
        schema_version: source_inspection::SCHEMA.to_owned(),
        site_id: site_snapshot.site_id.clone(),
        site_revision: site_snapshot.revision,
        profile_id: policy.profile().policy_id.clone(),
        policy_sha256: policy.policy_sha256(),
        readback: None,
        service_instance_id: OpaqueId::new("service_instance_id", "authored-conditional")?,
        stream_epoch: OpaqueId::new("stream_epoch", "authored-epoch")?,
    };
    let (run, parents) = start(
        path,
        0,
        producer()?,
        Configuration {
            original: config,
            policy,
            authority: "authored-conditional-receiver".to_owned(),
        },
        started,
        clock.clone(),
        Some(inspection_sender),
    )?;
    let sites: site_arrivals::Selection =
        file_selection(path, "target-input.json", &json!([site]))?;
    let (sites, _) = site_arrivals::start(
        path,
        0,
        producer()?,
        sites.read()?,
        &publisher.summary,
        started,
        clock.clone(),
        Some(parents.clone()),
        false,
    )?;
    let request: source_prediction::Selection = file_selection(
        path,
        "prediction-input.json",
        &authored_forecast_request(&selection),
    )?;
    let (forecasts, _) = source_prediction::start(
        path,
        0,
        request.read()?,
        &publisher.summary,
        started,
        clock,
        Some(parents.clone()),
        false,
    )?;
    let declaration = &run.decisions.declaration;
    let directory = path.join(
        declaration["directory"]
            .as_str()
            .context("decision directory")?,
    );
    let declaration_sha = declaration["declaration_sha256"]
        .as_str()
        .context("declaration pin")?
        .to_owned();
    let key = path.join("fixture.pk8");
    let output = process(Path::new(&receiver))
        .args(["--json", "development-signing-key", "--output"])
        .arg(&key)
        .output()?;
    anyhow::ensure!(output.status.success(), "fixture key creation failed");
    let public: Value = serde_json::from_slice(&output.stdout)?;
    let public = public["public_key_hex"].as_str().context("public pin")?;
    #[cfg(windows)]
    let endpoint = format!(
        r"\\.\pipe\eew-conditional-policy-fixture-{}",
        std::process::id()
    );
    #[cfg(unix)]
    let endpoint = path
        .join("relay.sock")
        .to_str()
        .context("socket path")?
        .to_owned();
    let relay_log = path.join("relay.log");
    let mut relay = ChildGuard(
        regional_relay(
            Path::new(&daemon),
            &endpoint,
            &key,
            &directory,
            &declaration_sha,
        )
        .stdout(Stdio::from(fs::File::create(
            path.join("relay-stdout.log"),
        )?))
        .stderr(Stdio::from(fs::File::create(&relay_log)?))
        .spawn()?,
    );
    let transcript = path.join("source-decisions-received.jsonl");
    let mut observer = ChildGuard(
        process(Path::new(&receiver))
            .args([
                "--json",
                "decision",
                "receive-shadow",
                "--endpoint",
                &endpoint,
                "--trusted-key",
                public,
                "--output",
            ])
            .arg(&transcript)
            .args([
                "--maximum-updates",
                "8",
                "--maximum-sessions",
                "16",
                "--deadline-millis",
                "30000",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::from(fs::File::create(path.join("observer.log"))?))
            .spawn()?,
    );
    timeout(Duration::from_secs(8), async {
        loop {
            anyhow::ensure!(
                relay.0.try_wait()?.is_none(),
                "conditional relay stopped: {}",
                fs::read_to_string(&relay_log)?
            );
            if fs::read_to_string(&transcript)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .any(|r| r["adopted"] == true)
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await??;
    let event_root = path.join("events");
    let mut event_ledger = BackendLifecycle::open_or_create(
        &event_root,
        BackendLifecycleSettings {
            evidence_class: EvidenceClass::ComponentOnly,
            producer: EventLifecycleProducer {
                software_sha256: crate::current_binary_hash()?,
                configuration_sha256: ContentHash::from_hex(
                    &publisher.summary.configuration_sha256,
                )?,
            },
            max_events: 2,
            max_evidence_refs: 4,
            max_lineage_refs: 4,
            max_commits: 16,
            max_storage_bytes: 4 * 1024 * 1024,
        },
        ContentHash::from_hex(&hash(b"authored-source-events"))?,
        ContentHash::from_hex(&hash(b"authored-conditional-clock"))?,
        manual.clone(),
    )?;
    let event_registration = hash(&fs::read(event_root.join("registration.json"))?);
    manual.advance(DurationNanos::from_nanos(10_000_000_000))?;
    let published = manual.now()?;
    let mut events = Vec::new();
    for label in ["a", "b"] {
        event_ledger.submit(authored_birth(label)?)?;
        let record = timeout(Duration::from_secs(5), async {
            loop {
                if let Some(receipt) = event_ledger.poll()? {
                    break receipt
                        .revisions
                        .into_iter()
                        .next()
                        .context("registered event birth");
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await??;
        events.push(record);
    }
    let event_head = event_ledger.head();
    event_ledger.close().await?;
    let original_a = native_parents(
        "a",
        34.0,
        &publisher.summary,
        started,
        published,
        &events[0],
    )?;
    let original_b = native_parents(
        "b",
        33.99,
        &publisher.summary,
        started,
        published,
        &events[1],
    )?;
    let mut current = BTreeMap::new();
    let mut readbacks = Vec::new();
    for (original, expected) in [(&original_a, 2), (&original_b, 4)] {
        source_prediction::offer(&forecasts.dispatch, original, true);
        current.extend(original.iter().map(|p| (p.product_id.clone(), p.clone())));
        site_arrivals::offer(&sites.dispatch, &current);
        wait_for(&directory, expected).await.with_context(|| {
            format!(
                "site={:?}, forecast={:?}, assessment={:?}, decision={:?}, relay={}",
                sites.dispatch.status.failure(),
                forecasts.dispatch.status.failure(),
                run.assessments.dispatch.status.failure(),
                run.decisions.dispatch.status.failure(),
                fs::read_to_string(path.join("relay-stdout.log")).unwrap_or_default(),
            )
        })?;
        let expected_cut = u64::try_from(expected)?;
        let readback = timeout(Duration::from_secs(5), async {
            loop {
                if let Some(readback) = inspection_receiver.borrow_and_update().clone()
                    && readback.cut.ordinal >= expected_cut
                {
                    return Ok::<_, anyhow::Error>(readback);
                }
                inspection_receiver.changed().await?;
            }
        })
        .await??;
        let bytes = fs::read(directory.join(format!("cut-{:08}.json", readback.cut.ordinal)))?;
        assert_eq!(hash(&bytes), readback.cut.sha256.to_hex());
        let durable: Value = serde_json::from_slice(&bytes)?;
        let published_view: DecisionView =
            serde_json::from_value(durable["decision_view"].clone())?;
        assert_eq!(
            published_view.registration_sha256,
            readback.cut.registration_sha256
        );
        assert_eq!(
            published_view.acknowledged_head,
            readback.cut.acknowledged_head
        );
        assert_eq!(
            durable["reference_payload_sha256"],
            readback.cut.assessment_sha256.to_hex()
        );
        assert_eq!(
            durable["evaluation_sha256"],
            readback.cut.evaluation_sha256.to_hex()
        );
        let mut parents: BTreeMap<_, ProductEnvelope> = readback
            .original
            .lineage
            .iter()
            .map(|pin| {
                let digest = pin.sha256.context("conditional assessment parent digest")?;
                let file = directory
                    .join("content")
                    .join(format!("{}.bin", digest.to_hex()));
                let parent = fs::read(file)?;
                assert_eq!(hash(&parent), digest.to_hex());
                Ok((pin.id.clone(), serde_json::from_slice(&parent)?))
            })
            .collect::<Result<_>>()?;
        let source_id = readback.original.lineage[2].id.clone();
        let mut inspection = inspection.clone();
        inspection.readback = Some(readback);
        let bound = inspection
            .bind(&site_snapshot, |id| parents.get(id))
            .context("bound scored assessment")?;
        let score = bound.assessment.score.value.context("conditional score")?;
        assert!((0.5..=1.0).contains(&score));
        let (mono, utc) = bound
            .assessment_cutoff
            .context("original assessment lease")?;
        let evaluation = bound.assessment.evaluated_at;
        let evaluated = ProtocolTimestamp::from_utc(evaluation.utc.utc());
        assert!(bound.current_at(evaluation.monotonic, evaluated));
        assert!(!bound.current_at(mono, evaluated));
        assert!(!bound.current_at(evaluation.monotonic, utc));
        parents.remove(&source_id).context("original source")?;
        assert!(
            inspection
                .bind(&site_snapshot, |id| parents.get(id))
                .is_none()
        );
        readbacks.push(inspection);
    }
    for lost in original_a {
        current.remove(&lost.product_id);
    }
    site_arrivals::offer(&sites.dispatch, &current);
    let after_loss = wait_for(&directory, 6).await?;
    let view: DecisionView = serde_json::from_value(after_loss[5]["decision_view"].clone())?;
    let owner = view.recorded_owner()?.context("loss checkpoint")?;
    let survivors = owner
        .records()
        .filter(|record| !record.state.is_terminal())
        .collect::<Vec<_>>();
    assert_eq!(survivors.len(), 1);
    assert_eq!(survivors[0].basis.event_refs, [events[1].identity]);
    manual.advance(DurationNanos::from_nanos(3_000_000_000))?;
    wait_for(&directory, 7).await?;
    assert_eq!(sites.finish().await["journal_terminal_state"], "closed");
    assert_eq!(forecasts.finish().await["journal_terminal_state"], "closed");
    drop(parents);
    let summary = run.finish(true).await;
    assert!(inspection_receiver.borrow().is_none());
    assert_eq!(
        summary["signed_decisions"]["terminal"], "upstream_closed",
        "{summary:#}"
    );
    let published = wait_for(&directory, 8).await?;
    assert_eq!(published.len(), 8);
    let status = wait_child(&mut observer).await?;
    assert!(
        status.success(),
        "{}\n{}",
        fs::read_to_string(path.join("observer.log"))?,
        fs::read_to_string(&relay_log)?
    );
    let received = fs::read_to_string(&transcript)?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let adopted: Vec<_> = received.iter().filter(|r| r["adopted"] == true).collect();
    assert_eq!(adopted.len(), published.len());
    let mut actions = Vec::new();
    for (row, expected) in adopted.iter().zip(&published) {
        let message: Value = serde_json::from_str(
            row["wire"]["message_utf8"]
                .as_str()
                .context("signed message")?,
        )?;
        let product = if let Some(products) = message["products"].as_array() {
            &products[0]
        } else {
            &message["changes"][0]["product"]
        };
        assert_eq!(product["payload"], expected["decision_view"]);
        assert_eq!(product["revision"], expected["ordinal"]);
        let revisions: Vec<DecisionLifecycleRecord> =
            serde_json::from_value(expected["decision_revisions"].clone())?;
        for record in revisions {
            assert_eq!(record.basis.event_refs.len(), 1);
            if matches!(
                record.action,
                DecisionAction::Issue | DecisionAction::Update
            ) {
                let assessment = expected["reference_payload_sha256"]
                    .as_str()
                    .context("signed assessment pin")?;
                let envelope: ProductEnvelope = serde_json::from_slice(&fs::read(
                    directory.join("content").join(format!("{assessment}.bin")),
                )?)?;
                let [_, _, source, hypothesis] = envelope.lineage.as_slice() else {
                    anyhow::bail!("assessment missing original event pins");
                };
                let read = |lineage: &LineageReference| -> Result<ProductEnvelope> {
                    let digest = lineage.sha256.context("original event digest")?;
                    let bytes = fs::read(
                        directory
                            .join("content")
                            .join(format!("{}.bin", digest.to_hex())),
                    )?;
                    assert_eq!(hash(&bytes), digest.to_hex());
                    Ok(serde_json::from_slice(&bytes)?)
                };
                assert_eq!(
                    record.basis.event_refs,
                    [source_event::match_revision(
                        &read(source)?,
                        &read(hypothesis)?
                    )?]
                );
            }
            actions.push(record.action);
        }
    }
    for action in [
        DecisionAction::Issue,
        DecisionAction::Update,
        DecisionAction::Cancel,
        DecisionAction::Expire,
    ] {
        assert!(actions.contains(&action), "{actions:?}");
    }
    assert_eq!(
        actions
            .iter()
            .filter(|a| **a == DecisionAction::Issue)
            .count(),
        2
    );
    assert_eq!(
        actions
            .iter()
            .filter(|a| **a == DecisionAction::Cancel)
            .count(),
        1
    );
    assert_eq!(
        actions
            .iter()
            .filter(|a| **a == DecisionAction::Expire)
            .count(),
        1
    );
    let cut = &published[1];
    let final_view: DecisionView = serde_json::from_value(published[7]["decision_view"].clone())?;
    let retained = eew_backend::decision::BackendDecision::read_snapshot(
        directory.join("decisions"),
        final_view.registration_sha256,
        final_view.acknowledged_head,
    )?;
    assert!(!retained.has_unacknowledged_tail());
    let terminal_owner = final_view.recorded_owner()?.context("final checkpoint")?;
    let terminal_records = terminal_owner.records().collect::<Vec<_>>();
    assert_eq!(terminal_records.len(), events.len());
    for (event, action) in events
        .iter()
        .zip([DecisionAction::Cancel, DecisionAction::Expire])
    {
        let record = terminal_records
            .iter()
            .find(|record| record.basis.event_refs == [event.identity])
            .context("terminal record for exact registered event revision")?;
        assert_eq!(record.action, action);
        assert!(record.state.is_terminal());
    }
    drop(retained);

    // Restart the normal relay on the same stopped publication. The independent
    // receiver resumes from the exact transcript of both original lifecycles.
    relay.0.kill()?;
    let _ = relay.0.wait()?;
    #[cfg(windows)]
    let resumed_endpoint = format!("{endpoint}-resume");
    #[cfg(unix)]
    let resumed_endpoint = path
        .join("resumed.sock")
        .to_str()
        .context("resumed socket path")?
        .to_owned();
    let resumed_transcript = path.join("source-decisions-resumed.jsonl");
    let prior_digest = hash(&fs::read(&transcript)?);
    {
        let resumed_log = path.join("resumed-relay.log");
        let log = fs::File::create(&resumed_log)?;
        let _resumed_relay = ChildGuard(
            regional_relay(
                Path::new(&daemon),
                &resumed_endpoint,
                &key,
                &directory,
                &declaration_sha,
            )
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .spawn()?,
        );
        let reopened = process(Path::new(&receiver))
            .args([
                "--json",
                "decision",
                "receive-shadow",
                "--endpoint",
                &resumed_endpoint,
                "--trusted-key",
                public,
                "--resume-from",
            ])
            .arg(&transcript)
            .args(["--resume-sha256", &prior_digest, "--output"])
            .arg(&resumed_transcript)
            .args([
                "--maximum-updates",
                "1",
                "--maximum-sessions",
                "16",
                "--deadline-millis",
                "8000",
            ])
            .output()?;
        assert!(
            reopened.status.success(),
            "{}
{}",
            String::from_utf8_lossy(&reopened.stderr),
            fs::read_to_string(resumed_log)?
        );
    }
    assert_eq!(hash(&fs::read(&transcript)?), prior_digest);
    let resumed = fs::read_to_string(&resumed_transcript)?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(resumed[0]["resumed_transcript_sha256"], prior_digest);
    let mut resumed_cuts = resumed.iter().filter(|row| row["adopted"] == true);
    let recovered = resumed_cuts.next().context("resumed terminal cut")?;
    assert!(resumed_cuts.next().is_none());
    let before_restart = adopted.last().context("terminal cut before restart")?;
    assert_eq!(recovered["continuity"], "same_cut_reconstructed");
    assert_eq!(
        recovered["logical_sequence"],
        before_restart["logical_sequence"]
    );
    assert_eq!(
        recovered
            .get("acknowledged_decision")
            .context("resumed decision owner")?,
        before_restart
            .get("acknowledged_decision")
            .context("original decision owner")?
    );
    let challenge = |rows: &[Value], session: &Value| -> Result<Sha256Hex> {
        let request = rows
            .iter()
            .find(|row| row["record_type"] == "session_request" && &row["session"] == session)
            .context("original signed session challenge")?;
        Ok(serde_json::from_value(
            request["request"]["session_nonce"].clone(),
        )?)
    };
    assert_ne!(
        challenge(&received, &before_restart["session"])?,
        challenge(&resumed, &recovered["session"])?
    );
    let snapshot: Value = serde_json::from_str(
        recovered["wire"]["message_utf8"]
            .as_str()
            .context("signed resumed snapshot")?,
    )?;
    assert_eq!(
        snapshot["products"][0]["payload"],
        published[7]["decision_view"]
    );
    assert_eq!(snapshot["products"][0]["revision"], published[7]["ordinal"]);
    let old_footer = received.last().context("closed original transcript")?;
    let new_footer = resumed.last().context("closed resumed transcript")?;
    assert_ne!(
        old_footer["regional_resume"]["cut"]["service"],
        new_footer["regional_resume"]["cut"]["service"]
    );
    assert_eq!(new_footer["state_updates"], 1);
    assert_eq!(new_footer["warning_capability"], false);
    assert_eq!(new_footer["protective_action_capability"], false);
    let verified = process(Path::new(&receiver))
        .args(["--json", "decision", "verify-events", "--root"])
        .arg(directory.join("decisions"))
        .args([
            "--registration-sha256",
            &final_view.registration_sha256.to_hex(),
            "--acknowledged-sequence",
            &final_view.acknowledged_head.sequence.to_string(),
            "--acknowledged-commit-sha256",
            &final_view.acknowledged_head.commit_sha256.to_hex(),
            "--event-root",
        ])
        .arg(&event_root)
        .args([
            "--event-registration-sha256",
            &event_registration,
            "--event-acknowledged-sequence",
            &event_head.sequence.to_string(),
            "--event-acknowledged-commit-sha256",
            &event_head.commit_sha256.to_hex(),
        ])
        .output()?;
    assert!(
        verified.status.success(),
        "{}
{}",
        String::from_utf8_lossy(&verified.stdout),
        String::from_utf8_lossy(&verified.stderr)
    );
    let event_report: Value = serde_json::from_slice(&verified.stdout)?;
    assert_eq!(
        event_report["status"],
        "all_declared_event_references_matched"
    );
    assert_eq!(
        event_report["event_reference_binding"]["all_matches_within_acknowledged_prefixes"],
        true
    );
    let references = event_report["event_reference_binding"]["references"]
        .as_array()
        .context("event references")?;
    assert_eq!(references.len(), events.len());
    for event in events {
        let identity = serde_json::to_value(event.identity)?;
        let row = references
            .iter()
            .find(|row| row["reference"] == identity)
            .context("emitted event identity")?;
        let exact = ContentHash::from_hex(&hash(&serde_json::to_vec(&event)?))?;
        assert_eq!(
            row["matched_revision"]["canonical_record_sha256"],
            serde_json::to_value(exact)?
        );
        assert_eq!(
            row["matched_revision"]["emission_within_acknowledged_prefix"],
            true
        );
    }
    if let Some(output) = std::env::var_os("EEW_TEST_SOURCE_POLICY_EVIDENCE") {
        retain_control(
            Path::new(&output),
            &directory,
            &transcript,
            public,
            &declaration_sha,
        )?;
        fs::copy(
            &resumed_transcript,
            Path::new(&output).join("resumed-receiver.jsonl"),
        )?;
        fs::write(
            Path::new(&output).join("registered-event-binding.json"),
            verified.stdout,
        )?;
        fs::write(
            Path::new(&output).join("scored-site-readbacks.json"),
            serde_json::to_vec_pretty(&readbacks)?,
        )?;
    }
    let issued = cut["reference_payload_sha256"]
        .as_str()
        .context("issued assessment")?;
    let assessment: ProductEnvelope = serde_json::from_slice(&fs::read(
        directory.join("content").join(format!("{issued}.bin")),
    )?)?;
    for (index, label) in [(0, "forecast"), (2, "source"), (3, "hypothesis")] {
        let digest = assessment.lineage[index].sha256.context("original pin")?;
        let original = directory
            .join("content")
            .join(format!("{}.bin", digest.to_hex()));
        let saved = fs::read(&original)?;
        fs::write(&original, format!("changed authored {label}"))?;
        #[cfg(windows)]
        let refusal_endpoint = format!("{endpoint}-tampered-{label}");
        #[cfg(unix)]
        let refusal_endpoint = path
            .join(format!("bad-{label}.sock"))
            .to_str()
            .context("tamper-check socket path")?
            .to_owned();
        let refusal_log = path.join(format!("refusal-{label}.log"));
        let log = fs::File::create(&refusal_log)?;
        let mut refusal = ChildGuard(
            regional_relay(
                Path::new(&daemon),
                &refusal_endpoint,
                &key,
                &directory,
                &declaration_sha,
            )
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .spawn()?,
        );
        assert!(!wait_child(&mut refusal).await?.success(), "{label}");
        let error = fs::read_to_string(&refusal_log)?;
        assert!(error.contains("content hash mismatch"), "{label}: {error}");
        fs::write(original, saved)?;
    }
    println!(
        "{}",
        json!({"signed_cuts":adopted.len(),"actions":actions,"scoped_cancellation":true,
        "resumed_exact_terminal_cut":true,"tampered_forecast_refused":true,"tampered_original_event_refused":true,
        "registered_event_references":references.len(),"warning_capability":false,"qualification":RELEASE_STAGE_ID})
    );
    Ok(())
}
