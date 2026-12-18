use super::*;

fn case_report(result: &regression::CaseResult) -> serde_json::Value {
    use emucap::analysis::regression::Verdict;
    let mut report = serde_json::json!({"id":result.id,"verdict":result.verdict.code()});
    if matches!(&result.verdict, Verdict::ReproError(reason) if reason == "unsafe_halt") {
        report["error_code"] = serde_json::json!("unsafe_halt");
    }
    report
}

pub(super) fn regression_run(server: &Emucap, a: RegressionRunArgs) -> CallToolResult {
    let staged = match crate::regression_import::stage_suite(
        server.memory_import_root.as_ref(),
        std::path::Path::new(&a.suite_dir),
    ) {
        Ok(staged) => staged,
        Err(error) => return invalid_request_result(error),
    };
    let cases = match regression::load_suite(staged.path()) {
        Ok(c) => c,
        Err(e) => return link_error_result(LinkError::Protocol(e)),
    };
    let planned = match prepare_suite(&cases) {
        Ok(planned) => planned,
        Err(e) => return link_error_result(LinkError::Protocol(e)),
    };
    let deadline = regression_deadline();
    let mut link = server.link();
    if let Err(e) = ensure_capabilities_loaded_before(&mut *link, deadline) {
        return link_error_result(e);
    }
    let started_running = match analysis_started_running(&mut *link, deadline) {
        Ok(value) => value,
        Err(error) => return link_error_result(error),
    };
    let rom_check_unsupported = !link
        .capabilities()
        .methods
        .iter()
        .any(|method| method == "get_rom_info");
    let mut results = Vec::new();
    for planned_case in &planned {
        let verdict = match &planned_case.prepared {
            Ok(prepared) => run_prepared_case(&mut *link, prepared, deadline),
            Err(verdict) => verdict.clone(),
        };
        results.push(regression::CaseResult {
            id: planned_case.id.clone(),
            verdict,
        });
    }
    if let Err(error) = restore_analysis_execution(&mut *link, started_running) {
        return link_error_result(error);
    }
    let summary = regression::Summary::from_results(results);
    let body = serde_json::json!({
        "passed": summary.passed, "failed": summary.failed, "invalid": summary.invalid,
        "ok": summary.ok(),
        "rom_check_unsupported": rom_check_unsupported,
        "cases": summary.results.iter()
            .map(case_report)
            .collect::<Vec<_>>(),
    });
    tool_output_result(ToolOutput::Json(body))
}

pub(super) fn verify_determinism(server: &Emucap, a: VerifyDeterminismArgs) -> CallToolResult {
    let replays = a.replays.unwrap_or(2);
    if !(2..=5).contains(&replays) {
        return invalid_request_result("replays must be between 2 and 5");
    }
    let observe = match parse_observe_spec(
        a.observe.as_deref(),
        a.memory_type.clone(),
        a.address.map(|number| number.get()),
        a.length.map(|number| number.get()),
    ) {
        Ok(observe) => observe,
        Err(error) => return invalid_request_result(error),
    };
    let staged = match crate::regression_import::stage_case(
        server.memory_import_root.as_ref(),
        std::path::Path::new(&a.case_dir),
    ) {
        Ok(staged) => staged,
        Err(error) => return invalid_request_result(error),
    };
    let case = match regression::load_case(staged.path()) {
        Ok(case) => case,
        Err(error) => return link_error_result(LinkError::Protocol(error)),
    };
    let prepared = prepare_case(staged.path(), &case);

    let result = match prepared {
        Err(verdict) => determinism_preflight_failure(verdict, replays),
        Ok(prepared) => {
            let deadline = regression_deadline();
            let mut link = server.link();
            if let Err(error) = ensure_capabilities_loaded_before(&mut *link, deadline) {
                return link_error_result(error);
            }
            let started_running = match analysis_started_running(&mut *link, deadline) {
                Ok(value) => value,
                Err(error) => return link_error_result(error),
            };
            let result = verify_determinism_prepared_core(
                &mut *link, &prepared, &observe, replays, deadline,
            );
            if let Err(error) = restore_analysis_execution(&mut *link, started_running) {
                return link_error_result(error);
            }
            result
        }
    };

    // Single-writer: return the result without writing the Tracking ledger. The agent records it
    // with Tracking MCP log_gate(determinism_replay, machine, passed).
    let mut body = serde_json::json!({
        "outcome": result.outcome.code(),
        "reproducible": result.outcome == DetOutcome::Reproducible,
        "passed": result.outcome.passed(),
        "observe_kind": result.observe_kind,
        "replays": result.replays,
        "hashes": result.hashes,
        "case_id": case.id,
        "note": "Scope: reproducibility of this harness path, not game or engine determinism. Startup gaps and same-process entropy remain limitations. Record the result with Tracking MCP log_gate(name=determinism_replay, kind=machine, passed).",
    });
    if matches!(&result.outcome, DetOutcome::MeasurementInvalid(reason) if reason == "repro_error: unsafe_halt")
    {
        body["error_code"] = serde_json::json!("unsafe_halt");
    }
    tool_output_result(ToolOutput::Json(body))
}

// Analysis may replay from reset or a snapshot; preserve execution mode, not guest state.
fn analysis_started_running(
    link: &mut dyn EmulatorLink,
    deadline: Instant,
) -> Result<bool, LinkError> {
    if Instant::now() >= deadline {
        return Err(LinkError::Protocol(format!(
            "regression operation exceeded {} ms",
            emucap::live::temporal::MAX_SYNC_OPERATION_MS
        )));
    }
    let status = link.call("status", serde_json::json!({}))?;
    match status.get("state").and_then(serde_json::Value::as_str) {
        Some("running") => Ok(true),
        Some("frozen") => Ok(false),
        _ => Err(LinkError::Protocol(
            "analysis requires a running or frozen runtime".into(),
        )),
    }
}

fn restore_analysis_execution(link: &mut dyn EmulatorLink, running: bool) -> Result<(), LinkError> {
    let expected = if running { "running" } else { "frozen" };
    let result = (|| {
        link.call(
            if running { "resume" } else { "pause" },
            serde_json::json!({}),
        )?;
        let status = link.call("status", serde_json::json!({}))?;
        if status.get("state").and_then(serde_json::Value::as_str) != Some(expected) {
            return Err(LinkError::Protocol(format!(
                "analysis cleanup did not establish {expected}"
            )));
        }
        Ok(())
    })();
    result.map_err(|error: LinkError| LinkError::Emulator {
        kind: "cleanup_failed".into(),
        message: format!("restoring analysis execution mode: {error}"),
    })
}

#[test]
fn regression_report_only_exposes_a_known_refusal_code() {
    use emucap::analysis::regression::Verdict;
    let report = |reason: &str| {
        case_report(&regression::CaseResult {
            id: "case".into(),
            verdict: Verdict::ReproError(reason.into()),
        })
    };
    assert_eq!(
        report("unsafe_halt"),
        serde_json::json!({"id":"case","verdict":"repro_error","error_code":"unsafe_halt"})
    );
    assert_eq!(
        report("private path with unsafe_halt"),
        serde_json::json!({"id":"case","verdict":"repro_error"})
    );
}
