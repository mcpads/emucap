use super::{Text, HEADER, RAM_SIZE};

#[test]
fn full_ram_image_can_split_one_dispatched_word_across_the_file_ends() {
    let mut bytes = vec![0; RAM_SIZE as usize];
    let n = bytes.len();
    bytes[n - 2..].copy_from_slice(&[1, 2]);
    bytes[..2].copy_from_slice(&[3, 4]);
    let text = Text {
        start: 2,
        bytes: &bytes,
    };
    let header = HEADER as u32;
    for pc in [0, 0x80200000, 0xa0600000] {
        assert_eq!(
            text.word(pc),
            Some((
                [
                    header + RAM_SIZE - 2,
                    header + RAM_SIZE - 1,
                    header,
                    header + 1
                ],
                0x04030201
            ))
        );
    }
    assert_eq!(text.word(0xc0000000), None);
    assert_eq!(text.word(0xa0800000), None);
    assert_eq!(
        Text {
            start: 2,
            bytes: &bytes[..n - 1]
        }
        .word(0),
        None
    );
}
