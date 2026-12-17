use super::*;

#[test]
fn native_fence_has_independent_component_ticks_and_order() {
    let (p, n) = Position::parse("15 7 100 72 950 28 951 6", true).unwrap();
    assert_eq!(n, 6);
    for (view, ord, tick) in [
        (View::Arm9, 72, 950),
        (View::Arm7, 28, 951),
        (View::Joint, 100, 100),
    ] {
        let f = p.fence(view);
        assert_eq!((f.frame, f.epoch, f.ordinal, f.tick), (15, 7, ord, tick));
    }
    assert!(Position::parse("15 7 99 72 950 28 951", false).is_err());
    assert!(Position::parse("15 7 100 72 950 28 951 1", false).is_err());
}
#[test]
fn all_banked_and_visible_cpu_words_keep_their_native_positions() {
    let mut row = [0; ROW_BYTES];
    for (i, chunk) in row[24..].as_chunks_mut::<4>().0.iter_mut().enumerate() {
        chunk.copy_from_slice(&(i as u32 + 1000).to_le_bytes());
    }
    let put = |row: &mut Row, i: usize, v: u32| {
        row[24 + i * 4..28 + i * 4].copy_from_slice(&v.to_le_bytes())
    };
    put(&mut row, 2, 4);
    put(&mut row, 19, 0x13);
    put(&mut row, 21, 1);
    let value = registers(&row).unwrap();
    for (name, expected) in [
        ("r0", 1003),
        ("r15", 1018),
        ("spsr", 1020),
        ("r8_usr", 1022),
        ("r14_usr", 1028),
        ("r8_fiq", 1029),
        ("r14_fiq", 1035),
        ("r13_svc", 1036),
        ("r14_und", 1043),
        ("spsr_fiq", 1044),
        ("spsr_und", 1048),
    ] {
        assert_eq!(value[name], expected, "{name}");
    }
    assert_eq!(value["spsr_valid"], true);
    put(&mut row, 21, 0);
    assert!(registers(&row).is_err());
    put(&mut row, 20, 0);
    put(&mut row, 2, 2);
    assert!(registers(&row).is_err());
    put(&mut row, 19, 0x30);
    assert!(registers(&row).is_ok());
}
