//! Provenance of one main RAM word: committed stores, serviced code reads and decoded dispatches.
//!
//! A code service snapshots the writer of each byte it read. A later store can replace RAM while
//! the CPU still holds the earlier instruction, so a dispatch refers to its service, not to RAM.
use super::{GdbTransport, NdsBridge, NdsBridgeError, NdsResult};
use serde::Deserialize;
use serde_json::{json, Value};

pub(super) const METHOD: &str = "nds_main_ram_writer";
const FIELDS: usize = 17;
const EXECUTIONS: usize = 128;
const CPU_STORE: u64 = 1;
const DMA_STORE: u64 = 2;
const OTHER_STORE: u64 = 3;
const CODE_SERVICE: u64 = 4;
const DISPATCH: u64 = 5;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Start { address: u32, capacity: u32 },
    Finish,
    Cancel,
}

#[derive(Clone, Copy)]
pub(super) struct Opening {
    address: u32,
    capacity: u32,
    epoch: u64,
}

type Row = [u64; FIELDS];

fn invalid(reason: &str) -> NdsBridgeError {
    NdsBridgeError::Emulator(format!("invalid native main RAM word history: {reason}"))
}

fn cpu_name(cpu: u64) -> &'static str {
    if cpu == 0 {
        "arm9"
    } else {
        "arm7"
    }
}

fn store(row: &Row) -> Value {
    let mut writer = json!({"index":row[0],"tick":row[3],"cpu":cpu_name(row[2]),
        "address":row[6],"value":row[9],"width":row[8]});
    match row[1] {
        CPU_STORE => {
            writer["actor"] = json!("cpu_instruction");
            writer["dispatch"] = json!({"global_ordinal":row[4],"cpu_ordinal":row[5],"pc":row[10]});
        }
        DMA_STORE => {
            writer["actor"] = json!("dma");
            writer["channel"] = json!(row[11]);
            writer["source"] = json!(row[12]);
        }
        _ => writer["actor"] = json!("cpu_other"),
    }
    writer
}

pub(super) fn resolve(open: &Opening, rows: &[Row]) -> NdsResult<Value> {
    let target = u64::from(open.address & 0x3f_fffc);
    let in_word = |row: &Row, widths: &[u64]| {
        row[2] <= 1
            && widths.contains(&row[8])
            && row[7] & !3 == target
            && (row[7] & 3) + row[8] <= 4
            && row[7] & (row[8] - 1) == 0
            && row[6..10].iter().all(|&v| v <= u32::MAX.into())
    };
    let (mut cpu, mut dma, mut services, mut total) = (0u64, 0u64, 0u64, 0u64);
    let mut executions = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if row[0] != i as u64 + 1 {
            return Err(invalid("row order"));
        }
        match row[1] {
            CPU_STORE | DMA_STORE | OTHER_STORE if in_word(row, &[1, 2, 4]) => {
                if row[1] == DMA_STORE {
                    dma += 1;
                } else {
                    cpu += 1;
                }
            }
            CODE_SERVICE if in_word(row, &[2, 4]) => services += 1,
            DISPATCH if in_word(row, &[2, 4]) => {
                total += 1;
                let service = match row[10] {
                    0 => None,
                    s if s <= i as u64 => {
                        let service = &rows[s as usize - 1];
                        if service[1] != CODE_SERVICE
                            || service[2] != row[2]
                            || service[6..10] != row[6..10]
                        {
                            return Err(invalid("dispatch differs from its code service"));
                        }
                        Some(service)
                    }
                    _ => return Err(invalid("dispatch service reference")),
                };
                if executions.len() < EXECUTIONS {
                    let mut execution = json!({"cpu":cpu_name(row[2]),"global_ordinal":row[4],
                        "cpu_ordinal":row[5],"tick":row[3],"address":row[6],"width":row[8],
                        "opcode":row[9],"fetched_before_interval":service.is_none()});
                    if let Some(service) = service {
                        execution["service"] = serviced(service, rows)?;
                    }
                    executions.push(execution);
                }
            }
            _ => return Err(invalid("row kind or physical span")),
        }
    }
    Ok(json!({
        "opening":{"epoch":open.epoch,"address":open.address,"offset":target,"capacity":open.capacity},
        "closing":{"epoch":open.epoch,"count":rows.len()},
        "clock_domain":"desmume.scheduler",
        "cpu_writes":cpu,"dma_writes":dma,"services":services,
        "execution_count":total,"omitted":total.saturating_sub(EXECUTIONS as u64),
        "executions":executions,
    }))
}

fn serviced(service: &Row, rows: &[Row]) -> NdsResult<Value> {
    let mut bytes = Vec::new();
    for lane in 0..service[8] {
        let value = service[9] >> (8 * lane) & 255;
        let offset = service[7] + lane;
        let mut byte = json!({"value":value,"offset":offset});
        let index = service[13 + lane as usize];
        if index != 0 {
            let writer = rows
                .get(index as usize - 1)
                .filter(|w| index < service[0] && (CPU_STORE..=OTHER_STORE).contains(&w[1]))
                .ok_or_else(|| invalid("service writer reference"))?;
            let covered = offset >= writer[7] && offset < writer[7] + writer[8];
            if !covered || writer[9] >> (8 * (offset - writer[7])) & 255 != value {
                return Err(invalid("serviced byte differs from its last commit"));
            }
            byte["writer"] = store(writer);
        }
        bytes.push(byte);
    }
    Ok(
        json!({"index":service[0],"tick":service[3],"address":service[6],
        "width":service[8],"opcode":service[9],"bytes":bytes}),
    )
}

impl<G: GdbTransport> NdsBridge<G> {
    fn ram_word(&mut self, operation: &str) -> NdsResult<String> {
        let reply = self.owned_exchange(&format!("qEmucap,ramWord{operation}"))?;
        match reply.as_str() {
            "NOT_PARKED" => Err(NdsBridgeError::BadState(
                "main RAM writer observation requires a frozen guest".into(),
            )),
            "UNAVAILABLE" => Err(NdsBridgeError::BadState(
                "main RAM writer observation requires the interpreter".into(),
            )),
            _ => Ok(reply),
        }
    }

    pub(super) fn probe_ram_writer(&mut self) -> NdsResult<()> {
        self.ram_writer = self.owned_exchange("qEmucap,ramWordVersion")? == "NWR1";
        Ok(())
    }

    pub(super) fn main_ram_writer(&mut self, params: &Value) -> NdsResult<Value> {
        let request: Request = serde_json::from_value(params.clone())
            .map_err(|e| NdsBridgeError::BadParams(e.to_string()))?;
        match request {
            Request::Start { address, capacity } => {
                if self.ram_open.is_some() {
                    return Err(NdsBridgeError::BadState(
                        "active main RAM writer interval".into(),
                    ));
                }
                if !(0x0200_0000..0x0240_0000).contains(&address)
                    || address & 3 != 0
                    || !(1..=4096).contains(&capacity)
                {
                    return Err(NdsBridgeError::BadParams(
                        "aligned main RAM word in 0x02000000..0x02400000 and capacity 1..4096 required".into(),
                    ));
                }
                let reply = self.ram_word(&format!("Start:{address},{capacity}"))?;
                let epoch = reply.parse().map_err(|_| {
                    NdsBridgeError::BadState(
                        "native observer refused this word: it overlaps DTCM, main RAM is not 4 MiB or another interval is active".into(),
                    )
                })?;
                let open = Opening {
                    address,
                    capacity,
                    epoch,
                };
                self.ram_open = Some(open);
                Ok(resolve(&open, &[])?["opening"].clone())
            }
            Request::Cancel => {
                self.ram_word("Clear")?;
                self.ram_open = None;
                Ok(json!({"cancelled":true}))
            }
            Request::Finish => {
                let open = self.ram_open.ok_or_else(|| {
                    NdsBridgeError::BadState("no active main RAM writer interval".into())
                })?;
                // A running guest keeps the interval open; every parked reply ends it.
                let reply = self.ram_word("Finish")?;
                self.ram_open = None;
                let result = self.read_ram_words(&open, &reply);
                self.ram_word("Clear")?;
                result
            }
        }
    }

    fn read_ram_words(&mut self, open: &Opening, finish: &str) -> NdsResult<Value> {
        if finish == "TRACE_LOST" {
            return Err(NdsBridgeError::BadState(
                "main RAM writer interval was invalidated by a state load, debugger write or capacity overrun".into(),
            ));
        }
        let count: u64 = finish.parse().map_err(|_| invalid("event count"))?;
        if count > open.capacity.into() {
            return Err(invalid("event count"));
        }
        let mut rows = Vec::with_capacity(count as usize);
        for index in 0..count {
            let fields = self
                .ram_word(&format!("Row:{index}"))?
                .split_ascii_whitespace()
                .map(|s| s.parse::<u64>().map_err(|_| invalid("row field")))
                .collect::<NdsResult<Vec<_>>>()?;
            rows.push(Row::try_from(fields).map_err(|_| invalid("row length"))?);
        }
        resolve(open, &rows)
    }
}

#[cfg(test)]
#[path = "ram_writer_tests.rs"]
mod tests;
