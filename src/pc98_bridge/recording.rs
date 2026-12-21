use super::*;
use crate::bundle::recording_manifest::ContentIdentity;
use crate::live::dispatch_recording::{self as archive, Fence, Profile, Source};
use crate::live::recording_capability::RecordingCapability;
use serde::Deserialize;
use std::time::Instant;
const STRIDE: usize = 200;
const PROFILE: Profile = Profile {
    opcode: "pc98_mame_i386sx_instruction",
    fence: "pc98_mame_i386sx_instruction_fence",
    clock: "mame.device_execute",
    rows: 131072,
    page: 128,
};
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Drive {
    pub device: String,
    pub path: PathBuf,
    pub content: ContentIdentity,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Launch {
    host: Value,
    media: Vec<Drive>,
}
pub(super) struct Recorder {
    pub host: Value,
    pub capability: RecordingCapability,
    pub table: Value,
    pub drives: Vec<Drive>,
    pub changed: bool,
}
fn pristine_drive(table: &str, device: &str, hard: bool) -> bool {
    let prefix = if hard { "HARDDISK:" } else { "FLOPPY:" };
    let Some(rows) = table.strip_prefix(prefix) else {
        return false;
    };
    let mut seen = BTreeSet::new();
    let mut pristine = false;
    for row in rows.split(';').filter(|r| !r.is_empty()) {
        let mut fields = row.split(',');
        let Some(name) = fields.next().filter(|n| !n.is_empty() && seen.insert(*n)) else {
            return false;
        };
        let (Some(mount), Some(mutation)) = (
            fields.next().and_then(|s| s.parse::<u64>().ok()),
            fields.next().and_then(|s| s.parse::<u64>().ok()),
        ) else {
            return false;
        };
        let kind = if hard {
            match fields.next() {
                Some("raw") => true,
                Some("other") => false,
                _ => return false,
            }
        } else {
            true
        };
        if fields.next().is_some() {
            return false;
        }
        if name == device {
            pristine = mount == 1 && mutation == 0 && kind;
        }
    }
    pristine
}
fn map_archive(e: archive::Error) -> BridgeError {
    match e {
        archive::Error::Invalid(s) => BridgeError::BadParams(s),
        archive::Error::Cancelled => BridgeError::Cancelled,
        archive::Error::Io(e) => BridgeError::Io(e),
        e => BridgeError::Emulator(e.to_string()),
    }
}
impl<G: GdbTransport> Bridge<G> {
    fn recording_packet(&mut self, name: &str, args: &str) -> BridgeResult<String> {
        let budget = self.recording_deadline.map_or(Duration::from_secs(2), |d| {
            d.saturating_duration_since(Instant::now())
                .min(Duration::from_secs(2))
        });
        if budget.is_zero() {
            return Err(BridgeError::Emulator(
                "recording exchange deadline reached".into(),
            ));
        }
        let packet = if args.is_empty() {
            format!("qEmucap,{name}")
        } else {
            format!("qEmucap,{name},{args}")
        };
        let mut stops = Vec::new();
        let response =
            crate::mame_owned_frames::exchange_packet(&mut self.gdb, name, &packet, budget, |s| {
                stops.push(s)
            });
        for stop in stops {
            self.frozen = true;
            self.events.push(stop_event(&stop));
        }
        Ok(response?)
    }
    pub(super) fn initialize_recording(&mut self) -> BridgeResult<()> {
        let Some(encoded) =
            std::env::var_os("EMUCAP_PC98_RECORDING_LAUNCH").filter(|v| !v.is_empty())
        else {
            return Ok(());
        };
        if !self.mame_features().contains("pc98_i386_dispatch_v1") {
            return Ok(());
        }
        let launch: Launch = serde_json::from_str(
            encoded
                .to_str()
                .ok_or_else(|| BridgeError::BadState("invalid PC98 launch identity".into()))?,
        )
        .map_err(|e| BridgeError::BadState(e.to_string()))?;
        let mut host = launch.host;
        if launch.media.is_empty()
            || launch.media.len() > 2
            || self.env.launch_id.is_none()
            || [
                "binary_sha256",
                "patchset_sha256",
                "firmware_manifest_sha256",
                "runtime_components_sha256",
            ]
            .iter()
            .any(|k| {
                host[k]
                    .as_str()
                    .is_none_or(|s| !crate::mame_rom_identity::sha256_text(s))
            })
            || ["upstream", "commit"]
                .iter()
                .any(|k| host[k].as_str().is_none_or(str::is_empty))
        {
            return Err(BridgeError::BadState(
                "incomplete PC98 recording identity".into(),
            ));
        }
        let raw = self.recording_packet("i386romidentity", "")?;
        let (table, digest) = crate::mame_rom_identity::parse(&raw, "pc9801rs", None)
            .map_err(|e| BridgeError::BadState(e.into()))?;
        host["loaded_rom_regions_sha256"] = json!(digest);
        self.recording = Some(Recorder {
            host,
            capability: archive::profiles_capability(
                std::slice::from_ref(&PROFILE),
                400004,
                512 * 1024 * 1024,
                120000,
            )
            .map_err(map_archive)?,
            table,
            drives: launch.media,
            changed: false,
        });
        Ok(())
    }
    pub(super) fn record_window(&mut self, p: &Value) -> BridgeResult<Value> {
        let req: archive::Window =
            serde_json::from_value(p.clone()).map_err(|e| BridgeError::BadParams(e.to_string()))?;
        let rec = self
            .recording
            .as_ref()
            .ok_or_else(|| BridgeError::BadState("PC98 recording is not admitted".into()))?;
        req.validate(&PROFILE, &rec.capability, self.env.launch_id.as_deref())
            .map_err(map_archive)?;
        let first = &rec.drives[0].content;
        if rec.changed
            || first.sha1 != req.content_identity.sha1
            || first.sha256 != req.content_identity.sha256
            || first.bytes != req.content_identity.bytes
        {
            return Err(BridgeError::BadState(
                "PC98 media differs from launch identity".into(),
            ));
        }
        if !self.frozen
            || self.events.len() > 0
            || self.recording_packet("haltstate", "")? != "frozen"
        {
            return Err(BridgeError::BadState(
                "PC98 capture requires verified halt and drained debugger events".into(),
            ));
        }
        self.verify_recording_drives()?;
        self.recording_arm_pending = true;
        let (last, terminal) = archive::record(
            self,
            &req,
            self.recording_progress.clone(),
            self.request_cancellation.clone().unwrap_or_default(),
        )
        .map_err(map_archive)?;
        self.last_recording = Some(last);
        Ok(terminal)
    }
    fn verify_recording_drives(&mut self) -> BridgeResult<()> {
        let disks = self.recording.as_ref().unwrap().drives.clone();
        let mounted = self.media_status()?.mounted;
        let actual: Vec<_> = mounted
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| v["mounted"] == true)
            .collect();
        let bad = || {
            BridgeError::BadState("PC98 attached drive, mount generation, buffered writes, or staged content differ from launch".into())
        };
        if actual.len() != disks.len() {
            return Err(bad());
        }
        let floppies = self.recording_packet("i386floppystatus", "")?;
        let hard = if disks.iter().any(|d| d.device == "hard") {
            self.recording_packet("i386harddiskstatus", "")?
        } else {
            String::new()
        };
        for disk in disks {
            let found = actual
                .iter()
                .find(|a| {
                    a["path"]
                        .as_str()
                        .is_some_and(|p| Path::new(p) == disk.path)
                })
                .ok_or_else(bad)?;
            let name = found["device"].as_str().ok_or_else(bad)?;
            let is_hard = disk.device == "hard";
            let matched = name == disk.device
                && pristine_drive(if is_hard { &hard } else { &floppies }, name, is_hard);
            let (sha1, sha256, bytes) =
                crate::content_identity::hash_regular_file(&disk.path, u64::MAX)?;
            if !matched
                || Some(sha1) != disk.content.sha1
                || Some(sha256) != disk.content.sha256
                || bytes != disk.content.bytes
            {
                return Err(bad());
            }
        }
        Ok(())
    }
}
impl<G: GdbTransport> Source<STRIDE> for Bridge<G> {
    fn profile() -> &'static Profile {
        &PROFILE
    }
    fn frame(&mut self) -> archive::Result<u64> {
        self.recording_packet("frame", "")
            .map_err(archive::protocol)?
            .parse()
            .map_err(archive::protocol)
    }
    fn position(&mut self) -> archive::Result<Option<Fence>> {
        let raw = self
            .recording_packet("i386traceposition", "")
            .map_err(archive::protocol)?;
        if raw == "OFF_FENCE" {
            Ok(None)
        } else {
            if self.recording_arm_pending {
                self.verify_recording_drives().map_err(archive::protocol)?;
                self.recording_arm_pending = false;
            }
            Ok(Some(archive::position(&raw, false)?.0))
        }
    }
    fn start(&mut self, open: Fence) -> archive::Result<Fence> {
        let raw = self
            .recording_packet(
                "i386tracestart",
                &format!("{},{}", open.frame, PROFILE.rows),
            )
            .map_err(archive::protocol)?;
        Ok(archive::position(&raw, false)?.0)
    }
    fn step(&mut self) -> archive::Result<()> {
        let outcome = self
            .owned_frame_step(1, self.request_cancellation.clone().unwrap_or_default())
            .map_err(archive::protocol)?;
        if outcome["status"] != "completed" {
            return Err(archive::protocol(format!(
                "MAME PC98 frame interrupted: {}",
                outcome["reason"]
            )));
        }
        Ok(())
    }
    fn finish(&mut self) -> archive::Result<(Fence, u64)> {
        let reply = self
            .recording_packet("i386tracefinish", "")
            .map_err(archive::protocol)?;
        if reply == "TRACE_LOST" {
            return Err(archive::Error::Loss(
                "native dispatch interval incomplete".into(),
            ));
        }
        archive::position(&reply, true)
    }
    fn page(&mut self, offset: u64, count: u64) -> archive::Result<Vec<u8>> {
        let raw = self
            .recording_packet("i386tracepart", &format!("{offset},{count}"))
            .map_err(archive::protocol)?;
        hex::decode(raw).map_err(archive::protocol)
    }
    fn decode(row: &[u8; STRIDE], epoch: u64, ordinal: u64) -> archive::Result<(u64, Value)> {
        crate::live::ia32_dispatch::decode(row, epoch, ordinal, 2, false)
    }
    fn clear(&mut self) -> archive::Result<()> {
        let raw = self
            .recording_packet("i386traceclear", "")
            .map_err(archive::protocol)?;
        if raw != "OK" {
            return Err(archive::protocol(format!(
                "MAME could not release trace: {raw}"
            )));
        }
        Ok(())
    }
    fn set_deadline(&mut self, deadline: Instant) {
        self.recording_deadline = Some(deadline);
    }
    fn cleanup(&mut self) -> archive::Result<u64> {
        self.recording_deadline = Some(Instant::now() + Duration::from_secs(1));
        let result = (|| {
            self.clear()?;
            if self.backend_terminal()
                || self
                    .recording_packet("haltstate", "")
                    .map_err(archive::protocol)?
                    != "frozen"
            {
                return Err(archive::protocol(
                    "MAME recording cleanup could not verify native halt",
                ));
            }
            self.frame()
        })();
        self.recording_deadline = None;
        if let Err(error) = &result {
            self.control_fatal = Some(error.to_string())
        }
        result
    }
}

#[cfg(test)]
#[path = "recording_tests.rs"]
mod tests;
