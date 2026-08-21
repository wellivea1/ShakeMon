//! Runs the published conformance vectors as tests.
//!
//! `schemas/local-client/v1/` is the canonical description of this protocol,
//! and these vectors are the part of it that can be executed. They are loaded
//! from the schema directory rather than duplicated here on purpose: a fixture
//! copied into Rust would drift from the published contract silently, and the
//! contract is what another implementation would be written against.
//!
//! A positive fixture must both deserialize into the typed message and satisfy
//! its invariants. A negative fixture must fail at one of those two steps —
//! which one is not asserted, because whether a rule is enforced by the type
//! system or by a check is an implementation detail, and moving a rule from one
//! to the other should not break the contract.

use std::{error::Error, fs, path::PathBuf};

use eew_protocol::{
    COMMAND_RESULT_SCHEMA, COMMAND_SCHEMA, ClientHello, ClientReducer, Command, CommandArguments,
    CommandArtifact, CommandResult, CommandStatus, CommandType, Delta, Limits, LogicalMessage,
    OpaqueId, PROTOCOL_VERSION, ProtocolErrorMessage, ProtocolTimestamp, Rate, Recovery,
    ReducerError, Sequence, ServerHello, Sha256Hex, Snapshot, WaveformRepresentation,
    WaveformViewportRequest,
};
use jsonschema::{Draft, JSONSchema};
use serde_json::Value;

fn vectors() -> Result<Value, Box<dyn Error>> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../schemas/local-client/v1/conformance-vectors.json");
    Ok(serde_json::from_str(&fs::read_to_string(path)?)?)
}

fn schema() -> Result<Value, Box<dyn Error>> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../schemas/local-client/v1/protocol.schema.json");
    Ok(serde_json::from_str(&fs::read_to_string(path)?)?)
}

fn schema_accepts(definition: &str, instance: &Value) -> Result<bool, Box<dyn Error>> {
    let mut selected = schema()?;
    let object = selected
        .as_object_mut()
        .ok_or("protocol schema is not an object")?;
    object.insert(
        "$ref".to_owned(),
        Value::String(format!("#/$defs/{definition}")),
    );
    let compiled = JSONSchema::options()
        .with_draft(Draft::Draft202012)
        .compile(&selected)
        .map_err(|error| error.to_string())?;
    Ok(compiled.is_valid(instance))
}

/// The limits the published vectors are written against.
const fn limits() -> Limits {
    Limits {
        maximum_message_bytes: 16_777_216,
        maximum_snapshot_products: 10_000,
        maximum_delta_changes: 1_024,
        maximum_waveform_viewport_samples: 262_144,
        journal_capacity: 100_000,
    }
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a Value, Box<dyn Error>> {
    value
        .get(name)
        .ok_or_else(|| format!("vector is missing {name}").into())
}

fn text<'a>(value: &'a Value, name: &str) -> Result<&'a str, Box<dyn Error>> {
    field(value, name)?
        .as_str()
        .ok_or_else(|| format!("{name} is not a string").into())
}

/// Deserializes and validates one instance against its named definition.
///
/// `Ok(())` means the instance is acceptable; `Err(reason)` names why not.
fn check(definition: &str, instance: &Value) -> Result<(), String> {
    match definition {
        // One definition in the schema, two shapes on the wire. The direction
        // discriminates, and a message carrying neither shape is not a hello.
        "hello" => match instance.get("direction").and_then(Value::as_str) {
            Some("client_to_server") => serde_json::from_value::<ClientHello>(instance.clone())
                .map_err(|error| error.to_string())
                .and_then(|hello| hello.validate().map_err(|error| error.to_string())),
            Some("server_to_client") => serde_json::from_value::<ServerHello>(instance.clone())
                .map_err(|error| error.to_string())
                .and_then(|hello| hello.validate().map_err(|error| error.to_string())),
            other => Err(format!("hello names an unknown direction: {other:?}")),
        },
        "snapshot" => serde_json::from_value::<Snapshot>(instance.clone())
            .map_err(|error| error.to_string())
            .and_then(|snapshot| {
                snapshot
                    .validate(limits())
                    .map_err(|error| error.to_string())
            }),
        "delta" => serde_json::from_value::<Delta>(instance.clone())
            .map_err(|error| error.to_string())
            .and_then(|delta| delta.validate(limits()).map_err(|error| error.to_string())),
        "command" => serde_json::from_value::<Command>(instance.clone())
            .map_err(|error| error.to_string())
            .and_then(|command| {
                command
                    .validate(limits())
                    .map_err(|error| error.to_string())
            }),
        "command_result" => serde_json::from_value::<CommandResult>(instance.clone())
            .map_err(|error| error.to_string())
            .and_then(|result| result.validate().map_err(|error| error.to_string())),
        "protocol_error" => serde_json::from_value::<ProtocolErrorMessage>(instance.clone())
            .map(|_| ())
            .map_err(|error| error.to_string()),
        other => Err(format!("vector names an unknown definition: {other}")),
    }
}

#[test]
fn every_conformance_fixture_lands_on_its_expected_side() -> Result<(), Box<dyn Error>> {
    let vectors = vectors()?;
    let fixtures = field(&vectors, "fixtures")?
        .as_array()
        .ok_or("fixtures is not an array")?;
    assert!(
        fixtures.len() >= 14,
        "the published bundle carries fourteen fixtures; found {}",
        fixtures.len()
    );

    let mut positive = 0_usize;
    let mut negative = 0_usize;
    for fixture in fixtures {
        let id = text(fixture, "id")?;
        let definition = text(fixture, "definition")?;
        let expected_valid = field(fixture, "expected_valid")?
            .as_bool()
            .ok_or("expected_valid is not a boolean")?;
        let outcome = check(definition, field(fixture, "instance")?);
        let schema_valid = schema_accepts(definition, field(fixture, "instance")?)?;

        assert_eq!(
            schema_valid, expected_valid,
            "{id} disagrees with the canonical JSON Schema"
        );

        if expected_valid {
            positive += 1;
            if let Err(reason) = outcome {
                return Err(format!("{id} should be accepted but was refused: {reason}").into());
            }
        } else {
            negative += 1;
            if outcome.is_ok() {
                let purpose = text(fixture, "purpose").unwrap_or("unstated");
                return Err(format!("{id} should be refused but was accepted: {purpose}").into());
            }
        }
    }

    // Both halves have to be populated. A run where every fixture happened to
    // be positive would equally pass a validator that accepts everything.
    assert!(positive >= 8, "expected at least eight positive fixtures");
    assert!(negative >= 6, "expected at least six negative fixtures");
    Ok(())
}

#[test]
fn the_reducer_vector_reaches_its_stated_final_state() -> Result<(), Box<dyn Error>> {
    let vectors = vectors()?;
    let vector = field(&vectors, "reducer_vector")?;
    let mut reducer = ClientReducer::new(limits());

    let snapshot: Snapshot = serde_json::from_value(field(vector, "initial_snapshot")?.clone())?;
    reducer.apply_snapshot(&snapshot)?;

    for step in field(vector, "steps")?
        .as_array()
        .ok_or("steps is not an array")?
    {
        let expected = text(step, "expected_outcome")?;
        let delta: Delta = serde_json::from_value(field(step, "input")?.clone())?;
        let outcome = reducer.apply_delta(&delta);
        match expected {
            // An exact resend changes nothing and is not an error. This is the
            // case the draft caught in this implementation: rejecting it would
            // turn a retried delta into a lost one.
            "applied" | "idempotent_duplicate" => {
                if let Err(error) = outcome {
                    return Err(format!("step {expected} should succeed: {error}").into());
                }
            }
            "reject_and_request_catch_up" | "reject_and_request_resnapshot" => {
                let wanted = if expected.ends_with("catch_up") {
                    Recovery::CatchUp
                } else {
                    Recovery::Resnapshot
                };
                let error = outcome.err().ok_or("step should have been rejected")?;
                assert_eq!(error.recovery(), Some(wanted), "wrong recovery: {error}");
            }
            other => return Err(format!("vector names an unknown outcome: {other}").into()),
        }
    }

    let expected_sequence = field(vector, "expected_final_sequence")?
        .as_u64()
        .ok_or("expected_final_sequence is not an integer")?;
    assert_eq!(reducer.applied_sequence(), Sequence::new(expected_sequence));

    for expected in field(vector, "expected_products")?
        .as_array()
        .ok_or("expected_products is not an array")?
    {
        let product_id = text(expected, "product_id")?;
        let held = reducer
            .products()
            .into_iter()
            .find(|envelope| envelope.product_id.as_str() == product_id)
            .ok_or_else(|| format!("{product_id} should be held"))?;
        assert_eq!(
            held.revision.get(),
            field(expected, "revision")?
                .as_u64()
                .ok_or("revision is not an integer")?,
            "{product_id} is at the wrong revision"
        );
        assert_eq!(
            serde_json::to_value(held.lifecycle)?,
            *field(expected, "lifecycle")?,
            "{product_id} is in the wrong lifecycle"
        );
    }
    Ok(())
}

#[test]
fn a_reducer_refuses_a_delta_before_it_has_a_snapshot() -> Result<(), Box<dyn Error>> {
    // Not from the published vectors: they begin from a snapshot, so nothing in
    // them exercises the state a client is actually in when it connects, which
    // is the one moment it is most tempted to guess.
    let vectors = vectors()?;
    let first = field(field(&vectors, "reducer_vector")?, "steps")?
        .get(0)
        .ok_or("the reducer vector has no steps")?;
    let delta: Delta = serde_json::from_value(field(first, "input")?.clone())?;
    let mut reducer = ClientReducer::new(limits());
    assert!(matches!(
        reducer.apply_delta(&delta),
        Err(ReducerError::NotInitialized)
    ));
    Ok(())
}

fn id(value: &str) -> Result<OpaqueId, Box<dyn Error>> {
    Ok(OpaqueId::new("conformance", value)?)
}

fn command(
    command_type: CommandType,
    arguments: CommandArguments,
) -> Result<Command, Box<dyn Error>> {
    Ok(Command {
        schema_version: COMMAND_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: id("message.command")?,
        command_id: id("command.1")?,
        generated_utc: ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
        client_instance_id: id("client.1")?,
        expected_service_instance_id: id("service.1")?,
        expected_stream_epoch: id("epoch.1")?,
        command_type,
        arguments,
    })
}

#[test]
fn every_rust_command_shape_matches_the_canonical_schema() -> Result<(), Box<dyn Error>> {
    let empty = CommandArguments::default();
    let commands = vec![
        command(CommandType::Play, empty.clone())?,
        command(CommandType::Pause, empty.clone())?,
        command(CommandType::Reset, empty.clone())?,
        command(CommandType::RequestResnapshot, empty.clone())?,
        command(CommandType::Disconnect, empty.clone())?,
        command(CommandType::ExportDiagnostics, empty.clone())?,
        command(
            CommandType::RequestCatchUp,
            CommandArguments {
                after_sequence: Some(Sequence::new(42)),
                ..empty.clone()
            },
        )?,
        command(
            CommandType::LoadBundledScenario,
            CommandArguments {
                scenario_id: Some(id("bundled.demo")?),
                ..empty.clone()
            },
        )?,
        command(
            CommandType::OpenVerifiedReplay,
            CommandArguments {
                descriptor_path: Some("C:\\sessions\\event one.json".to_owned()),
                ..empty.clone()
            },
        )?,
        command(
            CommandType::Step,
            CommandArguments {
                step_duration_ns: Some(100_000_000),
                ..empty.clone()
            },
        )?,
        command(
            CommandType::Seek,
            CommandArguments {
                seek_position_ns: Some(1_000_000_000),
                ..empty.clone()
            },
        )?,
        command(
            CommandType::SetRate,
            CommandArguments {
                rate: Some(Rate::new(4, 1)?),
                ..empty.clone()
            },
        )?,
        command(
            CommandType::RequestWaveformViewport,
            CommandArguments {
                viewport: Some(WaveformViewportRequest {
                    request_id: id("viewport.1")?,
                    canonical_source: "FDSN:XF_TEST_00_H_H_Z".to_owned(),
                    representation: WaveformRepresentation::RawCounts,
                    start_utc: ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
                    end_utc: ProtocolTimestamp::parse("2026-08-20T00:00:10Z")?,
                    maximum_points: 1_024,
                }),
                ..empty.clone()
            },
        )?,
        command(
            CommandType::SelectSite,
            CommandArguments {
                site_id: Some(id("site.demo")?),
                ..empty
            },
        )?,
    ];

    for command in commands {
        command.validate(limits())?;
        let value = serde_json::to_value(&command)?;
        assert!(
            schema_accepts("command", &value)?,
            "{:?} serialized outside the canonical schema: {value}",
            command.command_type
        );
    }
    Ok(())
}

#[test]
fn tagged_rust_wire_messages_match_the_logical_message_schema() -> Result<(), Box<dyn Error>> {
    let vectors = vectors()?;
    let fixtures = field(&vectors, "fixtures")?
        .as_array()
        .ok_or("fixtures is not an array")?;
    let mut covered = std::collections::BTreeSet::new();
    for fixture in fixtures {
        if field(fixture, "expected_valid")?.as_bool() != Some(true) {
            continue;
        }
        let definition = text(fixture, "definition")?;
        let instance = field(fixture, "instance")?.clone();
        let message = match definition {
            "hello" => match instance.get("direction").and_then(Value::as_str) {
                Some("client_to_server") => {
                    LogicalMessage::ClientHello(Box::new(serde_json::from_value(instance)?))
                }
                Some("server_to_client") => {
                    LogicalMessage::ServerHello(Box::new(serde_json::from_value(instance)?))
                }
                other => return Err(format!("unknown hello direction: {other:?}").into()),
            },
            "snapshot" => LogicalMessage::Snapshot(Box::new(serde_json::from_value(instance)?)),
            "delta" => LogicalMessage::Delta(Box::new(serde_json::from_value(instance)?)),
            "command" => LogicalMessage::Command(Box::new(serde_json::from_value(instance)?)),
            "command_result" => {
                LogicalMessage::CommandResult(Box::new(serde_json::from_value(instance)?))
            }
            "protocol_error" => {
                LogicalMessage::ProtocolError(Box::new(serde_json::from_value(instance)?))
            }
            other => return Err(format!("unknown definition: {other}").into()),
        };
        let value = serde_json::to_value(message)?;
        assert!(
            schema_accepts("logical_message", &value)?,
            "tagged Rust {definition} is outside the canonical schema: {value}"
        );
        covered.insert(definition);
    }
    assert_eq!(
        covered,
        std::collections::BTreeSet::from([
            "hello",
            "snapshot",
            "delta",
            "command",
            "command_result",
            "protocol_error",
        ])
    );
    Ok(())
}

#[test]
fn a_rust_command_artifact_matches_the_canonical_result_schema() -> Result<(), Box<dyn Error>> {
    let result = CommandResult {
        schema_version: COMMAND_RESULT_SCHEMA.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        message_id: id("message.result")?,
        generated_utc: ProtocolTimestamp::parse("2026-08-20T00:00:00Z")?,
        service_instance_id: id("service.1")?,
        stream_epoch: id("epoch.1")?,
        command_id: id("command.1")?,
        status: CommandStatus::Completed,
        resulting_sequence: Some(Sequence::new(42)),
        error: None,
        artifact: Some(CommandArtifact {
            kind: "diagnostic_bundle".to_owned(),
            id: id("diagnostic.bundle.1")?,
            sha256: Some(Sha256Hex::parse(&"a".repeat(64))?),
        }),
    };
    result.validate()?;
    let value = serde_json::to_value(&result)?;
    assert!(
        schema_accepts("command_result", &value)?,
        "the Rust artifact is outside the canonical result schema: {value}"
    );
    let wire = serde_json::to_value(LogicalMessage::CommandResult(Box::new(result)))?;
    assert!(schema_accepts("logical_message", &wire)?);
    Ok(())
}
