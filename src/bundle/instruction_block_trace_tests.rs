use super::*;
use serde_json::{json, Value};
const CLASS: &str = "dreamcast_sh4_instruction_block";
const FENCE: &str = "dreamcast_sh4_instruction_fence";

fn block(ordinal: u64, tick: u64, pcs: &[u32]) -> Value {
    let mut bytes = Vec::from(*b"EIB1");
    bytes.extend(72u16.to_le_bytes());
    bytes.extend((pcs.len() as u16).to_le_bytes());
    bytes.extend(ordinal.to_le_bytes());
    bytes.extend(tick.to_le_bytes());
    bytes.extend(pcs[0].to_le_bytes());
    bytes.resize(24 + 72 * 4, 0);
    for pair in pcs.windows(2) {
        bytes.extend([1, 1, 0, (pair[0] ^ pair[1]) as u8]);
    }
    json!({"ordinal":ordinal,"epoch":3,"rows":pcs.len(),"block_hex":hex::encode(bytes)})
}
fn replay(blocks: &[(u64, Value)], end: u64, end_tick: u64) -> Result<(String, String)> {
    let mut events = vec![
        ("frame_boundary", 0, json!({})),
        (FENCE, 20, json!({"ordinal":100,"epoch":3,"closing":false})),
    ];
    for (tick, b) in blocks {
        events.push((CLASS, *tick, b.clone()));
    }
    events.extend([
        (
            FENCE,
            end_tick,
            json!({"ordinal":end,"epoch":3,"closing":true}),
        ),
        ("frame_completed", 1, json!({})),
    ]);
    let mut file = Vec::new();
    for (i, (class, tick, payload)) in events.into_iter().enumerate() {
        serde_json::to_writer(&mut file,&json!({"sequence":i,"class":class,"contract_sha256":"test","frame":0,"clock":{"tick":tick,"domain":"test"},"payload":payload})).unwrap();
        file.push(b'\n');
    }
    let file_hash = hex::encode(Sha256::digest(&file));
    let limits = RecordingLimits {
        max_line_bytes: 65536,
        max_events: 100,
        max_bytes: 65536,
        max_frames: 1,
        max_host_ms: 100,
        progress_interval_ms: 10,
    };
    let scope = block_scope(
        InstructionProfile {
            cpu: "sh4",
            class: CLASS,
            fence: Some(FENCE),
        },
        RecordingOrigin::NextFrameBoundary,
    );
    let mut stream = Sha256::new();
    let (chunks, interval) = read_trace(
        file.as_slice(),
        &limits,
        &scope,
        &file_hash,
        &mut Default::default(),
        Some(&mut stream),
        |_| Ok(()),
    )?;
    assert!(interval.finish("sh4")?.verified());
    Ok((
        chunks.last().unwrap().chain_sha256.clone(),
        hex::encode(stream.finalize()),
    ))
}
#[test]
fn compact_stream_hash_binds_expanded_state_and_independent_fences() {
    let one = [(20, block(100, 20, &[4, 6, 8]))];
    let split = [(20, block(100, 20, &[4, 6])), (22, block(102, 22, &[8]))];
    assert_eq!(
        replay(&one, 103, 22).unwrap(),
        replay(&split, 103, 22).unwrap()
    );
    assert_ne!(
        replay(&one, 103, 22).unwrap(),
        replay(&[(20, block(100, 20, &[4, 6, 10]))], 103, 22).unwrap()
    );
    assert!(replay(&split, 102, 22).is_err());
    assert!(replay(&one, 103, 21).is_err());
    assert!(replay(
        &[(20, block(100, 20, &[4, 6])), (20, block(102, 20, &[8]))],
        103,
        22
    )
    .is_err());
    let mut inflated = one.clone();
    inflated[0].1["rows"] = json!(32_000_001);
    assert!(replay(&inflated, 103, 22).is_err());
    let mut wrong = one.clone();
    wrong[0].1["rows"] = json!(2);
    assert!(replay(&wrong, 102, 22).is_err());
}

#[test]
fn dolphin_executable_entry_requires_the_first_decoded_pc_and_both_fences() {
    let scope = TraceScope {
        neo_transfer: false,
        xbox_firmware: None,
        ps2_boot_identity: None,
        pce_irq: crate::bundle::pce_irq::Selection::Off,
        dma: false,
        dma_irq: false,
        irq: false,
        ngp_input: None,
        rsp_tasks: false,
        rsp_joint: false,
        ngp_port: false,
        ngp_port_plan: None,
        psx_serial: None,
        pcfx_pad: None,
        saturn_pad: None,
        gba_irq: false,
        psx_exceptions: false,
        md_irq: false,
        md_bus: false,
        ws_dma: false,
        md_fm: false,
        saturn_scu: false,
        neo_cd: false,
        start: 0,
        end: 1,
        origin: RecordingOrigin::LaunchFirstInstruction,
        profile: InstructionProfile {
            cpu: "gekko",
            class: "dolphin_ppc_instruction_block",
            fence: Some("dolphin_ppc_launch_fence"),
        },
        fenced: true,
    };
    let pc = 0x8000_3100u32;
    let mut data = vec![0; 972];
    data[24..28].copy_from_slice(&pc.to_le_bytes());
    let observe = |first: u64, declared_pc: u32, partial: bool, omit: bool| -> Result<()> {
        let event = |sequence: u64, class: &str, payload: Value| -> EventEnvelope {
            serde_json::from_value(
                json!({"sequence":sequence,"frame":0,"class":class,"contract_sha256":"test",
                 "clock":{"domain":"dolphin.ppc_core_timing","tick":100},"payload":payload}),
            )
            .unwrap()
        };
        let mut interval = DispatchInterval::default();
        let fence = scope.profile.fence.unwrap();
        interval.observe(&event(0, "frame_boundary", json!({})), &scope)?;
        interval.observe(&event(1,fence,json!({"ordinal":first,"epoch":1,"closing":false,"entry_pc":declared_pc,"initial_partial_field":partial})),&scope)?;
        if !omit {
            interval.observe(
                &event(
                    2,
                    scope.profile.class,
                    json!({"ordinal":0,"epoch":1,"rows":1,"block_hex":hex::encode(&data)}),
                ),
                &scope,
            )?;
        }
        interval.observe(&event(3,fence,json!({"ordinal":u64::from(!omit),"epoch":1,"closing":true,"entry_pc":declared_pc,"initial_partial_field":false})),&scope)?;
        interval.finish(scope.profile.cpu)?;
        Ok(())
    };
    assert!(observe(0, pc, true, false).is_ok());
    assert!(observe(1, pc, true, false).is_err());
    assert!(observe(0, pc + 4, true, false).is_err());
    assert!(observe(0, pc, false, false).is_err());
    assert!(observe(0, pc, true, true).is_ok());
}

fn block_scope(profile: InstructionProfile, origin: RecordingOrigin) -> TraceScope {
    TraceScope {
        neo_transfer: false,
        xbox_firmware: None,
        ps2_boot_identity: None,
        pce_irq: crate::bundle::pce_irq::Selection::Off,
        dma: false,
        dma_irq: false,
        irq: false,
        ngp_input: None,
        rsp_tasks: false,
        rsp_joint: false,
        ngp_port: false,
        ngp_port_plan: None,
        psx_serial: None,
        pcfx_pad: None,
        saturn_pad: None,
        gba_irq: false,
        psx_exceptions: false,
        md_irq: false,
        md_bus: false,
        ws_dma: false,
        md_fm: false,
        saturn_scu: false,
        neo_cd: false,
        start: 0,
        end: 1,
        origin,
        profile,
        fenced: true,
    }
}

#[test]
fn v810_reset_cannot_end_empty_or_start_after_the_reset_tick() {
    let fence = "pcfx_instruction_fence";
    let scope = block_scope(
        InstructionProfile {
            cpu: "v810",
            class: "pcfx_v810_instruction_block",
            fence: Some(fence),
        },
        RecordingOrigin::ResetRelease,
    );
    let event = |class: &str, tick: u64, payload: Value| -> EventEnvelope {
        let sequence = match (class, payload["closing"].as_bool()) {
            ("frame_boundary", _) => 0,
            (_, Some(false)) => 1,
            _ => 2,
        };
        serde_json::from_value(json!({"sequence":sequence,"frame":0,"class":class,"contract_sha256":"test","clock":{"domain":"pcfx.v810_clock","tick":tick},"payload":payload})).unwrap()
    };
    for (first_tick, last_ordinal) in [(1, 0), (0, 0), (0, 1)] {
        let mut interval = DispatchInterval::default();
        interval
            .observe(&event("frame_boundary", 0, json!({})), &scope)
            .unwrap();
        let opening = interval.observe(
            &event(
                fence,
                first_tick,
                json!({"ordinal":0,"epoch":1,"closing":false}),
            ),
            &scope,
        );
        if first_tick != 0 {
            assert!(opening.is_err());
            continue;
        }
        opening.unwrap();
        assert!(interval
            .observe(
                &event(
                    fence,
                    100,
                    json!({"ordinal":last_ordinal,"epoch":1,"closing":true})
                ),
                &scope
            )
            .is_err());
    }
}
