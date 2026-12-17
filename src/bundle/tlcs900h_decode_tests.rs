use super::decode;

#[test]
fn places_call_and_keeps_interrupt_return_dynamic() {
    let call = decode(&[0x1d, 0x34, 0x12, 0x20], 0x200040, 0xf300).unwrap();
    assert_eq!(call["static_control"]["direct_target"], 0x201234);
    assert_eq!(call["static_control"]["return_site"], 0x200044);
    assert_eq!(call["register_bank"], 3);
    let reti = decode(&[7], 0x4000, 0).unwrap();
    assert_eq!(reti["static_control"]["action"], "exception_return");
    assert!(reti["static_control"]["direct_target"].is_null());
}

#[test]
fn rejects_truncated_trailing_unsupported_and_out_of_range() {
    for bytes in [&[0x1d, 0x34][..], &[0, 0], &[0x01]] {
        assert!(decode(bytes, 0x200000, 0).is_err());
    }
    assert!(decode(&[0], 0x1000000, 0).is_err());
}

#[test]
fn all_condition_codes_match_native_flag_truth_table() {
    // Bit i gives the answer for entry S,Z,V,C = the four binary digits of i.
    let truth: [u16; 16] = [
        0x0, 0x33cc, 0xf3fc, 0xfafa, 0xcccc, 0xff00, 0xf0f0, 0xaaaa, 0xffff, 0xcc33, 0xc03, 0x505,
        0x3333, 0xff, 0xf0f, 0x5555,
    ];
    let formulas = [
        "false",
        "S != V",
        "Z || (S != V)",
        "C || Z",
        "V",
        "S",
        "Z",
        "C",
        "true",
        "S == V",
        "!Z && (S == V)",
        "!C && !Z",
        "!V",
        "!S",
        "!Z",
        "!C",
    ];
    for (code, mask) in truth.into_iter().enumerate() {
        for f in 0_u16..=255 {
            let sr = 0xfb00 | f;
            let flags = ((f >> 4) & 12) | ((f >> 1) & 2) | (f & 1);
            let c = code as u8;
            for (encoding, field, result_key) in [
                (&[0x60 | c, 0][..], "conditional_branch", "taken"),
                (&[0x70 | c, 0, 0], "conditional_branch", "taken"),
                (&[0xb0, 0xd0 | c], "conditional_branch", "taken"),
                (&[0xb0, 0xe0 | c], "conditional_branch", "taken"),
                (&[0xb0, 0xf0 | c], "conditional_branch", "taken"),
                (&[0xc8, 0x70 | c], "set_condition", "value"),
            ] {
                let r = decode(encoding, 0x200100, sr).unwrap();
                let b = &r[field];
                assert_eq!(b["formula"], formulas[code]);
                assert_eq!(b[result_key], mask & (1 << flags) != 0);
            }
        }
    }
}
