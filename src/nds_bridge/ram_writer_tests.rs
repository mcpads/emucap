use super::*;
use crate::nds_bridge::tests::FakeGdb;
use crate::nds_bridge::GdbBridgeEnv;

const ADDRESS: u32 = 0x0202_0000;

// Rows observed from DeSmuME 0037: a DMA word, its service and dispatch, a DMA halfword
// over the upper lanes, the next service and dispatch, then a CPU byte store.
const NATIVE: [Row; 7] = [
    [
        1, 2, 0, 818298, 121, 46, 33685504, 131072, 4, 3818913799, 0, 0, 33619968, 0, 0, 0, 0,
    ],
    [
        2, 4, 0, 818328, 130, 52, 33685504, 131072, 4, 3818913799, 0, 0, 0, 1, 1, 1, 1,
    ],
    [
        3, 5, 0, 818380, 139, 52, 33685504, 131072, 4, 3818913799, 2, 0, 0, 0, 0, 0, 0,
    ],
    [
        4, 2, 0, 818516, 174, 64, 33685506, 131074, 2, 58272, 0, 0, 33619984, 0, 0, 0, 0,
    ],
    [
        5, 4, 0, 818534, 182, 70, 33685504, 131072, 4, 3818913799, 0, 0, 0, 1, 1, 4, 4,
    ],
    [
        6, 5, 0, 818537, 182, 70, 33685504, 131072, 4, 3818913799, 5, 0, 0, 0, 0, 0, 0,
    ],
    [
        7, 1, 0, 818646, 187, 75, 33685504, 131072, 1, 9, 33554696, 0, 0, 0, 0, 0, 0,
    ],
];

fn opening() -> Opening {
    Opening {
        address: ADDRESS,
        capacity: 64,
        epoch: 3,
    }
}

fn text(row: &Row) -> String {
    row.iter().map(u64::to_string).collect::<Vec<_>>().join(" ")
}

fn bridge(mut replies: Vec<(String, String)>) -> NdsBridge<FakeGdb> {
    // Connecting queries the initial stop.
    replies.insert(0, ("?".into(), "S05".into()));
    let mut bridge = NdsBridge::new(FakeGdb::from_pairs(replies), None, GdbBridgeEnv::default());
    bridge.ram_writer = true;
    bridge
}

fn pair(operation: &str, reply: &str) -> (String, String) {
    (format!("qEmucap,ramWord{operation}"), reply.into())
}

#[test]
fn dispatch_names_the_writer_of_each_serviced_byte() {
    let result = resolve(&opening(), &NATIVE).unwrap();
    assert_eq!(result["cpu_writes"], 1);
    assert_eq!(result["dma_writes"], 2);
    assert_eq!(result["services"], 2);
    assert_eq!(result["execution_count"], 2);
    let second = &result["executions"][1];
    assert_eq!(second["cpu"], "arm9");
    assert_eq!(second["fetched_before_interval"], false);
    let bytes = second["service"]["bytes"].as_array().unwrap();
    assert_eq!(bytes[0]["writer"]["index"], 1);
    assert_eq!(bytes[2]["writer"]["index"], 4);
    assert_eq!(bytes[2]["writer"]["actor"], "dma");
    assert_eq!(bytes[2]["writer"]["source"], 33619984u64);
    assert_eq!(bytes[3]["value"], 0xe3);
}

#[test]
fn service_before_the_interval_has_no_claimed_writer() {
    let mut row = NATIVE[2];
    row[0] = 1;
    row[10] = 0;
    let result = resolve(&opening(), &[row]).unwrap();
    assert_eq!(result["executions"][0]["fetched_before_interval"], true);
    assert!(result["executions"][0].get("service").is_none());
}

#[test]
fn inconsistent_native_rows_are_refused() {
    let mut value = NATIVE;
    value[3][9] ^= 1 << 8;
    let mut order = NATIVE;
    order[1][0] = 9;
    let mut service = NATIVE;
    service[2][10] = 1;
    let mut span = NATIVE;
    span[0][7] += 4;
    for rows in [value, order, service, span] {
        assert!(resolve(&opening(), &rows).is_err());
    }
}

#[test]
fn start_and_finish_read_every_native_row() {
    let mut replies = vec![
        pair(&format!("Start:{ADDRESS},64"), "3"),
        pair("Finish", "7"),
    ];
    replies.extend(
        NATIVE
            .iter()
            .enumerate()
            .map(|(i, row)| pair(&format!("Row:{i}"), &text(row))),
    );
    replies.push(pair("Clear", "OK"));
    let mut bridge = bridge(replies);
    let start = json!({"action":"start","address":ADDRESS,"capacity":64});
    assert_eq!(bridge.main_ram_writer(&start).unwrap()["epoch"], 3);
    assert!(bridge.main_ram_writer(&start).is_err());
    let result = bridge.main_ram_writer(&json!({"action":"finish"})).unwrap();
    assert_eq!(result["closing"]["count"], 7);
    assert!(bridge.main_ram_writer(&json!({"action":"finish"})).is_err());
}

#[test]
fn running_guest_keeps_the_interval_and_a_lost_trace_ends_it() {
    let mut bridge = bridge(vec![
        pair(&format!("Start:{ADDRESS},1"), "3"),
        pair("Finish", "NOT_PARKED"),
        pair("Finish", "TRACE_LOST"),
        pair("Clear", "OK"),
    ]);
    let finish = json!({"action":"finish"});
    bridge
        .main_ram_writer(&json!({"action":"start","address":ADDRESS,"capacity":1}))
        .unwrap();
    assert!(bridge
        .main_ram_writer(&finish)
        .unwrap_err()
        .to_string()
        .contains("frozen"));
    assert!(bridge
        .main_ram_writer(&finish)
        .unwrap_err()
        .to_string()
        .contains("invalidated"));
    assert!(bridge.ram_open.is_none());
}

#[test]
fn unaligned_or_foreign_addresses_never_reach_the_native_observer() {
    let mut bridge = bridge(Vec::new());
    for (address, capacity) in [
        (ADDRESS + 1, 16),
        (0x0300_0000, 16),
        (ADDRESS, 0),
        (ADDRESS, 4097),
    ] {
        let request = json!({"action":"start","address":address,"capacity":capacity});
        assert!(matches!(
            bridge.main_ram_writer(&request),
            Err(NdsBridgeError::BadParams(_))
        ));
    }
}
