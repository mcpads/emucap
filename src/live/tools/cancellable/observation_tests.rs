use super::*;

fn request() -> BreakpointObservationRequest {
    BreakpointObservationRequest {
        launch_id: "fresh".into(),
        breakpoint_id: 3,
        hits: 2,
        max_frames: 4,
    }
}

fn terminal() -> Value {
    let e = json!({"type":"breakpoint_hit","kind":"exec","breakpoint_id":3,"address":7,
        "cpu":"main","frame":0,"pc":7,"regs":{"pc":7},
        "snapshot":[{"memory_type":"ram","address":2,"hex":"a100"}],
        "processor_observation":{"pc":7,"cpu":"main","boundary":"cpu_callback",
            "runtime_generation":"fresh","debugger_generation":9,"clock_epoch":2,
            "clock":{"domain":"cpu","value":10,"unit":"native_cpu_cycle","valid":true}}});
    json!({"status":"interrupted","reason":"breakpoint","breakpoint_id":3,"frame":0,"count":0,
        "generation":9,"observation":{"breakpoint_id":3,"requested_hits":2,
            "events":[e,e],"other_events_dropped":1}})
}

#[test]
fn only_an_exact_stop_at_the_selected_hit_completes_observation() {
    let mut r = terminal();
    let ToolOutput::Json(v) = request().output(r.clone()).unwrap() else {
        panic!()
    };
    assert_eq!(v["reason"], "hit_count");
    assert_eq!(v["other_events_dropped"], 1);
    assert_eq!(v["events"][0]["snapshot"][0]["hex"], "a100");
    r["observation"]["events"].as_array_mut().unwrap().pop();
    assert!(request().output(r.clone()).is_err());
    r["breakpoint_id"] = json!(4);
    let ToolOutput::Json(v) = request().output(r.clone()).unwrap() else {
        panic!()
    };
    assert_eq!(v["status"], "interrupted");
    assert_eq!(v["stop_breakpoint_id"], 4);
    assert_eq!(v["observed_hits"], 1);
    r["status"] = json!("completed");
    r["count"] = json!(4);
    r.as_object_mut().unwrap().remove("breakpoint_id");
    r.as_object_mut().unwrap().remove("reason");
    let ToolOutput::Json(v) = request().output(r).unwrap() else {
        panic!()
    };
    assert_eq!(v["reason"], "frame_limit");
}

#[test]
fn mixed_or_malformed_observation_never_looks_complete() {
    for (field, bad) in [
        ("/breakpoint_id", json!(4)),
        ("/regs/pc", json!(8)),
        ("/processor_observation/runtime_generation", json!("old")),
        ("/processor_observation/debugger_generation", json!(10)),
        ("/processor_observation/clock_epoch", json!(3)),
        ("/processor_observation/clock/value", json!(9)),
        ("/processor_observation/clock/valid", json!(false)),
        ("/snapshot/0/hex", json!("AAZ2")),
    ] {
        let mut r = terminal();
        *r["observation"]["events"][1].pointer_mut(field).unwrap() = bad;
        assert!(request().output(r).is_err(), "{field}");
    }
}
