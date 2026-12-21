use super::*;
use crate::bundle::recording_manifest::ControllerPollWord;

fn publication() -> Row {
    Row {
        epoch: 1,
        sequence: 0,
        kind: 1,
        next_cpu_ordinal: 21,
        sample_sequence: 1,
        slot: 63,
        sample_us_low: 0xffff_ffff,
        analog_le: 0xff804001,
        buttons: 0x2010008,
        native_word: 0x2010008,
        guest_address: 0,
        syscall_ordinal: 0,
        syscall_pc: 0,
        syscall_opcode: 0,
        syscall_tick: 0,
        replayed: false,
        negative: false,
        has_syscall: false,
    }
}

fn copy() -> Row {
    Row {
        kind: 4,
        sequence: 1,
        buttons: !(publication().buttons & USER_MASK),
        negative: true,
        guest_address: 0x8800100,
        native_word: 0,
        ..publication()
    }
}

#[test]
fn repeated_copies_compare_all_four_analog_bytes_mask_and_sample_time() {
    let mut ring = Ring::default();
    let mut samples = 0;
    publication()
        .verify(&mut ring, &mut samples, None, &mut 0, (21, 10))
        .unwrap();
    for _ in 0..2 {
        copy()
            .verify(&mut ring, &mut samples, None, &mut 0, (21, 10))
            .unwrap();
    }
    for bad in [
        Row {
            analog_le: copy().analog_le ^ 0x01000000,
            ..copy()
        },
        Row {
            sample_us_low: 0,
            ..copy()
        },
        Row { slot: 0, ..copy() },
        Row {
            negative: false,
            ..copy()
        },
        Row {
            sample_sequence: 0,
            ..copy()
        },
        Row {
            native_word: 1,
            ..copy()
        },
    ] {
        assert!(bad
            .verify(&mut ring, &mut samples, None, &mut 0, (21, 10))
            .is_err());
    }
}

#[test]
fn inherited_copy_checked_when_subsequent_publication_reveals_ring_phase() {
    let mut ring = Ring::default();
    let mut samples = 1;
    Row {
        kind: 4,
        slot: 62,
        sample_sequence: 0,
        ..copy()
    }
    .verify(&mut ring, &mut samples, None, &mut 0, (21, 10))
    .unwrap();
    // New sample #2 occupies 63, so #1 already occupied slot 62.
    assert!(Row {
        sample_sequence: 2,
        ..publication()
    }
    .verify(&mut ring, &mut samples, None, &mut 0, (21, 10))
    .is_err());
}

#[test]
fn physical_replay_does_not_change_system_bits() {
    let plan = ControllerPollReplay {
        format: PollReplayFormat::PspControllerV1,
        entries: vec![ControllerPollWord {
            xid_controls: None,
            selector: 1,
            controller_word: 0x40,
        }],
    };
    for (buttons, valid) in [(0x2010040, true), (0x40, false), (0x2010008, false)] {
        let r = Row {
            replayed: true,
            buttons,
            ..publication()
        };
        let mut consumed = 0;
        assert_eq!(
            r.verify(
                &mut Ring::default(),
                &mut 0,
                Some(&plan),
                &mut consumed,
                (0, 0)
            )
            .is_ok(),
            valid
        );
        assert_eq!(consumed, usize::from(valid));
    }
}

#[test]
fn immediate_syscall_correlates_even_if_dispatch_clock_exceeds_hook_tick() {
    let mut ring = Ring {
        last_cpu: Some(Dispatch {
            ordinal: 20,
            pc: 0x8800104,
            opcode: 0x04cc,
            tick: 75,
        }),
        ..Ring::default()
    };
    let mut samples = 0;
    publication()
        .verify(&mut ring, &mut samples, None, &mut 0, (0, 0))
        .unwrap();
    let owned = || Row {
        kind: 2,
        has_syscall: true,
        syscall_ordinal: 20,
        syscall_pc: 0x8800104,
        syscall_opcode: 0x04cc,
        syscall_tick: 75,
        ..copy()
    };
    owned()
        .verify(&mut ring, &mut samples, None, &mut 0, (0, 0))
        .unwrap();
    for bad in [
        Row {
            syscall_pc: 0,
            ..owned()
        },
        Row {
            syscall_tick: 74,
            ..owned()
        },
        Row { kind: 4, ..owned() },
        Row { kind: 3, ..copy() },
    ] {
        assert!(bad
            .verify(&mut ring, &mut samples, None, &mut 0, (0, 0))
            .is_err());
    }
}
