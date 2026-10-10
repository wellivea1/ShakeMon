//! Private development replay: export actual consumed inputs and WA outputs for
//! independent numerical comparison. No acquisition or protected evaluation.
use std::{collections::BTreeMap, error::Error, fs, path::Path};

use eew_domain::{ContentHash, UtcTimestamp};
use eew_protocol::{BuildIdentity, ProducerIdentity, ProtocolTimestamp, Sha256Hex};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[test]
#[ignore = "requires pinned development cases and a private output directory; no acquisition"]
fn actual_consumed_wood_anderson_natural_reference() -> Result<(), Box<dyn Error>> {
    let cases: Value = serde_json::from_slice(&fs::read(std::env::var(
        "EEW_COINCIDENT_DEVELOPMENT_CASES",
    )?)?)?;
    let output = std::env::var("EEW_LOCAL_MAGNITUDE_NATURAL_RESULT")?;
    fs::create_dir_all(&output)?;
    let producer = ProducerIdentity {
        component: "eew-backend".to_owned(),
        build: BuildIdentity {
            build_id: crate::identity("build.development-reference")?,
            commit_sha: "0".repeat(40),
            version: "test".to_owned(),
            target: "test".to_owned(),
            dirty: true,
        },
        configuration_sha256: Sha256Hex::parse(&"0".repeat(64))?,
    };
    for case in cases.as_array().ok_or("case array")? {
        let name = case["name"].as_str().ok_or("name")?;
        let mut verified = crate::historical::verify_file_path(Path::new(
            case["descriptor"].as_str().ok_or("descriptor")?,
        ))?;
        let descriptor = verified.descriptor().clone();
        assert!(
            descriptor
                .station_motion_development
                .as_ref()
                .is_some_and(|c| c.local_magnitude_development)
        );
        let archive = crate::read_session(&mut verified)?;
        let mut inputs = BTreeMap::<String, Vec<Value>>::new();
        let run = super::run_with_frame_observer(
            &producer,
            ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(
                descriptor.start_unix_nanos,
            )?),
            &descriptor,
            &archive,
            |frame| {
                let group = ContentHash::from_bytes(
                    Sha256::digest(
                        serde_json::to_vec(&frame.component_window().summary().group)
                            .expect("group"),
                    )
                    .into(),
                )
                .to_hex();
                let input = frame.canonical().map(|c| json!({
                    "unit":c.unit().stationxml_symbol(),
                    "start":c.output_start_utc().map(UtcTimestamp::unix_nanos),
                    "end":c.output_end_exclusive_utc().map(UtcTimestamp::unix_nanos),
                    "first_valid":c.validity().valid_from_output_sample_index,
                    "samples":c.values().iter().map(|v|[v.z_up,v.north,v.east]).collect::<Vec<_>>()
                }));
                inputs.entry(group).or_default().push(json!(input));
            },
        )?;
        let mut indices = BTreeMap::<String, usize>::new();
        let mut paired = Vec::new();
        for window in run.magnitude_windows() {
            let group = window.instrument_group.to_hex();
            let index = indices.entry(group.clone()).or_default();
            let input = inputs
                .get(&group)
                .and_then(|v| v.get(*index))
                .ok_or("paired input")?;
            *index += 1;
            paired.push(json!({
                "group":group,"site":window.site_id,"at_ns":window.at_ns,"input":input,
                "reset":window.waveform.reset,"unavailable":window.waveform.unavailable,
                "start":window.waveform.output_start_utc.map(UtcTimestamp::unix_nanos),
                "end":window.waveform.output_end_exclusive_utc.map(UtcTimestamp::unix_nanos),
                "coefficient_sha256":window.waveform.coefficient_bits_sha256.map(|h|h.to_hex()),
                "values_sha256":window.waveform.output_values_sha256.to_hex(),
                "samples":window.waveform.samples.iter().map(|v|[v.z_up,v.north,v.east]).collect::<Vec<_>>()
            }));
        }
        assert_eq!(
            paired.len(),
            usize::try_from(
                case["expected"]["frames"]
                    .as_u64()
                    .ok_or("expected frames")?
            )?
        );
        assert_eq!(
            indices.values().sum::<usize>(),
            inputs.values().map(Vec::len).sum::<usize>()
        );
        fs::write(
            Path::new(&output).join(format!("{name}-wa.json")),
            serde_json::to_vec(&json!({"summary":run.summary(),"windows":paired}))?,
        )?;
    }
    Ok(())
}
