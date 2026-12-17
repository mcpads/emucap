//! Place instructions from the Xbox TCG decoder in the shared IA-32 integer profile.
use super::{
    ia32_control::{branch_predicate, control},
    instruction_block::{self, Schema},
    instruction_trace::verify_checked_window_observing,
    publish::verify_published_recording,
};
use crate::event_contracts::EventContractRegistry;
use anyhow::{ensure, Context, Result};
use i386::{
    AddressSize, AnalysisPoint, CodeLocation, CodeMode, I386Code16, I386Code32, InterruptState,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use typed_isa_core::StaticSemantics;

// Only the shared integer encodings qualified here. Other Pentium III instructions
// may use meanings or prefix rules absent from the repository's i386 profile.
fn shared_encoding(mut bytes: &[u8]) -> bool {
    while let [0x66 | 0x67, rest @ ..] = bytes {
        bytes = rest;
    }
    matches!(bytes, [0x00..=0x05 | 0x08..=0x0d | 0x10..=0x15 | 0x18..=0x1d |
        0x20..=0x25 | 0x28..=0x2d | 0x30..=0x35 | 0x38..=0x3d |
        0x40..=0x61 | 0x68..=0x6b | 0x70..=0x81 | 0x83..=0x8b |
        0x8d | 0x90..=0x97 | 0xa0..=0xa3 | 0xa8 | 0xa9 | 0xb0..=0xbf |
        0xc0 | 0xc1 | 0xc2 | 0xc3 | 0xc6 | 0xc7 | 0xd0..=0xd3 |
        0xe0..=0xe3 | 0xe8 | 0xe9 | 0xeb, ..] |
        [0x0f, 0x80..=0x9f | 0xaf | 0xb6 | 0xb7 | 0xbe | 0xbf, ..])
}

struct Row {
    ordinal: u64,
    tick: u64,
    cells: Vec<u8>,
}

impl Row {
    fn cell(&self, index: usize) -> u32 {
        u32::from_le_bytes(
            self.cells[4 * index..4 * index + 4]
                .try_into()
                .expect("validated Xbox row"),
        )
    }
    fn coordinate(&self) -> Value {
        json!({"ordinal":self.ordinal, "tcg_icount":self.tick, "pc":self.cell(0), "eip":self.cell(1),
            "cs":self.cell(31), "cs_base":self.cell(32), "virtual_ns":u64::from(self.cell(17)) | (u64::from(self.cell(18)) << 32)})
    }
    fn decode(&self, next: Option<&Row>) -> Result<Value> {
        let bytes = &self.cells[28..28 + self.cell(6) as usize];
        ensure!(
            shared_encoding(bytes),
            "encoding outside the shared Xbox IA-32 integer profile"
        );
        let (mode, profile) = match self.cell(13) {
            16 => (CodeMode::Code16, i386::CODE16_PROFILE_ID),
            32 => (CodeMode::Code32, i386::CODE32_PROFILE_ID),
            _ => anyhow::bail!("unsupported Xbox code segment width"),
        };
        let decoded = i386::decode_bytes(bytes, mode)
            .map_err(|e| anyhow::anyhow!("unsupported IA-32 form: {e:?}"))?;
        let ins = decoded.instruction();
        let encoded = i386::encode_bytes(ins)
            .map_err(|e| anyhow::anyhow!("cannot encode IA-32 form: {e:?}"))?;
        ensure!(
            decoded.source_bytes() == bytes && encoded == bytes,
            "Xbox decoder and typed instruction extents differ"
        );
        let address = ins.prefixes().effective_address_size(mode);
        ensure!(
            (ins.prefixes().effective_operand_size(mode).byte_len() * 8) as u32 == self.cell(11)
                && (if address == AddressSize::Bits16 {
                    16
                } else {
                    32
                }) == self.cell(12),
            "Xbox native and typed decode widths differ"
        );
        let stack = if self.cell(38) & (1 << 22) != 0 {
            AddressSize::Bits32
        } else {
            AddressSize::Bits16
        };
        let at = AnalysisPoint::new(
            CodeLocation::new(self.cell(31).try_into()?, self.cell(1)),
            InterruptState::Unknown,
            stack,
        );
        let semantics = match mode {
            CodeMode::Code16 => I386Code16::semantics(ins, &at),
            CodeMode::Code32 => I386Code32::semantics(ins, &at),
        }
        .map_err(|e| anyhow::anyhow!("unsupported Xbox IA-32 semantics: {e:?}"))?;
        let flow = control(semantics.control_flow);
        let taken = branch_predicate(ins, self.cell(16), self.cell(20));
        let conditional = taken.map(|(predicate, taken)| json!({"taken":taken,"predicate":predicate,
            "cs_eip":flow[if taken {"direct_target"} else {"fallthrough"}],"eflags":self.cell(16),"ecx":self.cell(20)}));
        let accesses: Vec<_> = semantics.location_accesses.iter().map(|a|json!({
            "location":format!("{:?}",a.location),"kind":format!("{:?}",a.kind),"occurrence":format!("{:?}",a.occurrence)
        })).collect();
        Ok(
            json!({"coordinate":self.coordinate(),"next_dispatch":next.map(Self::coordinate),
            "isa_profile":profile,"instruction":i386::format_instruction(ins),"encoded_hex":hex::encode(encoded),
            "form":format!("{:?}",ins.form()),"static_control":flow,"conditional_successor":conditional,
            "static_accesses":accesses,"stack_address_bits":if stack==AddressSize::Bits32{32}else{16},
            "physical_first":u64::from(self.cell(2))|(u64::from(self.cell(3))<<32),
            "physical_last":u64::from(self.cell(4))|(u64::from(self.cell(5))<<32)}),
        )
    }
}

pub fn lookup(dir: &Path, digest: &str, ordinals: &[u64]) -> Result<Value> {
    ensure!(
        (1..=1024).contains(&ordinals.len()),
        "select 1 to 1024 Xbox ordinals"
    );
    let wanted: BTreeSet<_> = ordinals.iter().copied().collect();
    ensure!(wanted.len() == ordinals.len(), "duplicate Xbox ordinal");
    let registry = EventContractRegistry::builtin()?;
    let verified = verify_published_recording(dir, &registry)?;
    let m = &verified.manifest;
    ensure!(
        m.runtime.system == "xbox"
            && m.runtime.adapter_id == "xemu-rust-qmp-gdb"
            && m.request
                .event_classes
                .iter()
                .any(|e| e.id == "xbox_x86_instruction_block"),
        "expected Xbox TCG dispatch blocks"
    );
    let mut selected = BTreeMap::new();
    let trace = verify_checked_window_observing(verified, digest, &registry, None, |event| {
        let raw = event.payload["block_hex"]
            .as_str()
            .context("missing Xbox decoder block")?;
        ensure!(
            raw.len() <= 2 * instruction_block::MAX_BYTES,
            "oversized Xbox decoder block"
        );
        instruction_block::decode(
            Schema::Xbox,
            &hex::decode(raw)?,
            |ordinal, tick, _, cells| {
                if wanted.contains(&ordinal)
                    || ordinal.checked_sub(1).is_some_and(|n| wanted.contains(&n))
                {
                    selected.insert(
                        ordinal,
                        Row {
                            ordinal,
                            tick,
                            cells: cells.to_vec(),
                        },
                    );
                }
                Ok(())
            },
        )?;
        Ok(())
    })?
    .receipt;
    ensure!(
        trace.producer_coverage.verified(),
        "unverified Xbox native ordinal interval"
    );
    let mut dispatches = Vec::with_capacity(ordinals.len());
    for n in ordinals {
        dispatches.push(
            selected
                .get(n)
                .context("requested Xbox ordinal absent")?
                .decode(n.checked_add(1).and_then(|s| selected.get(&s)))?,
        );
    }
    Ok(
        json!({"manifest_sha256":trace.manifest_sha256,"instruction_records":trace.instruction_records,"processor":"xbox_pentium_iii","dispatches":dispatches}),
    )
}
