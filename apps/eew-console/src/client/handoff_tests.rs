#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::projection::{Projected, cache::ProjectionCache};

fn populated() -> BackendView {
    use eew_backend::{Representation, SampleRun, ViewportRequest};
    let mut products = crate::projection::bundled_envelopes_for_tests(eew_backend::DURATION_NS);
    let template = products[0].clone();
    let start = eew_domain::UtcTimestamp::from_unix_nanos(0).unwrap();
    let end = eew_domain::UtcTimestamp::from_unix_nanos(163_840_000_000).unwrap();
    let run = SampleRun {
        start_utc: start,
        sample_rate_hz: 100.0,
        values: (0..16_384).map(|n| f64::from(n % 97)).collect(),
    };
    for channel in 0..9 {
        let request = ViewportRequest {
            canonical_source: format!("XX.P{channel}.--.HHZ"),
            representation: Representation::RawCounts,
            start_utc: start,
            end_exclusive_utc: end,
            maximum_points: 8192,
            display_filter: None,
        };
        let body = eew_backend::waveform::build_viewport(
            &request,
            std::slice::from_ref(&run),
            Some("counts".to_owned()),
        )
        .unwrap();
        assert_eq!(body.output_point_count, 8192);
        let mut product = template.clone();
        product.product_id =
            OpaqueId::new("test viewport", format!("test.viewport.{channel}")).unwrap();
        product.product_kind = eew_protocol::ProductKind::WaveformViewport;
        product.payload_schema_version = body.schema_version.clone();
        product.payload = serde_json::to_value(body).unwrap();
        product.validate().unwrap();
        products.push(product);
    }
    BackendView {
        products: products.into(),
        connection: Connection::Compatible,
        mode: Some(eew_protocol::BackendMode::ArchiveReplay),
        ..Default::default()
    }
}

fn client(view: BackendView) -> BackendClient {
    let view = Arc::new(Mutex::new(Arc::new(view)));
    let (requests, _receiver) = queue::channel(Arc::clone(&view));
    BackendClient {
        view,
        requests,
        client_instance_id: "console.test".to_owned(),
        issued: AtomicU64::new(0),
    }
}

#[test]
fn frame_handoff_keeps_one_immutable_populated_snapshot() {
    let client = client(populated());
    let first = client.view();
    let original = first.products[0].clone();
    for _ in 0..100 {
        assert!(Arc::ptr_eq(&first, &client.view()));
    }
    record_session_loss(&client.view, "test disconnect".to_owned());
    let disconnected = client.view();
    assert!(!Arc::ptr_eq(&first, &disconnected));
    assert!(Arc::ptr_eq(&first.products, &disconnected.products));
    assert_eq!(first.connection, Connection::Compatible);
    assert!(matches!(
        disconnected.connection,
        Connection::Disconnected { .. }
    ));
    assert_eq!(first.products[0], original);
}

#[test]
fn unchanged_populated_frames_do_not_allocate_for_handoff_or_projection() {
    let client = client(populated());
    let mut cache = ProjectionCache::default();
    let mut projected = Projected::default();
    let now = Instant::now();
    assert!(cache.refresh(&client.view(), now, &mut projected));
    assert!(projected.grid().is_some());
    for channel in 0..9 {
        assert_eq!(
            projected
                .viewport(&format!("XX.P{channel}.--.HHZ"))
                .unwrap()
                .output_point_count,
            8192
        );
    }
    let counts = allocation_counter::measure(|| {
        for _ in 0..512 {
            let backend = client.view();
            assert!(!cache.refresh(&backend, now, &mut projected));
            std::hint::black_box(&projected);
        }
    });
    assert_eq!(counts.count_total, 0);
    assert_eq!(counts.bytes_total, 0);
}

#[test]
#[ignore = "opt-in engineering allocation/timing probe; authored field and nine 8192-point viewports"]
fn populated_frame_handoff_allocation_probe() {
    let client = client(populated());
    let mut cache = ProjectionCache::default();
    let mut projected = Projected::default();
    let now = Instant::now();
    assert!(cache.refresh(&client.view(), now, &mut projected));
    let mut samples = Vec::with_capacity(300);
    let optimized = allocation_counter::measure(|| {
        for _ in 0..300 {
            let start = Instant::now();
            let backend = client.view();
            cache.refresh(&backend, now, &mut projected);
            std::hint::black_box(&projected);
            samples.push(start.elapsed().as_nanos());
        }
    });
    let optimized_times = std::mem::take(&mut samples);
    samples = Vec::with_capacity(300);
    // Reconstruct the previous frame algorithm: own every envelope while the
    // shared view is locked, then decode the complete projection each frame.
    // This is a scoped reference comparison, not an old-revision native run.
    let reference = allocation_counter::measure(|| {
        for _ in 0..300 {
            let start = Instant::now();
            let backend = {
                let guard = client.view.lock().unwrap();
                let mut copied = guard.as_ref().clone();
                copied.products = guard.products.iter().cloned().collect::<Vec<_>>().into();
                copied
            };
            std::hint::black_box(Projected::from_backend(&backend, now));
            drop(backend);
            samples.push(start.elapsed().as_nanos());
        }
    });
    let timing = |mut values: Vec<u128>| {
        values.sort_unstable();
        serde_json::json!({"p50_ns":values[149],"p95_ns":values[284],"max_ns":values[299]})
    };
    let metrics = |counts: allocation_counter::AllocationInfo| serde_json::json!({"bytes_total":counts.bytes_total,"bytes_peak":counts.bytes_max,"allocation_count":counts.count_total});
    let record = serde_json::json!({"frames":300,"waveform_channels":9,"points_per_channel":8192,"evidence_class":"component engineering probe; authored populated inputs; one paired observation","scope":"client view lock, payload handoff and projection only; excludes rendering/GPU; reference reconstructs previous clone/decode algorithm", "optimized":metrics(optimized),"optimized_handoff_projection":timing(optimized_times),"reference":metrics(reference),"reference_handoff_projection":timing(samples)});
    use std::io::Write;
    writeln!(std::io::stdout().lock(), "EEW_UI_HANDOFF {record}").unwrap();
}
