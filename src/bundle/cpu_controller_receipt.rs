use super::*;
use crate::bundle::{
    np2kai_opna as pad,
    recording_manifest::{ControllerPollReplay, PollReplayFormat},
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
        "expected a complete CPU/controller recording"
    );
    let sio2 = m.runtime.adapter_id == "pcsx2-rust-pine";
    let e = if sio2 {
        &checked.pcsx2_sio2
    } else {
        &checked.np2kai_opna
    }
    .as_ref()
    .context("missing controller publication evidence")?;
    let plan = m.request.poll_replay.as_ref();
    let expected = plan_path
        .map(|path| -> Result<String> {
            let data = path_safety::read_bounded_regular_file_no_follow(path, 256 * 1024)?;
            let expected = ControllerPollReplay {
                format: if sio2 {
                    PollReplayFormat::Pcsx2Sio2V1
                } else {
                    PollReplayFormat::Np2kaiOpnaV1
                },
                entries: serde_json::from_slice(&data)?,
            };
            ensure!(
                Some(&expected) == plan,
                "external controller replay plan differs"
            );
            Ok(hex::encode(Sha256::digest(data)))
        })
        .transpose()?;
    let mut stream = Sha256::new();
    stream.update(if sio2 {
        crate::bundle::pcsx2_sio2::DOMAIN
    } else {
        pad::DOMAIN
    });
    for field in &e.fields {
        stream.update(field);
        if let Some(c) = campaign.as_deref_mut() {
            c.update(field);
        }
    }
    Ok(Receipt {
        format: if sio2 {
            "emucap-pcsx2-sio2-pad-responses-1"
        } else {
            "emucap-np2kai-opna-joy-reads-1"
        },
        manifest_sha256: digest.into(),
        launch_id: m.runtime.launch_id.clone(),
        f_start: m.scope.f_start,
        f_end: m.scope.f_end,
        clock_domain: if sio2 {
            crate::bundle::pcsx2_sio2::CLOCK
        } else {
            pad::CLOCK
        },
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
        wii_acl: None,
        gc_si: None,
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
