//! Serializable instruction coverage, chunk coordinates and golden-receipt comparison.
use std::path::Path;

use anyhow::{ensure, Result};
use serde::Serialize;

use super::md_scheduler_interval::MdSchedulerInterval;
use super::nds_instruction_interval::SchedulerInterval;
use super::recording_manifest::RecordingOrigin;

#[derive(Debug, Serialize)]
pub struct InstructionTraceReceipt {
    pub format: &'static str,
    pub manifest_sha256: String,
    pub launch_id: String,
    pub capture_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save_start: Option<super::save_start::SaveStart>,
    pub event_class: &'static str,
    pub clock_domain: String,
    pub origin: RecordingOrigin,
    pub f_start: u64,
    pub f_end: u64,
    pub events_sha256: String,
    pub instruction_records: u64,
    pub chunk_instructions: u64,
    pub chunks: Vec<TraceChunk>,
    pub producer_coverage: ProducerCoverage,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aica_uploads: Option<super::dc_aica::UploadProof>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aica_wave_dma: Option<super::dc_aica_dma::Proof>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n64_hle_entry: Option<R4300HleEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pce_irq: Option<super::pce_irq::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub psx_exceptions: Option<super::psx_exception::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub md_interrupt_service: Option<super::md_irq::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub psx_serial: Option<super::psx_serial::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pcfx_pad_transfers: Option<super::pcfx_pad::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saturn_intback: Option<super::saturn_pad::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ngp_input: Option<super::ngp_input::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ngp_controller_port: Option<super::ngp_port::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gba_irq: Option<super::gba_irq::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nds_dma_irq: Option<super::nds_dma_irq::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub psp_primary_module: Option<super::psp_launch_module::Module>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nds_dma: Option<super::nds_dma::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nds_irq: Option<super::nds_irq::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduler: Option<SchedulerInterval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wswan_sound_dma: Option<super::wswan_sound_dma::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub md_scheduler: Option<MdSchedulerInterval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saturn_shared: Option<super::saturn_shared_interval::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saturn_sound: Option<super::saturn_sound::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snes_joint: Option<super::snes_joint_bus::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub neo_sound_transfers: Option<super::neogeo_transfer::Summary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub neo_scheduler: Option<super::neogeo_scheduler::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rsp_r4300: Option<super::n64_rsp_clock::Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rsp_task_records: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub joint_r4300_instructions: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct R4300HleEntry {
    pub pc: u64,
    pub sp_dmem_physical: u64,
    pub opcode: u64,
    pub cartridge: super::recording_manifest::ContentIdentity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_ipl3_word_file_offsets: Option<[usize; 4]>,
}
impl R4300HleEntry {
    pub fn verify_cartridge(&mut self, path: &Path) -> Result<()> {
        use crate::n64_cartridge::{ByteOrder, MAX_CART_BYTES};
        use anyhow::Context;
        use sha2::{Digest, Sha256};
        let image = crate::path_safety::read_bounded_regular_file_no_follow(path, MAX_CART_BYTES)?;
        ensure!(
            image.len() >= 0x1000
                && image.len() as u64 == self.cartridge.bytes
                && self.cartridge.sha256.as_deref()
                    == Some(hex::encode(Sha256::digest(&image)).as_str()),
            "N64 boot cartridge identity differs"
        );
        let (offsets, word) = ByteOrder::from_image(&image)?
            .fetch(&image, 0x10000040)
            .context("missing cartridge IPL3 word")?;
        ensure!(
            u64::from(word) == self.opcode,
            "cartridge IPL3 word differs from the first SP DMEM dispatch"
        );
        self.verified_ipl3_word_file_offsets = Some(offsets);
        Ok(())
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ProducerCoverage {
    Unverified {
        reason: &'static str,
    },
    NativeOrdinals {
        cpu: &'static str,
        clock_epoch: u64,
        first_ordinal: u64,
        end_ordinal_exclusive: u64,
    },
}

impl ProducerCoverage {
    pub fn verified(&self) -> bool {
        matches!(self, Self::NativeOrdinals { .. })
    }
}

#[derive(Debug, Serialize)]
pub struct InstructionPoint {
    pub event_sequence: u64,
    pub frame: u64,
    pub pc: u64,
    pub clock_tick: u64,
}

#[derive(Debug, Serialize)]
pub struct TraceChunk {
    pub first_record: u64,
    pub records: u64,
    pub bytes: u64,
    pub first: InstructionPoint,
    pub last: InstructionPoint,
    pub content_sha256: String,
    pub previous_chain_sha256: Option<String>,
    pub chain_sha256: String,
}

pub fn compare_receipt(receipt: &impl Serialize, expected: &Path) -> Result<()> {
    // The input ceiling follows the number of independently verified chunks.
    // A full 16-frame capture can contain 125,000 chunk descriptions.
    struct ByteCount(u64);
    impl std::io::Write for ByteCount {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_add(bytes.len() as u64)
                .ok_or(std::io::ErrorKind::InvalidData)?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut bound = ByteCount(128 * 1024);
    serde_json::to_writer_pretty(&mut bound, receipt)?;
    let bytes = crate::path_safety::read_bounded_regular_file_no_follow(expected, bound.0)?;
    let expected: serde_json::Value = serde_json::from_slice(&bytes)?;
    ensure!(
        serde_json::to_value(receipt)? == expected,
        "instruction trace receipt differs"
    );
    Ok(())
}

pub(super) fn verify_window(
    bundle: &Path,
    manifest_sha256: &str,
    registry: &crate::event_contracts::EventContractRegistry,
    guest_stream: Option<&mut sha2::Sha256>,
) -> Result<super::instruction_trace::VerifiedWindow> {
    let verified = super::publish::verify_published_recording(bundle, registry)?;
    super::instruction_trace::verify_checked_window(
        verified,
        manifest_sha256,
        registry,
        guest_stream,
    )
}

/// Compare the complete rederived claim, including ordered chunks, to a saved receipt.
pub fn verify(bundle: &Path, manifest_sha256: &str) -> Result<InstructionTraceReceipt> {
    Ok(verify_window(
        bundle,
        manifest_sha256,
        &crate::event_contracts::EventContractRegistry::builtin()?,
        None,
    )?
    .receipt)
}

pub(super) fn number(event: &super::event::EventEnvelope, field: &str) -> Result<u64> {
    use anyhow::Context;
    event
        .payload
        .get(field)
        .and_then(|value| value.as_u64())
        .with_context(|| format!("{} lacks unsigned {field}", event.class))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct DispatchPosition {
    pub ordinal: u64,
    pub tick: u64,
}
