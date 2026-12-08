#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::requests::UiRequests;

fn client() -> (BackendClient, queue::Receiver) {
    let view = Arc::new(Mutex::new(Arc::new(BackendView {
        connection: Connection::Compatible,
        ..Default::default()
    })));
    let (requests, incoming) = queue::channel(Arc::clone(&view));
    (
        BackendClient {
            view,
            requests,
            client_instance_id: "console.test".to_owned(),
            issued: AtomicU64::new(0),
        },
        incoming,
    )
}
fn viewport(source: &str, start: i64) -> Request {
    Request::Viewport {
        canonical_source: source.to_owned(),
        start_unix_nanos: start,
        end_exclusive_unix_nanos: start + 100,
        maximum_points: 128,
        display_filter: None,
    }
}

#[test]
fn console_restarts_use_distinct_command_ids_for_the_same_local_counter() {
    let service = OpaqueId::new("service", "service.test").unwrap();
    let epoch = OpaqueId::new("epoch", "epoch.test").unwrap();
    let first = build_command(Request::Pause, 1, &service, &epoch, "console.first").unwrap();
    let restarted = build_command(Request::Pause, 1, &service, &epoch, "console.second").unwrap();
    assert_ne!(first.command_id, restarted.command_id);
}
fn fill_controls(client: &BackendClient) {
    for _ in 0..REQUEST_CAPACITY {
        assert!(client.request(Request::Pause).is_some());
    }
}

#[test]
fn full_control_queue_preserves_session_intent_until_actual_admission() {
    let (client, incoming) = client();
    fill_controls(&client);
    let mut intents = UiRequests::new(Some("authored-session.json".to_owned()));
    assert!(intents.opening_session());
    assert!(intents.service(&client, &client.view()));
    incoming.try_recv().unwrap().unwrap();
    assert!(!intents.service(&client, &client.view()));
    // Repeated frames must not enqueue the admitted session again.
    assert!(!intents.service(&client, &client.view()));
    let mut opened = Vec::new();
    while let Some(queued) = incoming.try_recv().unwrap() {
        if let Request::OpenSession(path) = queued.request {
            opened.push(path);
        }
    }
    assert_eq!(opened, ["authored-session.json"]);
}

#[test]
fn operator_archive_open_requires_a_current_offer_and_keeps_its_reply() {
    let (client, incoming) = client();
    let mut intents = UiRequests::default();
    let path = "C:/authored archives/event session.json";
    assert!(!intents.begin_archive_open(&client.view(), path.to_owned()));
    {
        let mut guard = client.view.lock().unwrap();
        let view = Arc::make_mut(&mut guard);
        view.replay_open_supported = true;
        view.connection = Connection::Resnapshotting;
    }
    assert!(!intents.begin_archive_open(&client.view(), path.to_owned()));
    Arc::make_mut(&mut client.view.lock().unwrap()).connection = Connection::Compatible;
    assert!(intents.begin_archive_open(&client.view(), path.to_owned()));
    assert!(!intents.begin_archive_open(&client.view(), "second.json".to_owned()));
    assert!(!intents.service(&client, &client.view()));
    let request = incoming.try_recv().unwrap().unwrap();
    assert_eq!(request.request, Request::OpenSession(path.to_owned()));
    let command_id = command_identity(&client.client_instance_id, request.id).unwrap();
    {
        let mut guard = client.view.lock().unwrap();
        let view = Arc::make_mut(&mut guard);
        let id = |value| OpaqueId::new("test", value).unwrap();
        view.command_results.push_back(CommandResult {
            schema_version: eew_protocol::COMMAND_RESULT_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: id("message.archive.rejected"),
            generated_utc: ProtocolTimestamp::parse("2026-08-24T12:00:00Z").unwrap(),
            service_instance_id: id("service.test"),
            stream_epoch: id("epoch.test"),
            command_id,
            status: CommandStatus::Rejected,
            resulting_sequence: None,
            error: Some(eew_protocol::TypedError {
                category: eew_protocol::ErrorCategory::CommandRejected,
                message: "archive decoder refused the descriptor".to_owned(),
                recoverability: eew_protocol::Recoverability::RetrySameConnection,
                details: None,
            }),
            artifact: None,
        });
        view.last_command_error = Some("unrelated later reply".to_owned());
        delivery::record(
            view,
            request.id,
            delivery::Phase::Acknowledged(CommandStatus::Rejected),
        );
    }
    assert!(!intents.service(&client, &client.view()));
    assert!(!intents.opening_session());
    assert_eq!(
        intents.session_failure(),
        Some("archive decoder refused the descriptor")
    );
    assert!(incoming.try_recv().unwrap().is_none());

    assert!(intents.begin_archive_open(&client.view(), path.to_owned()));
    assert!(intents.session_failure().is_none());
    Arc::make_mut(&mut client.view.lock().unwrap()).replay_open_supported = false;
    assert!(!intents.service(&client, &client.view()));
    assert!(!intents.opening_session());
    assert!(intents.session_failure().is_some());
    assert!(incoming.try_recv().unwrap().is_none());
}

#[test]
fn full_queue_preserves_recovery_until_drain_and_does_not_duplicate_it() {
    let (client, incoming) = client();
    fill_controls(&client);
    Arc::make_mut(&mut client.view.lock().unwrap()).connection = Connection::CatchingUp;
    let mut intents = UiRequests::default();
    assert!(intents.service(&client, &client.view()));
    incoming.try_recv().unwrap().unwrap();
    assert!(!intents.service(&client, &client.view()));
    assert!(!intents.service(&client, &client.view()));
    let mut recovered = 0;
    while let Some(queued) = incoming.try_recv().unwrap() {
        if matches!(queued.request, Request::CatchUp(0)) {
            recovered += 1;
        }
    }
    assert_eq!(recovered, 1);
}

#[test]
fn switching_the_display_filter_asks_for_every_channel_again() {
    let (client, incoming) = client();
    let channels = ["filter.A".to_owned(), "filter.B".to_owned()];
    let mut intents = UiRequests::default();
    let drain = |incoming: &queue::Receiver| {
        let mut asked = Vec::new();
        while let Some(queued) = incoming.try_recv().unwrap() {
            if let Request::Viewport {
                canonical_source,
                display_filter,
                ..
            } = queued.request
            {
                asked.push((canonical_source, display_filter));
            }
        }
        asked
    };
    let ask = |intents: &mut UiRequests| {
        intents.viewports(
            &client,
            &client.view(),
            &channels,
            (100, 200),
            128,
            |_, _| (false, None),
        );
    };
    ask(&mut intents);
    assert_eq!(
        drain(&incoming),
        vec![("filter.A".to_owned(), None), ("filter.B".to_owned(), None)]
    );
    ask(&mut intents);
    assert!(drain(&incoming).is_empty(), "unchanged intent asks again");

    let band = Some(eew_protocol::WaveformDisplayFilter::BandPass2To5Hz);
    intents.display_filter = band;
    ask(&mut intents);
    assert_eq!(
        drain(&incoming),
        vec![("filter.A".to_owned(), band), ("filter.B".to_owned(), band)]
    );
}

#[test]
fn partial_viewport_admission_retries_only_missing_channels() {
    let (client, incoming) = client();
    for n in 0..47 {
        assert!(client.request(viewport(&format!("old.{n}"), 0)).is_some());
    }
    let channels = [
        "desired.A".to_owned(),
        "desired.B".to_owned(),
        "desired.C".to_owned(),
    ];
    let mut intents = UiRequests::default();
    assert!(intents.viewports(
        &client,
        &client.view(),
        &channels,
        (100, 200),
        128,
        |_, _| (false, None)
    ));
    incoming.try_recv().unwrap().unwrap();
    incoming.try_recv().unwrap().unwrap();
    assert!(!intents.viewports(
        &client,
        &client.view(),
        &channels,
        (100, 200),
        128,
        |_, _| (false, None)
    ));
    assert!(!intents.viewports(
        &client,
        &client.view(),
        &channels,
        (100, 200),
        128,
        |_, _| (false, None)
    ));
    let mut desired = Vec::new();
    while let Some(queued) = incoming.try_recv().unwrap() {
        if let Request::Viewport {
            canonical_source, ..
        } = queued.request
            && canonical_source.starts_with("desired.")
        {
            desired.push(canonical_source);
        }
    }
    desired.sort();
    assert_eq!(desired, channels);
}

#[test]
fn an_interrupted_waveform_request_is_readmitted_after_coherent_reconnect() {
    let (client, incoming) = client();
    let mut intents = UiRequests::default();
    let channels = [
        "interrupted".to_owned(),
        "available".to_owned(),
        "rejected".to_owned(),
    ];
    let window = (100, 200);
    let has_viewport = |source: &str, _points: u32| (source == "available", None);
    assert!(!intents.viewports(
        &client,
        &client.view(),
        &channels,
        window,
        128,
        has_viewport
    ));
    for (source, phase) in [
        ("interrupted", delivery::Phase::Sent),
        (
            "available",
            delivery::Phase::Acknowledged(CommandStatus::Completed),
        ),
        (
            "rejected",
            delivery::Phase::Acknowledged(CommandStatus::Rejected),
        ),
    ] {
        let request = incoming.try_recv().unwrap().unwrap();
        assert!(matches!(
            request.request,
            Request::Viewport { canonical_source, .. } if canonical_source == source
        ));
        delivery::record(
            Arc::make_mut(&mut client.view.lock().unwrap()),
            request.id,
            phase,
        );
    }
    record_session_loss(&client.view, "waveform pipe closed".to_owned());
    assert!(!intents.viewports(
        &client,
        &client.view(),
        &channels,
        window,
        128,
        has_viewport
    ));
    assert!(incoming.try_recv().unwrap().is_none());

    mark_snapshot_compatible(Arc::make_mut(&mut client.view.lock().unwrap()));
    assert!(!intents.viewports(
        &client,
        &client.view(),
        &channels,
        window,
        128,
        has_viewport
    ));
    let retried = incoming
        .try_recv()
        .unwrap()
        .expect("the lost waveform request must be retried on a coherent connection");
    assert!(matches!(
        retried.request,
        Request::Viewport { canonical_source, .. } if canonical_source == "interrupted"
    ));
    assert!(!intents.viewports(
        &client,
        &client.view(),
        &channels,
        window,
        128,
        has_viewport
    ));
    assert!(incoming.try_recv().unwrap().is_none());
}

#[test]
fn a_late_buffer_revision_reissues_the_same_waveform_window_once() {
    let (client, incoming) = client();
    Arc::make_mut(&mut client.view.lock().unwrap()).live_waveform_support_advertised = true;
    let channels = ["station.A".to_owned()];
    let window = (100, 200);
    let mut intents = UiRequests::default();
    let refresh = |intents: &mut UiRequests, revision| {
        intents.viewports(&client, &client.view(), &channels, window, 128, |_, _| {
            (true, revision)
        })
    };
    assert!(!refresh(&mut intents, None));
    assert!(incoming.try_recv().unwrap().is_none());
    assert!(!refresh(&mut intents, Some(1)));
    let initial = incoming.try_recv().unwrap().unwrap();
    delivery::record(
        Arc::make_mut(&mut client.view.lock().unwrap()),
        initial.id,
        delivery::Phase::Sent,
    );
    assert!(refresh(&mut intents, Some(2)));
    assert!(incoming.try_recv().unwrap().is_none());
    delivery::record(
        Arc::make_mut(&mut client.view.lock().unwrap()),
        initial.id,
        delivery::Phase::Acknowledged(CommandStatus::Completed),
    );
    std::thread::sleep(crate::requests::LIVE_REFRESH_INTERVAL);
    assert!(!refresh(&mut intents, Some(3)));
    let updated = incoming.try_recv().unwrap().unwrap();
    assert_ne!(updated.id, initial.id);
    assert!(matches!(
        updated.request,
        Request::Viewport {
            canonical_source,
            start_unix_nanos: 100,
            end_exclusive_unix_nanos: 200,
            maximum_points: 128,
            display_filter: None,
        } if canonical_source == channels[0]
    ));
    assert!(!refresh(&mut intents, Some(3)));
    assert!(incoming.try_recv().unwrap().is_none());
}

#[test]
fn viewport_storm_coalesces_with_explicit_supersession_and_protects_controls() {
    let (client, incoming) = client();
    let first = client.request(viewport("same", 0)).unwrap();
    let latest = client.request(viewport("same", 500)).unwrap();
    assert_eq!(
        client.view().delivery(&first),
        Some(&delivery::Phase::Superseded)
    );
    for n in 0..47 {
        assert!(client.request(viewport(&format!("other.{n}"), 0)).is_some());
    }
    assert!(client.request(viewport("overflow", 0)).is_none());
    for _ in 0..16 {
        assert!(client.request(Request::Pause).is_some());
    }
    for _ in 0..15 {
        assert!(matches!(
            incoming.try_recv().unwrap().unwrap().request,
            Request::Pause
        ));
    }
    let queued = incoming.try_recv().unwrap().unwrap();
    assert_eq!(
        command_identity(&client.client_instance_id, queued.id).unwrap(),
        latest
    );
    assert!(matches!(
        queued.request,
        Request::Viewport {
            start_unix_nanos: 500,
            ..
        }
    ));
}

#[test]
fn closing_worker_fails_admitted_requests_instead_of_leaving_requested_flags() {
    let (client, incoming) = client();
    let id = client
        .request(Request::OpenSession("fixture.json".to_owned()))
        .unwrap();
    assert_eq!(client.view().delivery(&id), Some(&delivery::Phase::Queued));
    drop(incoming);
    assert_eq!(client.view().delivery(&id), Some(&delivery::Phase::Failed));
    assert!(client.request(Request::Resnapshot).is_none());
}

#[test]
fn transport_loss_fails_sent_and_accepted_but_retains_unsent_intent() {
    let (client, _incoming) = client();
    let queued = client.request(Request::Pause).unwrap();
    let sent = command_identity(&client.client_instance_id, 100).unwrap();
    let accepted = command_identity(&client.client_instance_id, 101).unwrap();
    {
        let mut guard = client.view.lock().unwrap();
        let view = Arc::make_mut(&mut guard);
        delivery::record(view, 100, delivery::Phase::Sent);
        delivery::record(
            view,
            101,
            delivery::Phase::Acknowledged(CommandStatus::Accepted),
        );
    }
    record_session_loss(
        &client.view,
        "test loss: transmitted outcome uncertain".to_owned(),
    );
    assert_eq!(
        client.view().delivery(&queued),
        Some(&delivery::Phase::Queued)
    );
    assert_eq!(
        client.view().delivery(&sent),
        Some(&delivery::Phase::Failed)
    );
    assert_eq!(
        client.view().delivery(&accepted),
        Some(&delivery::Phase::Failed)
    );
}

#[tokio::test]
async fn canceled_receive_does_not_lose_a_wakeup_or_queued_control() {
    let (client, incoming) = client();
    assert!(
        tokio::time::timeout(Duration::from_millis(1), incoming.recv())
            .await
            .is_err()
    );
    client.request(Request::Pause).unwrap();
    let queued = tokio::time::timeout(Duration::from_secs(1), incoming.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(queued.request, Request::Pause));
    drop(client);
    assert!(incoming.recv().await.is_none());
}

#[tokio::test]
async fn ui_close_wakes_a_worker_even_when_dispatch_is_full_and_queue_nonempty() {
    let (client, incoming) = client();
    fill_controls(&client);
    assert!(!incoming.is_closed());
    let closed = incoming.closed();
    tokio::pin!(closed);
    assert!(
        tokio::time::timeout(Duration::from_millis(1), closed.as_mut())
            .await
            .is_err()
    );
    drop(client);
    assert!(incoming.is_closed());
    tokio::time::timeout(Duration::from_secs(1), closed)
        .await
        .unwrap();
}

#[test]
fn connection_worker_exits_when_console_has_closed_instead_of_reconnecting() {
    let (client, mut incoming) = client();
    fill_controls(&client);
    let view = Arc::clone(&client.view);
    drop(client);
    let (finished, result) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        run_worker(
            "unused-closed-console-endpoint",
            &view,
            &mut incoming,
            "closed-console",
            &Wake(egui::Context::default()),
            None,
        );
        finished.send(()).unwrap();
    });
    result.recv_timeout(Duration::from_secs(2)).unwrap();
    worker.join().unwrap();
}

#[test]
fn sustained_controls_allow_a_viewport_within_one_bounded_burst() {
    let (client, incoming) = client();
    let display = client.request(viewport("desired", 0)).unwrap();
    for _ in 0..32 {
        client.request(Request::Pause).unwrap();
    }
    for _ in 0..15 {
        assert!(matches!(
            incoming.try_recv().unwrap().unwrap().request,
            Request::Pause
        ));
        client.request(Request::Pause).unwrap();
    }
    assert_eq!(
        command_identity(
            &client.client_instance_id,
            incoming.try_recv().unwrap().unwrap().id
        )
        .unwrap(),
        display
    );
}

#[test]
fn recent_delivery_history_is_bounded_without_retiring_queued_intent() {
    let (client, _incoming) = client();
    let pending = client.request(Request::Pause).unwrap();
    let mut guard = client.view.lock().unwrap();
    let view = Arc::make_mut(&mut guard);
    for id in 100..1100 {
        delivery::record(view, id, delivery::Phase::Superseded);
    }
    assert_eq!(view.deliveries.len(), 65);
    assert_eq!(view.delivery(&pending), Some(&delivery::Phase::Queued));
}

#[test]
fn session_completion_survives_snapshot_reconnect_and_is_not_reopened() {
    let (client, incoming) = client();
    let mut intents = UiRequests::new(Some("fixture.json".to_owned()));
    assert!(!intents.service(&client, &client.view()));
    let queued = incoming.try_recv().unwrap().unwrap();
    delivery::record(
        Arc::make_mut(&mut client.view.lock().unwrap()),
        queued.id,
        delivery::Phase::Acknowledged(CommandStatus::Accepted),
    );
    assert!(!intents.service(&client, &client.view()));
    assert!(intents.opening_session());
    {
        let mut guard = client.view.lock().unwrap();
        let view = Arc::make_mut(&mut guard);
        delivery::record(
            view,
            queued.id,
            delivery::Phase::Acknowledged(CommandStatus::Completed),
        );
        mark_snapshot_compatible(view);
    }
    assert!(!intents.service(&client, &client.view()));
    assert!(!intents.opening_session());
    assert!(incoming.try_recv().unwrap().is_none());
}

#[test]
fn failed_session_is_explicit_and_not_reexecuted_after_transport_loss() {
    let (client, incoming) = client();
    let mut intents = UiRequests::new(Some("fixture.json".to_owned()));
    assert!(!intents.service(&client, &client.view()));
    let queued = incoming.try_recv().unwrap().unwrap();
    delivery::record(
        Arc::make_mut(&mut client.view.lock().unwrap()),
        queued.id,
        delivery::Phase::Sent,
    );
    record_session_loss(&client.view, "outcome uncertain".to_owned());
    assert!(!intents.service(&client, &client.view()));
    assert!(intents.session_failure().is_some());
    assert!(!intents.opening_session());
    mark_snapshot_compatible(Arc::make_mut(&mut client.view.lock().unwrap()));
    assert!(!intents.service(&client, &client.view()));
    assert!(incoming.try_recv().unwrap().is_none());
}

#[test]
fn overlapping_map_consumers_reuse_a_denser_waveform_request() {
    let (client, incoming) = client();
    let mut intents = UiRequests::default();
    let channels = vec!["station.A".to_owned()];
    for (points, expected) in [
        (512, Some(512)),
        (128, None),
        (1024, Some(1024)),
        (512, None),
    ] {
        intents.begin_frame();
        assert!(!intents.viewports(
            &client,
            &client.view(),
            &channels,
            (100, 200),
            points,
            |_, _| (true, None)
        ));
        let got = incoming
            .try_recv()
            .expect("queue")
            .and_then(|item| match item.request {
                Request::Viewport { maximum_points, .. } => Some(maximum_points),
                _ => None,
            });
        assert_eq!(got, expected);
    }
}
