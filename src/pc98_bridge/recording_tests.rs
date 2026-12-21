use super::*;
#[test]
fn native_drive_identity_requires_one_original_mount_without_guest_writes() {
    assert!(pristine_drive("FLOPPY:flop1,1,0;flop2,1,0", "flop2", false));
    assert!(pristine_drive("HARDDISK:hard,1,0,raw", "hard", true));
    for table in [
        "FLOPPY:flop1,1,0",
        "FLOPPY:flop2,2,0",
        "FLOPPY:flop2,1,1",
        "FLOPPY:flop2,1,0;flop2,2,7",
        "FLOPPY:flop2,1,0,raw",
        "UNAVAILABLE",
    ] {
        assert!(!pristine_drive(table, "flop2", false), "{table}");
    }
    for table in [
        "HARDDISK:hard,1,0,other",
        "HARDDISK:hard,1,0",
        "HARDDISK:hard,1,2,raw",
        "FLOPPY:hard,1,0,raw",
    ] {
        assert!(!pristine_drive(table, "hard", true), "{table}");
    }
}
