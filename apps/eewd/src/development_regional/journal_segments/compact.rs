//! Lossless storage projection for the duplicated station-motion evidence.

use std::io::{self, Write};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::line;

const INDICES: &str = "compact_station_motion_indices";
const FIELDS: [(&str, &str); 2] = [
    (
        "orientation_summary",
        "/input_frame_summary/component_coherence/orientation_window",
    ),
    (
        "waveform_health",
        "/input_frame_summary/component_coherence/orientation_window/resampling_window/correction_window/health_assessed_window",
    ),
];

fn station_motion(product: &Value) -> bool {
    product["product_kind"] == "station_ground_motion"
        && product["payload"]["schema_version"] == "eew.product.station-observation/2"
}

/// An absent projection preserves the writer's original event line as-is.
pub(super) fn project(event: &Value) -> Result<Option<Vec<u8>>> {
    ensure!(
        event.get(INDICES).is_none(),
        "regional compact journal reserved event field"
    );
    let Some(products) = event["products"].as_array() else {
        return Ok(None);
    };
    let mut indices = Vec::new();
    for (index, product) in products.iter().enumerate() {
        if station_motion(product) && duplicates_match(&product["payload"])? {
            indices.push(index);
        }
    }
    if indices.is_empty() {
        return Ok(None);
    }

    let mut compact = event.clone();
    for index in &indices {
        let payload = compact["products"][index]["payload"]
            .as_object_mut()
            .context("regional compact station motion payload")?;
        for (field, _) in FIELDS {
            payload.remove(field);
        }
    }
    compact[INDICES] = serde_json::to_value(indices)?;
    Ok(Some(line(&compact)?))
}

fn duplicates_match(payload: &Value) -> Result<bool> {
    for (field, path) in FIELDS {
        let Some(value) = payload.get(field).filter(|value| value.is_object()) else {
            return Ok(false);
        };
        let Some(embedded) = payload.pointer(path).filter(|embedded| *embedded == value) else {
            return Ok(false);
        };
        // Value equality can equate floating-point values with different JSON
        // encodings, including signed zero.
        if serde_json::to_vec(value)? != serde_json::to_vec(embedded)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Check the prospective serialized byte count before cloning any embedded
/// values. The caller also verifies the restored bytes against the segment seal.
pub(super) fn restore(event: &mut Value, max_bytes: usize) -> Result<Option<Vec<u8>>> {
    let Some(indices) = event
        .as_object_mut()
        .and_then(|object| object.remove(INDICES))
    else {
        return Ok(None);
    };
    let indices: Vec<usize> = serde_json::from_value(indices)?;
    ensure!(
        !indices.is_empty() && indices.windows(2).all(|pair| pair[0] < pair[1]),
        "regional compact journal product indices must be strictly increasing"
    );

    let mut budget = ByteBudget(max_bytes);
    budget.charge(1)?; // Trailing newline.
    serde_json::to_writer(&mut budget, &*event)?;
    for &index in &indices {
        let product = event["products"]
            .get(index)
            .context("regional compact journal product index")?;
        ensure!(
            station_motion(product),
            "regional compact journal product schema"
        );
        let payload = &product["payload"];
        for (field, path) in FIELDS {
            ensure!(
                payload.get(field).is_none(),
                "regional compact journal duplicate field"
            );
            let nested = payload
                .pointer(path)
                .filter(|value| value.is_object())
                .context("regional compact journal embedded evidence")?;
            budget.charge(field.len() + 4)?; // Quotes, colon and comma.
            serde_json::to_writer(&mut budget, nested)?;
        }
    }

    for index in indices {
        let payload = &mut event["products"][index]["payload"];
        for (key, path) in FIELDS {
            let value = payload
                .pointer(path)
                .context("regional compact journal embedded evidence")?
                .clone();
            payload[key] = value;
        }
    }
    Ok(Some(line(event)?))
}

struct ByteBudget(usize);

impl ByteBudget {
    fn charge(&mut self, bytes: usize) -> io::Result<()> {
        self.0 = self.0.checked_sub(bytes).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "regional journal restored byte capacity",
            )
        })?;
        Ok(())
    }
}

impl Write for ByteBudget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.charge(bytes.len())?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;

    pub(in crate::development_regional::journal_segments) fn motion_event(amplitude: f64) -> Value {
        let health = json!({"quality":"accepted","amplitude":amplitude,"history":"x".repeat(1200)});
        let orientation = json!({"resampling_window":{"correction_window":{"health_assessed_window":health}},"metadata":"original"});
        json!({
            "record_type":"station_delivery",
            "products":[{
                "product_kind":"station_ground_motion",
                "payload":{
                    "schema_version":"eew.product.station-observation/2",
                    "input_frame_summary":{"component_coherence":{"orientation_window":orientation}},
                    "orientation_summary":orientation,
                    "waveform_health":health,
                },
            }, {"product_kind":"phase_pick","payload":{"phase":"P"}}],
        })
    }

    #[test]
    fn projection_requires_byte_identical_duplicates() -> Result<()> {
        let event = motion_event(-0.0);
        assert!(project(&event)?.is_some());
        let mut altered = event.clone();
        altered["products"][0]["payload"]["waveform_health"]["amplitude"] = json!(0.0);
        assert_eq!(event, altered);
        assert!(project(&altered)?.is_none());
        Ok(())
    }

    #[test]
    fn restore_checks_all_indices_and_the_exact_expansion_budget() -> Result<()> {
        let event = motion_event(-0.0);
        let original = line(&event)?;
        let projected = project(&event)?.context("compact projection")?;
        assert!(projected.len() < original.len());

        let compact: Value = serde_json::from_slice(&projected)?;
        let mut rebuilt = compact.clone();
        assert_eq!(
            restore(&mut rebuilt, original.len())?,
            Some(original.clone())
        );
        assert_eq!(rebuilt, event);
        let mut oversized = compact.clone();
        assert!(
            restore(&mut oversized, original.len() - 1)
                .unwrap_err()
                .to_string()
                .contains("restored byte capacity")
        );

        for invalid in [
            json!([]),
            json!([0, 0]),
            json!([1]),
            json!([2]),
            json!([-1]),
        ] {
            let mut malformed = compact.clone();
            malformed[INDICES] = invalid;
            assert!(restore(&mut malformed, original.len()).is_err());
        }
        let mut duplicate = compact.clone();
        duplicate["products"][0]["payload"]["orientation_summary"] = json!({});
        assert!(restore(&mut duplicate, original.len()).is_err());
        Ok(())
    }
}
