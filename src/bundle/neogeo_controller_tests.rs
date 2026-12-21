use super::*;
use crate::bundle::recording_manifest::ControllerPollWord;

#[test]
fn counts_only_high_lane_standard_player_and_start_reads() {
    for mem_mask in [0xff00, 0xffff] {
        assert_eq!(read_mask("neogeo_mvs", 0x300000, 0, mem_mask), Some(0xff00));
        assert_eq!(read_mask("neogeo_mvs", 0x300080, 0, mem_mask), None);
        assert_eq!(read_mask("neogeo_aes", 0x300080, 0, mem_mask), Some(0xff00));
        assert_eq!(read_mask("neogeo_mvs", 0x35fffe, 1, mem_mask), Some(0xff00));
        assert_eq!(read_mask("neogeo_cd", 0x380000, 2, mem_mask), Some(0x0f00));
        assert_eq!(read_mask("neogeo_mvs", 0x39fffe, 2, mem_mask), Some(0x0500));
    }
    for (addr, selector, mask) in [
        (0x300001, 0, 0xffff),
        (0x300000, 0, 0xff),
        (0x320000, 0, 0xffff),
        (0x340000, 0, 0xffff),
        (0x380000, 3, 0xffff),
        (0x380000, 2, 0),
    ] {
        assert!(read_mask("neogeo_aes", addr, selector, mask).is_none());
    }
}

#[test]
fn replay_preserves_low_lane_and_all_non_controller_bits() {
    let entry = ControllerPollWord {
        xid_controls: None,
        selector: 2,
        controller_word: 0x0100,
    };
    let read = Read {
        epoch: 1,
        index: 23,
        next_cpu_ordinal: 123,
        address: 0x380000,
        selector: 2,
        mem_mask: 0xff00,
        replay_mask: 0x0500,
        native_word: 0xa6ad,
        supplied_word: 0x0100,
        applied_word: 0xa3ad,
        replayed: true,
    };
    read.validate("neogeo_mvs", Some(&entry)).unwrap();
    for bad in [
        Read {
            applied_word: 0xa3ac,
            ..read
        },
        Read {
            applied_word: 0x0100,
            ..read
        },
        Read {
            native_word: 0xa4ad,
            ..read
        },
        Read {
            selector: 1,
            ..read
        },
        Read {
            replay_mask: 0xff00,
            ..read
        },
        Read {
            supplied_word: 0x0300,
            ..read
        },
        Read {
            replayed: false,
            ..read
        },
    ] {
        assert!(bad.validate("neogeo_mvs", Some(&entry)).is_err());
    }
    let neutral = Read {
        replayed: false,
        supplied_word: 0,
        applied_word: read.native_word,
        ..read
    };
    neutral.validate("neogeo_mvs", None).unwrap();
    assert!(neutral.validate("neogeo_mvs", Some(&entry)).is_err());
    assert!(read.validate("neogeo_mvs", None).is_err());
}
#[test]
fn mvs_system_rejects_select_bits_before_state_restore() {
    let p = ControllerPollReplay {
        format: PollReplayFormat::NeoGeoControllerV1,
        entries: vec![ControllerPollWord {
            xid_controls: None,
            selector: 2,
            controller_word: 0x0f00,
        }],
    };
    assert!(
        p.valid()
            && valid_machine_plan("neogeo_cd", Some(&p))
            && valid_machine_plan("neogeo_aes", Some(&p))
    );
    assert!(!valid_machine_plan("neogeo_mvs", Some(&p)));
    assert!(!word_valid(0, 0xff01));
}

#[test]
fn resealed_frame_rejects_missing_read_bad_counter_and_wrong_cpu_coordinate() {
    use crate::bundle::event::{ClockPoint, EventEnvelope};
    use crate::bundle::publish::RecordingStaging;
    use crate::bundle::publish_tests::complete_input;
    use crate::bundle::snes_controller_polls::verify_for_system;
    use crate::event_contracts::EventContractRegistry;
    use serde_json::json;
    let registry = EventContractRegistry::builtin().unwrap();
    for case in ["complete", "omitted", "counter", "cpu"] {
        let root = tempfile::tempdir().unwrap();
        let id = "capture-neogeoread";
        let mut input = complete_input(id, 1, 0);
        input.runtime.system = "neogeo_aes".into();
        input.runtime.adapter_id = "mame-neogeo-rust-gdb".into();
        input.runtime.firmware_manifest_sha256 = Some("dd".repeat(32));
        input.runtime.loaded_rom_regions_sha256 = Some("ab".repeat(32));
        input.validation.request.event_classes = registry.identities(classes(false)).unwrap();
        let mut stage = RecordingStaging::prepare(root.path(), id).unwrap();
        let mut writer = stage.open_event_writer(100, 1024 * 1024, 4096).unwrap();
        let cpu = |closing| json!({"ordinal":9,"epoch":2,"closing":closing});
        let pad = |ordinal, closing| json!({"ordinal":ordinal,"epoch":2,"next_cpu_ordinal":9,"closing":closing});
        let sample = json!({"epoch":2,"index":11,"next_cpu_ordinal":if case=="cpu"{10}else{9},"address":0x300000,"selector":0,"mem_mask":65535,
            "replay_mask":0xff00,"native_word":0xff04,"supplied_word":0,"applied_word":0xff04,"replayed":false});
        let mut rows = vec![
            ("frame_boundary", 10, json!({})),
            (FRAME_FENCE, 66, cpu(false)),
            (FENCE, 66, pad(11, false)),
        ];
        // A read from an already in-flight handler can occur before the frame's first dispatch.
        if case != "omitted" {
            rows.push((READ, 67, sample));
        }
        rows.extend([
            (
                FENCE,
                68,
                pad(if case == "counter" { 13 } else { 12 }, true),
            ),
            (FRAME_FENCE, 68, cpu(true)),
            ("frame_completed", 11, json!({})),
        ]);
        for (i, (class, tick, payload)) in rows.into_iter().enumerate() {
            let contract = registry.get(class).unwrap();
            let row = EventEnvelope {
                sequence: i as u64,
                class: class.into(),
                contract_sha256: contract.contract_sha256.clone(),
                clock: ClockPoint {
                    domain: contract.clock_domain.clone(),
                    tick,
                },
                frame: 10,
                payload,
            };
            let mut raw = serde_json::to_vec(&row).unwrap();
            raw.push(b'\n');
            writer.write_record(&raw).unwrap();
        }
        input.validation.terminal.counters.events = writer.events();
        input.validation.terminal.counters.bytes = writer.bytes();
        writer.finish().unwrap();
        let b = stage.publish(&registry, input).unwrap();
        let proof = verify_for_system(&b.bundle_path, &b.manifest_sha256, None, None);
        if case == "complete" {
            proof.unwrap();
        } else {
            assert!(proof.is_err(), "{case}");
        }
    }
}
