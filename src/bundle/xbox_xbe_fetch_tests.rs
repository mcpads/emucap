use super::*;

fn headers(spec: &[[u32; 5]]) -> Vec<u8> {
    let mut x = vec![0; 0x800];
    x[..4].copy_from_slice(b"XBEH");
    for (p, n) in [
        (0x104, 0x10000),
        (0x108, 0x300),
        (0x11c, spec.len() as u32),
        (0x120, 0x10128),
    ] {
        x[p..p + 4].copy_from_slice(&n.to_le_bytes());
    }
    for (i, section) in spec.iter().enumerate() {
        for (j, n) in section.iter().enumerate() {
            let p = 0x128 + 56 * i + j * 4;
            x[p..p + 4].copy_from_slice(&n.to_le_bytes());
        }
    }
    x
}

#[test]
fn maps_every_byte_across_page_and_section_boundaries() {
    let mut x = headers(&[
        [4, 0x20ffe, 2, 0x400, 2],
        [0, 0x21000, 3, 0x600, 2],
        [4, 0x21002, 1, 0x602, 1],
    ]);
    x[0x400..0x402].copy_from_slice(&[0x66, 0x68]);
    x[0x600..0x602].copy_from_slice(&[0x12, 0x34]);
    let layout = Layout::parse(&x).unwrap();
    let image = Image {
        disc_offset: 0x88000,
        xbe: x,
    };
    for (index, (xbe_offset, byte)) in [(0x400, 0x66), (0x401, 0x68), (0x600, 0x12), (0x601, 0x34)]
        .into_iter()
        .enumerate()
    {
        let c = layout.candidates(&image, 0x20ffe + index as u32);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].xbe_offset, Some(xbe_offset));
        assert_eq!(c[0].disc_offset, Some(0x88000 + u64::from(xbe_offset)));
        assert_eq!(c[0].byte, Some(byte));
        assert!(matches!(c[0].source,Source::File{executable,..} if executable==(index<2)));
    }
    let overlap = layout.candidates(&image, 0x21002);
    assert_eq!(overlap.len(), 2);
    assert!(matches!(overlap[0].source, Source::VirtualTail { .. }));
    assert_eq!(overlap[0].byte, None);
    assert!(layout.candidates(&image, 0x21003).is_empty());
    assert!(matches!(
        layout.candidates(&image, 0x10000)[0].source,
        Source::Header
    ));
}

#[test]
fn rejects_unreadable_xbe_sections_and_tables() {
    assert!(Layout::parse(&headers(&[[4, 0x10000, 64, 0x7ff, 2]])).is_err());
    assert!(Layout::parse(&headers(&[[4, u32::MAX, 2, 0x400, 2]])).is_err());
    let mut x = headers(&[[4, 0x11000, 2, 0x500, 2]]);
    x[0x120..0x124].copy_from_slice(&0xfffffff0u32.to_le_bytes());
    assert!(Layout::parse(&x).is_err());
}
