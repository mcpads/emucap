use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "emucap", about = "에뮬레이터 캡처 케이스 번들 도구")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(clap::Args)]
pub struct PollVerificationArgs {
    pub dir: PathBuf,
    #[arg(long)]
    pub manifest_sha256: String,
    #[arg(long)]
    pub expected_replay: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct RamWriterArgs {
    /// Published recording directory or pack-recording archive.
    pub recording: PathBuf,
    /// Trusted digest from the recording receipt.
    #[arg(long)]
    pub manifest_sha256: String,
    /// CPU bus address in decimal or hex. For GBA select an aligned EWRAM word.
    #[arg(long, value_parser = emucap::numparse::parse_num_str)]
    pub address: u64,
    /// Page examples from this inclusive native CPU ordinal. Totals cover the full history.
    #[arg(long)]
    pub from_ordinal: Option<u64>,
}

#[derive(clap::Args)]
pub struct RamWriterCampaignArgs {
    /// JSONL index of consecutive windows, each pinned by its manifest SHA-256.
    pub index: PathBuf,
    /// CPU bus address in decimal or hex. For GBA select an aligned EWRAM word.
    #[arg(long, value_parser = emucap::numparse::parse_num_str)]
    pub address: u64,
    /// Page examples from this inclusive native CPU ordinal. Totals cover the full history.
    #[arg(long)]
    pub from_ordinal: Option<u64>,
}

#[derive(clap::Args)]
pub struct CampaignArchiveArgs {
    /// Original manifest_chain_sha256, retained separately from the archive.
    #[arg(long)]
    pub chain_sha256: String,
    /// Exact original cartridge for replay. The archive omits the image.
    #[arg(long)]
    pub rom: PathBuf,
    /// The dump includes a 512-byte copier header.
    #[arg(long)]
    pub copier_header: bool,
    /// New archive file on pack, new campaign directory on restore. Parent must exist.
    #[arg(long)]
    pub output: PathBuf,
}

#[derive(clap::Args)]
pub struct PpuLineageArgs {
    /// Exact linear cartridge dump from the recorded launch.
    #[arg(long)]
    pub rom: PathBuf,
    /// The dump includes a 512-byte copier header.
    #[arg(long)]
    pub copier_header: bool,
    /// Select a renderer read site.
    #[arg(long, value_parser = ["bg_chr", "obj_chr", "bg_map", "palette", "mode7_map", "mode7_chr", "bg_h_offset", "bg_v_offset"])]
    reader: Option<String>,
    /// Physical byte offset in VRAM or CGRAM, odd for mode7_chr and even otherwise.
    #[arg(long, requires="reader", value_parser=emucap::numparse::parse_num_str)]
    address: Option<u64>,
    /// Restrict results to this absolute frame while replaying every earlier write.
    #[arg(long)]
    frame: Option<u64>,
    /// Trace one output pixel (absolute frame, zero-based x and y including padding).
    /// Repeat up to 16 times on a SNES pixel recording. Read filters do not remove pixel sources.
    #[arg(long, value_name = "FRAME,X,Y")]
    pixel: Vec<emucap::bundle::snes_ppu_lineage::PixelPoint>,
    /// Count output pixels per PRG byte among their tile, map or palette inputs.
    /// Repeat for up to 32 distinct offsets. Excludes a copier header and includes
    /// verified arithmetic dependencies.
    #[arg(long,value_name="OFFSET",value_parser=emucap::numparse::parse_num_str)]
    pixel_prg_offset: Vec<u64>,
    /// Maximum examples per reader. Totals always cover the whole selection.
    #[arg(long, default_value_t=1, value_parser=clap::value_parser!(u8).range(0..=16))]
    examples: u8,
    /// Show the first reads with this unresolved_byte_reads key. Totals stay unchanged.
    #[arg(long, conflicts_with_all = ["require_wram", "require_sram"])]
    example_gap: Option<emucap::bundle::snes_ppu_lineage::Gap>,
    /// Group unresolved byte reads by the first observed CPU or DMA site for each gap.
    #[arg(long)]
    gap_sites: bool,
    /// Require a read whose entire value passed from ROM through WRAM.
    #[arg(long)]
    require_wram: bool,
    /// Require every byte of one read to pass from ROM through SRAM.
    /// With --require-wram the same read must pass through both.
    #[arg(long)]
    require_sram: bool,
    /// Require a complete read with at least one verified arithmetic result byte.
    #[arg(long, conflicts_with_all = ["require_wram","require_sram","example_gap"])]
    require_computed: bool,
    /// Require a complete untouched VRAM or CGRAM read traced to the power-on fill.
    #[arg(long, conflicts_with_all = ["require_wram","require_sram","require_computed","example_gap"])]
    require_power_on: bool,
}

impl PpuLineageArgs {
    pub fn query(&self) -> anyhow::Result<emucap::bundle::snes_ppu_lineage::Query> {
        let offsets = self
            .pixel_prg_offset
            .iter()
            .copied()
            .map(u32::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        let (single, batch) = match offsets.as_slice() {
            [only] => (Some(*only), Default::default()),
            many => (None, many.try_into()?),
        };
        Ok(emucap::bundle::snes_ppu_lineage::Query {
            reader: self.reader.as_deref().map(str::parse).transpose()?,
            address: self.address.map(u32::try_from).transpose()?,
            frame: self.frame,
            pixels: self.pixel.as_slice().try_into()?,
            pixel_prg_offset: single,
            pixel_prg_offsets: batch,
            examples: self.examples,
            example_gap: self.example_gap,
            gap_sites: self.gap_sites,
            require_wram: self.require_wram,
            require_sram: self.require_sram,
            require_computed: self.require_computed,
            require_power_on: self.require_power_on,
        })
    }
}

#[derive(Subcommand)]
pub enum Command {
    /// 어댑터가 떨군 raw 번들을 검증된 manifest.json으로 확정한다.
    Finalize {
        dir: PathBuf,
        /// _raw.json의 rom_path 대신 이 ROM 경로로 SHA-1을 계산한다.
        #[arg(long)]
        rom: Option<PathBuf>,
    },
    /// 번들 요약을 출력한다.
    Inspect {
        dir: PathBuf,
        /// 사람용 표 대신 JSON으로 출력
        #[arg(long)]
        json: bool,
    },
    /// Verify a v2 recording and stream its exact members into a new private tar.zst.
    PackRecording {
        dir: PathBuf,
        /// Trusted digest returned by record_window.
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        output: PathBuf,
    },
    /// Restore a pinned recording to a new capture directory under an existing root.
    RestoreRecording {
        archive: PathBuf,
        /// Original record_window digest, supplied independently of the archive.
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        output_root: PathBuf,
    },
    /// Replay a pinned SNES campaign and archive only its published recordings.
    PackSnesPpuCampaign {
        index: PathBuf,
        #[command(flatten)]
        options: CampaignArchiveArgs,
    },
    /// Verify and replay a complete SNES campaign before publishing a new directory.
    RestoreSnesPpuCampaign {
        archive: PathBuf,
        /// Optional trusted digest of the compressed archive itself.
        #[arg(long)]
        archive_sha256: Option<String>,
        #[command(flatten)]
        options: CampaignArchiveArgs,
    },
    /// Verify native RP2A03 interrupt samples, entry and RTI across bounded frames.
    VerifyNesIrq {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
    },
    /// Verify native SM83 interrupt, RETI and HALT phases across bounded frames.
    VerifyGbIrq {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
    },
    /// Verify native SNES 65816/SPC700 opcode fetch and mailbox order across bounded frames.
    VerifySnesJointBus {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
    },
    /// Verify a recorded instruction interval and print its JSON receipt.
    VerifyInstructionTrace {
        dir: PathBuf,
        /// Trusted manifest digest from the record_window result.
        #[arg(long)]
        manifest_sha256: String,
        /// Compare the derived receipt to an earlier receipt (including every chunk).
        #[arg(long)]
        compare_receipt: Option<PathBuf>,
        /// Require independently fenced joint ARM9/ARM7 IRQ coverage.
        #[arg(long)]
        require_nds_irq: bool,
        /// Require native main-RAM DMA beat counts with both CPU frontiers.
        #[arg(long)]
        require_nds_dma: bool,
        /// Verify the original raw cartridge and first copied IPL3 word in a cold N64 entry receipt.
        #[arg(long)]
        n64_launch_rom: Option<PathBuf>,
        /// Accept a verified stream even when native instruction coverage is unavailable.
        #[arg(long)]
        transport_only: bool,
    },
    /// Measure the clock difference between two actual dispatches in one verified CPU interval.
    MeasureInstructionInterval {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        /// Zero-based instruction index within the selected CPU's window.
        #[arg(long)]
        start: u64,
        /// Zero-based index of the ending instruction boundary.
        #[arg(long)]
        end: u64,
        /// Processor name. Required for joint CPU streams.
        #[arg(long)]
        cpu: Option<String>,
    },
    /// Measure two dispatches across adjoining verified campaign windows.
    MeasureInstructionCampaign {
        index: PathBuf,
        /// Trusted chain digest from verify-instruction-campaign.
        #[arg(long)]
        chain_sha256: String,
        /// Zero-based index on the selected CPU across all windows.
        #[arg(long)]
        start: u64,
        #[arg(long)]
        end: u64,
        #[arg(long)]
        cpu: Option<String>,
    },
    /// Verify controller polls and, where supported, compare the exact replay words.
    VerifyControllerPolls(PollVerificationArgs),
    /// Verify SNES port-zero latches and optional exact replay words.
    VerifySnesControllerPolls(PollVerificationArgs),
    /// Decode the actual HuCard program bytes serviced for one native dispatch.
    VerifyPceHucardDecode {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        ordinal: u64,
    },
    /// Resolve a logical HuC6280 PC to byte-checked primary HuCard file offsets.
    LookupPceHucardFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Resolve a 24-bit 68000 bus PC to byte-checked Mega Drive cartridge file offsets.
    LookupMdCartridgeFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
        /// Decode one dispatch from its native returned opcode and consumed extension words.
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        typed_ordinal: Option<u64>,
    },
    /// Compare the consumed V810 halfword with the PC-FX disc boot image at a recorded PC.
    LookupPcfxIplFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        cue: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
        /// Decode the exact instruction at this native dispatch ordinal.
        #[arg(long)]
        typed_ordinal: Option<u64>,
        /// Decode up to 512 ordinals anywhere in the declared IPL RAM range.
        #[arg(long, value_delimiter = ',', conflicts_with = "typed_ordinal")]
        ipl_ordinals: Vec<u64>,
    },
    /// Verify contiguous PS2 SIF word archives from pinned JSON references on stdin.
    VerifyPs2SifCampaign {
        #[arg(long)]
        start: u64,
        #[arg(long)]
        frames: u64,
        #[arg(long)]
        require_cpu_lanes: bool,
    },
    /// Verify pinned managed PC-98 reset-aware windows read as JSON references on stdin.
    VerifyNp2kaiResetCampaign {
        #[arg(long, default_value_t = 0)]
        start: u64,
        #[arg(long)]
        frames: u64,
    },
    /// Verify a packed cold PC-98 dispatch stream with native CPU_RESETREQ boundaries.
    VerifyNp2kaiResetStream {
        #[arg(long)]
        frames: u64,
    },
    /// Decode a main Neo Geo MC68000 instruction from observed native words.
    LookupNeogeoM68kDispatch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long, required = true, value_parser = emucap::numparse::parse_num_str)]
        ordinal: Vec<u64>,
    },
    /// Decode a recorded PC-98 instruction at its native ordinal and compare the next CPU boundary.
    LookupPc98Dispatch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        /// Repeat to inspect several dispatches with one pass over the recording.
        #[arg(long, required = true, value_parser = emucap::numparse::parse_num_str)]
        ordinal: Vec<u64>,
    },
    /// Decode Xbox integer dispatches shared with the Retro ISA IA-32 profile.
    LookupXboxDispatch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long, required = true, value_delimiter = ',', value_parser = emucap::numparse::parse_num_str)]
        ordinal: Vec<u64>,
    },
    /// Compare decoder-observed IA-32 bytes with the original PC-98 HDI boot image.
    LookupNp2kaiHdiFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        hdi: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Look up a verified uncached MOV.L read and the latest observed word write in its window.
    LookupSaturnWramRead {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        /// Shared bus access ordinal, including writes on both CPUs.
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        ordinal: u64,
        /// High work RAM address, including its uncached SH-2 mirrors.
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Compare the master SH-2 dispatch word against the Saturn disc initial program.
    LookupSaturnIpFetch {
        /// Interpret this native master dispatch ordinal at the selected PC.
        #[arg(long)]
        typed_ordinal: Option<u64>,
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        cue: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Resolve a recorded TLCS-900H PC against raw NGP ROM, reporting changed bytes and ambiguous flash-status addresses.
    LookupNgpCartridgeFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Decode the selected native TLCS-900/H dispatch using its serviced bytes and source tags.
    LookupNgpDispatch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long)]
        ordinal: u64,
    },
    /// Resolve a 20-bit V30MZ bus PC to byte-checked WonderSwan cartridge file offsets.
    LookupWswanCartridgeFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
        /// Strictly decode the bytes returned to the V30MZ at this dispatch.
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        typed_ordinal: Option<u64>,
    },
    /// Verify a native Game Gear or SMS cartridge instruction at its primary Z80 fetch ordinal.
    VerifySmsCartridgeDecode {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long)]
        ordinal: u64,
    },
    /// Decode an observed Z80 cartridge instruction at its native dispatch ordinal.
    VerifyMsxCartridgeDecode {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long)]
        ordinal: u64,
    },
    /// Resolve native Z80 cartridge first-M1 fetches at a virtual PC to the supplied raw cartridge bytes.
    LookupMsxCartFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Resolve first-M1 fetches supplied by the pinned machine main BIOS at a virtual PC.
    LookupMsxMainBiosFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        bios: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Inspect the first IA-32 dispatch in a calibrated PC-98 frame save.
    InspectNp2kaiSave { save: PathBuf },
    /// Inspect the declared first instruction of a sealed Xbox recording image.
    InspectXboxSave { save: PathBuf },
    /// Bind an Xbox VBlank save to its closed, standalone QCOW2 snapshot image.
    SealXboxImageState {
        save: PathBuf,
        hdd_image: PathBuf,
        /// Original fenced recording that starts at this saved VBlank.
        #[arg(long, requires = "manifest_sha256")]
        source_window: Option<PathBuf>,
        #[arg(long, requires = "source_window")]
        manifest_sha256: Option<String>,
    },
    /// Inspect a calibrated Dreamcast VBlank save and its first restored SH-4 dispatch.
    InspectFlycastSave { save: PathBuf },
    /// Inspect a calibrated PCSX2 VSync and its first restored EE dispatch.
    InspectPs2Save { save: PathBuf },
    /// Inspect a calibrated VI-field state and its first restored PowerPC dispatch.
    InspectDolphinSave { save: PathBuf },
    /// Read the managed MAME save marker with its first restored Neo Geo 68000 dispatch.
    InspectNeogeoSave { save: PathBuf },
    /// Read the marked Allegrex CPU boundary and produce an external save_start declaration.
    InspectPspSave { save: PathBuf },
    /// Inspect a calibrated PC-FX optical savestate and its first consumed V810 opcode.
    InspectPcfxSave { save: PathBuf },
    /// Inspect an immediately dispatchable master SH-2 in a marked Saturn optical frame.
    InspectSaturnSave { save: PathBuf },
    /// Read the serialized R3000A pipeline and registers in a Mednafen PSX save.
    InspectPsxSave {
        save: PathBuf,
        #[arg(long)]
        bios: Option<PathBuf>,
        #[arg(long)]
        exe: Option<PathBuf>,
    },
    /// Inspect the TLCS registers, held pad and input RAM in a marked Neo Geo Pocket save.
    InspectNgpSave {
        save: PathBuf,
        #[arg(long)]
        rom: PathBuf,
    },
    /// Read a marked WonderSwan save and map its parked CS:IP to the supplied cartridge.
    InspectWswanSave {
        save: PathBuf,
        #[arg(long)]
        rom: PathBuf,
    },
    /// Read a marked Mesen Game Gear or Master System save and check its first mapped opcode against the cartridge.
    InspectSmsSave {
        save: PathBuf,
        #[arg(long)]
        rom: PathBuf,
    },
    /// Compare Allegrex opcodes at a virtual PC with load bytes from a standalone ELF or PBP.
    LookupPspElfFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        image: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
        /// Decode this native Allegrex ordinal at the supplied virtual PC.
        #[arg(long)]
        typed_ordinal: Option<u64>,
    },
    /// Compare R3000A dispatch words with the standalone PS-X EXE text loaded at their RAM offsets.
    LookupPsxExeFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        exe: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
        /// Decode the dispatched word at this native ordinal and show up to two following dispatches.
        #[arg(long)]
        typed_ordinal: Option<u64>,
    },
    /// Compare Neo Geo CD 68000 instructions with the initial IPL program declarations.
    LookupNeogeoCdFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        cue: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Compare observed 68000 words with the fixed Neo Bomberman cartridge image.
    LookupNeogeoCartFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        cart: PathBuf,
        /// JSON object returned by get_rom_info for this mounted cartridge.
        #[arg(long)]
        rom_info: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Compare executed x86 decoder bytes with the raw disc's default.xbe.
    LookupXboxXbeFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        disc: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Compare a dispatched SH-4 halfword with Reios's initial standalone ELF load image.
    LookupDcElfFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        elf: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Decode a recorded SH-4 dispatch at its actual virtual PC and check adjacent delay slots.
    DecodeDcElfFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        elf: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        ordinal: u64,
    },
    /// Compare executed ARM/Thumb opcodes at a DS PC with both nominal cartridge header segments.
    LookupNdsExecutableFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
        /// Decode the selected global scheduler dispatch at this PC, using its CPU and CPSR.
        #[arg(long)]
        typed_ordinal: Option<u64>,
    },
    /// Compare dispatched ARM/Thumb bytes with the latest prior main RAM DMA beat on each byte.
    LookupNdsDmaDispatch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        ordinal: u64,
    },
    /// Compare a DS dispatch with DMA writes observed across a continuous campaign.
    LookupNdsDmaDispatchCampaign {
        index: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        ordinal: u64,
    },
    /// Compare both native DS cartridge boot entries with the raw image and header load ranges.
    CompareNdsCartridgeEntry {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
    },
    /// Resolve observed R4300 fetches at a virtual PC to the supplied raw cartridge bytes.
    LookupN64CartFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
        /// Decode the dispatched word at this native ordinal and show up to two following dispatches.
        #[arg(long)]
        typed_ordinal: Option<u64>,
    },
    /// Compare executed RDRAM words at a physical address with the preceding observed cartridge PI copy.
    LookupN64PiDmaFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long,value_parser=emucap::numparse::parse_num_str)]
        rdram_address: u64,
    },
    /// Compare an executed Emotion Engine word at a virtual PC with a standalone ELF32 PT_LOAD.
    LookupPs2ElfFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        elf: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
        /// Decode this native EE ordinal at the supplied virtual PC.
        #[arg(long)]
        typed_ordinal: Option<u64>,
    },
    /// Compare a recorded Gekko or Broadway fetch with the standalone boot DOL.
    LookupDolphinDolFetch {
        /// Interpret one actual execute-stage word at this address and absolute native ordinal.
        #[arg(long)]
        typed_ordinal: Option<u64>,
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        dol: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Compare a dispatched ARM or Thumb opcode with the original raw Game Pak image.
    LookupGbaGamepakFetch {
        /// Decode matching execute-stage bytes at this PC using the recorded ARM7 mode.
        #[arg(long)]
        typed: bool,
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Decode complete serviced SM83 instructions in a native-sealed GB/GBC cartridge window.
    VerifyGbCartridgeDecode {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long)]
        ordinal: Option<u64>,
    },
    /// Verify SM83 cartridge opcode and operand fetches against a raw GB/GBC image.
    LookupGbPrgFetch {
        dir: PathBuf,
        /// Require independent native counts and a digest of serviced cartridge fetches.
        #[arg(long)]
        require_native_fences: bool,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Decode a selected RP2A03 instruction from serviced PRG reads at its native opcode ordinal.
    VerifyNesCartridgeDecode {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long)]
        ordinal: u64,
        #[arg(long, requires = "finish_manifest_sha256")]
        finish_with: Option<PathBuf>,
        #[arg(long, requires = "finish_with")]
        finish_manifest_sha256: Option<String>,
    },
    /// Resolve serviced RP2A03 opcode reads in a raw NROM or UxROM image.
    LookupNesCartridgeFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long, value_parser=emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Resolve serviced primary Z80 M1 reads in Game Gear and Master System cartridge images.
    LookupSmsCartridgeFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long, value_parser=emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Find the writers of executed ARM/Thumb bytes in one aligned GBA EWRAM word, including mirrors.
    LookupGbaEwramWriter(RamWriterArgs),
    /// Carry GBA EWRAM byte writers and serviced pipeline reads across native windows.
    LookupGbaEwramWriterCampaign(RamWriterCampaignArgs),
    /// Resolve NES NROM opcode fetches at one internal RAM byte across all four mirrors.
    LookupNesWramWriter(RamWriterArgs),
    /// Follow NES internal RAM writers across consecutive windows of one launch.
    LookupNesWramWriterCampaign(RamWriterCampaignArgs),
    /// Resolve an SM83 WRAM opcode fetch to the last observed committed writer at the same physical offset.
    LookupGbWramWriter(RamWriterArgs),
    /// Carry Game Boy WRAM writers across consecutive native windows from one launch.
    LookupGbWramWriterCampaign(RamWriterCampaignArgs),
    /// Resolve a 65816 WRAM opcode fetch to the last observed committed writer at the same physical offset.
    LookupSnesWramWriter(RamWriterArgs),
    /// Carry SNES WRAM writers across consecutive native windows from one launch.
    LookupSnesWramWriterCampaign(RamWriterCampaignArgs),
    /// Trace SNES renderer reads back through committed PPU and WRAM bytes to the original cartridge.
    LookupSnesPpuLineage {
        dir: PathBuf,
        /// Trusted digest supplied by record_window.
        #[arg(long)]
        manifest_sha256: String,
        #[command(flatten)]
        options: PpuLineageArgs,
    },
    /// Carry verified PPU and WRAM origins across pinned windows of one SNES launch.
    LookupSnesPpuLineageCampaign {
        /// A campaign.jsonl index or a packed campaign with --chain-sha256.
        #[arg(value_name = "INDEX_OR_ARCHIVE")]
        index: PathBuf,
        /// Trusted SHA-256 chain of the ordered window manifests.
        #[arg(long)]
        chain_sha256: Option<String>,
        /// Also verify the compressed bytes against the pack receipt.
        #[arg(long, requires = "chain_sha256")]
        archive_sha256: Option<String>,
        /// SHA-256 of the complete canonical port-0 movie, rebased from zero.
        #[arg(long)]
        movie_sha256: Option<String>,
        #[command(flatten)]
        options: PpuLineageArgs,
    },
    /// Compare complete SNES PPU campaigns on the same frames and input movie.
    /// Either input may be a packed campaign. Valid differences produce JSON.
    CompareSnesPpuCampaigns {
        /// First index or packed campaign (requires --first-chain-sha256 if packed).
        first: PathBuf,
        /// Second index or packed campaign (requires --second-chain-sha256 if packed).
        second: PathBuf,
        /// Cartridge for both campaigns unless --second-rom is given.
        #[arg(long)]
        rom: PathBuf,
        #[arg(long)]
        copier_header: bool,
        /// Explicitly compare a second cartridge against the first.
        #[arg(long)]
        second_rom: Option<PathBuf>,
        /// The separate second image includes a 512-byte copier header.
        #[arg(long, requires = "second_rom")]
        second_copier_header: bool,
        #[arg(long)]
        first_chain_sha256: Option<String>,
        #[arg(long)]
        second_chain_sha256: Option<String>,
        /// Verify the first archive against its pack receipt.
        #[arg(long, requires = "first_chain_sha256")]
        first_archive_sha256: Option<String>,
        /// Verify the second archive against its pack receipt.
        #[arg(long, requires = "second_chain_sha256")]
        second_archive_sha256: Option<String>,
        /// Trusted SHA-256 of the shared canonical port-0 input movie.
        #[arg(long)]
        movie_sha256: Option<String>,
    },
    /// Find recorded SNES PRG opcode fetches at a bus address in a linear cartridge dump.
    LookupSnesPrgFetch {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        /// The raw dump has a 512-byte copier header before its PRG bytes.
        #[arg(long)]
        copier_header: bool,
        #[arg(long, value_parser = emucap::numparse::parse_num_str)]
        address: u64,
    },
    /// Decode every executed PRG instruction from its serviced cartridge reads and live 65816 widths.
    VerifySnesPrgDecode {
        dir: PathBuf,
        #[arg(long)]
        manifest_sha256: String,
        #[arg(long)]
        rom: PathBuf,
        #[arg(long)]
        copier_header: bool,
        /// Adjacent record_window whose leading bus reads may finish the final primary dispatch.
        #[arg(long, requires = "finish_manifest_sha256")]
        finish_with: Option<PathBuf>,
        #[arg(long, requires = "finish_with")]
        finish_manifest_sha256: Option<String>,
        /// Include the source bytes and typed instruction at this recorded dispatch ordinal.
        #[arg(long)]
        ordinal: Option<u64>,
    },
    /// Verify adjoining native instruction windows from an ordered JSONL index.
    VerifyInstructionCampaign {
        index: PathBuf,
        #[arg(long)]
        compare_receipt: Option<PathBuf>,
    },
    /// Compare guest dispatches in independently launched, verified instruction campaigns.
    CompareInstructionCampaigns { first: PathBuf, second: PathBuf },
    /// Verify two consecutive campaign indexes from stdin, acknowledging each window on stdout.
    CompareInstructionStreams,
    /// 두 리전 덤프 디렉토리의 메모리를 비교해 최초 분기점을 보고한다.
    Diff {
        dir_a: PathBuf,
        dir_b: PathBuf,
        /// 비교 제외 범위(여러 번 가능): region:start-end (예: wram:256-512)
        #[arg(long = "ignore")]
        ignore: Vec<String>,
        /// 기준선 diff JSON(정상 지점의 diff): 여기 든 분기 오프셋을 제외(예상 차이 빼기)
        #[arg(long)]
        baseline: Option<PathBuf>,
        /// 상태(state.json) 디프에서 추가로 제외할 키 부분문자열(여러 번 가능)
        #[arg(long = "ignore-key")]
        ignore_key: Vec<String>,
        /// 사람용 표 대신 JSON으로 출력
        #[arg(long)]
        json: bool,
    },
    /// 확정 버그를 회귀 케이스로 등록한다.
    Regression {
        #[command(subcommand)]
        action: RegressionAction,
    },
    /// 실험 추적 원장을 다룬다(reindex/import/ls/show/compare/summarize).
    Track {
        #[command(subcommand)]
        action: TrackAction,
    },
}

#[derive(Subcommand)]
pub enum TrackAction {
    /// 파일 원장을 순회해 index.sqlite를 재생성한다.
    Reindex,
    /// 기존 번들(manifest.json)을 run으로 흡수한다.
    Import { bundle: PathBuf },
    /// run 목록을 출력한다.
    Ls {
        #[arg(long)]
        rom: Option<String>,
        #[arg(long)]
        goal: Option<String>,
    },
    /// run 상세(run.json)를 출력한다.
    Show {
        #[arg(long)]
        rom: String,
        run_id: String,
    },
    /// 두 run을 비교한다(메트릭·판정·재현성·개입·산출물).
    Compare { run_id_a: String, run_id_b: String },
    /// run들을 goal/tag/rom로 묶어 횡단 요약한다.
    Summarize {
        #[arg(long)]
        goal: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        rom: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum RegressionAction {
    /// 케이스를 스위트에 추가한다.
    Add {
        suite_dir: PathBuf,
        #[arg(long)]
        id: String,
        #[arg(long)]
        desc: String,
        /// savestate 케이스: 이 .mss를 복사
        #[arg(long)]
        from_savestate: Option<PathBuf>,
        /// savestate 진행 프레임
        #[arg(long, default_value_t = 0)]
        advance: u64,
        /// input_replay 케이스: 이 무비를 복사
        #[arg(long)]
        from_input: Option<PathBuf>,
        /// input_replay 시작점(reset 또는 베이스 .mss)
        #[arg(long)]
        start: Option<PathBuf>,
        /// input_replay 앵커 술어: memory_type:address:length:op:value (savestate 케이스는 무시됨)
        #[arg(long)]
        anchor: Option<String>,
        /// 판정 술어: memory_type:address:length:op:value
        #[arg(long)]
        predicate: String,
        /// Original ROM or optical media descriptor
        #[arg(long)]
        rom: PathBuf,
        /// For multi-file media, pin the managed get_rom_info rom_sha1 (sha256-…)
        #[arg(long)]
        content_id: Option<String>,
        #[arg(long, default_value = "absent")]
        expect: String,
    },
}
