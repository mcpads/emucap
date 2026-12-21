use super::*;

fn wire(header: [u64; 7], rows: &[[u64; 13]]) -> Vec<u8> {
    let mut bytes = ((7 + rows.len() * 13) as u32).to_le_bytes().to_vec();
    for value in header.iter().chain(rows.iter().flatten()) {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

#[test]
fn matched_word_and_unobserved_inherited_word() {
    let mut write = [0; 13];
    write[..5].copy_from_slice(&[1, 0x300000, 127, 77, 1]);
    let mut read = write;
    read[0] = 3;
    read[1] = 0x1d0200;
    let header = [2, 1, 1, 0, 0, 0, 0];
    assert_eq!(
        decode(&wire(header, &[write, read])).unwrap()["events"][1]["source_sequence"],
        0
    );
    assert!(decode(&wire(
        header,
        &[write, {
            let mut x = read;
            x[2] = 0;
            x
        }]
    ))
    .is_err());
    assert!(decode(&wire(
        header,
        &[write, {
            let mut x = read;
            x[3] = 0;
            x
        }]
    ))
    .is_err());
    assert!(decode(&wire(
        header,
        &[write, {
            let mut x = read;
            x[4] = 0;
            x
        }]
    ))
    .is_err());
    let mut inherited = read;
    inherited[4] = 0;
    assert!(
        decode(&wire([3, 0, 1, 0, 0, 0, 0], &[inherited])).unwrap()["events"][0]["source_sequence"]
            .is_null()
    );
}

#[test]
fn verifies_duplex_order_and_unaddressed_padding() {
    let payload = |second_local, padding_address, pad_value| {
        let mut words = vec![4u64, 2, 1, 1, 0, 1, 1, 0, 0, 0, 0, 0];
        for edge in [
            [0, 0, 5, padding_address, 0, 0x55, 1, 0, 0, 0, 0, 0, 0, 0, 0],
            [
                0,
                second_local,
                3,
                0x30000c,
                0,
                pad_value,
                1,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
            ],
        ] {
            words.extend_from_slice(&edge);
        }
        let mut bytes = (words.len() as u32).to_le_bytes().to_vec();
        for word in words {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        bytes
    };
    let absent = u64::from(u32::MAX);
    let valid = duplex(&payload(1, absent, 0x55)).unwrap();
    assert_eq!(valid["sif0"]["events"][0]["kind"], "iop_padding_write");
    assert!(valid["sif0"]["events"][0]["address"].is_null());
    assert_eq!(valid["sif0"]["events"][1]["source_sequence"], 0);
    assert!(duplex(&payload(0, absent, 0x55)).is_err());
    assert!(duplex(&payload(1, 0, 0x55)).is_err());
    assert!(duplex(&payload(1, absent, 0x56)).is_err());
}
