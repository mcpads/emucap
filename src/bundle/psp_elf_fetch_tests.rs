use super::*;

fn load_header(file: u32, vaddr: u32, size: u32, mem: u32) -> [u8; 32] {
    let mut header = [0; 32];
    for (i, v) in [1, file, vaddr, 0, size, mem].into_iter().enumerate() {
        header[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    header
}

#[test]
fn later_load_overwrites_part_of_a_word_including_zero_fill() {
    let mut elf = [0u8; 122];
    elf[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    elf[16..20].copy_from_slice(&[2, 0, 8, 0]);
    elf[28] = 52;
    elf[42] = 32;
    elf[44] = 2;
    elf[52..84].copy_from_slice(&load_header(116, 0x08900000, 4, 8));
    elf[84..116].copy_from_slice(&load_header(120, 0x08900001, 2, 3));
    elf[116..].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
    let load = LoadImage::parse(elf.to_vec(), 1000, None).unwrap();
    for pc in [0x08900000, 0x48900000, 0x88900000, 0xc8900000] {
        let (bytes, word) = load.word_at(pc);
        assert_eq!(word, Some(0x00060501));
        assert!(matches!(
            bytes,
            [
                LoadByte::File {
                    segment: 0,
                    offset: 1116
                },
                LoadByte::File {
                    segment: 1,
                    offset: 1120
                },
                LoadByte::File {
                    segment: 1,
                    offset: 1121
                },
                LoadByte::ZeroFill { segment: 1 },
            ]
        ));
    }
    assert_eq!(load.word_at(0).1, None);
    assert_eq!(load.word_at(0x8900004).1, Some(0));
    assert!(LoadImage::parse(elf[..121].to_vec(), 0, None).is_err());
    elf[16..18].copy_from_slice(&0xffa0u16.to_le_bytes());
    assert!(LoadImage::parse(elf.to_vec(), 0, None).is_err());
}

#[test]
fn relocatable_word_requires_matching_native_load_and_entry_coordinates() {
    let mut elf = vec![0u8; 88];
    elf[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    elf[16..20].copy_from_slice(&[0xa0, 0xff, 8, 0]);
    elf[24] = 8;
    elf[28] = 52;
    elf[42] = 32;
    elf[44] = 1;
    elf[52..84].copy_from_slice(&load_header(84, 8, 4, 8));
    elf[84..88].copy_from_slice(&[1, 2, 3, 4]);
    let mut module = Module {
        content_sha256: "f".repeat(64),
        content_bytes: 400,
        elf_offset: 200,
        elf_bytes: 88,
        entry_pc: 0x08900008,
        load_bias: 0x08900000,
        segments: vec![LoadSegment {
            index: 0,
            address: 0x08900008,
            file_offset: 84,
            file_size: 4,
            memory_size: 8,
        }],
    };
    assert!(LoadImage::parse(elf.clone(), 200, None).is_err());
    assert_eq!(
        LoadImage::parse(elf.clone(), 200, Some(&module))
            .unwrap()
            .word_at(0x08900008)
            .1,
        Some(0x04030201)
    );
    module.segments[0].file_offset += 4;
    assert!(LoadImage::parse(elf.clone(), 200, Some(&module)).is_err());
    module.segments[0].file_offset -= 4;
    module.entry_pc -= 4;
    assert!(LoadImage::parse(elf.clone(), 200, Some(&module)).is_err());
    module.entry_pc += 4;
    module.load_bias -= 4;
    assert!(LoadImage::parse(elf, 200, Some(&module)).is_err());
}
