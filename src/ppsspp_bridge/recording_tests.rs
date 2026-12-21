use super::*;
use crate::ppsspp_bridge::TungsteniteWs;
type Producer = PpssppBridge<TungsteniteWs>;

#[test]
fn decoder_preserves_raw_architectural_banks_and_rejects_stale_slot_data() {
    let mut row = [0; ROW];
    row[..8].copy_from_slice(&371u64.to_le_bytes());
    row[8..16].copy_from_slice(&99u64.to_le_bytes());
    row[44..48].copy_from_slice(&0x3351u32.to_le_bytes());
    for (i, byte) in row[60..].iter_mut().enumerate() {
        *byte = i as u8;
    }
    let (tick, p) = Producer::decode(&row, 7, 371).unwrap();
    assert_eq!(tick, 99);
    for (key, bank) in [
        ("gpr_le", &row[56..184]),
        ("fpr_bits_le", &row[184..312]),
        ("vfpu_bits_le", &row[312..824]),
        ("vfpu_ctrl_le", &row[824..]),
    ] {
        assert_eq!(hex::decode(p[key].as_str().unwrap()).unwrap(), bank);
    }
    row[24] = 4;
    assert!(Producer::decode(&row, 7, 371).is_err());
    row[28] = 1;
    assert!(Producer::decode(&row, 7, 371).is_ok());
    row[52] = 1;
    assert!(Producer::decode(&row, 7, 371).is_err());
    row[50] = 0x80;
    assert!(Producer::decode(&row, 7, 371).is_ok());
    assert!(Producer::decode(&row, 7, 372).is_err());
}
