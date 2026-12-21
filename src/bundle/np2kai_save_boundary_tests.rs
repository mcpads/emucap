use super::*;

fn section(out: &mut Vec<u8>, name: &[u8], version: u16, data: &[u8]) -> usize {
    let offset = out.len();
    out.extend_from_slice(name);
    out.resize(offset + 10, 0);
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    let start = out.len();
    out.extend_from_slice(data);
    out.resize(out.len().next_multiple_of(16), 0);
    start
}

#[test]
fn marker_cannot_replace_native_registers_or_redirect_a_disk() {
    let mut raw = vec![0; 48];
    raw[..15].copy_from_slice(b"Neko Project II");
    raw[16..33].copy_from_slice(b"create by NP2.EXE");
    raw[44..].copy_from_slice(&10850u32.to_le_bytes());
    section(&mut raw, b"PCCORE", 0, &[0; 36]);
    let mut cpu = [0; 800];
    cpu[48..52].copy_from_slice(&0x46u32.to_le_bytes());
    cpu[192..196].copy_from_slice(&0x1fc00u32.to_le_bytes());
    section(&mut raw, b"CPU286", 0, &cpu);
    section(&mut raw, b"MEMORY", 0, &vec![0; 0x130000]);
    section(&mut raw, b"CALENDAR", 0, &[0; 40]);
    section(&mut raw, b"uPD4990HRT", 0, &[0; 28]);
    section(&mut raw, b"FDD", 0, &[0; 4 * 4112]);
    let mut disks = vec![0; 12 + 4112];
    disks[0] = 1;
    disks[12..25].copy_from_slice(b"@EMUCAP-HDI0@");
    let drive_bytes = section(&mut raw, b"SXSI", 0, &disks);
    let mut mark = [0; 32];
    mark[..8].copy_from_slice(b"NPIA32F1");
    mark[24..28].copy_from_slice(&cpu[48..52]);
    mark[28..].copy_from_slice(&cpu[192..196]);
    let fence = section(&mut raw, b"EMUCAPIA32", 1, &mark);
    section(&mut raw, b"TERMINATE", 0, &[]);
    assert_eq!(read_native(&raw).unwrap().eip, 0x46);
    raw[fence + 24] ^= 1;
    assert!(read_native(&raw)
        .unwrap_err()
        .to_string()
        .contains("serialized CPU registers"));
    raw[fence + 24] ^= 1;
    raw[drive_bytes + 12] = b'/';
    assert!(read_native(&raw)
        .unwrap_err()
        .to_string()
        .contains("HDI0 mount"));
}
