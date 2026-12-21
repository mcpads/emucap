use super::*;
use crate::bundle::event::ClockPoint;

fn example() -> (EventEnvelope, Vec<u8>) {
    let mut image = vec![0; 16384];
    image[8191] = 0x3e;
    image[8192] = 0x35;
    // Crossing the end of an 8K window goes through a second physical byte.
    let event = EventEnvelope {
        sequence: 1,
        class: CLASS.into(),
        contract_sha256: String::new(),
        clock: ClockPoint {
            tick: 5,
            domain: "openmsx.active_cpu_emutime".into(),
        },
        frame: 1,
        payload: json!({
            "ordinal":4,"pc":0x5fff,"mapper":4,"source_kind":1,"rom_offset":8191,"opcode":0x3e,
            "program_reads":"010060350100200000","primary_slot":1,"secondary_slot":0,"expanded":false
        }),
    };
    (event, image)
}

#[test]
fn exact_bytes_require_the_serviced_address_backing_and_value() {
    let (mut event, image) = example();
    let valid = row(&event, &image, true).unwrap().unwrap();
    assert_eq!(valid["file_offsets"], json!([8191, 8192]));
    for (reads, reason) in [
        ("00", "incomplete"),
        ("010060350000000000", "non-cartridge"),
        ("010160350101200000", "byte or bank position differs"),
        ("010060350101200000", "byte or bank position differs"),
        ("010060360100200000", "byte or bank position differs"),
        ("020060350100200000", "read count"),
    ] {
        event.payload["program_reads"] = json!(reads);
        assert!(row(&event, &image, true)
            .unwrap_err()
            .to_string()
            .contains(reason));
    }
    event.class = "msx_z80_cartridge_instruction".into();
    assert!(row(&event, &image, true)
        .unwrap_err()
        .to_string()
        .contains("incomplete"));
}
