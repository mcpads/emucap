use super::*;

fn writes(store: &RuntimeStore) -> usize {
    store.link_writes.load(std::sync::atomic::Ordering::Relaxed)
}

struct CancelDuringStep(SequenceLink);

impl EmulatorLink for CancelDuringStep {
    fn capabilities(&self) -> &Capabilities {
        self.0.capabilities()
    }

    fn endpoint_port(&self) -> Option<u16> {
        self.0.endpoint_port()
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, LinkError> {
        self.0.call(method, params)
    }

    fn call_with_progress(
        &mut self,
        method: &str,
        params: Value,
        _: &mut ProgressObserver<'_>,
        control: &ProgressCallControl,
    ) -> Result<Value, LinkError> {
        assert_eq!(method, "step");
        assert!(!control.cancellation.is_cancelled());
        control.cancellation.cancel();
        self.call(method, params)
    }
}

#[test]
fn cancelled_tap_defers_only_the_duplicate_release_until_verified_cleanup() {
    use serde_json::json;
    let _env = crate::test_env::lock_env();
    for case in [
        "released",
        "scoped",
        "lost-controller",
        "lost-finish",
        "lost-release",
        "no-local-cancel",
        "other-stop",
        "late-cancel",
        "changed-input",
        "changed-identity",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let store = RuntimeStore::new(tmp.path().join("sessions"));
        let port = 47816;
        let generation = current(&store, port);
        let id = &generation.launch_id;
        let key = temporal_key(id);
        let read = || {
            store
                .read_link_json::<LinkRecord>(port, id)
                .unwrap()
                .unwrap()
        };
        let mut step = json!({"status":"interrupted","state":"frozen","reason":"cancelled",
            "unit":"frames","count":1,"requested":20});
        match case {
            "other-stop" => step["reason"] = json!("breakpoint"),
            "late-cancel" => {
                step = json!({"status":"completed","state":"frozen","unit":"frames","count":20})
            }
            _ => {}
        }
        let result = |fail| {
            if fail {
                Outcome::Timeout
            } else {
                Outcome::Ok(json!({"status":"completed"}))
            }
        };
        let mut link = ObservedLink::with_store(
            CancelDuringStep(SequenceLink::new(
                port,
                id,
                [
                    result(false),
                    Outcome::Ok(step),
                    result(case == "lost-release"),
                    result(case == "lost-finish"),
                ],
            )),
            store.clone(),
        );
        link.begin_temporal_control(&key).unwrap();
        link.call(
            "set_input",
            json!({"_temporal_owner":key,"port":0,"buttons":["a"]}),
        )
        .unwrap();
        let pressed = read();
        assert_eq!(pressed.last_method.as_deref(), Some("set_input"));
        assert_eq!(writes(&store), 2);
        let advance = json!({"_temporal_owner":key,"frames":20});
        if case == "no-local-cancel" {
            link.call("step", advance).unwrap();
        } else {
            link.call_with_progress(
                "step",
                advance,
                &mut |_| Ok(()),
                &ProgressCallControl::default(),
            )
            .unwrap();
        }
        let mut release = json!({"_temporal_owner":key,"port":0,"buttons":[]});
        match case {
            "scoped" => release["_input_scope"] = json!("release"),
            "changed-input" => release["axes"] = json!({"x":7}),
            "changed-identity" => link.inner.0.caps.identity.build = Some("other".into()),
            _ => {}
        }
        let reply = link.call("set_input", release);
        if case == "lost-release" {
            assert!(matches!(reply, Err(LinkError::Timeout)));
            assert!(read().last_failure.unwrap().active);
            link.finish_temporal_control(&key, false).unwrap();
            assert_eq!(
                read().temporal_operation.unwrap().state,
                TemporalState::Unverified
            );
            continue;
        }
        reply.unwrap();
        let deferred = matches!(
            case,
            "released" | "scoped" | "lost-controller" | "lost-finish"
        );
        assert_eq!(writes(&store), if deferred { 2 } else { 3 }, "{case}");
        if deferred {
            assert_eq!(read(), pressed);
        }
        if case == "lost-controller" {
            drop(link);
            let mut next = ObservedLink::with_store(SequenceLink::new(port, id, []), store.clone());
            assert!(next.call("step", json!({"frames":1})).is_err());
            assert_eq!(read().temporal_operation, pressed.temporal_operation);
            continue;
        }
        let cleanup = link.call("finish_temporal_operation", json!({"_temporal_owner":key}));
        if case == "lost-finish" {
            assert!(matches!(cleanup, Err(LinkError::Timeout)));
            assert!(read().last_failure.unwrap().active);
            link.finish_temporal_control(&key, false).unwrap();
            assert_eq!(
                read().temporal_operation.unwrap().state,
                TemporalState::Unverified
            );
        } else {
            cleanup.unwrap();
            link.finish_temporal_control(&key, true).unwrap();
            assert_eq!(writes(&store), if deferred { 3 } else { 4 }, "{case}");
            assert!(read().temporal_operation.is_none());
            assert_eq!(
                read().last_method.as_deref(),
                Some("finish_temporal_operation")
            );
        }
    }
}

#[test]
fn existing_control_lease_is_checked_without_a_refresh_only_write() {
    let tmp = tempfile::tempdir().unwrap();
    let store = RuntimeStore::new(tmp.path().join("sessions"));
    let port = 47812;
    let generation = current(&store, port);
    let mut link = ObservedLink::with_store(
        SequenceLink::new(
            port,
            &generation.launch_id,
            [
                Outcome::Ok(serde_json::json!({"events":[],"dropped":0})),
                Outcome::Ok(serde_json::json!({"cleared":1})),
            ],
        ),
        store.clone(),
    );
    link.call("poll_events", Value::Null).unwrap();
    assert_eq!(
        writes(&store),
        2,
        "first ownership must be durable before dequeue"
    );
    link.call("clear_breakpoint", Value::Null).unwrap();
    assert_eq!(writes(&store), 3, "persist the actual reply once");
    let record: LinkRecord = store
        .read_link_json(port, &generation.launch_id)
        .unwrap()
        .unwrap();
    assert_eq!(record.last_method.as_deref(), Some("clear_breakpoint"));
    assert_eq!(record.lease.unwrap().holder, link.holder);
}

#[test]
fn unchanged_observations_still_contact_the_producer_and_publish_recovery() {
    let tmp = tempfile::tempdir().unwrap();
    let store = RuntimeStore::new(tmp.path().join("sessions"));
    let port = 47813;
    let generation = current(&store, port);
    let first = serde_json::json!({"state":"frozen","frame":23});
    let changed = serde_json::json!({"state":"frozen","frame":24});
    let empty = serde_json::json!({"events":[],"dropped":0});
    let mut link = ObservedLink::with_store(
        SequenceLink::new(
            port,
            &generation.launch_id,
            [
                Outcome::Ok(first.clone()),
                Outcome::Ok(first),
                Outcome::Ok(changed.clone()),
                Outcome::Timeout,
                Outcome::Ok(changed.clone()),
                Outcome::Ok(empty.clone()),
                Outcome::Ok(empty),
                Outcome::Ok(serde_json::json!({"events":[{"type":"hit"}],"dropped":0})),
                Outcome::Ok(serde_json::json!({"events":[],"dropped":1})),
            ],
        ),
        store.clone(),
    );
    // These hello-only descriptors are deliberately absent from serialized identities.
    link.inner.caps.identity.state_groups = vec!["cpu".into()];
    link.inner.caps.identity.cpu_targets = vec![crate::debug_selection::CpuTarget {
        id: "main".into(),
        aliases: vec![],
        default: true,
        disassembly_modes: vec![],
    }];
    let read = || {
        store
            .read_link_json::<LinkRecord>(port, &generation.launch_id)
            .unwrap()
            .unwrap()
    };
    // Keep the duplicate window independent of the duration of a filesystem sync.
    fn reply_at(link: &mut ObservedLink<SequenceLink>, method: &str, now: u64) {
        let publication = link.prepare_request(method, &Value::Null).unwrap();
        let value = link.inner.call(method, Value::Null).unwrap();
        link.record_success(method, &value, publication, now, false);
    }
    reply_at(&mut link, "status", 1000);
    let initial = read();
    reply_at(&mut link, "status", 1249);
    assert_eq!(writes(&store), 1);
    assert_eq!(read(), initial);
    assert_eq!(
        link.continuity().transport.last_response_unix_ms,
        Some(1249)
    );
    assert_eq!(
        link.failure_context()["link_failure"]["last_response_unix_ms"],
        1249
    );
    assert_eq!(read().last_response_unix_ms, Some(1000));
    assert_eq!(link.capabilities().identity.cpu_targets[0].id, "main");
    assert_eq!(link.capabilities().identity.state_groups, ["cpu"]);
    assert_eq!(link.call("status", Value::Null).unwrap(), changed);
    assert_eq!(read().last_status, Some(changed));
    assert_eq!(writes(&store), 2);
    assert!(matches!(
        link.call("status", Value::Null),
        Err(LinkError::Timeout)
    ));
    assert!(read().last_failure.unwrap().active);
    link.call("status", Value::Null).unwrap();
    assert!(read().last_failure.unwrap().recovered_at_unix_ms.is_some());
    assert_eq!(writes(&store), 4);
    let at = read().last_response_unix_ms.unwrap();
    for (i, expected) in [5, 5, 6, 7].into_iter().enumerate() {
        reply_at(&mut link, "poll_events", at + i as u64);
        assert_eq!(writes(&store), expected);
    }
    assert!(link.inner.outcomes.is_empty());
}

#[test]
fn timestamp_only_repetition_expires_even_with_continuous_reads() {
    let mut record = LinkRecord::new("managed".into());
    let mut reply = SuccessfulResponse {
        at: 1000,
        first_at: 1000,
        cancelled_step: false,
        method: "status".into(),
        identity: EmulatorIdentity {
            launch_id: Some("managed".into()),
            ..Default::default()
        },
    };
    let value = serde_json::json!({"state":"frozen","frame":0});
    record.last_status = Some(value.clone());
    reply.apply(&mut record);
    for (now, reuse) in [
        (999, false),
        (1000, true),
        (1249, true),
        (1250, false),
        (1251, false),
    ] {
        reply.at = now;
        assert_eq!(reply.repeats(&record, &value), reuse, "{now}");
    }
    reply.at = 1001;
    assert!(!reply.repeats(&record, &serde_json::json!({"state":"frozen","frame":1})));
    record.truncated = true;
    assert!(!reply.repeats(&record, &value));
    record.truncated = false;
    record.consecutive_timeouts = 1;
    assert!(!reply.repeats(&record, &value));
    record.consecutive_timeouts = 0;
    record.transport_state = TransportState::Disconnected;
    assert!(!reply.repeats(&record, &value));
    record.transport_state = TransportState::Connected;
    reply.identity.build = Some("other".into());
    assert!(!reply.repeats(&record, &value));
    reply.identity.build = None;
    for (method, eligible) in [
        ("read_memory", true),
        ("read_memory_batch", true),
        ("write_memory", false),
        ("step", false),
        ("set_input", false),
        ("pause", false),
        ("poll_events", false),
    ] {
        reply.method = method.into();
        assert!(!reply.repeats(&record, &value));
        record.last_method = Some(method.into());
        assert_eq!(reply.repeats(&record, &value), eligible, "{method}");
    }
    assert!(reply.repeats(&record, &serde_json::json!({"events":[],"dropped":0})));
    assert!(!reply.repeats(&record, &serde_json::json!({"events":[]})));
}

#[test]
fn poll_checks_the_locked_session_even_when_the_process_is_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let store = RuntimeStore::new(tmp.path().join("sessions"));
    let port = 47814;
    let generation = current(&store, port);
    let mut link = ObservedLink::with_store(
        SequenceLink::new(port, &generation.launch_id, []),
        store.clone(),
    );
    link.control_key = Some("original".into());
    link.acquire_control_lease(&generation.launch_id).unwrap();
    let changed = store
        .update_current_link_json::<LinkRecord, _>(port, &generation.launch_id, |record| {
            let mut record = record.unwrap();
            record.lease.as_mut().unwrap().control_session_key = Some("changed".into());
            Ok(record)
        })
        .unwrap();
    let count = writes(&store);
    assert!(link.call("poll_events", Value::Null).is_err());
    assert_eq!(writes(&store), count);
    assert_eq!(
        store
            .read_link_json::<LinkRecord>(port, &generation.launch_id)
            .unwrap(),
        Some(changed)
    );
}
