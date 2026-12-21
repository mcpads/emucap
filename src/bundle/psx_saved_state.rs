//! Parked R3000A pipeline. A pending IRQ or fetch fault can displace the saved PC.
use super::mednafen_saved_fields::NativeFields;
use anyhow::{ensure, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Serialize)]
pub struct SavedR3000 {
    #[serde(skip_serializing_if = "Option::is_none", flatten)]
    pub origin: Option<ExecutableOrigin>,
    pub save_sha256: String,
    pub bios_sha256: Option<String>,
    pub save_bytes: usize,
    pub pc: u32,
    pub next_pc: u32,
    pub branch_delay: u32,
    pub gpr: [u32; 32],
    pub hi: u32,
    pub lo: u32,
    pub load_target: u32,
    pub load_value: u32,
    pub sr: u32,
    pub cause: u32,
    pub epc: u32,
}

#[derive(Serialize)]
pub struct ExecutableOrigin {
    pub source_phase: &'static str,
    pub direct_ports: u8,
    pub source_clock_tick: u64,
    pub source_frame: u64,
    pub content_md5: String,
    pub content_sha256: String,
}

pub fn inspect(path: &Path, bios: Option<&Path>) -> Result<SavedR3000> {
    inspect_with_executable(path, bios, None)
}

pub fn inspect_with_executable(
    path: &Path,
    bios: Option<&Path>,
    exe: Option<&Path>,
) -> Result<SavedR3000> {
    let save = crate::path_safety::read_bounded_regular_file_no_follow(path, 512 << 20)?;
    let firmware = bios
        .map(|path| crate::path_safety::read_bounded_regular_file_no_follow(path, 512 << 10))
        .transpose()?;
    let executable = exe
        .map(|path| crate::path_safety::read_bounded_regular_file_no_follow(path, 2048 + (2 << 20)))
        .transpose()?;
    decode(&save, firmware.as_deref(), executable.as_deref())
}

pub(super) fn decode(
    save: &[u8],
    bios: Option<&[u8]>,
    executable: Option<&[u8]>,
) -> Result<SavedR3000> {
    let fields = NativeFields::read(
        save,
        &[b"CPU", b"BIOS_HASH", b"FIOP0_Gamepad", b"FIOP1_Gamepad"],
    )?;
    // Older upstream states can omit the optional BIOS_HASH section.
    let firmware = fields.optional_field(b"BIOS_HASH", b"sr_dig.data()");
    if let Some(digest) = firmware {
        ensure!(digest.len() == 32, "invalid saved PSX BIOS digest");
    }
    if let Some(bytes) = bios {
        ensure!(
            bytes.len() == 512 << 10 && firmware == Some(&Sha256::digest(bytes)[..]),
            "PSX BIOS differs from saved firmware or digest is unavailable"
        );
    }
    // Older Mednafen versions encoded a PC mask and offset instead of BDBT and NPC.
    ensure!(
        u32::from_le_bytes(save[16..20].try_into()?) >= 0x939,
        "unsupported PSX pipeline encoding"
    );
    let phase = match fields.wrapper.get(..8) {
        Some(b"ECHPSCPU") => Some("cpu"),
        Some(b"ECHPSFRM") => Some("frame"),
        _ => None,
    };
    let module: &[u8; 16] = b"psx\0\0\0\0\0\0\0\0\0\0\0\0\0";
    let origin = if let Some(source_phase) = phase {
        ensure!(
            fields.wrapper.get(8..24) == Some(module.as_slice()),
            "invalid marked PSX module"
        );
        let bound = fields.bound_origin(save, executable, "PSX executable")?;
        Some(ExecutableOrigin {
            source_phase,
            direct_ports: u8::from(fields.optional_field(b"FIOP0_Gamepad", b"dtr").is_some())
                | (u8::from(fields.optional_field(b"FIOP1_Gamepad", b"dtr").is_some()) << 1),
            source_clock_tick: bound.tick,
            source_frame: bound.frame,
            content_md5: bound.content_md5,
            content_sha256: bound.content_sha256,
        })
    } else {
        ensure!(executable.is_none(), "save has no bound PSX executable");
        if !fields.wrapper.is_empty() {
            fields.generic_history(save, module)?;
        }
        None
    };
    let reg = |name: &[u8]| -> Result<u32> { Ok(fields.scalar(b"CPU", name, 4)? as u32) };
    let cp0 = fields.words::<32>(b"CPU", b"CP0.Regs")?;
    let branch_delay = reg(b"BACKED_new_PC_mask")?;
    let load_target = reg(b"BACKED_LDWhich")?;
    ensure!(
        branch_delay <= 3 && load_target <= 32,
        "invalid PSX pipeline state"
    );
    Ok(SavedR3000 {
        origin,
        save_sha256: hex::encode(Sha256::digest(save)),
        bios_sha256: firmware.map(hex::encode),
        save_bytes: save.len(),
        pc: reg(b"BACKED_PC")?,
        next_pc: reg(b"BACKED_new_PC")?,
        branch_delay,
        gpr: fields.words(b"CPU", b"GPR")?,
        hi: reg(b"HI")?,
        lo: reg(b"LO")?,
        load_target,
        load_value: reg(b"BACKED_LDValue")?,
        sr: cp0[12],
        cause: cp0[13],
        epc: cp0[14],
    })
}
