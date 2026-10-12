//! Full demo comparison: exact structure/metadata, bounded derived numbers.
//!
//! The 2e-9 absolute bound is the existing products reference-vector bound.
//! It is confined to calculated demo fields, never configuration, categorical
//! decisions, clocks, units, identity, revisions, shape or ordering. This is
//! synthetic component conformance, not scientific decision qualification.

use serde_json::Value;

const ABSOLUTE_TOLERANCE: f64 = 2e-9;

fn derived_number(product: &str, path: &str) -> bool {
    let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
    let index = |value: &str| value.parse::<usize>().is_ok();
    match (product, parts.as_slice()) {
        ("arrival.P" | "arrival.S", ["payload", "earliest_s" | "nominal_s" | "latest_s", cell]) => {
            index(cell)
        }
        (
            "event.demo.rupture",
            [
                "payload",
                patch,
                "rupture_onset_s" | "along_strike_km" | "down_dip_km",
            ],
        ) => index(patch),
        (
            "event.demo.rupture",
            [
                "payload",
                patch,
                "center",
                "latitude_deg" | "longitude_deg" | "depth_km",
            ],
        ) => index(patch),
        ("ground-motion.grid", ["payload", "values" | "nearest_observation_km", cell]) => {
            index(cell)
        }
        (station, ["payload", "value"]) => station
            .strip_prefix("station.")
            .and_then(|index| index.parse::<usize>().ok())
            .is_some_and(|index| index < 8),
        _ => false,
    }
}

pub fn compare(expected: &Value, actual: &Value) -> Result<(), String> {
    compare_at(expected, actual, "", None)
}

fn compare_at<'a>(
    expected: &'a Value,
    actual: &Value,
    path: &str,
    product: Option<(&'a str, usize)>,
) -> Result<(), String> {
    match (expected, actual) {
        (Value::Object(left), Value::Object(right)) => {
            if left.len() != right.len() || left.keys().any(|key| !right.contains_key(key)) {
                return Err(format!("object fields differ at {path}"));
            }
            let product = if left.get("schema_version").and_then(Value::as_str)
                == Some(eew_protocol::PRODUCT_ENVELOPE_SCHEMA)
            {
                left.get("product_id")
                    .and_then(Value::as_str)
                    .map(|id| (id, path.len()))
            } else {
                product
            };
            for (key, value) in left {
                let other = right
                    .get(key)
                    .ok_or_else(|| format!("missing {path}/{key}"))?;
                compare_at(value, other, &format!("{path}/{key}"), product)?;
            }
            Ok(())
        }
        (Value::Array(left), Value::Array(right)) => {
            if left.len() != right.len() {
                return Err(format!("array length differs at {path}"));
            }
            for (index, (value, other)) in left.iter().zip(right).enumerate() {
                compare_at(value, other, &format!("{path}/{index}"), product)?;
            }
            Ok(())
        }
        (Value::Number(left), Value::Number(right))
            if product.is_some_and(|(id, start)| derived_number(id, &path[start..])) =>
        {
            if !left.is_f64() || !right.is_f64() {
                return Err(format!("derived number type differs at {path}"));
            }
            let left = left
                .as_f64()
                .ok_or_else(|| format!("non-float at {path}"))?;
            let right = right
                .as_f64()
                .ok_or_else(|| format!("non-float at {path}"))?;
            if left.is_finite() && right.is_finite() && (left - right).abs() <= ABSOLUTE_TOLERANCE {
                Ok(())
            } else {
                Err(format!(
                    "derived number differs at {path}: {left} versus {right}"
                ))
            }
        }
        _ if expected == actual => Ok(()),
        _ => Err(format!("exact field differs at {path}")),
    }
}

#[cfg(test)]
mod tests {
    use super::compare;
    use serde_json::json;

    fn product() -> serde_json::Value {
        json!({
            "schema_version": eew_protocol::PRODUCT_ENVELOPE_SCHEMA,
            "product_id": "ground-motion.grid",
            "revision": 1,
            "payload": {
                "values": [1.0, null],
                "quality": ["supported", "missing"],
                "units": "cm/s2",
                "sigma_ln": [0.7, 0.7],
            },
        })
    }

    #[test]
    fn derived_ulp_difference_is_allowed_but_material_change_is_refused() {
        let reference = product();
        let mut changed = reference.clone();
        changed["payload"]["values"][0] = json!(1.0_f64.next_up());
        assert!(compare(&reference, &changed).is_ok());
        changed["payload"]["values"][0] = json!(1.0 + 4e-9);
        assert!(compare(&reference, &changed).is_err());
    }

    #[test]
    fn nonderived_numbers_units_quality_shape_and_nulls_remain_exact() {
        let reference = product();
        for (path, value) in [
            ("/revision", json!(2)),
            ("/payload/units", json!("m/s2")),
            ("/payload/quality/0", json!("missing")),
            ("/payload/sigma_ln/0", json!(0.7_f64.next_up())),
            ("/payload/values/1", json!(0.0)),
            ("/payload/values", json!([1.0])),
            ("/payload/values/0", json!(1)),
        ] {
            let mut changed = reference.clone();
            *changed.pointer_mut(path).expect("authored path") = value;
            assert!(compare(&reference, &changed).is_err(), "accepted {path}");
        }
        let mut changed = reference.clone();
        changed["payload"]["unexpected"] = json!(0);
        assert!(compare(&reference, &changed).is_err());
    }
}
