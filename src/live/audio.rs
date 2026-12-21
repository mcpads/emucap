//! Bounded guest-sample artifacts. Execution ownership is supplied by tools::cancellable.
use super::link::{EmulatorLink, LinkError, RequestCancellation};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::PathBuf};

pub const MAX_SAMPLE_FRAMES: u64 = 16_777_216;
fn default_samples() -> u64 {
    MAX_SAMPLE_FRAMES
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordAudioRequest {
    /// Existing real absolute directory below Control MCP's `EMUCAP_EXPORT_ROOT`; a fresh capture
    /// child is published below it.
    pub output_root: PathBuf,
    /// Render-frame progress from the current frozen boundary (1..=5000).
    pub frames: u64,
    /// Stereo sample-frame budget, at most 16777216 (64 MiB PCM).
    #[serde(default = "default_samples")]
    pub max_sample_frames: u64,
}

fn invalid(message: impl Into<String>) -> LinkError {
    LinkError::Protocol(format!("audio capture: {}", message.into()))
}
fn io(error: std::io::Error) -> LinkError {
    invalid(error.to_string())
}
fn number(value: &Value, field: &str) -> Result<u64, LinkError> {
    value[field]
        .as_u64()
        .ok_or_else(|| invalid(format!("missing {field}")))
}

pub(crate) struct AudioStaging {
    directory: PathBuf,
    destination: PathBuf,
    output: Option<crate::mcp_files::McpExportDirectory>,
}
impl Drop for AudioStaging {
    fn drop(&mut self) {
        if self.check_output().is_ok() {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
}
impl AudioStaging {
    fn check_output(&self) -> Result<(), LinkError> {
        if let Some(output) = &self.output {
            output
                .require_current(self.directory.parent().expect("staging parent"))
                .map_err(io)?;
        }
        Ok(())
    }

    pub(crate) fn prepare(
        request: &RecordAudioRequest,
        output: Option<crate::mcp_files::McpExportDirectory>,
    ) -> Result<Self, LinkError> {
        if !(1..=5000).contains(&request.frames)
            || !(1..=MAX_SAMPLE_FRAMES).contains(&request.max_sample_frames)
        {
            return Err(invalid("frame or sample budget out of range"));
        }
        let root = &request.output_root;
        let metadata = fs::symlink_metadata(root).map_err(io)?;
        if !root.is_absolute() || !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(invalid(
                "output_root must be an existing absolute directory",
            ));
        }
        let root = fs::canonicalize(root).map_err(io)?;
        let id = format!(
            "audio-{}",
            ulid::Ulid::generate().to_string().to_ascii_lowercase()
        );
        let directory = root.join(format!(".{id}.staging"));
        if let Some(output) = &output {
            output.require_current(&root).map_err(io)?;
        }
        crate::private_fs::create_private_dir(&directory).map_err(io)?;
        Ok(Self {
            directory,
            destination: root.join(id),
            output,
        })
    }

    pub(crate) fn capture(
        &self,
        link: &mut dyn EmulatorLink,
        request: &RecordAudioRequest,
        cancellation: &RequestCancellation,
    ) -> Result<Value, LinkError> {
        if cancellation.is_cancelled() {
            return Err(LinkError::Cancelled);
        }
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_millis(crate::live::temporal::MAX_SYNC_OPERATION_MS);
        let identity = link.capabilities().identity.clone();
        if link.call("status", json!({}))?["state"] != "frozen" {
            return Err(invalid("capture requires a frozen runtime"));
        }
        let content = link.call("get_rom_info", json!({}))?;
        let start = link.call(
            "capture_audio",
            json!({
                "action":"begin", "max_sample_frames":request.max_sample_frames
            }),
        )?;
        if start["outcome"] != "active"
            || number(&start, "sample_frames")? != 0
            || number(&start, "start_cursor")? != number(&start, "end_cursor")?
            || number(&start, "generation")? != number(&start, "start_generation")?
        {
            return Err(invalid("invalid native admission witness"));
        }
        let progress = link.call("step", json!({"frames":request.frames}))?;
        let end = link.call("capture_audio", json!({"action":"stop"}))?;
        let frames = number(&end, "sample_frames")?;
        let rate = number(&end, "sample_rate")?;
        number(&end, "generation")?;
        let epoch = number(&start, "epoch")?;
        let start_cursor = number(&start, "start_cursor")?;
        let end_cursor = number(&end, "end_cursor")?;
        let outcome = end["outcome"]
            .as_str()
            .ok_or_else(|| invalid("missing sink outcome"))?;
        if !matches!(
            outcome,
            "stopped" | "budget_exhausted" | "discontinuity" | "rate_changed"
        ) || frames > request.max_sample_frames
            || end_cursor.checked_sub(start_cursor) != Some(frames)
            || number(&end, "epoch")? != epoch
            || end["start_cursor"] != start["start_cursor"]
            || end["start_generation"] != start["start_generation"]
            || end["sample_rate"] != start["sample_rate"]
            || rate == 0
            || rate > u64::from(u32::MAX / 4)
        {
            return Err(invalid("invalid sealed sample window"));
        }
        let complete = outcome == "stopped"
            && end["generation"] == start["generation"]
            && progress["status"] == "completed"
            && progress["state"] == "frozen"
            && progress["count"].as_u64() == Some(request.frames);
        // Cancellation has a short cleanup deadline; do not spend it exporting a large file.
        if cancellation.is_cancelled() {
            return Err(LinkError::Cancelled);
        }
        if std::time::Instant::now() >= deadline {
            return Err(invalid("host export budget exhausted"));
        }
        let bytes = (frames * 4) as u32;
        self.check_output()?;
        let mut wav = crate::private_fs::create_private_file(&self.directory.join("audio.wav"))
            .map_err(io)?;
        let header = wav_header(bytes, rate as u32);
        wav.write_all(&header).map_err(io)?;
        let mut payload_hash = Sha256::new();
        let mut wav_hash = Sha256::new();
        wav_hash.update(header);
        let mut offset = 0;
        while offset < frames {
            if std::time::Instant::now() >= deadline {
                return Err(invalid("host export budget exhausted"));
            }
            if cancellation.is_cancelled() {
                return Err(LinkError::Cancelled);
            }
            let count = (frames - offset).min(4096);
            let chunk = link.call(
                "capture_audio",
                json!({
                    "action":"read", "offset":offset, "sample_frames":count
                }),
            )?;
            for field in [
                "epoch",
                "outcome",
                "start_cursor",
                "end_cursor",
                "generation",
                "start_generation",
                "sample_rate",
                "sample_frames",
            ] {
                if chunk[field] != end[field] {
                    return Err(invalid("sealed window changed during export"));
                }
            }
            let encoded = chunk["hex"]
                .as_str()
                .ok_or_else(|| invalid("missing PCM bytes"))?;
            if encoded.len() != count as usize * 8 {
                return Err(invalid("PCM chunk length mismatch"));
            }
            let pcm = hex::decode(encoded).map_err(|_| invalid("invalid PCM encoding"))?;
            wav.write_all(&pcm).map_err(io)?;
            payload_hash.update(&pcm);
            wav_hash.update(&pcm);
            offset += count;
        }
        wav.sync_all().map_err(io)?;
        Ok(json!({
            "status":if complete {"completed"} else {"interrupted"}, "state":"frozen",
            "sink_outcome":outcome, "progress":progress,
            "producer":{"system":identity.system,"adapter":identity.adapter,"build":identity.build,
                "launch_id":identity.launch_id,"host_build":identity.host_build}, "content":content,
            "clock":{"domain":"snes.dsp_sample","epoch":epoch,"start":start_cursor,"end":end_cursor,
                "start_generation":start["generation"],"end_generation":end["generation"]},
            "audio":{"source":"snes.dsp","file":"audio.wav","format":"pcm_s16le","channels":2,
                "sample_rate":rate,"sample_frames":frames,"payload_bytes":bytes,
                "payload_sha256":hex::encode(payload_hash.finalize()),
                "file_sha256":hex::encode(wav_hash.finalize())}
        }))
    }

    pub(crate) fn publish(self, manifest: Value) -> Result<Value, LinkError> {
        self.check_output()?;
        let mut file =
            crate::private_fs::create_private_file(&self.directory.join("manifest.json"))
                .map_err(io)?;
        let bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| invalid(e.to_string()))?;
        file.write_all(&bytes).map_err(io)?;
        file.sync_all().map_err(io)?;
        drop(file);
        crate::path_safety::sync_directory(&self.directory).map_err(io)?;
        if self.destination.try_exists().map_err(io)? {
            return Err(invalid("destination already exists"));
        }
        self.check_output()?;
        crate::path_safety::rename_directory(&self.directory, &self.destination).map_err(io)?;
        crate::path_safety::sync_directory(self.destination.parent().unwrap()).map_err(io)?;
        Ok(json!({"status":manifest["status"],"state":"frozen",
            "output_path":self.destination, "manifest_sha256":hex::encode(Sha256::digest(&bytes)),
            "manifest":manifest}))
    }
}

fn wav_header(bytes: u32, rate: u32) -> [u8; 44] {
    let mut h = [0; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(bytes + 36).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&2u16.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * 4).to_le_bytes());
    h[32..34].copy_from_slice(&4u16.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&bytes.to_le_bytes());
    h
}

#[cfg(test)]
#[path = "audio_tests.rs"]
mod tests;
