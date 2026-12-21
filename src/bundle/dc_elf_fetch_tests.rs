use super::*;

fn elf(parts: &[(u32, u32, u32)]) -> Vec<u8> {
    let mut bytes = vec![0; 256];
    bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    for (offset, value) in [
        (16, 2u16),
        (18, 42),
        (40, 52),
        (42, 32),
        (44, parts.len() as u16),
    ] {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
    bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
    bytes[28..32].copy_from_slice(&52u32.to_le_bytes());
    for (i, &(address, file_len, memory_len)) in parts.iter().enumerate() {
        let base = 52 + i * 32;
        let file = 224 + i * 4;
        for (offset, value) in [
            (0, 1),
            (4, file as u32),
            (8, address),
            (16, file_len),
            (20, memory_len),
        ] {
            bytes[base + offset..base + offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes[file..file + 2].copy_from_slice(&[0x3a + i as u8, 0xbb]);
    }
    bytes
}

#[test]
fn resolves_two_bytes_independently_across_aliased_segments() {
    let image = elf(&[(0x8c010000, 2, 2), (0xac010001, 1, 2)]);
    let first = Coordinate::parse(&image, 0x8c010000).unwrap();
    assert_eq!(first.candidate_segments, [1, 2]);
    assert_eq!(first.load_opcode, Some(0x3b3a));
    assert_eq!(
        first.bytes,
        [
            Byte::File {
                segment: 0,
                offset: 224
            },
            Byte::File {
                segment: 1,
                offset: 228
            }
        ]
    );
    let tail = Coordinate::parse(&image, 0xac010002).unwrap();
    assert_eq!(tail.bytes, [Byte::ZeroFill { segment: 1 }, Byte::Outside]);
    assert_eq!(tail.load_opcode, None);
    assert_eq!(
        Coordinate::parse(&image, 0x0c010000).unwrap().bytes,
        [Byte::Unresolved; 2]
    );
}

#[test]
fn refuses_invalid_load_ranges_and_wrong_target() {
    for ranges in [
        &[(0x8cffffff, 2, 2)][..],
        &[(0x8c000000, 2, 1)],
        &[(0x8c000000, 64, 64)],
    ] {
        assert!(Coordinate::parse(&elf(ranges), 0x8c010000).is_err());
    }
    let mut image = elf(&[(0x8c000000, 2, 2)]);
    image[18] = 40;
    assert!(Coordinate::parse(&image, 0x8c010000).is_err());
}

#[test]
fn cold_entry_requires_real_bytes_at_the_unique_reios_title_entry() {
    let base = 0x8c010000u32;
    for (parts, header, accepted) in [
        (vec![(base, 2, 2)], base, true),
        (vec![(base, 1, 2)], base, false),
        (vec![(base, 2, 2), (0xac010000, 2, 2)], base, false),
        (vec![(base, 2, 2)], base + 2, false),
    ] {
        let mut bytes = elf(&parts);
        bytes[24..28].copy_from_slice(&header.to_le_bytes());
        assert_eq!(entry_opcode(&bytes).ok(), accepted.then_some(0xbb3a));
    }
}
