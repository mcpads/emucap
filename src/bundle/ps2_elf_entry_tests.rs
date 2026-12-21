use super::*;
use serde_json::{json, Value};

fn event(class: &str, frame: u64, tick: u64, payload: Value) -> EventEnvelope {
    serde_json::from_value(json!({"class":class, "sequence":1,"frame":frame,
        "clock":{"domain":"pcsx2.ee_interpreter_cycle_q3","tick":tick},
        "contract_sha256":"test", "payload":payload}))
    .unwrap()
}

#[test]
fn loader_fences_bind_the_first_state_without_rebasing_the_bios_counters() {
    let sha = "ab".repeat(32);
    let declaration = json!({"ordinal":1234,"epoch":3,"closing":false,"entry_frame":42,
        "entry_pc":0x100000,"entry_opcode":0x42000018,"elf_sha256":sha,
        "entry_tick":5555,"entry_ordinal":1234,"initial_partial_frame":true});
    let opening = event(FENCE, 42, 5555, declaration.clone());
    let mut seen = None;
    assert!(Entry::observe_fence(&mut seen, &opening, false, false, Some("another-elf")).is_err());
    Entry::observe_fence(&mut seen, &opening, false, false, Some(&sha)).unwrap();
    let mut raw = Vec::from(*b"EIB1");
    raw.extend(292u16.to_le_bytes());
    raw.extend(1u16.to_le_bytes());
    raw.extend(1234u64.to_le_bytes());
    raw.extend(5555u64.to_le_bytes());
    raw.extend(0x100000u64.to_le_bytes());
    raw.extend(0x42000018u64.to_le_bytes());
    raw.resize(24 + 292 * 4, 0);
    let entry = seen.as_ref().unwrap();
    let check =
        |b: &[u8]| entry.check_first(&event(CPU, 42, 5555, json!({"block_hex":hex::encode(b)})));
    check(&raw).unwrap();
    // Change ordinal, tick, PC, opcode and branch delay flag independently.
    for i in [8, 16, 24, 32, 40] {
        let mut different = raw.clone();
        different[i] ^= 1;
        assert!(check(&different).is_err());
    }
    let mut closing = declaration;
    closing["closing"] = json!(true);
    closing["initial_partial_frame"] = json!(false);
    closing["ordinal"] = json!(1243);
    let close = event(FENCE, 42, 6001, closing.clone());
    assert!(Entry::observe_fence(&mut seen, &close, true, false, Some(&sha)).is_err());
    Entry::observe_fence(&mut seen, &close, true, true, Some(&sha)).unwrap();
    closing["entry_tick"] = json!(5554);
    assert!(Entry::observe_fence(
        &mut seen,
        &event(FENCE, 42, 6001, closing),
        true,
        true,
        Some(&sha)
    )
    .is_err());
}

#[test]
fn bios_reset_fence_ties_firmware_members_to_ordinal_zero() {
    use sha2::{Digest, Sha256};
    let members =
        serde_json::to_vec(&json!({"bios":"ab".repeat(32),"nvm":"cd".repeat(32)})).unwrap();
    let sha = hex::encode(Sha256::digest(&members));
    let payload = json!({"ordinal":0,"epoch":2,"closing":false,"entry_pc":0xbfc00000_u32,
        "entry_frame":0,"entry_tick":0,"entry_ordinal":0,"entry_opcode":0x401a7800,
        "firmware_members_le":hex::encode(&members)});
    let accepts = |payload| {
        Entry::observe_fence(
            &mut None,
            &event(BIOS_FENCE, 0, 0, payload),
            false,
            false,
            Some(&sha),
        )
        .is_ok()
    };
    assert!(accepts(payload.clone()));
    for (key, invalid) in [
        ("entry_pc", json!(0x100000)),
        ("entry_ordinal", json!(1)),
        ("entry_frame", json!(1)),
        ("entry_tick", json!(8)),
        ("firmware_members_le", json!(hex::encode(b"{}"))),
    ] {
        let mut forged = payload.clone();
        forged[key] = invalid;
        assert!(!accepts(forged));
    }
}
