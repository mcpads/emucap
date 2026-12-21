use super::*;
use crate::bundle::{
    gc_si as pad,
    recording_manifest::{ControllerPollReplay, PollReplayFormat},
    wii_acl,
};

pub(super) fn read(
    checked: &VerifiedPublishedRecording,
    digest: &str,
    plan_path: Option<&Path>,
    mut campaign: Option<&mut Sha256>,
) -> Result<Receipt> {
    let m = &checked.manifest;
    ensure!(
        checked.manifest_sha256 == digest
            && m.terminal.integrity == Integrity::Complete
            && m.terminal.execution_outcome == ExecutionOutcome::TargetReached,
        "expected a complete Dolphin controller recording"
    );
    let (e, replay, format, domain, clock, gc_si, wii_acl) =
        match (&checked.gc_si, &checked.wii_acl) {
            (Some(e), None) => (
                &e.coordinates,
                PollReplayFormat::GcSiPad0V1,
                "emucap-gamecube-si-publications-1",
                pad::DOMAIN,
                pad::CLOCK,
                Some(e.interval),
                None,
            ),
            (None, Some(e)) => (
                &e.coordinates,
                PollReplayFormat::WiiAclRemote1V1,
                "emucap-wii-ios-acl-publications-1",
                wii_acl::DOMAIN,
                wii_acl::CLOCK,
                None,
                Some(e.interval),
            ),
            _ => anyhow::bail!("missing or ambiguous Dolphin controller delivery evidence"),
        };
    let plan = m.request.poll_replay.as_ref();
    let expected = plan_path
        .map(|path| -> Result<String> {
            let data = path_safety::read_bounded_regular_file_no_follow(path, 256 * 1024)?;
            let expected = ControllerPollReplay {
                format: replay,
                entries: serde_json::from_slice(&data)?,
            };
            ensure!(
                Some(&expected) == plan,
                "external Dolphin replay plan differs"
            );
            Ok(hex::encode(Sha256::digest(data)))
        })
        .transpose()?;
    let mut stream = Sha256::new();
    stream.update(domain);
    for field in &e.fields {
        stream.update(field);
        if let Some(c) = campaign.as_deref_mut() {
            c.update(field);
        }
    }
    Ok(Receipt {
        format,
        manifest_sha256: digest.into(),
        launch_id: m.runtime.launch_id.clone(),
        f_start: m.scope.f_start,
        f_end: m.scope.f_end,
        clock_domain: clock,
        clock_epoch: e.epoch,
        opening_tick: e.open_tick,
        closing_tick: e.close_tick,
        opening_native_count: e.start,
        closing_native_count: e.end,
        polls: e.end - e.start,
        replayed: e.replayed,
        input_stream_sha256: Some(hex::encode(stream.finalize())),
        expected_replay_sha256: expected,
        declared_poll_replay_sha256: plan
            .map(|p| serde_json::to_vec(p).map(|v| hex::encode(Sha256::digest(v))))
            .transpose()?,
        first_cpu_ordinal: Some(e.first_cpu),
        end_cpu_ordinal_exclusive: Some(e.end_cpu),
        maple_pending: None,
        gc_si,
        wii_acl,
        nes_port_topology: None,
        latch_stream_sha256: None,
        p1_stream_sha256: None,
        joybus_stream_sha256: None,
        joybus_replay_span: None,
        psp_controller: None,
        md_transactions: None,
        pce_controller: None,
        poll_context: None,
        instruction_trace: None,
    })
}
