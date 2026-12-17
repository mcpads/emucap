//! Little-endian fetched-byte and architectural instruction fields shared by PC-98 interpreters.
use super::dispatch_recording as archive;
use serde_json::{json, Value};
const FIELDS: [&str; 40] = [
    "eip",
    "pc",
    "eflags",
    "cr0",
    "cr2",
    "cr3",
    "cr4",
    "eax",
    "ecx",
    "edx",
    "ebx",
    "esp",
    "ebp",
    "esi",
    "edi",
    "cs",
    "ss",
    "ds",
    "es",
    "fs",
    "gs",
    "cs_base",
    "ss_base",
    "ds_base",
    "es_base",
    "fs_base",
    "gs_base",
    "default_operand_width",
    "default_address_width",
    "operand_width",
    "address_width",
    "cpl",
    "rep_prefix",
    "prefix_count",
    "byte_count",
    "outcome",
    "exception_vector",
    "rep_iterations",
    "rep_resume",
    "fetched_mask",
];

pub(crate) fn decode(
    row: &[u8; 200],
    epoch: u64,
    ordinal: u64,
    max_outcome: u32,
    allow_rep_resume: bool,
) -> archive::Result<(u64, Value)> {
    let count = validate(row, ordinal, max_outcome, allow_rep_resume)?;
    let tick = u64::from_le_bytes(row[8..16].try_into().unwrap());
    let word = |i: usize| u32::from_le_bytes(row[16 + 4 * i..20 + 4 * i].try_into().unwrap());
    let bytes = &row[176..176 + count];
    let mut payload =
        json!({"epoch":epoch,"ordinal":ordinal,"instruction_bytes":hex::encode(bytes)});
    for (i, name) in FIELDS.iter().enumerate() {
        payload[*name] = json!(word(i));
    }
    Ok((tick, payload))
}

/// Validate the native row without allocating its JSON projection.
pub(crate) fn validate(
    row: &[u8; 200],
    ordinal: u64,
    max_outcome: u32,
    allow_rep_resume: bool,
) -> archive::Result<usize> {
    let native_ordinal = u64::from_le_bytes(row[..8].try_into().unwrap());
    let word = |i: usize| u32::from_le_bytes(row[16 + 4 * i..20 + 4 * i].try_into().unwrap());
    let count = word(34) as usize;
    let mask = word(39);
    if native_ordinal != ordinal
        || !(1..=24).contains(&count)
        || mask & 1 == 0
        || mask >> count != 0
        || (27..31).any(|i| !matches!(word(i), 16 | 32))
        || !matches!(word(32), 0 | 0xf2 | 0xf3)
        || word(31) > 3
        || word(33) > count as u32
        || word(35) > max_outcome
        || word(38) > u32::from(allow_rep_resume)
        || (15..21).any(|i| word(i) > 0xffff)
        || word(0).wrapping_add(word(21)) != word(1)
    {
        return Err(archive::protocol(
            "IA32 invalid native opcode or IA32 register coordinates",
        ));
    }
    let bytes = &row[176..176 + count];
    if bytes
        .iter()
        .enumerate()
        .any(|(i, &b)| mask & (1 << i) == 0 && b != 0)
    {
        return Err(archive::protocol(
            "IA32 unfetched instruction byte has a value",
        ));
    }
    Ok(count)
}
