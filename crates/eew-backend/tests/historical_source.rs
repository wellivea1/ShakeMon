//! Authored historical source products through verified metadata and backend state.
use eew_backend::{
    BackendService, FileReference, HistoricalSession, ReferenceKind, source::HistoricalSourceConfig,
};
use eew_products::{
    arrival::{Phase, VelocityModel},
    geometry::{GeoPoint, great_circle_km},
    grid::Grid,
    source_v2::SourceRevisionV2,
};
use eew_protocol::{
    BuildIdentity, COMMAND_SCHEMA, Command, CommandArguments, CommandStatus, CommandType, Limits,
    OpaqueId, PROTOCOL_VERSION, ProducerIdentity, ProductKind, ProtocolTimestamp, Sha256Hex,
};
use eew_source::SourceConfig;
use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use sha2::{Digest, Sha256};
use std::{error::Error, fs};
const START: i64 = 1_484_006_400_000_000_000;
fn id(text: &str) -> Result<OpaqueId, Box<dyn Error>> {
    Ok(OpaqueId::new("test", text)?)
}
fn service() -> Result<BackendService, Box<dyn Error>> {
    Ok(BackendService::new(
        "service.source",
        "epoch.source",
        ProducerIdentity {
            component: "eew-backend".to_owned(),
            build: BuildIdentity {
                build_id: id("build.source")?,
                commit_sha: "0".repeat(40),
                version: "test".to_owned(),
                target: "test".to_owned(),
                dirty: false,
            },
            configuration_sha256: Sha256Hex::parse(&"0".repeat(64))?,
        },
        ProtocolTimestamp::parse("2026-10-09T00:00:00Z")?,
        Limits {
            maximum_message_bytes: 16_777_216,
            maximum_snapshot_products: 10_000,
            maximum_delta_changes: 4096,
            maximum_waveform_viewport_samples: 262_144,
            journal_capacity: 100_000,
            maximum_monitored_sites: 32,
        },
    )?)
}
fn command(
    service: &BackendService,
    kind: CommandType,
    args: CommandArguments,
    label: &str,
) -> Result<Command, Box<dyn Error>> {
    Ok(Command {
        schema_version: COMMAND_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: id(&format!("message.{label}"))?,
        command_id: id(label)?,
        generated_utc: ProtocolTimestamp::parse("2026-10-09T00:00:00Z")?,
        client_instance_id: id("client.source")?,
        expected_service_instance_id: id("service.source")?,
        expected_stream_epoch: service.store().journal().stream_epoch().clone(),
        command_type: kind,
        arguments: args,
    })
}
fn config() -> Result<HistoricalSourceConfig, Box<dyn Error>> {
    Ok(HistoricalSourceConfig {
        ground_motion: None,
        intensity: None,
        fitting: SourceConfig {
            model: VelocityModel::new("authored-constant-reference/1", 6.0, 3.5, 0.1)?,
            grid: Grid::new("source-authored", 34.5, 35.5, -118.5, -117.5, 21, 21)?,
            fixed_depth_km: 10.0,
            additional_depths_km: Vec::new(),
            residual_tolerance_s: 0.3,
            minimum_stations: 4,
            maximum_hypotheses: 4,
            maximum_observations: 64,
            maximum_distance_km: 200.0,
            refinement_rounds: 3,
            maximum_evaluations: 2_000_000,
            search_strategy: eew_source::SearchStrategy::CoarseConsensusV1,
        },
        availability_delay_nanos: 200_000_000,
        observation_window_nanos: 30_000_000_000,
        event_lease_nanos: 10_000_000_000,
        maximum_updates: 64,
        maximum_total_evaluations: 20_000_000,
    })
}
#[expect(
    clippy::cast_possible_truncation,
    reason = "bounded authored onset offsets, rounded to exact nanoseconds"
)]
fn fixture(
    concurrent: bool,
) -> Result<(tempfile::TempDir, std::path::PathBuf, GeoPoint), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let config = config()?;
    let actual = GeoPoint::new(35.013, -118.027, 10.0)?;
    let stations = [
        (34.7, -118.0),
        (35.3, -118.0),
        (35.0, -118.3),
        (35.0, -117.7),
        (34.8, -118.2),
        (35.2, -117.8),
    ];
    let mut xml = String::from(
        "<FDSNStationXML xmlns=\"http://www.fdsn.org/xml/station/1\" schemaVersion=\"1.2\"><Source>authored</Source><Created>2017-01-01T00:00:00Z</Created><Network code=\"CI\" startDate=\"2016-01-01T00:00:00Z\">",
    );
    let mut phase = String::from("700001 eq l 2017/1/10,00:00:00.003 0.0 0.0 50.0 1.2 l 1.0\n");
    for (i, (lat, lon)) in stations.into_iter().enumerate() {
        xml.push_str(&format!(r#"<Station code="STA{i}" startDate="2016-01-01T00:00:00Z"><Latitude>{lat}</Latitude><Longitude>{lon}</Longitude><Elevation>100</Elevation><Site><Name>Authored</Name></Site><Channel code="HHZ" locationCode="00" startDate="2016-01-01T00:00:00Z"><Latitude>{lat}</Latitude><Longitude>{lon}</Longitude><Elevation>100</Elevation><Depth>0</Depth><Azimuth>0</Azimuth><Dip>-90</Dip><SampleRate>100</SampleRate><Response><InstrumentSensitivity><Value>2000</Value><Frequency>10</Frequency><InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits></InstrumentSensitivity></Response></Channel></Station>"#));
        let receiver = GeoPoint::new(lat, lon, -0.1)?;
        let mut sources = vec![(actual, 100_000_000)];
        if concurrent {
            sources.push((GeoPoint::new(35.12, -117.88, 10.0)?, 2_100_000_000));
        }
        let phases = if concurrent {
            vec![Phase::P, Phase::S]
        } else {
            vec![Phase::P]
        };
        for (source, origin) in sources {
            for &wave_phase in &phases {
                let offset = origin
                    + (config
                        .fitting
                        .model
                        .travel_time_s(wave_phase, &source, &receiver)
                        * 1_000_000_000.0)
                        .round() as i64
                    - 3_000_000;
                phase.push_str(&format!(
                    "CI STA{i} HHZ 00 0.0 0.0 999.0 {} c. i 0.8 3.0 {}.{:09}\n",
                    wave_phase.label(),
                    offset / 1_000_000_000,
                    offset % 1_000_000_000
                ));
            }
        }
    }
    xml.push_str("</Network></FDSNStationXML>");
    let waveform = encode(
        &MseedRecord::new_v3()
            .with_nslc("CI", "STA0", "00", "HHZ")
            .with_start_time(NanoTime {
                year: 2017,
                day: 10,
                hour: 0,
                minute: 0,
                second: 0,
                nanosecond: 0,
            })
            .with_sample_rate(100.0)
            .with_encoding(EncodingFormat::Int32)
            .with_samples(Samples::Int(vec![1; 100])),
    )?;
    let mut files = Vec::new();
    for (name, kind, bytes) in [
        (
            "wave.ms",
            ReferenceKind::WaveformObject,
            waveform.as_slice(),
        ),
        ("meta.xml", ReferenceKind::StationMetadata, xml.as_bytes()),
        (
            "event.phase",
            ReferenceKind::ExternalStpPhases,
            phase.as_bytes(),
        ),
    ] {
        let path = dir.path().join(name);
        fs::write(&path, bytes)?;
        files.push(FileReference {
            metadata_source_url: None,
            kind,
            path,
            sha256: format!("{:x}", Sha256::digest(bytes)),
            canonical_source: (kind == ReferenceKind::WaveformObject)
                .then(|| "FDSN:CI_STA0_00_H_H_Z".to_owned()),
        });
    }
    let descriptor = HistoricalSession {
        schema_version: eew_backend::historical::HISTORICAL_SESSION_SCHEMA_V4.to_owned(),
        metadata_parser_identity: None,
        station_motion_development: None,
        system_source_development: None,
        station_processing: None,
        source_development: Some(config),
        session_id: "source.authored".to_owned(),
        evidence_class: "synthetic_fault_injection".to_owned(),
        provider: "authored-provider".to_owned(),
        endpoint: "authored-endpoint".to_owned(),
        start_unix_nanos: START,
        end_exclusive_unix_nanos: START + 30_000_000_000,
        channels: vec!["FDSN:CI_STA0_00_H_H_Z".to_owned()],
        files,
        expected_stream_registry: None,
        external_reference: None,
        metadata_source_url: Some("https://example.invalid/authored".to_owned()),
    };
    let path = dir.path().join("session.json");
    fs::write(&path, serde_json::to_vec(&descriptor)?)?;
    Ok((dir, path, actual))
}
#[test]
fn historical_source_consumes_opt_in_search_without_changing_legacy_admission()
-> Result<(), Box<dyn Error>> {
    let (_dir, path, actual) = fixture(false)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    let fitting = &mut descriptor
        .source_development
        .as_mut()
        .ok_or("source config")?
        .fitting;
    fitting.grid = Grid::new("source-authored", 34.5, 35.5, -118.5, -117.5, 2, 2)?;
    fitting.refinement_rounds = 4;
    for strategy in [
        eew_source::SearchStrategy::CoarseConsensusV1,
        eew_source::SearchStrategy::RefineSeedBeamV1,
    ] {
        descriptor
            .source_development
            .as_mut()
            .ok_or("source config")?
            .fitting
            .search_strategy = strategy;
        fs::write(&path, serde_json::to_vec(&descriptor)?)?;
        let mut backend = service()?;
        let opened = backend.handle(&command(
            &backend,
            CommandType::OpenVerifiedReplay,
            CommandArguments {
                descriptor_path: Some(path.display().to_string()),
                ..Default::default()
            },
            "open-search-profile",
        )?)?;
        assert_eq!(
            opened.result.status,
            CommandStatus::Completed,
            "{:?}",
            opened.result
        );
        seek(&mut backend, 9_000_000_000, "seek-search-profile")?;
        let products = backend.store().products();
        let sources: Vec<_> = products
            .iter()
            .filter(|product| {
                product.product_kind == ProductKind::SourceRevision
                    && product.lifecycle.is_current()
            })
            .collect();
        if strategy == eew_source::SearchStrategy::CoarseConsensusV1 {
            assert!(
                sources.is_empty(),
                "legacy coarse grid has no accepted source"
            );
        } else {
            assert_eq!(sources.len(), 1);
            let source: SourceRevisionV2 = serde_json::from_value(sources[0].payload.clone())?;
            assert!(
                great_circle_km(source.geometry.hypocenter().ok_or("hypocenter")?, &actual) < 0.2
            );
            assert!(source.horizontal_uncertainty_km.is_none());
            assert!(sources[0].lineage.iter().any(|input| input.kind
                == eew_protocol::LineageKind::Configuration
                && input.sha256.is_some()));
        }
    }
    Ok(())
}

#[test]
fn backend_publishes_computed_source_at_modeled_availability_then_expires()
-> Result<(), Box<dyn Error>> {
    let (_dir, path, actual) = fixture(false)?;
    let mut service = service()?;
    let opened = service.handle(&command(
        &service,
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(path.display().to_string()),
            ..Default::default()
        },
        "open",
    )?)?;
    assert_eq!(
        opened.result.status,
        CommandStatus::Completed,
        "{:?}",
        opened.result
    );
    assert!(
        !service
            .store()
            .products()
            .iter()
            .any(|p| p.product_kind == ProductKind::SourceRevision)
    );
    seek(&mut service, 5_400_000_000, "before-fourth-station")?;
    assert!(
        scientific(&service).is_empty(),
        "future external references leaked before modeled availability"
    );
    let outcome = service.handle(&command(
        &service,
        CommandType::Seek,
        CommandArguments {
            seek_position_ns: Some(9_000_000_000),
            ..Default::default()
        },
        "seek",
    )?)?;
    assert_eq!(
        outcome.result.status,
        CommandStatus::Completed,
        "{:?}",
        outcome.result
    );
    let products = service.store().products();
    let source = products
        .iter()
        .find(|p| p.product_kind == ProductKind::SourceRevision && p.lifecycle.is_current())
        .ok_or("no computed source")?;
    let source: SourceRevisionV2 = serde_json::from_value(source.payload.clone())?;
    source.validate()?;
    assert!(
        great_circle_km(
            source.geometry.hypocenter().ok_or("no hypocenter")?,
            &actual
        ) < 0.2
    );
    assert!((source.origin_time.nominal_s - 0.1).abs() < 0.02);
    assert!(source.origin_time.earliest_s.is_none());
    assert!(source.horizontal_uncertainty_km.is_none());
    assert!(
        products
            .iter()
            .any(|p| p.product_kind == ProductKind::EventHypothesis)
    );
    assert_eq!(
        products
            .iter()
            .filter(|p| p.product_kind == ProductKind::ArrivalField && p.lifecycle.is_current())
            .count(),
        2
    );
    let end = service.handle(&command(
        &service,
        CommandType::Seek,
        CommandArguments {
            seek_position_ns: Some(29_000_000_000),
            ..Default::default()
        },
        "end",
    )?)?;
    assert_eq!(end.result.status, CommandStatus::Completed);
    assert!(!service.store().products().iter().any(|p| matches!(
        p.product_kind,
        ProductKind::SourceRevision | ProductKind::EventHypothesis | ProductKind::ArrivalField
    ) && p.lifecycle.is_current()));
    Ok(())
}

#[test]
fn source_reference_predictions_bind_original_parent_and_follow_replay_expiry()
-> Result<(), Box<dyn Error>> {
    check_reference_replay(false)?;
    check_reference_replay(true)
}

fn check_reference_replay(model_footprint: bool) -> Result<(), Box<dyn Error>> {
    use eew_products::source_prediction::{
        DistanceBasis, FIELD_SCHEMA, FaultStyle, FieldConfig, MODEL_ID, ReferenceSiteScenario,
        Region, SourcePredictionField, UnavailableReason,
    };
    let (_dir, path, _actual) = fixture(false)?;
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor
        .source_development
        .as_mut()
        .ok_or("source config")?
        .ground_motion = Some(FieldConfig {
        model_id: MODEL_ID.to_owned(),
        grid: Some(Grid::new(
            "native-reference-scenario",
            34.5,
            35.5,
            -118.5,
            -117.5,
            2,
            2,
        )?),
        region: Region::WesternNorthAmericaActiveShallowCrust,
        fault_style: FaultStyle::Unspecified,
        distance_basis: DistanceBasis::PointSurfaceProjectionScenario,
        reference_site: ReferenceSiteScenario {
            vs30_mps: 760.0,
            label: "authored uniform reference rock; not measured site data".to_owned(),
        },
        selected_sa_periods_s: vec![0.2, 1.0, 3.0],
    });
    descriptor
        .source_development
        .as_mut()
        .ok_or("source config")?
        .intensity = Some(eew_products::source_intensity::FieldConfig {
        component_model_id: eew_products::source_intensity::COMPONENT_MODEL_ID.to_owned(),
        gmice_model_id: eew_products::intensity::WORDEN_BILINEAR_ID.to_owned(),
        region: eew_products::source_intensity::Region::California,
        distance_basis:
            eew_products::source_intensity::DistanceBasis::PointHypocentralRuptureScenario,
    });
    let mut input = serde_json::to_value(&descriptor)?;
    if model_footprint {
        input["source_development"]["ground_motion"]
            .as_object_mut()
            .ok_or("model request")?
            .remove("grid");
    }
    fs::write(&path, serde_json::to_vec(&input)?)?;
    let mut service = service()?;
    let opened = service.handle(&command(
        &service,
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(path.display().to_string()),
            ..Default::default()
        },
        "prediction-open",
    )?)?;
    assert_eq!(
        opened.result.status,
        CommandStatus::Completed,
        "{:?}",
        opened.result
    );
    assert!(
        service
            .capabilities()
            .product_schema_versions
            .iter()
            .any(|s| s == FIELD_SCHEMA)
    );
    seek(&mut service, 5_400_000_000, "prediction-before-parent")?;
    assert!(
        !service
            .store()
            .products()
            .iter()
            .any(|p| p.payload_schema_version == FIELD_SCHEMA)
    );
    seek(&mut service, 9_000_000_000, "prediction-present")?;
    let products = service.store().products();
    let parent = products
        .iter()
        .find(|p| p.payload_schema_version == SourceRevisionV2::SCHEMA && p.lifecycle.is_current())
        .ok_or("source")?;
    let children: Vec<_> = products
        .iter()
        .filter(|p| p.payload_schema_version == FIELD_SCHEMA && p.lifecycle.is_current())
        .map(|p| (*p).clone())
        .collect();
    assert_eq!(children.len(), 5);
    let intensities: Vec<_> = products
        .iter()
        .filter(|p| {
            p.payload_schema_version == eew_products::source_intensity::FIELD_SCHEMA
                && p.lifecycle.is_current()
        })
        .map(|p| (*p).clone())
        .collect();
    assert_eq!(intensities.len(), 2);
    assert!(
        service
            .capabilities()
            .product_schema_versions
            .iter()
            .any(|s| s == eew_products::source_intensity::FIELD_SCHEMA)
    );
    for child in &intensities {
        let field: eew_products::source_intensity::SourceIntensityField =
            serde_json::from_value(child.payload.clone())?;
        field.validate()?;
        let original = children
            .iter()
            .find(|p| p.product_id.as_str() == field.input_prediction.product_id)
            .ok_or("prediction parent")?;
        assert_eq!(
            serde_json::to_value(&field.input_prediction)?,
            original.payload
        );
        assert_eq!(
            field.input_prediction_payload_sha256,
            format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&original.payload)?)
            )
        );
        assert_eq!(child.expiry_utc, original.expiry_utc);
        assert_eq!(child.revision, original.revision);
        assert!(
            field
                .cells
                .iter()
                .all(|c| c.estimate.is_none() && c.total_sigma_mmi.is_none())
        );
    }
    for child in &children {
        child.validate()?;
        let field: SourcePredictionField = serde_json::from_value(child.payload.clone())?;
        field.validate()?;
        assert_eq!(serde_json::to_value(&field.source)?, parent.payload);
        assert_eq!(
            field.source_payload_sha256,
            format!("{:x}", Sha256::digest(serde_json::to_vec(&parent.payload)?))
        );
        assert_eq!(child.revision, parent.revision);
        assert_eq!(child.created_utc, parent.created_utc);
        assert_eq!(child.expiry_utc, parent.expiry_utc);
        assert_eq!(
            field.config.grid.rows(),
            if model_footprint { 1 } else { 2 }
        );
        assert!(field.cells.iter().all(|c| c.prediction.is_none()
            && c.unavailable_reason == Some(UnavailableReason::IncompatibleMagnitude)));
    }
    seek(&mut service, 29_000_000_000, "prediction-expired")?;
    for child in service
        .store()
        .products()
        .iter()
        .filter(|p| p.payload_schema_version == eew_products::source_intensity::FIELD_SCHEMA)
    {
        assert!(!child.lifecycle.is_current());
        let field: eew_products::source_intensity::SourceIntensityField =
            serde_json::from_value(child.payload.clone())?;
        field.validate()?;
        assert!(field.cells.iter().all(|c| c.estimate.is_none()
            && c.unavailable_reason
                == Some(
                    eew_products::source_intensity::IntensityUnavailable::InputPrediction {
                        reason: UnavailableReason::SourceWithdrawn
                    }
                )));
    }
    for child in service
        .store()
        .products()
        .iter()
        .filter(|p| p.payload_schema_version == FIELD_SCHEMA)
    {
        assert!(!child.lifecycle.is_current());
        child.validate()?;
        let field: SourcePredictionField = serde_json::from_value(child.payload.clone())?;
        field.validate()?;
        assert!(field.cells.iter().all(|c| c.prediction.is_none()
            && c.unavailable_reason == Some(UnavailableReason::SourceWithdrawn)));
    }
    seek(&mut service, 9_000_000_000, "prediction-repeat")?;
    let repeated_intensities: Vec<_> = service
        .store()
        .products()
        .iter()
        .filter(|p| {
            p.payload_schema_version == eew_products::source_intensity::FIELD_SCHEMA
                && p.lifecycle.is_current()
        })
        .map(|p| (*p).clone())
        .collect();
    assert_eq!(intensities, repeated_intensities);
    let repeated: Vec<_> = service
        .store()
        .products()
        .iter()
        .filter(|p| p.payload_schema_version == FIELD_SCHEMA && p.lifecycle.is_current())
        .map(|p| (*p).clone())
        .collect();
    assert_eq!(children, repeated);
    Ok(())
}

fn seek(service: &mut BackendService, at: u64, label: &str) -> Result<(), Box<dyn Error>> {
    let outcome = service.handle(&command(
        service,
        CommandType::Seek,
        CommandArguments {
            seek_position_ns: Some(at),
            ..Default::default()
        },
        label,
    )?)?;
    assert_eq!(
        outcome.result.status,
        CommandStatus::Completed,
        "{:?}",
        outcome.result
    );
    Ok(())
}

fn scientific(service: &BackendService) -> Vec<eew_protocol::ProductEnvelope> {
    service
        .store()
        .products()
        .into_iter()
        .filter(|p| {
            matches!(
                p.product_kind,
                ProductKind::SourceRevision
                    | ProductKind::EventHypothesis
                    | ProductKind::ArrivalField
            )
        })
        .cloned()
        .collect()
}

#[test]
fn historical_steps_and_forward_seeks_release_the_same_native_source_products()
-> Result<(), Box<dyn Error>> {
    let (_dir, path, _) = fixture(false)?;
    let open = |backend: &mut BackendService| -> Result<(), Box<dyn Error>> {
        let outcome = backend.handle(&command(
            backend,
            CommandType::OpenVerifiedReplay,
            CommandArguments {
                descriptor_path: Some(path.display().to_string()),
                ..Default::default()
            },
            "open",
        )?)?;
        assert_eq!(outcome.result.status, CommandStatus::Completed);
        Ok(())
    };
    let mut direct = service()?;
    open(&mut direct)?;
    seek(&mut direct, 9_000_000_000, "direct")?;
    let expected = scientific(&direct);
    assert!(
        expected
            .iter()
            .any(|p| p.product_kind == ProductKind::SourceRevision)
    );
    assert!(
        expected
            .iter()
            .any(|p| p.product_kind == ProductKind::EventHypothesis)
    );
    assert!(
        expected
            .iter()
            .any(|p| p.product_kind == ProductKind::ArrivalField)
    );
    seek(&mut direct, 29_000_000_000, "expired")?;
    let expired = scientific(&direct);
    assert!(expired.iter().all(|p| !p.lifecycle.is_current()));

    for (label, steps, seek_after, timed) in [
        ("small", vec![1_000_000_000; 9], false, false),
        ("large", vec![3_000_000_000; 3], false, false),
        ("single", vec![9_000_000_000], false, false),
        ("step_then_seek", vec![7_000_000_000], true, false),
        ("backend_clock", vec![3_000_000_000; 3], false, true),
    ] {
        let mut stepped = service()?;
        open(&mut stepped)?;
        let manual = eew_core::ManualClock::new(
            eew_domain::ServerReceiptTimestamp::new(eew_domain::UtcTimestamp::from_unix_nanos(
                START,
            )?),
            eew_domain::MonotonicTimestamp::from_nanos(0),
        );
        if timed {
            stepped.enable_backend_replay(std::sync::Arc::new(manual.clone()))?;
        }
        let playing = stepped.handle(&command(
            &stepped,
            CommandType::Play,
            CommandArguments::default(),
            "play",
        )?)?;
        assert_eq!(playing.result.status, CommandStatus::Completed);
        for (index, duration) in steps.into_iter().enumerate() {
            if timed {
                manual.advance(eew_domain::DurationNanos::from_nanos(duration))?;
                stepped.drive_execution()?;
                continue;
            }
            let outcome = stepped.handle(&command(
                &stepped,
                CommandType::Step,
                CommandArguments {
                    step_duration_ns: Some(duration),
                    ..Default::default()
                },
                &format!("step.{index}"),
            )?)?;
            assert_eq!(outcome.result.status, CommandStatus::Completed);
        }
        if seek_after {
            seek(&mut stepped, 9_000_000_000, "forward")?;
        }
        assert_eq!(stepped.clock().replay_position_ns, Some(9_000_000_000));
        assert!(
            scientific(&stepped) == expected,
            "{label} release differs from seek"
        );
        let outcome = stepped.handle(&command(
            &stepped,
            CommandType::Step,
            CommandArguments {
                step_duration_ns: Some(20_000_000_000),
                ..Default::default()
            },
            "expire",
        )?)?;
        assert_eq!(outcome.result.status, CommandStatus::Completed);
        assert!(
            scientific(&stepped) == expired,
            "{label} expiry differs from seek"
        );
        seek(&mut stepped, 0, "backward")?;
        assert!(scientific(&stepped).is_empty());
        seek(&mut stepped, 9_000_000_000, "rebuild")?;
        assert!(scientific(&stepped) == expected, "{label} rebuild differs");
    }
    Ok(())
}

#[test]
#[ignore = "requires a permitted retained development descriptor in EEW_REPLAY_RELEASE_SESSION"]
fn retained_development_products_match_step_seek_and_rebuild() -> Result<(), Box<dyn Error>> {
    let path = std::path::PathBuf::from(std::env::var("EEW_REPLAY_RELEASE_SESSION")?);
    let mut backend = service()?;
    let opened = backend.handle(&command(
        &backend,
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(path.display().to_string()),
            ..Default::default()
        },
        "natural.open",
    )?)?;
    assert_eq!(opened.result.status, CommandStatus::Completed);
    let native = |backend: &BackendService| {
        backend
            .store()
            .products()
            .into_iter()
            .filter(|p| {
                !matches!(
                    p.product_kind,
                    ProductKind::ServiceHealth
                        | ProductKind::FeedHealth
                        | ProductKind::HistoricalSession
                        | ProductKind::DiagnosticEvent
                )
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    seek(&mut backend, u64::MAX, "natural.direct")?;
    let target = backend.clock().replay_position_ns.expect("archive cursor");
    assert!(target > 0);
    let expected = native(&backend);
    assert!(expected.iter().any(|p| matches!(
        p.product_kind,
        ProductKind::DetectionObservation
            | ProductKind::PhasePick
            | ProductKind::StationGroundMotion
    )));
    for (label, quantum, timed) in [
        ("small", 1_000_000_000_u64, false),
        ("large", 137_000_000_000, false),
        ("backend_clock", 137_000_000_000, true),
    ] {
        seek(&mut backend, 0, &format!("natural.{label}.reset"))?;
        let manual = eew_core::ManualClock::new(
            eew_domain::ServerReceiptTimestamp::new(eew_domain::UtcTimestamp::from_unix_nanos(
                START,
            )?),
            eew_domain::MonotonicTimestamp::from_nanos(0),
        );
        if timed {
            backend.enable_backend_replay(std::sync::Arc::new(manual.clone()))?;
            let playing = backend.handle(&command(
                &backend,
                CommandType::Play,
                CommandArguments::default(),
                "natural.play",
            )?)?;
            assert_eq!(playing.result.status, CommandStatus::Completed);
        }
        let mut position = 0;
        let mut index = 0;
        while position < target {
            let duration = quantum.min(target - position);
            if timed {
                manual.advance(eew_domain::DurationNanos::from_nanos(duration))?;
                backend.drive_execution()?;
                position += duration;
                continue;
            }
            let stepped = backend.handle(&command(
                &backend,
                CommandType::Step,
                CommandArguments {
                    step_duration_ns: Some(duration),
                    ..Default::default()
                },
                &format!("natural.{label}.{index}"),
            )?)?;
            assert_eq!(stepped.result.status, CommandStatus::Completed);
            position += duration;
            index += 1;
        }
        assert_eq!(backend.clock().replay_position_ns, Some(target));
        assert!(
            native(&backend) == expected,
            "{label} retained native state differs"
        );
    }
    seek(&mut backend, 0, "natural.rebuild.reset")?;
    seek(&mut backend, target, "natural.rebuild")?;
    assert!(
        native(&backend) == expected,
        "retained backward rebuild differs"
    );
    Ok(())
}

#[test]
#[ignore = "requires a permitted coincident session with explicit MMI/direct-motion configuration and a new private result path; no provider contact"]
fn permitted_natural_mmi_and_direct_motion_preserve_original_inputs() -> Result<(), Box<dyn Error>>
{
    use eew_products::{
        direct_motion::{DirectMotionNowcast, SCHEMA as DIRECT_SCHEMA},
        ground_motion_v2::{STATION_MOTION_SCHEMA, StationMotionObservation},
        station_intensity::{STATION_MMI_SCHEMA, StationMmiObservation},
    };
    use std::io::Write;

    let path = std::path::PathBuf::from(std::env::var("EEW_REPLAY_RELEASE_SESSION")?);
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(std::env::var("EEW_REPLAY_RELEASE_RESULT")?)?;
    let verified = eew_backend::historical::verify_file_path(&path)?;
    let config = verified
        .descriptor()
        .station_motion_development
        .as_ref()
        .ok_or("requires explicit motion configuration")?;
    assert!(config.mmi_development);
    let direct_config = config
        .direct_nowcast
        .clone()
        .ok_or("direct configuration")?;
    let source_independent = verified.descriptor().source_development.is_none()
        && verified.descriptor().system_source_development.is_none();
    let mut backend = service()?;
    let opened = backend.handle(&command(
        &backend,
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(path.display().to_string()),
            ..Default::default()
        },
        "natural.motion.open",
    )?)?;
    assert_eq!(
        opened.result.status,
        CommandStatus::Completed,
        "{:?}",
        opened.result
    );
    let mut snapshots = Vec::new();
    for (label, position_ns) in [
        ("545s", 545_000_000_000_u64),
        ("570s", 570_000_000_000),
        ("900s", 900_000_000_000),
    ] {
        seek(
            &mut backend,
            position_ns,
            &format!("natural.motion.cut.{label}"),
        )?;
        assert_eq!(backend.clock().replay_position_ns, Some(position_ns));
        let products = backend.store().products();
        let replay_utc = backend
            .clock()
            .data_time_utc
            .ok_or("data clock")?
            .unix_nanos();
        if source_independent {
            assert!(!products.iter().any(|p| {
                p.product_kind == ProductKind::SourceRevision && p.lifecycle.is_current()
            }));
        }
        let check_parent = |motion: &StationMotionObservation,
                            revision: u64,
                            payload_hash: &str,
                            expiry: i64|
         -> Result<(), Box<dyn Error>> {
            let original = products
                .iter()
                .find(|p| {
                    p.payload_schema_version == STATION_MOTION_SCHEMA
                        && p.product_id.as_str() == motion.observation_id
                        && p.revision.get() == revision
                })
                .ok_or("missing original native motion revision")?;
            assert!(original.lifecycle.is_current());
            assert!(expiry > replay_utc, "derived input motion lease expired");
            assert_eq!(
                payload_hash,
                format!(
                    "{:x}",
                    Sha256::digest(serde_json::to_vec(&original.payload)?)
                )
            );
            let typed: StationMotionObservation = serde_json::from_value(original.payload.clone())?;
            assert_eq!(motion, &typed);
            assert_eq!(
                original.expiry_utc.ok_or("motion lease")?.unix_nanos(),
                expiry
            );
            Ok(())
        };
        let mut mmi_count = 0;
        let mut measures = std::collections::BTreeSet::new();
        for envelope in products.iter().filter(|p| p.lifecycle.is_current()) {
            match envelope.payload_schema_version.as_str() {
                STATION_MMI_SCHEMA => {
                    let value: StationMmiObservation =
                        serde_json::from_value(envelope.payload.clone())?;
                    value.validate()?;
                    assert!(envelope.expiry_utc.ok_or("MMI lease")?.unix_nanos() > replay_utc);
                    check_parent(
                        &value.input_motion,
                        value.input_motion_revision,
                        &value.input_motion_payload_sha256,
                        envelope.expiry_utc.ok_or("MMI lease")?.unix_nanos(),
                    )?;
                    assert!(value.pga.total_sigma_mmi.is_none());
                    assert!(value.pgv.total_sigma_mmi.is_none());
                    mmi_count += 1;
                }
                DIRECT_SCHEMA => {
                    let value: DirectMotionNowcast =
                        serde_json::from_value(envelope.payload.clone())?;
                    value.validate()?;
                    assert!(value.expiry_unix_nanos > replay_utc);
                    assert_eq!(
                        envelope.expiry_utc.ok_or("direct lease")?.unix_nanos(),
                        value.expiry_unix_nanos
                    );
                    assert_eq!(value.config, direct_config);
                    assert!(value.include_mmi && value.live_timing.is_none());
                    for input in &value.inputs {
                        check_parent(
                            &input.motion,
                            input.revision,
                            &input.payload_sha256,
                            input.expiry_unix_nanos,
                        )?;
                    }
                    assert!(
                        value
                            .cells
                            .iter()
                            .all(|c| { c.total_sigma_ln.is_none() && c.mmi_total_sigma.is_none() })
                    );
                    measures.insert(value.measure.label());
                }
                _ => {}
            }
        }
        // Input-span end is a paused replay cut, not the later motion lease
        // deadline. Do not invent expiry by changing the scientific input span.
        assert!(mmi_count > 0, "missing current natural MMI observations");
        assert_eq!(measures, std::collections::BTreeSet::from(["PGA", "PGV"]));
        snapshots.push(backend.snapshot());
    }
    // This is the original snapshot array for independent numerical and client
    // inspection, not a new product representation or a scientific score.
    serde_json::to_writer(&mut output, &snapshots)?;
    output.flush()?;
    Ok(())
}

#[test]
fn revisions_repeat_backwards_seek_and_snapshots_preserve_computed_products()
-> Result<(), Box<dyn Error>> {
    let (_dir, path, _) = fixture(false)?;
    let mut service = service()?;
    service.handle(&command(
        &service,
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(path.display().to_string()),
            ..Default::default()
        },
        "open",
    )?)?;
    seek(&mut service, 9_000_000_000, "first")?;
    let expected = scientific(&service);
    assert!(
        expected
            .iter()
            .any(|p| p.product_kind == ProductKind::SourceRevision && p.revision.get() > 1)
    );
    assert!(
        expected
            .iter()
            .filter(|p| p.product_kind == ProductKind::SourceRevision)
            .flat_map(|p| &p.lineage)
            .all(|p| p.sha256.is_some())
    );
    let snapshot = service.snapshot();
    assert!(
        snapshot
            .products
            .iter()
            .any(|p| p.product_kind == ProductKind::EventHypothesis)
    );
    let cursor = service.store().journal().last_sequence();
    seek(&mut service, 9_000_000_000, "repeat")?;
    assert_eq!(scientific(&service), expected);
    assert_eq!(service.store().journal().last_sequence(), cursor);
    seek(&mut service, 0, "back")?;
    assert!(scientific(&service).is_empty());
    assert_ne!(service.snapshot().stream_epoch, snapshot.stream_epoch);
    seek(&mut service, 9_000_000_000, "forward")?;
    assert_eq!(scientific(&service), expected);
    seek(&mut service, 29_000_000_000, "expired")?;
    assert!(
        scientific(&service)
            .iter()
            .all(|p| !p.lifecycle.is_current())
    );
    seek(&mut service, 9_000_000_000, "restore")?;
    assert_eq!(scientific(&service), expected);
    Ok(())
}

#[tokio::test]
async fn a_reconnected_client_receives_the_current_source_revisions_over_framed_ipc()
-> Result<(), Box<dyn Error>> {
    use eew_backend::{
        ClientSession, DEFAULT_MAX_FRAME_BYTES, client_hello, read_frame, write_frame,
    };
    use eew_protocol::{ClientReducer, LogicalMessage};
    let (_dir, path, _) = fixture(false)?;
    let mut service = service()?;
    service.handle(&command(
        &service,
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(path.display().to_string()),
            ..Default::default()
        },
        "open",
    )?)?;
    seek(&mut service, 9_000_000_000, "source")?;
    let expected = scientific(&service);
    for client in ["client.first", "client.reconnected"] {
        let (server, mut stream) = tokio::io::duplex(1 << 20);
        let build = expected
            .first()
            .ok_or("source products missing")?
            .producer
            .build
            .clone();
        let hello = client_hello(
            client,
            build,
            ProtocolTimestamp::parse("2026-10-09T00:00:00Z")?,
            1 << 20,
        )?;
        write_frame(
            &mut stream,
            &LogicalMessage::ClientHello(Box::new(hello)),
            DEFAULT_MAX_FRAME_BYTES,
        )
        .await?;
        let session = ClientSession::handshake(server, &mut service).await?;
        assert!(matches!(
            read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?,
            LogicalMessage::ServerHello(_)
        ));
        let LogicalMessage::Snapshot(snapshot) =
            read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await?
        else {
            return Err("snapshot missing".into());
        };
        let mut reducer = ClientReducer::new(snapshot.capabilities.limits);
        reducer.apply_snapshot(&snapshot)?;
        assert_eq!(
            reducer.current_of_kind(ProductKind::SourceRevision).len(),
            1
        );
        assert_eq!(reducer.current_of_kind(ProductKind::ArrivalField).len(), 2);
        let held: Vec<_> = reducer
            .products()
            .into_iter()
            .filter(|p| {
                matches!(
                    p.product_kind,
                    ProductKind::SourceRevision
                        | ProductKind::EventHypothesis
                        | ProductKind::ArrivalField
                )
            })
            .cloned()
            .collect();
        assert_eq!(held.len(), expected.len());
        for (received, original) in held.iter().zip(&expected) {
            let mut identity = original.clone();
            identity.payload = received.payload.clone();
            assert!(
                received == &identity,
                "reconnect changed envelope identity, revision, lineage or withdrawal state"
            );
            let mut payload = received.payload.clone();
            // JSON decimal parsing can differ by one ULP. Use the established
            // 2e-9 reference bound only for calculated floats; every identity,
            // UTC integer, configuration, categorical value and shape is exact.
            let paths: &[&str] = match original.product_kind {
                ProductKind::SourceRevision => &[
                    "/origin_time/nominal_s",
                    "/effective_time_s",
                    "/generated_time_s",
                    "/expiry_time_s",
                    "/geometry/hypocenter/latitude_deg",
                    "/geometry/hypocenter/longitude_deg",
                    "/geometry/hypocenter/depth_km",
                ],
                ProductKind::EventHypothesis => &[
                    "/created_time_s",
                    "/rms_seconds",
                    "/azimuthal_gap_degrees",
                    "/search_scale_km",
                ],
                _ => &[],
            };
            for path in paths {
                compare_derived_float(&original.payload, &mut payload, path)?;
            }
            match original.product_kind {
                ProductKind::ArrivalField => {
                    for field in ["earliest_s", "nominal_s", "latest_s"] {
                        for index in 0..original.payload[field]
                            .as_array()
                            .ok_or("arrival array")?
                            .len()
                        {
                            compare_derived_float(
                                &original.payload,
                                &mut payload,
                                &format!("/{field}/{index}"),
                            )?;
                        }
                    }
                }
                ProductKind::EventHypothesis => {
                    for index in 0..original.payload["residual_seconds"]
                        .as_array()
                        .ok_or("residual array")?
                        .len()
                    {
                        compare_derived_float(
                            &original.payload,
                            &mut payload,
                            &format!("/residual_seconds/{index}/1"),
                        )?;
                    }
                }
                _ => {}
            }
            assert!(
                payload == original.payload,
                "reconnect changed exact payload fields"
            );
        }
        drop(session);
    }
    Ok(())
}

fn compare_derived_float(
    original: &serde_json::Value,
    received: &mut serde_json::Value,
    path: &str,
) -> Result<(), Box<dyn Error>> {
    let expected = original.pointer(path).ok_or("expected derived field")?;
    let actual = received.pointer_mut(path).ok_or("received derived field")?;
    let a = expected.as_f64().ok_or("expected derived float")?;
    let b = actual.as_f64().ok_or("received derived float")?;
    assert!(
        a.is_finite() && b.is_finite() && (a - b).abs() <= 2e-9,
        "wire numerical bound exceeded at {path}"
    );
    *actual = expected.clone();
    Ok(())
}

#[test]
#[ignore = "requires explicitly supplied permitted development session with incomplete multi-station metadata; no provider contact"]
fn permitted_natural_references_with_one_supported_station_do_not_invent_a_location()
-> Result<(), Box<dyn Error>> {
    let path = std::path::PathBuf::from(std::env::var("EEW_SOURCE_DEVELOPMENT_SESSION")?);
    let mut verified = eew_backend::historical::verify_file_path(&path)?;
    let descriptor = verified.descriptor().clone();
    assert_eq!(descriptor.evidence_class, "historical_scientific_replay");
    let archive = eew_backend::read_session(&mut verified)?;
    let supported: std::collections::BTreeSet<_> = archive
        .external_phases()
        .iter()
        .filter(|input| {
            matches!(
                input.support,
                eew_backend::external_phase::ExternalPhaseSupport::Ready { .. }
            )
        })
        .map(|input| (&input.observation.network, &input.observation.station))
        .collect();
    assert_eq!(
        supported.len(),
        1,
        "this diagnostic specifically consumes incomplete metadata coverage"
    );
    let mut service = service()?;
    let source = eew_backend::source::run(
        &service.snapshot().products[0].producer,
        &descriptor,
        &archive,
    )?;
    assert!(source.summary.admitted_observations > 0);
    assert!(source.summary.metadata_unavailable > 0);
    assert!(source.scheduled.is_empty());
    if let Ok(result_path) = std::env::var("EEW_SOURCE_DEVELOPMENT_RESULT") {
        fs::write(result_path, serde_json::to_vec_pretty(&source.summary)?)?;
    }
    Ok(())
}

#[test]
#[ignore = "requires explicitly supplied permitted coincident development session; no provider contact or accuracy claim"]
fn permitted_coincident_references_produce_separate_conditional_source_products()
-> Result<(), Box<dyn Error>> {
    use std::collections::{BTreeMap, BTreeSet};
    use std::io::{BufWriter, Write};

    #[derive(serde::Serialize)]
    struct ScheduledReport<'a> {
        at_ns: u64,
        envelope: &'a eew_protocol::ProductEnvelope,
    }
    #[derive(serde::Serialize)]
    struct Report<'a> {
        summary: &'a eew_backend::source::SourceRunSummary,
        detection_summary: &'a Option<eew_backend::detection::DetectionRunSummary>,
        supported_stations: &'a BTreeSet<(&'a String, &'a String)>,
        supported_reference_ids: &'a BTreeSet<String>,
        scheduled: Vec<ScheduledReport<'a>>,
    }

    let path = std::path::PathBuf::from(std::env::var("EEW_SOURCE_DEVELOPMENT_SESSION")?);
    // Refuse an occupied result path before spending work on the archive.
    let mut result_writer = std::env::var("EEW_SOURCE_DEVELOPMENT_RESULT")
        .ok()
        .map(|result_path| {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(result_path)
                .map(BufWriter::new)
        })
        .transpose()?;
    let mut verified = eew_backend::historical::verify_file_path(&path)?;
    let descriptor = verified.descriptor().clone();
    assert_eq!(descriptor.evidence_class, "historical_scientific_replay");
    let archive = eew_backend::read_session(&mut verified)?;
    let supported: Vec<_> = archive
        .external_phases()
        .iter()
        .filter(|input| {
            matches!(
                input.support,
                eew_backend::external_phase::ExternalPhaseSupport::Ready { .. }
            )
        })
        .collect();
    let stations: BTreeSet<_> = supported
        .iter()
        .map(|input| (&input.observation.network, &input.observation.station))
        .collect();
    assert!(
        stations.len() >= 4,
        "coincident metadata support is required"
    );
    let reference_ids: BTreeSet<_> = supported
        .iter()
        .map(|input| input.observation.reference_id.to_hex())
        .collect();
    let backend = service()?;
    let magnitude_enabled = descriptor
        .station_motion_development
        .as_ref()
        .is_some_and(|config| config.local_magnitude_development);
    let mut detection_summary = None;
    let mut motion_payloads = BTreeMap::new();
    let source_result = (|| -> Result<_, Box<dyn Error>> {
        if magnitude_enabled {
            let detection = eew_backend::detection::run(
                backend.producer(),
                ProtocolTimestamp::from_utc(eew_domain::UtcTimestamp::from_unix_nanos(
                    descriptor.start_unix_nanos,
                )?),
                &descriptor,
                &archive,
            )?;
            detection_summary = Some(detection.summary().clone());
            for entry in detection.scheduled().iter().filter(|entry| {
                entry.operation == eew_protocol::Operation::Upsert
                    && entry.envelope.payload_schema_version
                        == eew_products::ground_motion_v2::STATION_MOTION_SCHEMA
            }) {
                // The original payload also carries frame/orientation/health
                // extensions. The typed motion is its declared projection,
                // not a byte-for-byte replacement for that original payload.
                let typed: eew_products::ground_motion_v2::StationMotionObservation =
                    serde::Deserialize::deserialize(&entry.envelope.payload)?;
                let _old = motion_payloads.insert(
                    (
                        entry.envelope.product_id.as_str().to_owned(),
                        entry.envelope.revision.get(),
                    ),
                    (
                        format!(
                            "{:x}",
                            Sha256::digest(serde_json::to_vec(&entry.envelope.payload)?)
                        ),
                        format!("{:x}", Sha256::digest(serde_json::to_vec(&typed)?)),
                    ),
                );
            }
            Ok(eew_backend::source::run_with_detection(
                backend.producer(),
                &descriptor,
                &archive,
                &detection,
            )?)
        } else {
            Ok(eew_backend::source::run(
                backend.producer(),
                &descriptor,
                &archive,
            )?)
        }
    })();
    if let Err(refusal) = &source_result
        && let Some(writer) = result_writer.as_mut()
    {
        serde_json::to_writer_pretty(
            &mut *writer,
            &serde_json::json!({
                "refusal": refusal.to_string(),
                "detection_summary": detection_summary,
                "supported_stations": stations,
                "supported_reference_ids": reference_ids,
            }),
        )?;
        writer.flush()?;
    }
    let source = source_result?;
    if let Some(writer) = result_writer.as_mut() {
        let report = Report {
            summary: &source.summary,
            detection_summary: &detection_summary,
            supported_stations: &stations,
            supported_reference_ids: &reference_ids,
            scheduled: source
                .scheduled
                .iter()
                .map(|entry| ScheduledReport {
                    at_ns: entry.at_ns,
                    envelope: &entry.envelope,
                })
                .collect(),
        };
        serde_json::to_writer_pretty(&mut *writer, &report)?;
        writer.flush()?;
    }
    assert!(
        source.summary.births > 0,
        "no supported development source fit"
    );
    let mut phases = BTreeSet::new();
    let mut source_count = 0;
    let mut available_magnitudes = 0;
    for entry in &source.scheduled {
        entry.envelope.validate()?;
        match entry.envelope.product_kind {
            ProductKind::SourceRevision
                if entry.envelope.payload_schema_version == SourceRevisionV2::SCHEMA =>
            {
                let product: SourceRevisionV2 =
                    serde_json::from_value(entry.envelope.payload.clone())?;
                product.validate()?;
                assert!(product.qualification.contains("uncalibrated"));
                assert!(
                    product
                        .input_observation_ids
                        .iter()
                        .all(|id| reference_ids.contains(id))
                );
                source_count += 1;
            }
            ProductKind::SourceRevision
                if entry.envelope.payload_schema_version
                    == eew_products::local_magnitude::SOURCE_MAGNITUDE_SCHEMA =>
            {
                use eew_products::local_magnitude::SourceMagnitudeObservation;
                let value: SourceMagnitudeObservation =
                    serde_json::from_value(entry.envelope.payload.clone())?;
                value.validate()?;
                for input in value.stations.iter().flat_map(|station| &station.inputs) {
                    let (original_hash, original_typed_hash) = motion_payloads
                        .get(&(input.motion_product_id.clone(), input.motion_revision))
                        .ok_or("magnitude reference missing from actual detection schedule")?;
                    assert_eq!(&input.motion_payload_sha256, original_hash);
                    let typed_payload_hash =
                        format!("{:x}", Sha256::digest(serde_json::to_vec(&input.motion)?));
                    assert_eq!(&typed_payload_hash, original_typed_hash);
                }
                let parent = source
                    .scheduled
                    .iter()
                    .find(|candidate| {
                        candidate.envelope.product_id.as_str() == value.source_product_id
                            && candidate.envelope.revision.get() == u64::from(value.source_revision)
                    })
                    .ok_or("missing original source revision for magnitude")?;
                assert_eq!(parent.envelope.expiry_utc, entry.envelope.expiry_utc);
                assert_eq!(
                    parent.envelope.payload["magnitude"],
                    serde_json::to_value(&value.estimate)?
                );
                let hash = Sha256Hex::parse(&format!(
                    "{:x}",
                    Sha256::digest(serde_json::to_vec(&parent.envelope.payload)?)
                ))?;
                assert!(
                    entry
                        .envelope
                        .lineage
                        .iter()
                        .any(|reference| reference.sha256.as_ref() == Some(&hash))
                );
                if value.estimate.value().is_some() {
                    available_magnitudes += 1;
                }
            }
            ProductKind::ArrivalField => {
                let product: eew_products::arrival::ArrivalField =
                    serde_json::from_value(entry.envelope.payload.clone())?;
                product.validate()?;
                phases.insert(product.phase.label());
            }
            _ => {}
        }
    }
    assert!(source_count > 0);
    assert_eq!(phases, BTreeSet::from(["P", "S"]));
    if magnitude_enabled {
        assert!(available_magnitudes > 0, "no supported waveform local ML");
    } else {
        assert_eq!(available_magnitudes, 0);
    }
    Ok(())
}

#[test]
fn backend_keeps_concurrent_sources_and_four_independent_arrival_fields()
-> Result<(), Box<dyn Error>> {
    let (_dir, path, first) = fixture(true)?;
    let mut service = service()?;
    let opened = service.handle(&command(
        &service,
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(path.display().to_string()),
            ..Default::default()
        },
        "open",
    )?)?;
    assert_eq!(
        opened.result.status,
        CommandStatus::Completed,
        "{:?}",
        opened.result
    );
    seek(&mut service, 16_000_000_000, "both")?;
    let current: Vec<_> = scientific(&service)
        .into_iter()
        .filter(|p| p.lifecycle.is_current())
        .collect();
    let sources: Vec<SourceRevisionV2> = current
        .iter()
        .filter(|p| p.product_kind == ProductKind::SourceRevision)
        .map(|p| serde_json::from_value(p.payload.clone()))
        .collect::<Result<_, _>>()?;
    assert_eq!(sources.len(), 2);
    for (point, origin) in [(first, 0.1), (GeoPoint::new(35.12, -117.88, 10.0)?, 2.1)] {
        assert!(sources.iter().any(|s| {
            s.geometry
                .hypocenter()
                .is_some_and(|p| great_circle_km(p, &point) < 0.2)
                && (s.origin_time.nominal_s - origin).abs() < 0.02
        }));
    }
    let assigned: Vec<_> = sources
        .iter()
        .flat_map(|p| &p.input_observation_ids)
        .collect();
    assert_eq!(
        assigned.len(),
        assigned
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    );
    assert_eq!(
        current
            .iter()
            .filter(|p| p.product_kind == ProductKind::ArrivalField)
            .count(),
        4
    );
    assert_eq!(
        current
            .iter()
            .filter(|p| p.product_kind == ProductKind::EventHypothesis)
            .count(),
        2
    );
    Ok(())
}

#[test]
fn source_capacity_refusal_leaves_the_open_session_and_stream_unchanged()
-> Result<(), Box<dyn Error>> {
    let (_dir, path, _) = fixture(false)?;
    let mut service = service()?;
    service.handle(&command(
        &service,
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(path.display().to_string()),
            ..Default::default()
        },
        "open",
    )?)?;
    seek(&mut service, 9_000_000_000, "before")?;
    let before = service.snapshot();
    let mut descriptor: HistoricalSession = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor
        .source_development
        .as_mut()
        .ok_or("missing config")?
        .maximum_total_evaluations = 1;
    fs::write(&path, serde_json::to_vec(&descriptor)?)?;
    let rejected = service.handle(&command(
        &service,
        CommandType::OpenVerifiedReplay,
        CommandArguments {
            descriptor_path: Some(path.display().to_string()),
            ..Default::default()
        },
        "refused",
    )?)?;
    assert_eq!(rejected.result.status, CommandStatus::Rejected);
    let after = service.snapshot();
    assert_eq!(after.stream_epoch, before.stream_epoch);
    assert_eq!(after.sequence, before.sequence);
    assert_eq!(after.clock, before.clock);
    assert_eq!(after.mode, before.mode);
    assert!(
        after.products == before.products,
        "a rejected source run changed held products"
    );
    descriptor
        .source_development
        .as_mut()
        .ok_or("missing config")?
        .fitting
        .maximum_observations = 65;
    assert!(
        descriptor
            .source_development
            .as_ref()
            .ok_or("missing config")?
            .validate()
            .is_err()
    );
    Ok(())
}
