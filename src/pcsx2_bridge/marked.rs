//! Calibrate a native VSync save in a different managed interpreter.
use super::*;
use crate::bundle::{
    instruction_block::{self, Schema},
    ps2_save_boundary::{self as packet, Boundary},
};
use crate::live::dispatch_recording::{Fence, Source};
use crate::live::recording_capability::CORE_MAX_RECORDING_STATE_BYTES as LIMIT;
use sha2::{Digest, Sha256};
use std::io::Write;

fn bad(e: impl std::fmt::Display) -> Pcsx2BridgeError {
    Pcsx2BridgeError::BadState(e.to_string())
}
fn destination(params: &Value, key: &str) -> BridgeResult<PathBuf> {
    let s = required_str(params, key)?;
    validate_state_path(s)?;
    let p = PathBuf::from(s);
    if p.symlink_metadata().is_ok() {
        return Err(bad("destination already exists"));
    }
    Ok(p)
}
fn publish(path: &Path, bytes: &[u8]) -> BridgeResult<()> {
    let mut tmp =
        tempfile::NamedTempFile::new_in(path.parent().ok_or_else(|| bad("missing parent"))?)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}
pub(super) fn first_row(block: &[u8]) -> anyhow::Result<(u64, String)> {
    let mut first = None;
    let h = instruction_block::decode(Schema::EmotionEngine, block, |ord, tick, _, cells| {
        if ord == 0 {
            first = Some((tick, hex::encode(cells)));
        }
        Ok(())
    })?;
    anyhow::ensure!(h.ordinal == 0, "first EE block has nonzero ordinal");
    first.ok_or_else(|| anyhow::anyhow!("missing first EE dispatch"))
}
impl<T: PineTransport> Pcsx2Bridge<T> {
    fn check_marked(&mut self) -> BridgeResult<()> {
        if self.host_api < 13
            || !self.recording_eligible()
            || !self.breakpoints.is_empty()
            || self.control_unverified
        {
            return Err(bad(
                "requires an owned API13 EE interpreter without active debug hooks",
            ));
        }
        self.require_frozen("marked EE state")?;
        self.check_marked_boot()
    }
    fn check_marked_boot(&mut self) -> BridgeResult<()> {
        self.check_boot()?;
        let path = self
            .recording_boot_path
            .as_ref()
            .ok_or_else(|| bad("missing staged PS2 media"))?;
        let digest = match crate::content_identity::identify_composite_content_for_adapter(
            path,
            Some("pcsx2"),
        )? {
            Some(graph) => graph.digest,
            None => crate::content_identity::hash_regular_file(path, u64::MAX)?.1,
        };
        if self
            .record_identity
            .as_ref()
            .is_none_or(|id| id.primary_content_sha256 != digest)
        {
            return Err(bad("current PS2 media bytes differ from launch"));
        }
        Ok(())
    }
    pub(super) fn marked_save(&mut self, params: &Value) -> BridgeResult<Value> {
        self.check_marked()?;
        let path = destination(params, "path")?;
        let f = self
            .position()
            .map_err(bad)?
            .ok_or_else(|| bad("EE is not at an untouched VSync"))?;
        let dir = tempfile::tempdir()?;
        let native = dir.path().join("state.p2s");
        self.path_state_command(0xa8, &json!({"path":native}))?;
        let raw = crate::path_safety::read_bounded_regular_file_no_follow(&native, LIMIT)?;
        let n = packet::read_native(&raw).map_err(bad)?;
        if (n.frame, n.tick, n.ordinal) != (f.frame, f.tick, f.ordinal)
            || self.position().map_err(bad)? != Some(f)
        {
            return Err(bad("native mark changed the source position"));
        }
        let id = self.record_identity.as_ref().unwrap();
        let b = Boundary {
            system: "ps2".into(),
            cpu: "ee".into(),
            content_sha256: id.primary_content_sha256.clone(),
            firmware_manifest_sha256: id.firmware_manifest_sha256.clone(),
            runtime_components_sha256: id.runtime_components_sha256.clone(),
            emulator_build: id.host_binary_sha256.clone(),
            emulator_patchset_sha256: id.host_patchset_sha256.clone(),
            source_launch_id: self.launch_id.clone().unwrap(),
            state_sha256: hex::encode(Sha256::digest(&raw)),
            state_bytes: raw.len() as u64,
            saved_frame: n.frame,
            opening_tick: n.tick,
            original_ordinal: n.ordinal,
            parked_pc: n.pc,
            cards: n.cards,
            first_tick: None,
            first_cells_le: None,
        };
        let envelope = packet::pack(&b, &raw).map_err(bad)?;
        publish(&path, &envelope)?;
        self.issued_mark = true;
        Ok(
            json!({"status":"completed","format":"pcsx2-pending-dispatch-v1","path":path,"bytes":envelope.len(),"sha256":hex::encode(Sha256::digest(&envelope)),"frame":f.frame,"state":"frozen","calibration_required":true}),
        )
    }
    pub(super) fn marked_restore(&mut self, b: &Boundary, raw: &[u8]) -> BridgeResult<Fence> {
        self.check_marked()?;
        let id = self.record_identity.as_ref().unwrap();
        if b.content_sha256 != id.primary_content_sha256
            || b.emulator_build != id.host_binary_sha256
            || b.emulator_patchset_sha256 != id.host_patchset_sha256
            || b.firmware_manifest_sha256 != id.firmware_manifest_sha256
            || b.runtime_components_sha256 != id.runtime_components_sha256
        {
            return Err(bad("saved EE identity differs from bound EE generation"));
        }
        let tmp = tempfile::tempdir()?;
        let file = tmp.path().join("origin.p2s");
        std::fs::write(&file, raw)?;
        let restored = (|| {
            self.path_state_command(0xa9, &json!({"path":file}))?;
            self.check_marked_boot()?;
            self.position()
                .map_err(bad)?
                .filter(|f| {
                    f.epoch > 0
                        && f.ordinal == 0
                        && f.frame == b.saved_frame
                        && f.tick == b.opening_tick
                })
                .ok_or_else(|| bad("restored native EE position differs"))
        })();
        if restored.is_err() {
            self.control_unverified = true;
        }
        restored
    }
    pub(super) fn marked_calibrate(&mut self, params: &Value) -> BridgeResult<Value> {
        self.check_marked()?;
        let path = Path::new(required_str(params, "path")?);
        let dest = destination(params, "output_path")?;
        if !path.is_absolute() || self.issued_mark {
            return Err(bad(
                "requires a separate managed calibration generation and absolute source",
            ));
        }
        let bytes = crate::path_safety::read_bounded_regular_file_no_follow(path, LIMIT)?;
        let (mut b, raw) = packet::unpack(&bytes, false).map_err(bad)?;
        if self.launch_id.as_ref() == Some(&b.source_launch_id) {
            return Err(bad("calibration generation is the source generation"));
        }
        let f = self.marked_restore(&b, raw)?;
        self.recording_blocks = Some(0);
        let result = (|| {
            if self.start(f).map_err(bad)? != f {
                return Err(bad("first EE arm differs from restored fence"));
            }
            Source::step(self).map_err(bad)?;
            let (end, count) = self.finish().map_err(bad)?;
            if count == 0
                || end.frame != f.frame + 1
                || end.epoch != f.epoch
                || end.ordinal != count
            {
                return Err(bad("no complete restored EE frame"));
            }
            let (tick, cells) = first_row(&self.block(0).map_err(bad)?).map_err(bad)?;
            Ok((tick, cells, end.frame))
        })();
        let release = self.clear();
        self.recording_blocks = None;
        if let Err(e) = release {
            self.control_unverified = true;
            return Err(bad(e));
        }
        let (tick, cells, frame) = result?;
        b.first_tick = Some(tick);
        b.first_cells_le = Some(cells);
        let packed = packet::pack(&b, raw).map_err(bad)?;
        publish(&dest, &packed)?;
        Ok(
            json!({"status":"calibrated","path":dest,"sha256":hex::encode(Sha256::digest(&packed)),"bytes":packed.len(),"state":"frozen","frame":frame,"final_frame":frame}),
        )
    }
}
