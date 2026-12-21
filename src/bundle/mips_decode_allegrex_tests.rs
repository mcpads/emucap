use super::decode;

#[test]
fn vector_accesses_require_representable_prefix_state() {
    let vadd_pair = 0x6000_0080;
    for prefixes in [[0x10_00e4, 0xe4, 0], [0xe4, 0xe4, 0x1000], [0xe4, 0xe4, 2]] {
        assert!(decode(0x0890_0100, vadd_pair, "matches_load_image", prefixes).is_err());
    }
    // Scalar effects are independent of an unavailable vector interpretation.
    assert!(decode(
        0x0890_0100,
        0x2402_0009,
        "matches_load_image",
        [0xe4, 0xe4, 2]
    )
    .is_ok());
}
