//! Direct ELF loader edge retained before the first EE dispatch.
use super::recording::{fence, read_word};
use super::*;
use crate::live::dispatch_recording::{self as archive, Fence};
#[derive(Copy, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(super) fence: Fence,
    pub(super) pc: u32,
    pub(super) word: u32,
}
impl Entry {
    pub(super) fn parse(data: &[u8]) -> archive::Result<Self> {
        if data.len() != 48 {
            return Err(archive::protocol("invalid EE entry packet"));
        }
        Ok(Self {
            fence: fence(&data[..32])?,
            pc: read_word(&data[32..40])?
                .try_into()
                .map_err(archive::protocol)?,
            word: read_word(&data[40..])?
                .try_into()
                .map_err(archive::protocol)?,
        })
    }
}
impl<T: PineTransport> Pcsx2Bridge<T> {
    pub(super) fn bind_elf_entry(&mut self) -> BridgeResult<()> {
        use sha2::{Digest, Sha256};
        if self.host_api < 15 || !self.ee_clock {
            return Err(Pcsx2BridgeError::BadState(
                "ELF entry requires API15 EE interpreter".into(),
            ));
        }
        let id = self
            .record_identity
            .as_ref()
            .ok_or_else(|| Pcsx2BridgeError::BadState("missing ELF identity".into()))?;
        let path = self
            .recording_boot_path
            .as_deref()
            .ok_or_else(|| Pcsx2BridgeError::BadState("missing staged ELF".into()))?;
        let bytes =
            crate::path_safety::read_bounded_regular_file_no_follow(path, 128 * 1024 * 1024)
                .map_err(|e| Pcsx2BridgeError::BadState(e.to_string()))?;
        let (pc, word) = crate::bundle::ps2_elf_fetch::direct_entry(&bytes)
            .map_err(|e| Pcsx2BridgeError::BadState(e.to_string()))?;
        if hex::encode(Sha256::digest(&bytes)) != id.primary_content_sha256 {
            return Err(Pcsx2BridgeError::BadState(
                "staged direct ELF hash differs".into(),
            ));
        }
        self.wait_for_boot_entry(pc, word)
    }

    pub(super) fn bind_bios_reset(&mut self, path: &std::path::Path) -> BridgeResult<()> {
        use sha2::{Digest, Sha256};
        if self.host_api < 16 || !self.ee_clock {
            return Err(Pcsx2BridgeError::BadState(
                "BIOS reset requires API16 EE interpreter".into(),
            ));
        }
        let id = self
            .record_identity
            .as_ref()
            .ok_or_else(|| Pcsx2BridgeError::BadState("missing BIOS recording identity".into()))?;
        let raw = crate::path_safety::read_bounded_regular_file_no_follow(path, 16 * 1024 * 1024)
            .map_err(|err| Pcsx2BridgeError::BadState(err.to_string()))?;
        let word = raw
            .get(..4)
            .and_then(|s| s.try_into().ok())
            .map(u32::from_le_bytes)
            .ok_or_else(|| Pcsx2BridgeError::BadState("BIOS lacks reset vector".into()))?;
        let members = serde_json::to_vec(&id.firmware_members)
            .map_err(|e| Pcsx2BridgeError::BadState(e.to_string()))?;
        if id.firmware_members.get("bios") != Some(&hex::encode(Sha256::digest(raw)))
            || hex::encode(Sha256::digest(members)) != id.firmware_manifest_sha256
        {
            return Err(Pcsx2BridgeError::BadState(
                "verified BIOS differs from the launch firmware manifest".into(),
            ));
        }
        self.bios_reset = true;
        self.wait_for_boot_entry(0xbfc00000, word)
    }

    fn wait_for_boot_entry(&mut self, pc: u32, word: u32) -> BridgeResult<()> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(raw) = self.record_call(0xaf, &[])? {
                let e =
                    Entry::parse(&raw).map_err(|e| Pcsx2BridgeError::Protocol(e.to_string()))?;
                self.check_boot()?;
                if (e.pc, e.word) != (pc, word)
                    || self.bios_reset
                        && (e.fence.frame != 0 || e.fence.ordinal != 0 || e.fence.tick != 0)
                {
                    return Err(Pcsx2BridgeError::BadState(
                        "parked EE PC/word differ from ELF entry".into(),
                    ));
                }
                self.elf_entry = Some(e);
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(Pcsx2BridgeError::BadState(
                    "EE did not park at direct ELF entry".into(),
                ));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    pub(super) fn check_first_entry_block(&mut self, block: &[u8]) -> archive::Result<()> {
        if self.first_entry_block {
            let e = self
                .elf_entry
                .ok_or_else(|| archive::protocol("missing ELF entry"))?;
            if block.len() < 48
                || &block[..4] != b"EIB1"
                || read_word(&block[8..16])? != e.fence.ordinal
                || read_word(&block[16..24])? != e.fence.tick
                || read_word(&block[24..32])? != u64::from(e.pc)
                || read_word(&block[32..40])? != u64::from(e.word)
                || read_word(&block[40..48])? != 0
            {
                return Err(archive::protocol(
                    "first actual EE dispatch differs from ELF entry",
                ));
            }
            self.first_entry_block = false;
        }
        Ok(())
    }
}
