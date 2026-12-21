use super::*;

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
