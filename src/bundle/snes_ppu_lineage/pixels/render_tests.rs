use super::*;
#[test]
fn overlapping_primary_and_operand_masks_count_each_displayed_pixel_once() {
    let sample = Contribution {
        layer: 0,
        operand: 0,
        mode: 0,
        origins: 1,
        wide: false,
        dark: false,
        clipped: false,
        half: false,
        subtracted: false,
        direct: false,
        primary: 0b011,
        operand_hit: 0b110,
    };
    let mut totals = Totals::default();
    totals.count(
        sample,
        PixelPoint {
            frame: 1,
            x: 2,
            y: 3,
        },
        2,
        2,
    );
    for (i, (primary, operand)) in [(4, 0), (4, 4), (0, 4), (0, 0)].into_iter().enumerate() {
        let m = &totals.matches[i];
        assert_eq!(
            (m.primary, m.operand, m.pixels),
            (primary, operand, primary.max(operand))
        );
    }
}
