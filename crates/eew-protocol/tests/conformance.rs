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
    ClientHello, ClientReducer, Command, CommandResult, Delta, Limits, ProtocolErrorMessage,
    Recovery, ReducerError, Sequence, ServerHello, Snapshot,
};
use serde_json::Value;

fn vectors() -> Result<Value, Box<dyn Error>> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../schemas/local-client/v1/conformance-vectors.json");
    Ok(serde_json::from_str(&fs::read_to_string(path)?)?)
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
            .map(|_| ())
            .map_err(|error| error.to_string()),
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
