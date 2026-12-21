use super::decode;

#[test]
fn exact_consumed_big_endian_extent_and_privilege() {
    let at = 0xff00_1040;
    let r = decode(&[0x67, 0, 0xff, 0xfc], at, 0x2004).unwrap();
    assert_eq!(r["static_control"]["direct_target"]["pc"], at - 2);
    assert_eq!(r["static_control"]["direct_target"]["bus_address"], 0x103e);
    assert_eq!(
        r["static_control"]["fallthrough"]["privilege"],
        "Supervisor"
    );
    assert_eq!(r["conditional_branch"]["taken"], true);
    let r = decode(&[0x67, 0, 0xff, 0xfc], at, 0).unwrap();
    assert_eq!(r["conditional_branch"]["taken"], false);
    assert_eq!(r["static_control"]["fallthrough"]["privilege"], "User");
    assert!(decode(&[0x67, 0], at, 0).is_err());
    assert!(decode(&[0x4e, 0x71, 0, 0], at, 0).is_err());
    assert!(decode(&[0x4e, 0x71], at + 1, 0).is_err());
}

#[test]
fn dbcc_uses_entry_flags_before_testing_the_word_counter() {
    let pc = 0x100800;
    for c in 0u8..16 {
        for sr in 0u16..16 {
            let result = decode(&[0x50 | c, 0xc9, 0xff, 0xfe], pc, sr).unwrap();
            let [carry, overflow, zero, negative] = [1, 2, 4, 8].map(|mask| sr & mask != 0);
            let paired = [
                true,
                !carry && !zero,
                !carry,
                !zero,
                !overflow,
                !negative,
                negative == overflow,
                !zero && negative == overflow,
            ];
            let condition = paired[usize::from(c / 2)] ^ (c & 1 != 0);
            assert_eq!(result["decrement_condition"]["holds"], condition);
            assert_eq!(result["decrement_condition"]["register"], "d1");
            assert_eq!(result["static_control"]["direct_target"]["pc"], pc);
            assert_eq!(result["static_control"]["fallthrough"]["pc"], pc + 4);
        }
    }
}
