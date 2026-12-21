//! Marked fixed-calendar HDI state and independent first-dispatch calibration.
use super::*;
use crate::bundle::np2kai_save_boundary::{self as packet, Boundary};
use crate::live::dispatch_recording::Fence;

fn bad(e: impl std::fmt::Display) -> Np2kaiError {
    Np2kaiError::BadState(e.to_string())
}

fn write_new(path: &Path, bytes: &[u8]) -> Np2kaiResult<()> {
    let parent = path
        .parent()
        .ok_or_else(|| bad("missing destination parent"))?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

impl Np2kaiHost {
    fn marked_api(&mut self) -> Np2kaiResult<MarkedApi> {
        self.require_frozen("marked PC-98 state")?;
        self.ensure_initialized()?;
        if !self.fixed_rtc
            || self.control_unverified
            || self.recording.is_none()
            || self.recording_media_changed
            || !self.breakpoints.is_empty()
            || self.tracing
            || unsafe { (self.api.debug_stop_requested)() } != 0
        {
            return Err(bad("marked PC-98 state requires the original fixed-calendar HDI and a frozen CPU without debug hooks"));
        }
        self.verify_marked_media()?;
        self.api
            .marked
            .ok_or_else(|| bad("native marked PC-98 ABI unavailable"))
    }
    fn verify_marked_media(&self) -> Np2kaiResult<()> {
        if self.current_hdd_bytes().as_deref() != Some(path_cstring(&self.content_path)?.as_bytes())
            || self.content_path.metadata()?.len() != self.content_size
            || sha256_file(&self.content_path)? != self.content_sha256
        {
            return Err(bad(
                "native PC-98 HDD0 mount path, size or current bytes differ from launch",
            ));
        }
        Ok(())
    }
    pub(super) fn save_marked(&mut self, params: &Value) -> Np2kaiResult<Value> {
        let path = absolute_path_param(params, "path")?;
        let api = self.marked_api()?;
        let mut prior = [0; 4];
        let rec = self
            .api
            .record
            .ok_or_else(|| bad("native IA-32 recording unavailable"))?;
        if unsafe { (rec.position)(prior.as_mut_ptr(), 4) } != 1 || prior[0] != self.frame {
            return Err(bad(
                "marked state requires the completed native frame fence",
            ));
        }
        let size = unsafe { (api.size)() };
        if size == 0 || size as u64 > MAX_STATE_BYTES {
            return Err(bad("marked state size outside native frame or bound"));
        }
        let mut raw = vec![0; size];
        let mut after = [0; 4];
        if unsafe { (api.save)(raw.as_mut_ptr().cast(), size) } != 1
            || unsafe { (rec.position)(after.as_mut_ptr(), 4) } != 1
            || prior != after
        {
            return Err(bad(
                "native marked save did not preserve the original fence",
            ));
        }
        self.verify_marked_media()?;
        let f = packet::read_native(&raw).map_err(bad)?;
        if f.frame != prior[0] || f.tick != prior[3] {
            return Err(bad("serialized PC-98 frame differs from live position"));
        }
        let marker = Boundary {
            system: "pc98".into(),
            cpu: "ia32".into(),
            content_sha256: self.content_sha256.clone(),
            firmware_manifest_sha256: self.firmware_sha256.clone(),
            binary_sha256: self.core_sha256.clone(),
            patchset_sha256: self.patchset_sha256.clone(),
            source_launch_id: self
                .launch_id
                .clone()
                .ok_or_else(|| bad("missing managed launch"))?,
            state_sha256: hex::encode(Sha256::digest(&raw)),
            state_bytes: raw.len() as u64,
            saved_frame: f.frame,
            opening_tick: f.tick,
            parked_eip: f.eip,
            parked_cs_base: f.cs_base,
            first_row_le: None,
        };
        let packed = packet::pack(&marker, &raw).map_err(bad)?;
        write_new(&path, &packed)?;
        self.issued_mark = true;
        Ok(
            json!({"status":"completed","format":"np2kai-pending-dispatch-v1","path":path,"bytes":packed.len(),"sha256":hex::encode(Sha256::digest(&packed)),"frame":self.frame,"state":"frozen","calibration_required":true}),
        )
    }
    pub(super) fn restore_marked(&mut self, marker: &Boundary, raw: &[u8]) -> Np2kaiResult<Fence> {
        let api = self.marked_api()?;
        if marker.content_sha256 != self.content_sha256
            || marker.firmware_manifest_sha256 != self.firmware_sha256
            || marker.binary_sha256 != self.core_sha256
            || marker.patchset_sha256 != self.patchset_sha256
        {
            return Err(bad(
                "calibrated PC-98 marker identity differs from current managed runtime",
            ));
        }
        self.video_fresh = false;
        self.boundary_seq += 1;
        let mut pos = [0; 4];
        if unsafe { (api.restore)(raw.as_ptr().cast(), raw.len(), pos.as_mut_ptr(), 4) } != 1
            || pos[0] != marker.saved_frame
            || pos[1] == 0
            || pos[2] != 0
            || pos[3] != marker.opening_tick
        {
            self.control_unverified = true;
            return Err(bad("native marked PC-98 restore failed its exact fence"));
        }
        self.frame = pos[0];
        if let Err(e) = self.verify_marked_media() {
            self.control_unverified = true;
            return Err(e);
        }
        Ok(Fence {
            frame: pos[0],
            epoch: pos[1],
            ordinal: 0,
            tick: pos[3],
        })
    }
    pub(super) fn calibrate_marked(&mut self, params: &Value) -> Np2kaiResult<Value> {
        let path = absolute_path_param(params, "path")?;
        let dest = absolute_path_param(params, "output_path")?;
        if self.issued_mark || path == dest || dest.symlink_metadata().is_ok() {
            return Err(bad(
                "calibration requires an independent generation and fresh destination",
            ));
        }
        let data = crate::path_safety::read_bounded_regular_file_no_follow(&path, MAX_STATE_BYTES)?;
        let (mut marker, raw) = packet::unpack(&data, false).map_err(bad)?;
        if self.launch_id.as_deref() == Some(&marker.source_launch_id) {
            return Err(bad("calibrate in a separate managed generation"));
        }
        let open = self.restore_marked(&marker, raw)?;
        let rec = self
            .api
            .record
            .ok_or_else(|| bad("native IA-32 record ABI unavailable"))?;
        let mut active = [0; 4];
        if unsafe { (rec.start)(open.frame, 400_000, active.as_mut_ptr(), 4) } != 1
            || active != [open.frame, open.epoch, 0, open.tick]
        {
            unsafe { (rec.clear)() };
            return Err(bad(
                "native IA-32 calibration arm disagrees with restored fence",
            ));
        }
        let result = (|| {
            if !self.run_one_frame()? {
                return Err(bad("interrupt before calibration frame completed"));
            }
            let mut end = [0; 5];
            let mut first = [0; 200];
            if unsafe { (rec.finish)(end.as_mut_ptr(), 5) } != 1
                || end[0] != open.frame + 1
                || end[1] != open.epoch
                || end[2] != end[4]
                || end[4] == 0
                || unsafe { (rec.part)(0, 1, first.as_mut_ptr(), 200) } != 1
                || first[..8] != [0; 8]
            {
                return Err(bad(
                    "no complete native first IA-32 dispatch at this restored boundary",
                ));
            }
            self.verify_marked_media()?;
            Ok(hex::encode(&first[8..]))
        })();
        if unsafe { (rec.clear)() } != 1 {
            self.control_unverified = true;
            return Err(bad("native calibration recorder release failed"));
        }
        marker.first_row_le = Some(result?);
        let packed = packet::pack(&marker, raw).map_err(bad)?;
        write_new(&dest, &packed)?;
        Ok(
            json!({"status":"calibrated","path":dest,"sha256":hex::encode(Sha256::digest(&packed)),"bytes":packed.len(),"state":"frozen","frame":self.frame,"final_frame":self.frame}),
        )
    }
}
