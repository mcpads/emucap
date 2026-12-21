use super::*;
use std::collections::VecDeque;
use std::io::{Cursor, Write};

#[path = "pc98_bridge/event_tests.rs"]
mod event_tests;

#[derive(Default)]
struct FakeGdb {
    replies: VecDeque<(String, String)>,
    calls: Vec<String>,
    no_reply: Vec<String>,
    nonblocking: VecDeque<String>,
    /// (trigger payload, stop) pairs: when `send` serves the trigger, the stop is enqueued to
    /// `nonblocking`. Models an async stop that arrives *after* a command (e.g. a frame-target
    /// stop that coincides with a BP hit), which a pre-command drain must not see early.
    nonblocking_after: Vec<(String, String)>,
    timeout: Duration,
    timeouts: Vec<Duration>,
    interrupts: usize,
    /// Reply to the host feature probe, answered outside the scripted sequence. None models a
    /// host without the batch/pacing bindings.
    features: Option<String>,
}

impl FakeGdb {
    fn with(replies: &[(&str, &str)]) -> Self {
        Self {
            replies: replies
                .iter()
                .map(|(a, b)| ((*a).into(), (*b).into()))
                .collect(),
            ..Default::default()
        }
    }

    fn from_pairs(replies: Vec<(String, String)>) -> Self {
        Self {
            replies: replies.into(),
            ..Default::default()
        }
    }

    fn with_nonblocking(mut self, replies: &[&str]) -> Self {
        self.nonblocking = replies.iter().map(|reply| (*reply).into()).collect();
        self
    }

    fn enqueue_nonblocking_after(mut self, trigger: &str, stop: &str) -> Self {
        self.nonblocking_after.push((trigger.into(), stop.into()));
        self
    }
}

impl GdbTransport for FakeGdb {
    fn send_with_timeout(
        &mut self,
        payload: &str,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.send(payload)
    }

    fn recv_reply_with_timeout(&mut self, budget: Duration) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.recv_reply()
    }

    fn recv_nonblocking_with_timeout(
        &mut self,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<Option<String>> {
        assert!(!budget.is_zero());
        self.recv_nonblocking()
    }

    fn send(&mut self, payload: &str) -> GdbResult<String> {
        self.calls.push(payload.into());
        if payload == "qEmucap,features" {
            return Ok(self.features.clone().unwrap_or_default());
        }
        let Some((expected, reply)) = self.replies.pop_front() else {
            return Err(GdbError::Emulator(format!(
                "unexpected fake GDB call: {payload}"
            )));
        };
        assert_eq!(payload, expected);
        if let Some(pos) = self
            .nonblocking_after
            .iter()
            .position(|(trigger, _)| trigger == payload)
        {
            let (_, stop) = self.nonblocking_after.remove(pos);
            self.nonblocking.push_back(stop);
        }
        Ok(reply)
    }

    fn send_no_reply(&mut self, payload: &str) -> GdbResult<()> {
        self.no_reply.push(payload.into());
        Ok(())
    }

    fn interrupt(&mut self) -> GdbResult<String> {
        self.interrupts += 1;
        Ok("S05".into())
    }

    fn get_timeout(&self) -> GdbResult<Duration> {
        if self.timeout.is_zero() {
            Ok(Duration::from_secs(5))
        } else {
            Ok(self.timeout)
        }
    }

    fn set_timeout(&mut self, timeout: Duration) -> GdbResult<()> {
        self.timeout = timeout;
        self.timeouts.push(timeout);
        Ok(())
    }

    fn recv_nonblocking(&mut self) -> GdbResult<Option<String>> {
        Ok(self.nonblocking.pop_front())
    }
}

#[test]
fn bridge_startup_confirms_a_live_stop_before_advertising_frozen() {
    let bridge = Bridge::new(FakeGdb::with(&[("?", "S05")]), GdbBridgeEnv::default());

    assert!(bridge.frozen);
    assert_eq!(bridge.gdb.interrupts, 1);
}

fn i386_regs_hex(values: &[(&str, u32)]) -> String {
    let mut out = Vec::new();
    for name in I386_REGS {
        let value = values
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| *v)
            .unwrap_or(0);
        out.extend_from_slice(&value.to_le_bytes());
    }
    hex::encode(out)
}

fn media_descriptor(id: &str, path: Option<&str>) -> String {
    format!(
        "{}|{}|0|0|{}|{}|{}",
        hex::encode(id),
        hex::encode("floppy"),
        if path.is_some() { "1" } else { "0" },
        if path.is_some() { "1" } else { "0" },
        hex::encode(path.unwrap_or("")),
    )
}

fn media_status(id: &str, path: Option<&str>) -> String {
    format!("MEDIA:{}", media_descriptor(id, path))
}

struct StateSaveGdb {
    regs_hex: String,
    save_items_dir: Option<PathBuf>,
    framebuffer_path: Option<PathBuf>,
    reads: usize,
    fail_at_read: Option<usize>,
}

impl StateSaveGdb {
    fn new(regs_hex: String) -> Self {
        Self {
            regs_hex,
            save_items_dir: None,
            framebuffer_path: None,
            reads: 0,
            fail_at_read: None,
        }
    }

    /// Fake a region read that times out on the Nth `m` read, so save_state fails mid-zip.
    fn failing_at_read(regs_hex: String, fail_at_read: usize) -> Self {
        Self {
            regs_hex,
            save_items_dir: None,
            framebuffer_path: None,
            reads: 0,
            fail_at_read: Some(fail_at_read),
        }
    }
}

fn write_emulator_owned_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let mut file = crate::private_fs::create_private_file(path)?;
        file.write_all(bytes)
    }
    #[cfg(not(windows))]
    {
        std::fs::write(path, bytes)
    }
}

impl GdbTransport for StateSaveGdb {
    fn send_with_timeout(
        &mut self,
        payload: &str,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        if payload.starts_with("qEmucap,saveitems,") {
            assert!(budget > Duration::from_secs(5) && budget <= Duration::from_secs(30));
        } else {
            assert!(budget <= Duration::from_secs(5));
        }
        self.send(payload)
    }

    fn recv_reply_with_timeout(&mut self, budget: Duration) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.recv_reply()
    }

    fn recv_nonblocking_with_timeout(
        &mut self,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<Option<String>> {
        assert!(!budget.is_zero());
        self.recv_nonblocking()
    }

    fn send(&mut self, payload: &str) -> GdbResult<String> {
        if payload == "?" {
            return Ok("S05".into());
        }
        if payload == "qEmucap,stop" {
            return Ok("OK".into());
        }
        if payload == "g" {
            return Ok(self.regs_hex.clone());
        }
        if let Some(hex_path) = payload.strip_prefix("qEmucap,saveitems,") {
            let bytes = hex::decode(hex_path)
                .map_err(|_| GdbError::Emulator("bad saveitems path hex".into()))?;
            let path = PathBuf::from(
                String::from_utf8(bytes)
                    .map_err(|_| GdbError::Emulator("bad saveitems path utf8".into()))?,
            );
            std::fs::create_dir_all(&path)?;
            write_emulator_owned_file(&path.join("manifest.txt"), b"item\n")?;
            self.save_items_dir = Some(path);
            return Ok("OK|1|0".into());
        }
        if let Some(hex_path) = payload.strip_prefix("qEmucap,savepixels,") {
            let bytes = hex::decode(hex_path)
                .map_err(|_| GdbError::Emulator("bad savepixels path hex".into()))?;
            let path = PathBuf::from(
                String::from_utf8(bytes)
                    .map_err(|_| GdbError::Emulator("bad savepixels path utf8".into()))?,
            );
            write_emulator_owned_file(&path, &[1_u8, 2, 3, 4, 5, 6, 7, 8])?;
            self.framebuffer_path = Some(path);
            return Ok("OK|2|1|8".into());
        }
        if let Some(rest) = payload.strip_prefix('m') {
            let Some((_addr, len_hex)) = rest.split_once(',') else {
                return Err(GdbError::Emulator(format!("bad read: {payload}")));
            };
            let len = usize::from_str_radix(len_hex, 16)
                .map_err(|_| GdbError::Emulator(format!("bad read len: {payload}")))?;
            self.reads += 1;
            if self.fail_at_read == Some(self.reads) {
                return Err(GdbError::Emulator("simulated region read timeout".into()));
            }
            return Ok("00".repeat(len));
        }
        Err(GdbError::Emulator(format!("unexpected call: {payload}")))
    }

    fn send_no_reply(&mut self, _payload: &str) -> GdbResult<()> {
        Ok(())
    }

    fn interrupt(&mut self) -> GdbResult<String> {
        Ok("S05".into())
    }
}

#[derive(Default)]
struct StateLoadGdb {
    fail_at: Option<&'static str>,
    restored_item_count: usize,
    regs_hex: String,
    writes: Vec<String>,
    regprobe_specs: Vec<String>,
    load_items_dirs: Vec<PathBuf>,
    loaded_framebuffers: Vec<PathBuf>,
    completed_state_loads: usize,
    postload_health_checks: usize,
    postload_health_reply: String,
    media_status_replies: VecDeque<String>,
}

impl StateLoadGdb {
    fn new(regs_hex: String) -> Self {
        Self {
            regs_hex,
            postload_health_reply: "READY|73|0".into(),
            restored_item_count: 1,
            media_status_replies: VecDeque::from(["MEDIA:".into(), "MEDIA:".into()]),
            ..Default::default()
        }
    }
}

impl GdbTransport for StateLoadGdb {
    fn send_with_timeout(
        &mut self,
        payload: &str,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        if payload.starts_with("qEmucap,loaditems,") {
            assert!(budget > Duration::from_secs(5) && budget <= Duration::from_secs(30));
        } else {
            assert!(budget <= Duration::from_secs(5));
        }
        self.send(payload)
    }

    fn recv_reply_with_timeout(&mut self, budget: Duration) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.recv_reply()
    }

    fn recv_nonblocking_with_timeout(
        &mut self,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<Option<String>> {
        assert!(!budget.is_zero());
        self.recv_nonblocking()
    }

    fn send(&mut self, payload: &str) -> GdbResult<String> {
        if self
            .fail_at
            .is_some_and(|prefix| payload.starts_with(prefix))
        {
            return Err(GdbError::Emulator("injected restore failure".into()));
        }
        if payload == "?" {
            return Ok("S05".into());
        }
        if payload == "qEmucap,stop" {
            return Ok("OK".into());
        }
        if payload == "qEmucap,mediastatus" {
            return Ok(self
                .media_status_replies
                .pop_front()
                .unwrap_or_else(|| "MEDIA:".into()));
        }
        if let Some(hex_path) = payload.strip_prefix("qEmucap,loaditems,") {
            let bytes = hex::decode(hex_path)
                .map_err(|_| GdbError::Emulator("bad loaditems path hex".into()))?;
            self.load_items_dirs
                .push(PathBuf::from(String::from_utf8(bytes).map_err(|_| {
                    GdbError::Emulator("bad loaditems path utf8".into())
                })?));
            return Ok(format!("OK|{}|0", self.restored_item_count));
        }
        if payload.starts_with('M') {
            self.writes.push(payload.into());
            return Ok("OK".into());
        }
        if payload == "qEmucap,finishload" {
            assert!(
                !self.load_items_dirs.is_empty(),
                "postload without device restoration"
            );
            assert!(
                !self.writes.is_empty(),
                "postload preceded memory restoration"
            );
            self.completed_state_loads += 1;
            return Ok("OK".into());
        }
        if payload == "qEmucap,postloadhealth" {
            self.postload_health_checks += 1;
            return Ok(self.postload_health_reply.clone());
        }
        if payload == "qEmucap,inputstatus" {
            return Ok("0".into());
        }
        if let Some(hex_path) = payload.strip_prefix("qEmucap,loadpixels,") {
            let bytes = hex::decode(hex_path)
                .map_err(|_| GdbError::Emulator("bad loadpixels path hex".into()))?;
            let path = PathBuf::from(
                String::from_utf8(bytes)
                    .map_err(|_| GdbError::Emulator("bad loadpixels path utf8".into()))?,
            );
            assert_eq!(std::fs::read(&path)?, [1_u8, 2, 3, 4, 5, 6, 7, 8]);
            self.loaded_framebuffers.push(path);
            return Ok("OK|2|1|8".into());
        }
        if let Some(hex_regs) = payload.strip_prefix("qEmucap,regload,") {
            let bytes =
                hex::decode(hex_regs).map_err(|_| GdbError::Emulator("bad regload hex".into()))?;
            let regs = String::from_utf8(bytes)
                .map_err(|_| GdbError::Emulator("bad regload utf8".into()))?;
            assert_eq!(regs, self.regs_hex);
            return Ok(format!("OK|{}", self.regs_hex));
        }
        if let Some(hex_spec) = payload.strip_prefix("qEmucap,regprobe,") {
            assert_eq!(
                self.completed_state_loads,
                usize::from(!self.load_items_dirs.is_empty() && self.restored_item_count > 0),
                "probe resumed before device restoration finished"
            );
            let bytes =
                hex::decode(hex_spec).map_err(|_| GdbError::Emulator("bad regprobe hex".into()))?;
            let spec = String::from_utf8(bytes)
                .map_err(|_| GdbError::Emulator("bad regprobe utf8".into()))?;
            self.regprobe_specs.push(spec);
            return Ok(format!("HEX:cafe|FRAME:3|REGS:{}", self.regs_hex));
        }
        Err(GdbError::Emulator(format!("unexpected call: {payload}")))
    }

    fn send_no_reply(&mut self, _payload: &str) -> GdbResult<()> {
        Ok(())
    }

    fn interrupt(&mut self) -> GdbResult<String> {
        Ok("S05".into())
    }
}

fn write_test_state(path: &Path, regs_hex: &str) {
    write_test_state_with_items(path, regs_hex, true);
}

fn write_test_state_with_items(path: &Path, regs_hex: &str, include_items: bool) {
    write_state_manifest_fixture(path, Some(json!(regs_hex)), STATE_FORMAT, include_items);
}

fn write_state_manifest_fixture(
    path: &Path,
    registers: Option<Value>,
    format: &str,
    include_items: bool,
) {
    let file = File::create(path).unwrap();
    let mut zip = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file("tvram.bin", options).unwrap();
    zip.write_all(&[0xAA, 0xBB]).unwrap();
    zip.start_file(SAVE_ITEMS_MANIFEST, options).unwrap();
    zip.write_all(b"0|1|1|1|item_000000.bin\n").unwrap();
    zip.start_file("saveitems/item_000000.bin", options)
        .unwrap();
    zip.write_all(&[0]).unwrap();
    zip.start_file(FRAMEBUFFER_MEMBER, options).unwrap();
    zip.write_all(&[1_u8, 2, 3, 4, 5, 6, 7, 8]).unwrap();
    zip.start_file("state.json", options).unwrap();
    let mut manifest = json!({
        "format": format,
        "system": "pc98",
        "adapter": "mame-pc98-gdb",
        "registers_hex": registers,
        "regions": [{
            "name": "tvram",
            "memory_type": "tvram",
            "base_address": 0xA0000,
            "size": 2,
            "file": "tvram.bin",
        }],
        "save_items": {"items": 1, "skipped": 0, "dir": SAVE_ITEMS_DIR},
        "framebuffer": {
            "file": FRAMEBUFFER_MEMBER,
            "encoding": "mame_rgb32_native",
            "width": 2,
            "height": 1,
            "bytes": 8,
        },
        "state_restore": state_restore_info(),
    });
    if registers.is_none() {
        manifest.as_object_mut().unwrap().remove("registers_hex");
    }
    if !include_items {
        manifest.as_object_mut().unwrap().remove("save_items");
    }
    zip.write_all(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    zip.finish().unwrap();
}

fn save_items_archive(manifest: &[u8], members: &[(&str, &[u8])]) -> ZipArchive<Cursor<Vec<u8>>> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file(SAVE_ITEMS_MANIFEST, options).unwrap();
    zip.write_all(manifest).unwrap();
    for (name, bytes) in members {
        zip.start_file(format!("{SAVE_ITEMS_DIR}/{name}"), options)
            .unwrap();
        zip.write_all(bytes).unwrap();
    }
    ZipArchive::new(Cursor::new(zip.finish().unwrap().into_inner())).unwrap()
}

fn write_format_only_state(path: &Path, format: &str) {
    let file = File::create(path).unwrap();
    let mut zip = ZipWriter::new(file);
    zip.start_file("state.json", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(&serde_json::to_vec(&json!({"format":format})).unwrap())
        .unwrap();
    zip.finish().unwrap();
}

fn write_state_with_unsafe_save_item_manifest(path: &Path) {
    let mut zip = ZipWriter::new(File::create(path).unwrap());
    let options = SimpleFileOptions::default();
    zip.start_file(SAVE_ITEMS_MANIFEST, options).unwrap();
    zip.write_all(b"0|1|1|1|../../outside.bin\n").unwrap();
    zip.start_file("saveitems/item.bin", options).unwrap();
    zip.write_all(&[0]).unwrap();
    zip.start_file("state.json", options).unwrap();
    zip.write_all(
        &serde_json::to_vec(&json!({
            "format": STATE_FORMAT,
            "registers_hex": i386_regs_hex(&[]),
            "save_items": {"dir": SAVE_ITEMS_DIR}
        }))
        .unwrap(),
    )
    .unwrap();
    zip.finish().unwrap();
}

fn eocd_offset(bytes: &[u8]) -> usize {
    bytes
        .windows(4)
        .rposition(|window| window == [0x50, 0x4b, 0x05, 0x06])
        .expect("test ZIP has EOCD")
}

#[test]
fn state_archive_preflight_accepts_supported_v1_and_v2() {
    let root = tempfile::tempdir().unwrap();
    for format in [LEGACY_STATE_FORMAT, STATE_FORMAT] {
        let path = root.path().join(format!("{format}.zip"));
        write_format_only_state(&path, format);
        let mut archive = open_pc98_state_archive(&path).unwrap();
        let manifest = read_state_manifest(&mut archive).unwrap();
        assert_eq!(state_format(&manifest).unwrap(), format);
    }
}

#[test]
fn state_archive_preflight_rejects_oversize_excess_entries_and_zip64() {
    let root = tempfile::tempdir().unwrap();
    let oversized = root.path().join("oversized.zip");
    File::create(&oversized)
        .unwrap()
        .set_len(MAX_STATE_ARCHIVE_BYTES + 1)
        .unwrap();
    assert!(matches!(
        open_pc98_state_archive(&oversized),
        Err(BridgeError::BadParams(message)) if message.contains("archive exceeds")
    ));

    let excess = root.path().join("excess.zip");
    {
        let mut zip = ZipWriter::new(File::create(&excess).unwrap());
        for index in 0..=MAX_STATE_ARCHIVE_ENTRIES {
            zip.start_file(
                format!("entry-{index:04}.bin"),
                SimpleFileOptions::default(),
            )
            .unwrap();
        }
        zip.finish().unwrap();
    }
    assert!(matches!(
        open_pc98_state_archive(&excess),
        Err(BridgeError::BadParams(message)) if message.contains("entry count")
    ));

    let zip64 = root.path().join("zip64.zip");
    write_format_only_state(&zip64, STATE_FORMAT);
    let mut bytes = fs::read(&zip64).unwrap();
    let eocd = eocd_offset(&bytes);
    bytes[eocd + 8..eocd + 12].fill(0xff);
    fs::write(&zip64, bytes).unwrap();
    assert!(matches!(
        open_pc98_state_archive(&zip64),
        Err(BridgeError::BadParams(message)) if message.contains("Zip64")
    ));

    let oversized_directory = root.path().join("oversized-directory.zip");
    write_format_only_state(&oversized_directory, STATE_FORMAT);
    let mut bytes = fs::read(&oversized_directory).unwrap();
    let eocd = eocd_offset(&bytes);
    bytes[eocd + 12..eocd + 16]
        .copy_from_slice(&(MAX_STATE_CENTRAL_DIRECTORY_BYTES as u32 + 1).to_le_bytes());
    fs::write(&oversized_directory, bytes).unwrap();
    assert!(matches!(
        open_pc98_state_archive(&oversized_directory),
        Err(BridgeError::BadParams(message)) if message.contains("central directory exceeds")
    ));

    let shadowed_eocd = root.path().join("shadowed-eocd.zip");
    write_format_only_state(&shadowed_eocd, STATE_FORMAT);
    let mut bytes = fs::read(&shadowed_eocd).unwrap();
    let real_eocd = eocd_offset(&bytes);
    let fake_directory = [0u8; 46];
    let fake_eocd_offset = bytes.len() + fake_directory.len();
    let comment_len = u16::try_from(fake_directory.len() + 22).unwrap();
    bytes[real_eocd + 20..real_eocd + 22].copy_from_slice(&comment_len.to_le_bytes());
    bytes.extend_from_slice(&fake_directory);
    bytes.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&(fake_directory.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&((fake_eocd_offset - fake_directory.len()) as u32).to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    assert!(ZipArchive::new(Cursor::new(bytes.clone())).is_ok());
    fs::write(&shadowed_eocd, bytes).unwrap();
    assert!(matches!(
        open_pc98_state_archive(&shadowed_eocd),
        Err(BridgeError::BadParams(message)) if message.contains("central directory has an invalid entry")
    ));
}

#[test]
fn state_archive_preflight_does_not_fall_back_from_malformed_selected_extra_fields() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("malformed-selected-extra.zip");
    write_format_only_state(&path, STATE_FORMAT);
    let mut bytes = fs::read(&path).unwrap();
    // The earlier directory must describe a usable state on its own. Whether the ZIP
    // library retries it after seeing a malformed extra field varies by version.
    assert!(ZipArchive::new(Cursor::new(&bytes))
        .unwrap()
        .by_name("state.json")
        .is_ok());
    let real_eocd = eocd_offset(&bytes);

    let mut fake_directory = vec![0u8; 46];
    fake_directory[..4].copy_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
    fake_directory[4..6].copy_from_slice(&20u16.to_le_bytes());
    fake_directory[6..8].copy_from_slice(&20u16.to_le_bytes());
    fake_directory[30..32].copy_from_slice(&4u16.to_le_bytes());
    // A Zip64 extra header claiming 24 bytes but carrying none.
    fake_directory.extend_from_slice(&[0x01, 0x00, 0x18, 0x00]);
    let fake_directory_offset = bytes.len();
    let appended_len = fake_directory.len() + 22;
    bytes[real_eocd + 20..real_eocd + 22]
        .copy_from_slice(&u16::try_from(appended_len).unwrap().to_le_bytes());
    bytes.extend_from_slice(&fake_directory);
    bytes.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&(fake_directory.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&(fake_directory_offset as u32).to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());

    assert_eq!(
        eocd_offset(&bytes),
        fake_directory_offset + fake_directory.len()
    );
    fs::write(&path, bytes).unwrap();
    assert!(matches!(
        open_pc98_state_archive(&path),
        Err(BridgeError::BadParams(message)) if message.contains("extra fields")
    ));
}

#[cfg(unix)]
#[test]
fn state_archive_preflight_rejects_symlinks() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("target.zip");
    write_format_only_state(&target, STATE_FORMAT);
    let linked = root.path().join("linked.zip");
    symlink(&target, &linked).unwrap();
    assert!(matches!(
        open_pc98_state_archive(&linked),
        Err(BridgeError::BadParams(message)) if message.contains("non-symlink")
    ));
}

#[test]
fn invalid_state_archives_are_rejected_before_guest_control_calls() {
    let root = tempfile::tempdir().unwrap();
    let malformed_zip = root.path().join("malformed.zip");
    fs::write(&malformed_zip, b"not a ZIP archive").unwrap();
    let unsafe_manifest = root.path().join("unsafe-manifest.zip");
    write_state_with_unsafe_save_item_manifest(&unsafe_manifest);
    for path in [&malformed_zip, &unsafe_manifest] {
        for method in ["load_state", "probe"] {
            let mut bridge = Bridge::new(FakeGdb::default(), GdbBridgeEnv::default());
            bridge.gdb.calls.clear();
            bridge.gdb.no_reply.clear();
            bridge.gdb.interrupts = 0;
            let params = if method == "load_state" {
                json!({"path":path})
            } else {
                json!({"state":path, "memory_type":"tvram", "address":0, "length":1})
            };
            let response = bridge.handle_request(Request::new(1, method, params));
            assert!(
                response.error.is_some(),
                "{method} accepted {}",
                path.display()
            );
            assert!(
                bridge.gdb.calls.is_empty(),
                "{method} called the guest backend"
            );
            assert!(
                bridge.gdb.no_reply.is_empty(),
                "{method} sent a guest command"
            );
            assert_eq!(bridge.gdb.interrupts, 0, "{method} interrupted the guest");
        }
    }
}

fn extract_test_save_items(
    manifest: &[u8],
    members: &[(&str, &[u8])],
) -> BridgeResult<Option<PathBuf>> {
    let mut archive = save_items_archive(manifest, members);
    let output = tempfile::tempdir().unwrap();
    extract_save_items(
        &mut archive,
        &json!({"save_items":{"dir":SAVE_ITEMS_DIR}}),
        output.path(),
        false,
    )
}

#[test]
fn packed_items_keep_manifest_order_and_original_state_members() {
    let manifest = b"8|1|2|2|z.bin\n4|2|1|2|items.bin\n1|1|0|0|empty.bin\n";
    // An item may itself be named like the private staging file.
    let mut archive = save_items_archive(
        manifest,
        &[("empty.bin", b""), ("items.bin", b"cd"), ("z.bin", b"ab")],
    );
    let output = tempfile::tempdir().unwrap();
    let root = extract_save_items(
        &mut archive,
        &json!({"save_items":{"dir":SAVE_ITEMS_DIR}}),
        output.path(),
        true,
    )
    .unwrap()
    .unwrap();
    assert_eq!(fs::read(root.join("items.bin")).unwrap(), b"abcd");
    assert_eq!(fs::read(root.join("manifest.txt")).unwrap(), manifest);
    let members = save_item_members(&root).unwrap();
    assert_eq!(members.len(), 2);
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    write_packed_save_items(&mut zip, SimpleFileOptions::default(), &members, Some(3)).unwrap();
    let mut restored = ZipArchive::new(zip.finish().unwrap()).unwrap();
    assert_eq!(restored.len(), 4);
    for name in archive
        .file_names()
        .map(|n| n.unwrap().into_owned())
        .collect::<Vec<_>>()
    {
        let mut expected = Vec::new();
        let mut actual = Vec::new();
        archive
            .by_name(&name)
            .unwrap()
            .read_to_end(&mut expected)
            .unwrap();
        restored
            .by_name(&name)
            .unwrap()
            .read_to_end(&mut actual)
            .unwrap();
        assert_eq!(expected, actual, "{name}");
    }
}

#[test]
fn packed_items_reject_unbound_bytes_and_invalid_manifest() {
    let manifest = "0|1|2|2|a.bin\n";
    for (data, text, count) in [
        ("a", manifest, 1),
        ("abc", manifest, 1),
        ("ab", manifest, 2),
        ("ab", "0|1|2|2|../outside.bin\n", 1),
        ("ab", "0|1|1|1|a.bin\n1|1|1|1|A.bin\n", 2),
    ] {
        // Elevated Windows runners may assign ordinary temp files to the
        // Administrators group. Mirror the bridge's per-save ownership here.
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(SAVE_ITEMS_DIR);
        crate::private_fs::create_private_dir(&root).unwrap();
        write_emulator_owned_file(&root.join("items.bin"), data.as_bytes()).unwrap();
        write_emulator_owned_file(&root.join("manifest.txt"), text.as_bytes()).unwrap();
        let members = save_item_members(&root).unwrap();
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        assert!(write_packed_save_items(
            &mut zip,
            SimpleFileOptions::default(),
            &members,
            Some(count)
        )
        .is_err());
        assert!(ZipArchive::new(zip.finish().unwrap()).unwrap().is_empty());
    }
}

#[test]
fn packed_items_require_negotiation_and_ignore_stale_acknowledgements() {
    let gdb = StaleStopReadGdb {
        stale: Some("OK".into()),
        hex: "OK|3|0".into(),
        reads: Vec::new(),
    };
    let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());
    let root = Path::new("/a");
    assert!(!bridge.packed_state_items());
    bridge
        .state_items_command("saveitems", root, bridge.packed_state_items())
        .unwrap();
    bridge.mame_features = Some(BTreeSet::from(["packed_state_items_v1".to_string()]));
    assert!(bridge.packed_state_items());
    bridge.gdb.stale = Some("OK".into());
    bridge
        .state_items_command("loaditems", root, bridge.packed_state_items())
        .unwrap();
    assert_eq!(
        bridge.gdb.reads,
        ["qEmucap,saveitems,2f61", "qEmucap,loaditems,2f61,packed_v1"]
    );
}

#[test]
fn save_item_manifest_rejects_unsafe_or_inconsistent_references() {
    let traversal =
        extract_test_save_items(b"0|1|1|1|../../outside.bin\n", &[("item_000000.bin", &[0])]);
    assert!(matches!(
        traversal,
        Err(BridgeError::BadParams(message)) if message.contains("unsafe filename")
    ));

    let windows_traversal =
        extract_test_save_items(b"0|1|1|1|..\\outside.bin\n", &[("item.bin", &[0])]);
    assert!(matches!(
        windows_traversal,
        Err(BridgeError::BadParams(message)) if message.contains("unsafe filename")
    ));

    let unreferenced_windows_path = extract_test_save_items(
        b"0|1|1|1|item.bin\n",
        &[("item.bin", &[0]), ("C:/Users/Public/target.bin", &[1])],
    );
    assert!(matches!(
        unreferenced_windows_path,
        Err(BridgeError::BadParams(message)) if message.contains("unexpected PC-98 save item member")
    ));

    let wrong_product = extract_test_save_items(b"0|2|2|3|item.bin\n", &[("item.bin", &[0, 1, 2])]);
    assert!(matches!(
        wrong_product,
        Err(BridgeError::BadParams(message)) if message.contains("size * count")
    ));

    let wrong_member_size = extract_test_save_items(b"0|1|2|2|item.bin\n", &[("item.bin", &[0])]);
    assert!(matches!(
        wrong_member_size,
        Err(BridgeError::BadParams(message)) if message.contains("length does not match")
    ));

    let duplicate_index = extract_test_save_items(
        b"0|1|1|1|first.bin\n00|1|1|1|second.bin\n",
        &[("first.bin", &[0]), ("second.bin", &[0])],
    );
    assert!(matches!(
        duplicate_index,
        Err(BridgeError::BadParams(message)) if message.contains("repeats index")
    ));

    let legacy_empty = extract_test_save_items(b"1|1|0|0|empty.bin\n", &[("empty.bin", &[])]);
    assert!(legacy_empty.is_ok());
}

#[test]
fn breakpoint_snapshot_admission_is_bounded() {
    let exact_count_and_total = (0..MAX_BREAKPOINT_SNAPSHOTS)
        .map(|_| Value::String("tvram:0:0x400".into()))
        .collect::<Vec<_>>();
    let parsed = parse_snapshot_specs(Some(&Value::Array(exact_count_and_total))).unwrap();
    assert_eq!(parsed.len(), MAX_BREAKPOINT_SNAPSHOTS);

    let too_many = (0..=MAX_BREAKPOINT_SNAPSHOTS)
        .map(|_| Value::String("tvram:0:1".into()))
        .collect::<Vec<_>>();
    assert!(matches!(
        parse_snapshot_specs(Some(&Value::Array(too_many))),
        Err(BridgeError::BadParams(message)) if message.contains("at most 16")
    ));

    assert!(matches!(
        parse_snapshot_specs(Some(&json!(["tvram:0:0x2001", "tvram:$0:8193"]))),
        Err(BridgeError::BadParams(message)) if message.contains("byte total")
    ));
    assert!(parse_snapshot_specs(Some(&json!(["tvram:0:0"]))).is_err());
    assert!(parse_snapshot_specs(Some(&json!(["tvram:0x3fff:2"]))).is_err());
}

#[test]
fn state_region_reader_rejects_declared_sizes_outside_the_known_region() {
    let file = tempfile::NamedTempFile::new().unwrap();
    {
        let mut zip = ZipWriter::new(file.reopen().unwrap());
        zip.start_file("tvram.bin", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&[0]).unwrap();
        zip.finish().unwrap();
    }
    let mut archive = ZipArchive::new(file.reopen().unwrap()).unwrap();
    let manifest = json!({
        "regions": [{
            "memory_type": "tvram",
            "size": memory_region("tvram").unwrap().size as u64 + 1,
            "file": "tvram.bin"
        }]
    });
    assert!(matches!(
        read_state_regions(&mut archive, &manifest),
        Err(BridgeError::BadParams(message)) if message.contains("size is invalid")
    ));
}

#[test]
fn hello_advertises_only_implemented_rust_methods() {
    let env = GdbBridgeEnv {
        name: Some("pc98".into()),
        session_token: Some("token".into()),
        build: Some("abc123".into()),
        ..Default::default()
    };
    let mut bridge = Bridge::new(
        FakeGdb::from_pairs(vec![
            ("?".into(), "S05".into()),
            (
                "qEmucap,mediastatus".into(),
                media_status("flop1", Some("/tmp/disk1.hdm")),
            ),
            ("qEmucap,pointerstatus".into(), "NONE".into()),
        ]),
        env,
    );
    let response = bridge.handle_request(Request::new(1, "hello", json!({})));
    let result = response.result.unwrap();
    assert_eq!(result["adapter"], "mame-pc98-rust-gdb");
    assert_eq!(result["name"], "pc98");
    assert!(result.get("session_token").is_none());
    assert_eq!(result["build"], "abc123");
    assert_eq!(result["breakpoint_kinds"][3]["kind"], "access");
    assert_eq!(result["breakpoint_kinds"][0]["snapshot"], true);
    assert_eq!(result["contracts"]["catalog"], crate::contracts::CATALOG_ID);
    assert_eq!(
        result["contracts"]["active_exceptions"],
        json!([
            "pc98.call-stack.best-effort",
            "pc98.input-hold.port-zero-only",
            "pc98.input-pulse.constraints"
        ])
    );
    assert!(result["contracts"].get("authority").is_none());
    let advertised_methods: Vec<String> = result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .map(String::from)
        .collect();
    let contract_status = crate::contracts::validate_advertisement(
        &crate::contracts::advertisement_from_hello(&result),
        result["adapter"].as_str(),
        result["system"].as_str(),
        &advertised_methods,
    );
    assert_eq!(
        contract_status.state, "validated",
        "{:?}",
        contract_status.errors
    );
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "read_memory"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "find_pattern"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "screenshot"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "run_frames"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "step_instructions"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "disassemble"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "set_breakpoint"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "poll_events"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "watch_register"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "set_trace"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "get_trace"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "call_stack"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "load_state"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "probe"));
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "change_media"));
    assert_eq!(result["media_devices"][0]["id"], "flop1");
    assert_eq!(result["media_devices"][0]["supports_runtime_change"], true);
    assert_eq!(
        result["memory_types"],
        json!(["cpu", "gvram_b", "gvram_g", "gvram_i", "gvram_r", "physical", "ram", "tvram"])
    );
}

#[test]
fn change_media_mounts_an_existing_image_while_frozen_and_returns_readback() {
    let temporary = tempfile::tempdir().unwrap();
    let previous = temporary.path().join("disk1.hdm");
    let requested = temporary.path().join("disk2.hdm");
    std::fs::write(&previous, b"old disk").unwrap();
    std::fs::write(&requested, b"new disk").unwrap();
    let previous = previous.canonicalize().unwrap();
    let requested = requested.canonicalize().unwrap();
    let spec = format!(
        "{}|mount|{}",
        hex::encode("flop1"),
        hex::encode(requested.to_str().unwrap())
    );
    let mut bridge = Bridge::new(
        FakeGdb::from_pairs(vec![
            ("?".into(), "S05".into()),
            (
                "qEmucap,mediastatus".into(),
                media_status("flop1", previous.to_str()),
            ),
            (
                format!("qEmucap,mediachange,{}", hex::encode(spec)),
                format!("MEDIAOK|{}", media_descriptor("flop1", requested.to_str())),
            ),
        ]),
        GdbBridgeEnv::default(),
    );
    let response = bridge.handle_request(Request::new(
        40,
        "change_media",
        json!({
            "device": "flop1",
            "path": requested,
            "expected_sha1": sha1_file(&requested).unwrap(),
        }),
    ));
    assert!(response.ok, "{:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["state"], "frozen");
    assert_eq!(result["previous"]["path"], previous.to_str().unwrap());
    assert_eq!(result["current"]["path"], requested.to_str().unwrap());
    assert_eq!(result["media"]["sha1"], sha1_file(&requested).unwrap());
}

#[test]
fn change_media_rejects_running_and_invalid_requests_before_backend_mutation() {
    let temporary = tempfile::tempdir().unwrap();
    let requested = temporary.path().join("disk2.hdm");
    std::fs::write(&requested, b"new disk").unwrap();

    let mut bridge = Bridge::new(FakeGdb::with(&[("?", "S05")]), GdbBridgeEnv::default());
    bridge.frozen = false;
    let running = bridge.handle_request(Request::new(
        41,
        "change_media",
        json!({"device":"flop1", "path": requested}),
    ));
    assert!(!running.ok);
    assert_eq!(running.error.unwrap().kind, "bad_state");
    assert_eq!(bridge.gdb.calls, ["?"]);

    bridge.frozen = true;
    for params in [
        json!({"device":"flop1", "path":"relative.hdm"}),
        json!({"device":"flop1", "eject":true, "path":"/tmp/disk.hdm"}),
        json!({"device":"flop1"}),
    ] {
        let response = bridge.handle_request(Request::new(42, "change_media", params));
        assert!(!response.ok);
        assert_eq!(response.error.unwrap().kind, "bad_params");
        assert_eq!(bridge.gdb.calls, ["?"]);
    }

    let mismatch = bridge.handle_request(Request::new(
        42,
        "change_media",
        json!({
            "device":"flop1",
            "path": requested,
            "expected_sha1": "0000000000000000000000000000000000000000"
        }),
    ));
    assert!(!mismatch.ok);
    let error = mismatch.error.unwrap();
    assert_eq!(error.kind, "bad_params");
    assert!(error.message.contains("media SHA-1 mismatch"));
    assert!(!error.message.contains(&sha1_file(&requested).unwrap()));
    assert!(!error
        .message
        .contains("0000000000000000000000000000000000000000"));
    assert_eq!(bridge.gdb.calls, ["?"]);
}

#[test]
fn change_media_failure_reports_rollback_and_current_slot() {
    let temporary = tempfile::tempdir().unwrap();
    let previous = temporary.path().join("disk1.hdm");
    let requested = temporary.path().join("disk2.hdm");
    std::fs::write(&previous, b"old disk").unwrap();
    std::fs::write(&requested, b"new disk").unwrap();
    let previous = previous.canonicalize().unwrap();
    let requested = requested.canonicalize().unwrap();
    let spec = format!(
        "{}|mount|{}",
        hex::encode("flop1"),
        hex::encode(requested.to_str().unwrap())
    );
    let mut bridge = Bridge::new(
        FakeGdb::from_pairs(vec![
            ("?".into(), "S05".into()),
            (
                "qEmucap,mediastatus".into(),
                media_status("flop1", previous.to_str()),
            ),
            (
                format!("qEmucap,mediachange,{}", hex::encode(spec)),
                format!(
                    "MEDIAERR|{}|restored|{}",
                    hex::encode("unsupported image"),
                    media_descriptor("flop1", previous.to_str())
                ),
            ),
        ]),
        GdbBridgeEnv::default(),
    );
    let response = bridge.handle_request(Request::new(
        43,
        "change_media",
        json!({"device":"flop1", "path": requested}),
    ));
    assert!(!response.ok);
    let error = response.error.unwrap();
    assert_eq!(error.kind, "emulator_error");
    assert!(error.message.contains("rollback=restored"));
    let (_, current) = error.message.split_once("; current=").unwrap();
    let current: Value = serde_json::from_str(current).unwrap();
    assert_eq!(current["path"], previous.to_str().unwrap());
}

#[test]
fn change_media_ejects_the_requested_slot_and_stays_frozen() {
    let temporary = tempfile::tempdir().unwrap();
    let previous = temporary.path().join("disk1.hdm");
    std::fs::write(&previous, b"old disk").unwrap();
    let previous = previous.canonicalize().unwrap();
    let spec = format!("{}|eject|", hex::encode("flop1"));
    let mut bridge = Bridge::new(
        FakeGdb::from_pairs(vec![
            ("?".into(), "S05".into()),
            (
                "qEmucap,mediastatus".into(),
                media_status("flop1", previous.to_str()),
            ),
            (
                format!("qEmucap,mediachange,{}", hex::encode(spec)),
                format!("MEDIAOK|{}", media_descriptor("flop1", None)),
            ),
        ]),
        GdbBridgeEnv::default(),
    );
    let response = bridge.handle_request(Request::new(
        44,
        "change_media",
        json!({"device":"flop1", "eject":true}),
    ));
    assert!(response.ok, "{:?}", response.error);
    let result = response.result.unwrap();
    assert_eq!(result["action"], "eject");
    assert_eq!(result["state"], "frozen");
    assert_eq!(result["current"]["mounted"], false);
}

#[test]
fn read_and_write_memory_map_regions_to_absolute_gdb_addresses() {
    let fake = FakeGdb::with(&[
        ("?", "S05"),
        ("ma0010,4", "01020304"),
        ("Ma0010,2:aabb", "OK"),
    ]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());

    let read = bridge.handle_request(Request::new(
        2,
        "read_memory",
        json!({"memory_type":"tvram","address":"0x10","length":4}),
    ));
    assert_eq!(read.result.unwrap()["hex"], "01020304");

    let write = bridge.handle_request(Request::new(
        3,
        "write_memory",
        json!({"memory_type":"tvram","address":"$10","hex":"aabb"}),
    ));
    assert_eq!(write.result.unwrap()["written"], 2);
}

#[test]
fn large_memory_writes_preserve_full_region_and_partial_chunk_data() {
    for (start, length) in [(0, 0x100000), (0x23, 0x4001)] {
        let data: Vec<u8> = (0..length).map(|index| (index % 251) as u8).collect();
        let mut expected = vec![("?".into(), "S05".into())];
        for offset in (0..length).step_by(0x4000) {
            let end = (offset + 0x4000).min(length);
            expected.push((
                format!(
                    "M{:x},{:x}:{}",
                    start + offset,
                    end - offset,
                    hex::encode(&data[offset..end])
                ),
                "OK".into(),
            ));
        }
        let mut bridge = Bridge::new(FakeGdb::from_pairs(expected), GdbBridgeEnv::default());
        let response = bridge.handle_request(Request::new(
            3,
            "write_memory",
            json!({"memory_type":"physical", "address":start, "hex":hex::encode_upper(data)}),
        ));
        assert!(response.ok, "{:?}", response.error);
        assert_eq!(response.result.unwrap()["written"], length);
        assert!(bridge.gdb.replies.is_empty());
        assert!(bridge.frozen);
    }
}

#[test]
fn chunked_memory_write_stops_after_backend_failure() {
    let fake = FakeGdb::from_pairs(vec![
        ("?".into(), "S05".into()),
        (format!("M0,4000:{}", "ab".repeat(0x4000)), "OK".into()),
        (format!("M4000,4000:{}", "ab".repeat(0x4000)), "E00".into()),
    ]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(
        3,
        "write_memory",
        json!({"address":0, "hex":"ab".repeat(0x8001)}),
    ));
    assert!(!response.ok);
    assert!(response.result.is_none());
    assert_eq!(response.error.unwrap().kind, "emulator_error");
    assert_eq!(
        bridge.gdb.calls.len(),
        3,
        "stop before the third write chunk"
    );
    assert!(bridge.frozen);
}

#[test]
fn memory_write_preflights_full_payload_before_first_chunk() {
    for (start, raw) in [
        (0, String::new()),
        (0xfc000, "aa".repeat(0x4001)),
        (0, "ag".into()),
    ] {
        let mut bridge = Bridge::new(FakeGdb::with(&[("?", "S05")]), GdbBridgeEnv::default());
        let response = bridge.handle_request(Request::new(
            3,
            "write_memory",
            json!({"address":start, "hex":raw}),
        ));
        assert_eq!(response.error.unwrap().kind, "bad_params");
        assert_eq!(
            bridge.gdb.calls,
            vec!["?"],
            "reject the whole request before any chunk"
        );
    }
}

#[test]
fn read_memory_rejects_access_straddling_region_end() {
    let mut bridge = Bridge::new(FakeGdb::with(&[("?", "S05")]), GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(
        4,
        "read_memory",
        json!({"memory_type":"tvram","address":"0x3fff","length":2}),
    ));
    assert!(!response.ok);
    let error = response.error.unwrap();
    assert_eq!(error.kind, "bad_params");
    assert!(error.message.contains("tvram access out of range"));
    assert_eq!(bridge.gdb.calls, vec!["?"], "reject before GDB read");
}

#[test]
fn write_memory_rejects_access_straddling_region_end() {
    let mut bridge = Bridge::new(FakeGdb::with(&[("?", "S05")]), GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(
        5,
        "write_memory",
        json!({"memory_type":"tvram","address":"0x3fff","hex":"aabb"}),
    ));
    assert!(!response.ok);
    let error = response.error.unwrap();
    assert_eq!(error.kind, "bad_params");
    assert!(error.message.contains("tvram access out of range"));
    assert_eq!(bridge.gdb.calls, vec!["?"], "reject before GDB write");
}

#[test]
fn memory_access_ending_exactly_at_region_end_is_allowed() {
    let fake = FakeGdb::with(&[("?", "S05"), ("ma3fff,1", "7f"), ("Ma3fff,1:80", "OK")]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());

    let read = bridge.handle_request(Request::new(
        6,
        "read_memory",
        json!({"memory_type":"tvram","address":"0x3fff","length":1}),
    ));
    assert_eq!(read.result.unwrap()["hex"], "7f");

    let write = bridge.handle_request(Request::new(
        7,
        "write_memory",
        json!({"memory_type":"tvram","address":"0x3fff","hex":"80"}),
    ));
    assert_eq!(write.result.unwrap()["written"], 1);
}

#[test]
fn find_pattern_scans_region_with_match_limit() {
    let mut bridge = Bridge::new(
        FakeGdb::with(&[("?", "S05"), ("m0,8", "aa00aa00aa00aa00")]),
        GdbBridgeEnv::default(),
    );
    let response = bridge.handle_request(Request::new(
        7,
        "find_pattern",
        json!({"memory_type":"ram","start":0,"length":8,"hex":"aa00","max_matches":2}),
    ));
    let result = response.result.unwrap();
    assert_eq!(result["matches"], json!([0, 2]));
    assert_eq!(result["count"], 2);
    assert_eq!(result["truncated_matches"], true);
    assert_eq!(result["truncated"], true);
}

#[test]
fn input_methods_send_lua_commands_with_normalized_buttons() {
    let mut bridge = Bridge::new(
        FakeGdb::with(&[
            ("?", "S05"),
            ("qEmucap,setinput,656e7465722c657363", "OK"),
            ("qEmucap,press,333a612c62", "OK"),
            ("qEmucap,frame", "42"),
            ("qEmucap,reset", "OK"),
            ("qEmucap,breakonreset,31", "OK"),
        ]),
        GdbBridgeEnv::default(),
    );

    let set = bridge.handle_request(Request::new(
        8,
        "set_input",
        json!({"buttons":["start","escape"]}),
    ));
    assert_eq!(set.result.unwrap()["buttons"], json!(["enter", "esc"]));

    let press = bridge.handle_request(Request::new(
        9,
        "press_buttons",
        json!({"buttons":["a","b"],"frames":3}),
    ));
    assert_eq!(
        press.result.unwrap(),
        json!({
            "status":"completed",
            "buttons":["a","b"],
            "frames":3,
            "frame":42,
            "state":"running"
        })
    );

    let reset = bridge.handle_request(Request::new(10, "reset", json!({})));
    assert_eq!(reset.result.unwrap()["reset"], "scheduled");

    let br = bridge.handle_request(Request::new(11, "break_on_reset", json!({"enabled":true})));
    assert_eq!(br.result.unwrap()["mode"], "machine_reset_notifier");
}

#[test]
fn keypad_aliases_share_one_canonical_name_without_collapsing_digit_row() {
    let raw = json!(["0", "kp0", "numpad0", "kp_0", "0 (pad)"]);
    assert_eq!(
        normalize_buttons(Some(&raw)).unwrap(),
        ["0", "kp0", "kp0", "kp0", "kp0"]
    );
}

#[test]
fn every_advertised_pc98_button_is_accepted_by_input_normalization() {
    let advertised = input_buttons_json()["buttons"].clone();
    let normalized = normalize_buttons(Some(&advertised)).unwrap();
    assert_eq!(normalized.len(), PC98_INPUT_BUTTONS.len());
    assert_eq!(
        normalized,
        PC98_INPUT_BUTTONS
            .iter()
            .map(|button| (*button).to_string())
            .collect::<Vec<_>>()
    );
}

#[test]
fn ordinary_digit_and_keypad_digit_send_distinct_mame_inputs() {
    let fake = FakeGdb::with(&[
        ("?", "S05"),
        ("qEmucap,setinput,30", "OK"),
        ("qEmucap,setinput,6b7030", "OK"),
    ]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());

    let ordinary = bridge.handle_request(Request::new(81, "set_input", json!({"buttons": ["0"]})));
    assert_eq!(ordinary.result.unwrap()["buttons"], json!(["0"]));

    let keypad = bridge.handle_request(Request::new(
        82,
        "set_input",
        json!({"buttons": ["0 (pad)"]}),
    ));
    assert_eq!(keypad.result.unwrap()["buttons"], json!(["kp0"]));
}

#[test]
fn status_reports_only_callable_canonical_runtime_input_names() {
    let fake = FakeGdb::with(&[
        ("?", ""),
        ("qEmucap,mediastatus", "MEDIA:"),
        (
            "qEmucap,inputfields",
            "0,0 (pad),kp1,numpad2,backend diagnostic field",
        ),
        ("qEmucap,inputstatus", "0"),
        ("qEmucap,pointerstatus", "NONE"),
        ("qEmucap,frame", "12"),
    ]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(83, "status", json!({})));
    let available = response.result.unwrap()["input_buttons"]["available"].clone();
    assert_eq!(available, json!(["0", "kp0", "kp1", "kp2"]));

    let normalized = normalize_buttons(Some(&available)).unwrap();
    assert_eq!(normalized, ["0", "kp0", "kp1", "kp2"]);
}

#[test]
fn breakpoint_methods_set_list_clear_and_enrich_events() {
    let condition = "(pc >= 2000) && ((wpdata & FF) == 42)";
    let set_spec = format!("3|a0010|5|1|{condition}");
    let clear_spec = "wp|7";
    let regs = i386_regs_hex(&[("eip", 0x1234), ("cs", 0)]);
    let fake = FakeGdb::from_pairs(vec![
        ("?".into(), "S05".into()),
        (
            format!("qEmucap,setpoint,{}", hex::encode(set_spec.as_bytes())),
            "WP:7".into(),
        ),
        (
            format!("qEmucap,clearpoint,{}", hex::encode(clear_spec.as_bytes())),
            "OK".into(),
        ),
        (
            format!(
                "qEmucap,setpoint,{}",
                hex::encode("0|a0000|1|1|".as_bytes())
            ),
            "BP:2".into(),
        ),
        ("qEmucap,pollreset".into(), "NONE".into()),
        ("g".into(), regs),
        ("ma0000,2".into(), "aabb".into()),
    ])
    .with_nonblocking(&["T05hwbreak:00000a00;idx:2;"]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());

    let set = bridge.handle_request(Request::new(
        12,
        "set_breakpoint",
        json!({
            "kind": "read",
            "memory_type": "tvram",
            "start": "0x10",
            "end": "0x14",
            "pc_min": "0x2000",
            "value": "0x42"
        }),
    ));
    assert_eq!(set.result.unwrap()["id"], 1);

    let list = bridge.handle_request(Request::new(13, "list_breakpoints", json!({})));
    assert_eq!(
        list.result.unwrap()["breakpoints"],
        json!([{
            "id": 1,
            "kind": "read",
            "start": 0xA0010,
            "end": 0xA0014,
            "condition": condition,
        }])
    );

    let cleared = bridge.handle_request(Request::new(14, "clear_breakpoint", json!({"id": 1})));
    assert_eq!(cleared.result.unwrap()["cleared"], 1);

    let set_exec = bridge.handle_request(Request::new(
        15,
        "set_breakpoint",
        json!({"kind": "exec", "memory_type": "tvram", "start": 0, "snapshot": ["tvram:0:2"]}),
    ));
    assert_eq!(set_exec.result.unwrap()["id"], 2);
    bridge.frozen = false;

    let events = bridge.handle_request(Request::new(16, "poll_events", json!({})));
    let events = events.result.unwrap();
    assert_eq!(events["dropped"], 0);
    assert_eq!(
        events["events"][0],
        json!({
            "type": "breakpoint_hit",
            "signal": "05",
            "raw": "T05hwbreak:00000a00;idx:2;",
            "kind": "exec",
            "address": 0xA0000,
            "backend_id": 2,
            "id": 2,
            "breakpoint_id": 2,
            "regs": {
                "cpu.eax": 0, "cpu.ecx": 0, "cpu.edx": 0, "cpu.ebx": 0,
                "cpu.esp": 0, "cpu.ebp": 0, "cpu.esi": 0, "cpu.edi": 0,
                "cpu.eip": 0x1234, "cpu.eflags": 0, "cpu.cs": 0, "cpu.ss": 0,
                "cpu.ds": 0, "cpu.es": 0, "cpu.fs": 0, "cpu.gs": 0,
                "cpu.offset_pc": 0x1234, "cpu.pc": 0x1234,
            },
            "snapshot": [{"memory_type": "tvram", "address": 0, "hex": "aabb"}],
        })
    );
}

#[test]
fn breakpoint_budget_is_shared_with_watches_and_reclaimed_only_after_clear() {
    let mut replies = vec![("?".into(), "S05".into())];
    for i in 0..128 {
        replies.push((
            format!("qEmucap,setpoint,{}", hex::encode(format!("0|{i:x}|1|1|"))),
            format!("BP:{}", i + 1),
        ));
    }
    let clear = format!("qEmucap,clearpoint,{}", hex::encode("bp|1"));
    replies.push((clear.clone(), "E02".into()));
    replies.push((clear, "OK".into()));
    replies.push((
        format!("qEmucap,setpoint,{}", hex::encode("0|100|1|1|")),
        "BP:129".into(),
    ));
    let mut bridge = Bridge::new(FakeGdb::from_pairs(replies), GdbBridgeEnv::default());
    for i in 0..128 {
        assert_eq!(
            bridge.set_breakpoint(&json!({"start":i})).unwrap()["id"],
            i + 1
        );
    }
    let calls = bridge.gdb.calls.len();
    assert!(bridge
        .set_breakpoint(&json!({"start":256}))
        .unwrap_err()
        .to_string()
        .contains("128"));
    assert!(bridge
        .watch_register(&json!({}))
        .unwrap_err()
        .to_string()
        .contains("128"));
    assert_eq!(bridge.gdb.calls.len(), calls);
    assert_eq!(bridge.next_bp, 129);
    assert!(bridge.clear_breakpoint(&json!({"id":1})).is_err());
    assert_eq!(bridge.bps.len(), 128);
    bridge.clear_breakpoint(&json!({"id":1})).unwrap();
    assert_eq!(
        bridge.set_breakpoint(&json!({"start":256})).unwrap()["id"],
        129
    );
    assert_eq!(bridge.bps.len(), 128);
    assert!(bridge.gdb.replies.is_empty());
}

#[test]
fn breakpoint_id_exhaustion_precedes_pc98_native_mutation() {
    let mut bridge = Bridge::new(FakeGdb::with(&[("?", "S05")]), GdbBridgeEnv::default());
    let calls = bridge.gdb.calls.len();
    bridge.next_bp = u64::MAX;
    assert!(bridge
        .set_breakpoint(&json!({"start":0}))
        .unwrap_err()
        .to_string()
        .contains("id space exhausted"));
    assert!(bridge
        .watch_register(&json!({}))
        .unwrap_err()
        .to_string()
        .contains("id space exhausted"));
    assert_eq!(bridge.gdb.calls.len(), calls);
    assert!(bridge.bps.is_empty());
}

#[test]
fn set_breakpoint_rejects_out_of_range_region_offset() {
    // tvram is 0x4000; without the bound, region.base + start lands past the region and MAME's
    // setpoint may silently accept an address that can never fire. Reject before arming.
    let fake = FakeGdb::with(&[("?", "S05")]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    let r = bridge.handle_request(Request::new(
        1,
        "set_breakpoint",
        json!({"kind": "exec", "memory_type": "tvram", "start": "0x5000"}),
    ));
    assert!(!r.ok);
    let err = r.error.unwrap();
    assert_eq!(err.kind, "bad_params");
    assert!(
        err.message.contains("out of range") && err.message.contains("tvram"),
        "names the region and the out-of-range condition: {}",
        err.message
    );
    // Nothing was armed on the emulator.
    assert!(!bridge.gdb.calls.iter().any(|c| c.contains("setpoint")));
}

#[test]
fn set_breakpoint_in_range_resolves_to_region_base_plus_offset() {
    // tvram base 0xA0000 + start 0x100 = 0xA0100; the setpoint spec carries the absolute address.
    let set_spec = format!("0|{:x}|1|1|", 0xA0000u64 + 0x100);
    let fake = FakeGdb::from_pairs(vec![
        ("?".into(), "S05".into()),
        (
            format!("qEmucap,setpoint,{}", hex::encode(set_spec.as_bytes())),
            "BP:9".into(),
        ),
    ]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    let r = bridge.handle_request(Request::new(
        1,
        "set_breakpoint",
        json!({"kind": "exec", "memory_type": "tvram", "start": "0x100"}),
    ));
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.result.unwrap()["id"], 1);
}

#[test]
fn watch_register_sets_regpoint_and_reports_value() {
    let spec = "1|(esp < 1000) || (esp > 2000)";
    let regs = i386_regs_hex(&[("esp", 0x3000), ("eip", 0x2222), ("cs", 0)]);
    let fake = FakeGdb::from_pairs(vec![
        ("?".into(), "S05".into()),
        (
            format!("qEmucap,setregpoint,{}", hex::encode(spec.as_bytes())),
            "RP:3".into(),
        ),
        ("qEmucap,pollreset".into(), "NONE".into()),
        ("g".into(), regs),
    ])
    .with_nonblocking(&["T05regwatch:00100000;idx:3;"]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());

    let set = bridge.handle_request(Request::new(
        17,
        "watch_register",
        json!({"register": "sp", "min": "0x1000", "max": "0x2000"}),
    ));
    assert_eq!(set.result.unwrap()["id"], 1);
    bridge.frozen = false;

    let events = bridge.handle_request(Request::new(18, "poll_events", json!({})));
    assert_eq!(
        events.result.unwrap()["events"][0],
        json!({
            "type": "register_break",
            "signal": "05",
            "raw": "T05regwatch:00100000;idx:3;",
            "pc": 0x1000,
            "address": 0x1000,
            "backend_id": 3,
            "id": 1,
            "breakpoint_id": 1,
            "register": "sp",
            "min": 0x1000,
            "max": 0x2000,
            "value": 0x3000,
            "regs": {
                "cpu.eax": 0, "cpu.ecx": 0, "cpu.edx": 0, "cpu.ebx": 0,
                "cpu.esp": 0x3000, "cpu.ebp": 0, "cpu.esi": 0, "cpu.edi": 0,
                "cpu.eip": 0x2222, "cpu.eflags": 0, "cpu.cs": 0, "cpu.ss": 0,
                "cpu.ds": 0, "cpu.es": 0, "cpu.fs": 0, "cpu.gs": 0,
                "cpu.offset_pc": 0x2222, "cpu.pc": 0x2222,
            },
        })
    );
}

#[test]
fn run_frames_sends_lua_command_with_scaled_timeout() {
    let fake = FakeGdb::with(&[
        ("?", "S05"),
        ("qEmucap,runframes,33303030", "OK"),
        ("qEmucap,frame", "42"),
    ]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(14, "run_frames", json!({"n": 3000})));
    let result = response.result.unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["frames"], 3000);
    assert_eq!(result["frame"], 42);
    assert_eq!(result["state"], "running");
    assert!(bridge
        .gdb
        .timeouts
        .iter()
        .any(|t| *t > Duration::from_secs(5)));
    assert_eq!(bridge.gdb.get_timeout().unwrap(), Duration::from_secs(5));
}

#[test]
fn run_frames_rejects_work_past_backend_deadline_before_mutation() {
    let fake = FakeGdb::with(&[("?", "S05")]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    let requested = bridge.max_sync_frame_count() + 1;
    let response = bridge.handle_request(Request::new(14, "run_frames", json!({"n": requested})));

    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "bad_params");
    assert_eq!(bridge.gdb.calls, vec!["?"]);
}

#[test]
fn press_buttons_reports_breakpoint_interruption_and_releases_operation() {
    let fake = FakeGdb::with(&[
        ("?", "S05"),
        (
            "qEmucap,press,31303a656e746572",
            "T05hwbreak:01000000;idx:2;",
        ),
        ("qEmucap,frame", "77"),
    ]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(
        15,
        "press_buttons",
        json!({"buttons":["start"],"frames":10}),
    ));
    let result = response.result.unwrap();
    assert_eq!(result["status"], "interrupted");
    assert_eq!(result["reason"], "breakpoint");
    assert_eq!(result["raw"], "T05hwbreak:01000000;idx:2;");
    assert_eq!(result["buttons"], json!(["enter"]));
    assert_eq!(result["frames"], 10);
    assert_eq!(result["frame"], 77);
}

#[test]
fn input_rejects_nonzero_port_and_oversized_pulse_before_mutation() {
    for (method, params) in [
        ("set_input", json!({"port": 1, "buttons": ["start"]})),
        (
            "press_buttons",
            json!({"port": 1, "buttons": ["start"], "frames": 1}),
        ),
        (
            "press_buttons",
            json!({
                "buttons": ["start"],
                "frames": MAX_SYNC_TIMED_INPUT_FRAMES + 1
            }),
        ),
    ] {
        let fake = FakeGdb::with(&[("?", "S05")]);
        let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
        let response = bridge.handle_request(Request::new(19, method, params));
        assert!(!response.ok, "{method} must reject before mutation");
        assert_eq!(response.error.unwrap().kind, "bad_params");
        assert_eq!(bridge.gdb.calls, ["?"]);
    }
}

#[test]
fn relative_pointer_move_advances_exact_window_and_returns_frozen() {
    let fake = FakeGdb::with(&[
        ("?", "S05"),
        ("qEmucap,pointerstatus", "RELATIVE"),
        ("qEmucap,pointermove,333a2d353a37", "OK"),
        ("qEmucap,frame", "42"),
    ]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(
        20,
        "move_pointer",
        json!({"dx": -5, "dy": 7, "frames": 3}),
    ));
    assert!(response.ok, "{:?}", response.error);
    assert_eq!(
        response.result.unwrap(),
        json!({
            "status": "completed",
            "dx": -5,
            "dy": 7,
            "frames": 3,
            "frame": 42,
            "state": "frozen",
        })
    );
    assert!(bridge.frozen);
}

#[test]
fn relative_pointer_move_is_not_advertised_without_patched_mame_api() {
    let fake = FakeGdb::with(&[
        ("?", "S05"),
        ("qEmucap,mediastatus", "MEDIA:"),
        ("qEmucap,pointerstatus", "NONE"),
    ]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(20, "hello", json!({})));
    let methods = response.result.unwrap()["methods"]
        .as_array()
        .unwrap()
        .clone();
    assert!(!methods.iter().any(|method| method == "move_pointer"));
}

#[test]
fn relative_pointer_move_advertises_patched_capability_and_constraints() {
    let fake = FakeGdb::with(&[
        ("?", "S05"),
        ("qEmucap,mediastatus", "MEDIA:"),
        ("qEmucap,pointerstatus", "RELATIVE"),
    ]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(20, "hello", json!({})));
    let result = response.result.unwrap();
    assert!(result["methods"]
        .as_array()
        .unwrap()
        .iter()
        .any(|method| method == "move_pointer"));
    assert_eq!(result["capability_notes"]["relative_pointer"], true);
    assert!(result["contracts"]["active_exceptions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|id| id == "pc98.pointer-relative.constraints"));
}

#[test]
fn relative_pointer_move_rejects_port_delta_and_frame_bounds_before_motion() {
    for params in [
        json!({"port": 1, "dx": 1, "dy": 1, "frames": 1}),
        json!({"dx": MAX_POINTER_DELTA + 1, "dy": 0, "frames": 1}),
        json!({"dx": 0, "dy": -MAX_POINTER_DELTA - 1, "frames": 1}),
        json!({"dx": 0, "dy": 0, "frames": 1}),
        json!({"dx": 1, "dy": 0, "frames": 0}),
        json!({"dx": 1, "dy": 0, "frames": MAX_SYNC_TIMED_INPUT_FRAMES + 1}),
    ] {
        let fake = FakeGdb::with(&[("?", "S05"), ("qEmucap,pointerstatus", "RELATIVE")]);
        let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
        let response = bridge.handle_request(Request::new(20, "move_pointer", params));
        assert!(!response.ok);
        assert_eq!(response.error.unwrap().kind, "bad_params");
        assert!(!bridge
            .gdb
            .calls
            .iter()
            .any(|call| call.starts_with("qEmucap,pointermove")));
    }
}

#[test]
fn status_reports_plugin_input_ownership() {
    let fake = FakeGdb::with(&[
        ("?", "S05"),
        ("qEmucap,mediastatus", "MEDIA:"),
        ("qEmucap,inputfields", "enter"),
        ("qEmucap,inputstatus", "-1"),
        ("qEmucap,pointerstatus", "NONE"),
        ("qEmucap,frame", "42"),
    ]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(20, "status", json!({})));
    let result = response.result.unwrap();
    let input = &result["input_override"];
    assert_eq!(input["observable"], true);
    assert_eq!(input["engaged"], true);
    assert_eq!(input["mode"], "persistent");
    assert_eq!(
        result["execution_limits"]["frame"]["max_count"],
        bridge.max_sync_frame_count()
    );
    assert_eq!(
        result["execution_limits"]["max_sync_operation_ms"],
        crate::live::temporal::MAX_SYNC_OPERATION_TIME.as_millis() as u64
    );
}

#[test]
fn step_frames_returns_interrupted_on_stop_reply() {
    let fake = FakeGdb::with(&[
        ("?", "S05"),
        ("qEmucap,framestep,3130", "T05hwbreak:01000000;idx:2;"),
        ("qEmucap,frame", "77"),
    ]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(15, "step", json!({"frames": 10})));
    let result = response.result.unwrap();
    assert_eq!(result["status"], "interrupted");
    assert_eq!(result["reason"], "breakpoint");
    assert_eq!(result["raw"], "T05hwbreak:01000000;idx:2;");
    assert_eq!(result["frame"], 77);
}

#[test]
fn step_frames_drains_immediate_stop_after_ok() {
    // The stop arrives *after* the framestep "OK" (a frame-target that coincides with a BP hit),
    // so drain_immediate_stops must pick it up as the result. Enqueued on the framestep send so
    // the new pre-command drain (which only sees stops buffered *before* the command) can't eat
    // it early.
    let fake = FakeGdb::with(&[
        ("?", "S05"),
        ("qEmucap,framestep,31", "OK"),
        ("qEmucap,frame", "9"),
    ])
    .enqueue_nonblocking_after("qEmucap,framestep,31", "S05");
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(16, "step", json!({"frames": 1})));
    let result = response.result.unwrap();
    assert_eq!(result["status"], "interrupted");
    assert_eq!(result["raw"], "S05");
    assert_eq!(result["frame"], 9);
}

#[test]
fn step_instructions_sends_gdb_single_step_count() {
    let fake = FakeGdb::with(&[("?", "S05"), ("s", "S05"), ("s", "S05"), ("s", "S05")]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    let response =
        bridge.handle_request(Request::new(17, "step_instructions", json!({"count": 3})));
    let result = response.result.unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["unit"], "instructions");
    assert_eq!(result["count"], 3);
    assert_eq!(
        bridge
            .gdb
            .calls
            .iter()
            .filter(|call| call.as_str() == "s")
            .count(),
        3
    );
}

#[test]
fn step_instructions_rejects_over_sync_cap_before_mutation() {
    let fake = FakeGdb::with(&[("?", "S05")]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(
        17,
        "step_instructions",
        json!({"count": crate::live::temporal::MAX_SYNC_ADVANCE_COUNT + 1}),
    ));

    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "bad_params");
    assert_eq!(bridge.gdb.calls, vec!["?"]);
}

struct DasmGdb;

impl GdbTransport for DasmGdb {
    fn send_with_timeout(
        &mut self,
        payload: &str,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.send(payload)
    }

    fn recv_reply_with_timeout(&mut self, budget: Duration) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.recv_reply()
    }

    fn recv_nonblocking_with_timeout(
        &mut self,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<Option<String>> {
        assert!(!budget.is_zero());
        self.recv_nonblocking()
    }

    fn send(&mut self, payload: &str) -> GdbResult<String> {
        if payload == "?" {
            return Ok("S05".into());
        }
        let prefix = "qEmucap,dasm,";
        if let Some(hex_spec) = payload.strip_prefix(prefix) {
            let bytes = hex::decode(hex_spec)
                .map_err(|_| GdbError::Emulator("bad dasm spec hex".into()))?;
            let spec = String::from_utf8(bytes)
                .map_err(|_| GdbError::Emulator("bad dasm spec utf8".into()))?;
            let mut parts = spec.split('|');
            let path = parts
                .next()
                .ok_or_else(|| GdbError::Emulator("missing dasm path".into()))?;
            let address = parts
                .next()
                .ok_or_else(|| GdbError::Emulator("missing dasm address".into()))?;
            let len = parts
                .next()
                .ok_or_else(|| GdbError::Emulator("missing dasm length".into()))?;
            assert_eq!(address, "1000");
            assert_eq!(len, "20");
            std::fs::write(
                path,
                "00001000: b8 34 12 mov ax,1234\n00001003: cd 18 int 18\n",
            )?;
            return Ok("OK".into());
        }
        Err(GdbError::Emulator(format!("unexpected call: {payload}")))
    }

    fn send_no_reply(&mut self, _payload: &str) -> GdbResult<()> {
        Ok(())
    }

    fn interrupt(&mut self) -> GdbResult<String> {
        Ok("S05".into())
    }
}

#[test]
fn disassemble_uses_lua_dasm_and_parses_instruction_rows() {
    let mut bridge = Bridge::new(DasmGdb, GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(
        19,
        "disassemble",
        json!({"address":"0x1000","count":2}),
    ));
    let result = response.result.unwrap();
    assert_eq!(
        result["instructions"],
        json!([
            {"addr": 0x1000, "text": "mov ax,1234", "bytes": "b83412"},
            {"addr": 0x1003, "text": "int 18", "bytes": "cd18"},
        ])
    );
}

#[derive(Default)]
struct TraceGdb {
    path: Option<PathBuf>,
    flushes: usize,
    stops: usize,
}

impl TraceGdb {
    fn write_trace(&self) -> GdbResult<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        std::fs::write(
            path,
            concat!(
                "00001000: e8 00 00 call 2000\n",
                "00002000: 90 nop\n",
                "00002001: c3 ret\n",
                "00001003: e8 00 00 call 3000\n",
            ),
        )?;
        Ok(())
    }
}

impl GdbTransport for TraceGdb {
    fn send_with_timeout(
        &mut self,
        payload: &str,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.send(payload)
    }

    fn recv_reply_with_timeout(&mut self, budget: Duration) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.recv_reply()
    }

    fn recv_nonblocking_with_timeout(
        &mut self,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<Option<String>> {
        assert!(!budget.is_zero());
        self.recv_nonblocking()
    }

    fn send(&mut self, payload: &str) -> GdbResult<String> {
        if payload == "?" {
            return Ok("S05".into());
        }
        let prefix = "qEmucap,tracestart,";
        if let Some(hex_path) = payload.strip_prefix(prefix) {
            let bytes = hex::decode(hex_path)
                .map_err(|_| GdbError::Emulator("bad trace path hex".into()))?;
            let path = String::from_utf8(bytes)
                .map_err(|_| GdbError::Emulator("bad trace path utf8".into()))?;
            self.path = Some(PathBuf::from(path));
            self.write_trace()?;
            return Ok("OK".into());
        }
        if payload == "qEmucap,traceflush" {
            self.flushes += 1;
            self.write_trace()?;
            return Ok("OK".into());
        }
        if payload == "qEmucap,tracestop" {
            self.stops += 1;
            return Ok("OK".into());
        }
        Err(GdbError::Emulator(format!("unexpected call: {payload}")))
    }

    fn send_no_reply(&mut self, _payload: &str) -> GdbResult<()> {
        Ok(())
    }

    fn interrupt(&mut self) -> GdbResult<String> {
        Ok("S05".into())
    }
}

#[test]
fn trace_methods_manage_lua_trace_file_and_parse_rows() {
    let mut bridge = Bridge::new(TraceGdb::default(), GdbBridgeEnv::default());
    let started = bridge.handle_request(Request::new(20, "set_trace", json!({"enabled": true})));
    let started = started.result.unwrap();
    assert_eq!(started["tracing"], true);
    assert!(started["path"]
        .as_str()
        .unwrap()
        .contains("emucap_pc98_trace_"));

    let trace = bridge.handle_request(Request::new(21, "get_trace", json!({"count": 2})));
    let trace = trace.result.unwrap();
    assert_eq!(trace["tracing"], true);
    assert_eq!(trace["total"], 4);
    assert_eq!(
        trace["trace"],
        json!([
            {"pc": 0x2001, "text": "ret", "raw": "00002001: c3 ret", "bytes": "c3"},
            {"pc": 0x1003, "text": "call 3000", "raw": "00001003: e8 00 00 call 3000", "bytes": "e80000"},
        ])
    );

    let stack = bridge.handle_request(Request::new(22, "call_stack", json!({})));
    let stack = stack.result.unwrap();
    assert_eq!(stack["call_stack"], json!([0x1003]));
    assert_eq!(stack["depth"], 1);
    assert_eq!(
        stack["frames"],
        json!([{"pc": 0x1003, "text": "call 3000"}])
    );

    let stopped = bridge.handle_request(Request::new(23, "set_trace", json!({"enabled": false})));
    assert_eq!(stopped.result.unwrap()["tracing"], false);
    assert_eq!(bridge.gdb.stops, 1);
}

#[test]
fn status_drains_nonblocking_stop_when_running() {
    let fake = FakeGdb::with(&[
        ("?", ""),
        ("qEmucap,mediastatus", "MEDIA:"),
        ("qEmucap,inputfields", "enter,esc,space,a,b"),
        ("qEmucap,inputstatus", "0"),
        ("qEmucap,pointerstatus", "NONE"),
        ("qEmucap,frame", "12"),
    ])
    .with_nonblocking(&["S05"]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    bridge.frozen = false;
    let response = bridge.handle_request(Request::new(18, "status", json!({})));
    let result = response.result.unwrap();
    assert_eq!(result["state"], "frozen");
    assert_eq!(
        result["input_buttons"]["available"],
        json!(["enter", "esc", "space", "a", "b"])
    );
}

#[test]
fn dump_memory_writes_regions_under_requested_directory() {
    let mut replies = vec![("?".to_string(), "S05".to_string())];
    for name in DUMP_REGION_NAMES {
        let region = memory_region(name).unwrap();
        let mut offset = 0usize;
        while offset < region.size as usize {
            let chunk = MAX_READ_CHUNK.min(region.size as usize - offset);
            replies.push((
                format!("m{:x},{:x}", region.base as usize + offset, chunk),
                "00".repeat(chunk),
            ));
            offset += chunk;
        }
    }
    let mut bridge = Bridge::new(FakeGdb::from_pairs(replies), GdbBridgeEnv::default());
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("dump");
    let response = bridge.handle_request(Request::new(
        12,
        "dump_memory",
        json!({"path": out.to_str().unwrap()}),
    ));
    assert_eq!(response.result.unwrap()["regions"], DUMP_REGION_NAMES.len());
    let regions: Value =
        serde_json::from_slice(&std::fs::read(out.join("regions.json")).unwrap()).unwrap();
    assert_eq!(regions.as_array().unwrap().len(), DUMP_REGION_NAMES.len());
    assert_eq!(
        std::fs::metadata(out.join("ram.bin")).unwrap().len(),
        memory_region("ram").unwrap().size as u64
    );
    assert_eq!(
        std::fs::metadata(out.join("tvram.bin")).unwrap().len(),
        memory_region("tvram").unwrap().size as u64
    );
}

#[test]
fn save_state_writes_python_compatible_zip_bundle() {
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("state.zip");
    let regs = i386_regs_hex(&[("eip", 0x8000), ("cs", 0x1234)]);
    let mut bridge = Bridge::new(StateSaveGdb::new(regs.clone()), GdbBridgeEnv::default());

    let response = bridge.handle_request(Request::new(
        24,
        "save_state",
        json!({"path": out.display().to_string()}),
    ));
    let result = response.result.unwrap();
    assert_eq!(result["format"], STATE_FORMAT);
    assert_eq!(
        result["save_items"],
        json!({"items": 1, "skipped": 0, "dir": SAVE_ITEMS_DIR})
    );
    assert!(result["bytes"].as_u64().unwrap() > 0);
    assert!(bridge.gdb.reads > 0);
    assert!(bridge.gdb.framebuffer_path.is_some());

    let file = File::open(&out).unwrap();
    let mut zip = ZipArchive::new(file).unwrap();
    assert!(zip.by_name(SAVE_ITEMS_MANIFEST).is_ok());
    assert!(zip.by_name(FRAMEBUFFER_MEMBER).is_ok());
    let manifest = read_state_manifest(&mut zip).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&out).unwrap().permissions().mode() & 0o077, 0);
    }
    assert_eq!(manifest["format"], STATE_FORMAT);
    assert_eq!(manifest["registers_hex"], regs);
    assert_eq!(manifest["framebuffer"]["width"], 2);
    assert_eq!(manifest["framebuffer"]["height"], 1);
    assert_eq!(
        manifest["regions"].as_array().unwrap().len(),
        DUMP_REGION_NAMES.len()
    );
}

#[test]
fn save_state_preserves_prior_save_on_mid_save_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("state.zip");
    // A pre-existing valid savestate with a distinct byte fingerprint. A mid-save failure must
    // leave it byte-for-byte intact — never truncated by an in-place File::create.
    let prior = b"PRIOR-VALID-SAVESTATE-BYTES".to_vec();
    std::fs::write(&out, &prior).unwrap();

    let regs = i386_regs_hex(&[("eip", 0x8000), ("cs", 0x1234)]);
    // Fail on the first region read (timeout mid-zip), after the staging file is created.
    let mut bridge = Bridge::new(
        StateSaveGdb::failing_at_read(regs, 1),
        GdbBridgeEnv::default(),
    );
    let response = bridge.handle_request(Request::new(
        60,
        "save_state",
        json!({"path": out.display().to_string()}),
    ));
    assert!(
        !response.ok,
        "a mid-save read failure must be reported as an error"
    );

    // The prior savestate survives byte-for-byte (not truncated, not overwritten).
    assert_eq!(
        std::fs::read(&out).unwrap(),
        prior,
        "the pre-existing savestate must survive a mid-save failure"
    );

    // The staging .partial temp is cleaned up, not left behind.
    let leftovers: Vec<String> = std::fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".partial"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "the staging .partial temp must be removed: {leftovers:?}"
    );
}

#[test]
fn run_frames_drains_pre_command_stale_stop() {
    // A buffered stop left after a prior resume() that hit a pause_on_hit BP sits ahead of the
    // frames command. Without a pre-command drain, drain_immediate_stops mis-consumes it as the
    // frames result → spurious interrupted+frozen. Draining it first routes it to the event queue
    // and the frames run completes normally (frozen stays false).
    let gdb = FakeGdb::from_pairs(vec![
        ("?".into(), "S05".into()),
        (
            format!("qEmucap,runframes,{}", hex::encode("3")),
            "OK".into(),
        ),
        ("qEmucap,frame".into(), "42".into()),
    ])
    .with_nonblocking(&["T05hwbreak:00100000;idx:2"]);
    let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(50, "run_frames", json!({"n": 3})));
    let result = response.result.unwrap();
    assert_eq!(
        result["status"], "completed",
        "the buffered stop must not be mis-consumed as the frames result"
    );
    assert_eq!(result["frames"], 3);
    assert_eq!(result["state"], "running");
    assert!(
        !bridge.frozen,
        "frozen must stay false after a completed run"
    );
    // The buffered stop was drained to the event queue, not returned as the frames result.
    assert_eq!(bridge.events.len(), 1);
    assert_eq!(bridge.events[0]["raw"], "T05hwbreak:00100000;idx:2");
}

#[test]
fn step_framestep_drains_pre_command_stale_stop() {
    let gdb = FakeGdb::from_pairs(vec![
        ("?".into(), "S05".into()),
        (
            format!("qEmucap,framestep,{}", hex::encode("2")),
            "OK".into(),
        ),
        ("qEmucap,frame".into(), "7".into()),
    ])
    .with_nonblocking(&["T05hwbreak:00200000;idx:3"]);
    let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(
        51,
        "step",
        json!({"frames": 2, "unit": "frames"}),
    ));
    let result = response.result.unwrap();
    assert_eq!(
        result["status"], "completed",
        "the buffered stop must not be mis-consumed as the framestep result"
    );
    assert_eq!(result["frames"], 2);
    // The buffered stop was drained to the event queue, not returned as the framestep result.
    assert_eq!(bridge.events.len(), 1);
    assert_eq!(bridge.events[0]["raw"], "T05hwbreak:00200000;idx:3");
}

#[test]
fn pause_preserves_real_bp_hit_buffered_before_interrupt() {
    // A pause_on_hit BP fired and its stop is buffered just before pause() injects an interrupt.
    // Pause must drain that real hit to the event queue before issuing its own interrupt.
    let regs = i386_regs_hex(&[("eip", 0x1234), ("cs", 0)]);
    let gdb = FakeGdb::from_pairs(vec![
        ("?".into(), "S05".into()),
        ("qEmucap,pollreset".into(), "NONE".into()),
        ("g".into(), regs),
    ])
    .with_nonblocking(&["T05hwbreak:00100000;idx:2"]);
    let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());
    bridge.frozen = false; // core running, so pause() actually injects an interrupt
    bridge.pause().unwrap();
    bridge.resume().unwrap();
    let response = bridge.handle_request(Request::new(80, "poll_events", json!({})));
    let events = response.result.unwrap()["events"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        events.len(),
        1,
        "the real BP hit must surface and the echo must not: {events:?}"
    );
    assert_eq!(events[0]["raw"], "T05hwbreak:00100000;idx:2");
    assert_eq!(events[0]["type"], "breakpoint_hit");
}

#[test]
fn load_state_restores_save_items_memory_and_registers() {
    // Loading a frozen PC-98 state must also rebuild the visible screen at that same
    // boundary. Requiring zero advanced frames prevents a hidden step from trading
    // debugger accuracy for a fresh image.
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state.zip");
    let regs = i386_regs_hex(&[("eip", 0x8000), ("cs", 0x1234)]);
    write_test_state(&state, &regs);
    let mut bridge = Bridge::new(StateLoadGdb::new(regs), GdbBridgeEnv::default());

    let response = bridge.handle_request(Request::new(
        25,
        "load_state",
        json!({"path": state.display().to_string()}),
    ));
    let result = response.result.unwrap();
    assert_eq!(result["format"], STATE_FORMAT);
    assert_eq!(result["regions"], 1);
    assert_eq!(result["save_items_restored"], 1);
    assert_eq!(result["restore_strategy"], "lua_register_load_hold");
    assert_eq!(result["post_restore_instruction_exact"], true);
    assert_eq!(result["visual_refresh"]["status"], "completed");
    assert_eq!(result["visual_refresh"]["frames_advanced"], 0);
    assert_eq!(
        result["visual_refresh"]["strategy"],
        "saved_presented_framebuffer"
    );
    assert_eq!(bridge.gdb.writes, vec!["Ma0000,2:aabb"]);
    assert_eq!(bridge.gdb.load_items_dirs.len(), 1);
    assert_eq!(bridge.gdb.loaded_framebuffers.len(), 1);
    assert_eq!(bridge.gdb.completed_state_loads, 1);
    assert_eq!(bridge.gdb.postload_health_checks, 1);
    assert_eq!(result["control_health"]["status"], "ready");
    assert_eq!(result["control_health"]["input_fields_rebound"], 73);
    assert_eq!(result["control_health"]["input_holds_reapplied"], 0);
    assert_eq!(result["media_boundary"]["current_mounts_preserved"], true);
    assert_eq!(result["media_boundary"]["snapshot_binds_media"], false);
}

#[test]
fn load_state_does_not_report_success_when_postload_control_is_unhealthy() {
    // A backend-local error after state callbacks must close load_state explicitly without
    // poisoning the connection. Otherwise the next input request sees a transport timeout and
    // turns one adapter exception into a lost control session.
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state.zip");
    let regs = i386_regs_hex(&[("eip", 0x8000), ("cs", 0x1234)]);
    write_test_state(&state, &regs);
    let mut gdb = StateLoadGdb::new(regs);
    gdb.postload_health_reply = "E1B".into();
    let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());

    let response = bridge.handle_request(Request::new(
        251,
        "load_state",
        json!({"path": state.display().to_string()}),
    ));
    let error = response.error.expect("load_state must fail explicitly");
    assert_eq!(error.kind, "emulator_error");
    assert!(error.message.contains("postloadhealth"), "{error:?}");
    assert!(!bridge.backend_terminal());
    assert_eq!(bridge.lua_cmd_reply("inputstatus", None).unwrap(), "0");
}

#[test]
fn load_state_rejects_an_implicit_mounted_media_change() {
    // External media is outside the PC-98 bundle. Loading may preserve the caller's current
    // mounts, but an emulator-side topology change must never be reported as that policy.
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state.zip");
    let regs = i386_regs_hex(&[("eip", 0x8000), ("cs", 0x1234)]);
    write_test_state(&state, &regs);
    let media = |path: &str| {
        format!(
            "MEDIA:{}|{}|0|0|1|0|{}",
            hex::encode("flop1"),
            hex::encode("floppydisk"),
            hex::encode(path)
        )
    };
    let mut gdb = StateLoadGdb::new(regs);
    gdb.media_status_replies = VecDeque::from([media("/tmp/a.hdm"), media("/tmp/b.hdm")]);
    let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());

    let response = bridge.handle_request(Request::new(
        252,
        "load_state",
        json!({"path": state.display().to_string()}),
    ));
    let error = response
        .error
        .expect("implicit mounted-media change must fail");
    assert_eq!(error.kind, "emulator_error");
    assert!(error.message.contains("changed mounted media"), "{error:?}");
    assert!(!bridge.backend_terminal());
}

#[test]
fn probe_restores_state_and_uses_lua_register_probe() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state.zip");
    let regs = i386_regs_hex(&[("eip", 0x8000), ("cs", 0x1234)]);
    write_test_state(&state, &regs);
    let mut bridge = Bridge::new(StateLoadGdb::new(regs.clone()), GdbBridgeEnv::default());

    let response = bridge.handle_request(Request::new(
        26,
        "probe",
        json!({
            "state": state.display().to_string(),
            "frame": 3,
            "memory_type": "tvram",
            "address": 0,
            "length": 2
        }),
    ));
    let result = response.result.unwrap();
    assert_eq!(result["status"], "completed");
    assert_eq!(result["requested_frames"], 3);
    assert_eq!(result["completed_frames"], 3);
    assert_eq!(result["state"], "frozen");
    assert_eq!(result["hex"], "cafe");
    assert_eq!(result["frame"], 3);
    assert_eq!(result["save_items_restored"], 1);
    assert_eq!(bridge.gdb.writes, vec!["Ma0000,2:aabb"]);
    assert_eq!(bridge.gdb.regprobe_specs, vec![format!("{regs}|3|a0000|2")]);
    assert_eq!(bridge.gdb.completed_state_loads, 1);
    assert_eq!(result["postload"]["status"], "completed");
}

#[test]
fn probe_rejects_unbounded_work_and_invalid_spans_before_guest_mutation() {
    let max_frames = {
        let bridge = Bridge::new(FakeGdb::default(), GdbBridgeEnv::default());
        bridge.max_sync_frame_count()
    };
    let ram_size = u64::from(memory_region("ram").unwrap().size);
    let cases = [
        json!({"frame": max_frames + 1, "memory_type":"ram", "address":0, "length":1}),
        json!({"frame": 0, "memory_type":"ram", "address":0, "length":0}),
        json!({"frame": 0, "memory_type":"ram", "address":0, "length":MAX_READ_CHUNK as u64 + 1}),
        json!({"frame": 0, "memory_type":"ram", "address":ram_size, "length":1}),
        json!({"frame": 0, "memory_type":"ram", "address":u64::MAX, "length":1}),
    ];

    for mut params in cases {
        params.as_object_mut().unwrap().insert(
            "state".into(),
            Value::String("/state-must-not-be-opened.zip".into()),
        );
        let mut bridge = Bridge::new(FakeGdb::default(), GdbBridgeEnv::default());
        bridge.gdb.calls.clear();
        bridge.gdb.no_reply.clear();
        bridge.gdb.interrupts = 0;
        let response = bridge.handle_request(Request::new(27, "probe", params));
        assert!(!response.ok);
        assert_eq!(response.error.unwrap().kind, "bad_params");
        assert!(bridge.gdb.calls.is_empty());
        assert!(bridge.gdb.no_reply.is_empty());
        assert_eq!(bridge.gdb.interrupts, 0);
    }
}

#[test]
fn get_state_decodes_i386_register_packet_and_segmented_pc() {
    let regs = i386_regs_hex(&[("eip", 0x8000), ("cs", 0x1234), ("esp", 0xAA55)]);
    let mut bridge = Bridge::new(
        FakeGdb::with(&[("?", "S05"), ("g", &regs)]),
        GdbBridgeEnv::default(),
    );
    let response = bridge.handle_request(Request::new(4, "get_state", json!({})));
    let state = &response.result.unwrap()["state"];
    assert_eq!(state["cpu.eip"], 0x8000);
    assert_eq!(state["cpu.esp"], 0xAA55);
    assert_eq!(state["cpu.pc"], 0x12340 + 0x8000);
}

#[test]
fn get_rom_info_hashes_content_path() {
    let tmp = tempfile::tempdir().unwrap();
    let disk = tmp.path().join("game.hdi");
    std::fs::write(&disk, b"pc98").unwrap();
    let env = GdbBridgeEnv {
        content: Some(disk.clone()),
        ..Default::default()
    };
    let mut bridge = Bridge::new(FakeGdb::with(&[("?", "S05")]), env);
    let response = bridge.handle_request(Request::new(5, "get_rom_info", json!({})));
    let result = response.result.unwrap();
    assert_eq!(result["name"], "game.hdi");
    assert_eq!(result["size"], 4);
    assert_eq!(result["media_type"], "hdi");
    assert_eq!(result["sha1"], sha1_file(&disk).unwrap());
}

#[test]
fn unknown_method_uses_protocol_unknown_method_kind() {
    let mut bridge = Bridge::new(FakeGdb::with(&[("?", "S05")]), GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(6, "not_a_method", json!({})));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "unknown_method");
}

struct SnapshotGdb;

impl GdbTransport for SnapshotGdb {
    fn send_with_timeout(
        &mut self,
        payload: &str,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.send(payload)
    }

    fn recv_reply_with_timeout(&mut self, budget: Duration) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.recv_reply()
    }

    fn recv_nonblocking_with_timeout(
        &mut self,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<Option<String>> {
        assert!(!budget.is_zero());
        self.recv_nonblocking()
    }

    fn send(&mut self, payload: &str) -> GdbResult<String> {
        if payload == "?" {
            return Ok("S05".into());
        }
        if payload == "qEmucap,frame" {
            return Ok("42".into());
        }
        let prefix = "qEmucap,snapshot,";
        if let Some(hex_path) = payload.strip_prefix(prefix) {
            let bytes = hex::decode(hex_path)
                .map_err(|_| GdbError::Emulator("bad snapshot path hex".into()))?;
            let path = String::from_utf8(bytes)
                .map_err(|_| GdbError::Emulator("bad snapshot path utf8".into()))?;
            std::fs::write(path, b"\x89PNG\r\n\x1a\nfake")?;
            return Ok("OK".into());
        }
        Err(GdbError::Emulator(format!("unexpected call: {payload}")))
    }

    fn send_no_reply(&mut self, _payload: &str) -> GdbResult<()> {
        Ok(())
    }

    fn interrupt(&mut self) -> GdbResult<String> {
        Ok("S05".into())
    }
}

#[test]
fn screenshot_returns_png_base64_from_lua_snapshot() {
    let mut bridge = Bridge::new(SnapshotGdb, GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(13, "screenshot", json!({})));
    let result = response.result.unwrap();
    assert_eq!(
        result["png_base64"],
        base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nfake")
    );
    assert_eq!(
        result["sha256"],
        hex::encode(Sha256::digest(b"\x89PNG\r\n\x1a\nfake"))
    );
    assert_eq!(result["byte_len"], 12);
    assert_eq!(result["state"], "frozen");
    assert_eq!(result["frame_before"], 42);
    assert_eq!(result["frame_after"], 42);
    assert_eq!(result["frame_stable"], true);
    assert_eq!(result["freshness"], "unverified");
    assert_eq!(result["frame_binding"], "unverified");
}

// P1: stale async stop이 데이터 명령의 응답 자리에 오배달돼도 send_cmd가 이벤트 큐로
// 걷어내고 진짜 응답을 이어 읽어 off-by-one 디싱크를 막는지 검증한다.
#[derive(Default)]
struct StaleStopGdb {
    stale: Option<String>,
    reply: String,
}

impl GdbTransport for StaleStopGdb {
    fn send_with_timeout(
        &mut self,
        payload: &str,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.send(payload)
    }

    fn recv_reply_with_timeout(&mut self, budget: Duration) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.recv_reply()
    }

    fn recv_nonblocking_with_timeout(
        &mut self,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<Option<String>> {
        assert!(!budget.is_zero());
        self.recv_nonblocking()
    }

    fn send(&mut self, payload: &str) -> GdbResult<String> {
        if payload == "?" {
            return Ok("S05".into());
        }
        Ok(self.stale.take().unwrap_or_else(|| self.reply.clone()))
    }

    fn recv_reply(&mut self) -> GdbResult<String> {
        Ok(self.reply.clone())
    }

    fn send_no_reply(&mut self, _payload: &str) -> GdbResult<()> {
        Ok(())
    }

    fn interrupt(&mut self) -> GdbResult<String> {
        Ok("S05".into())
    }
}

#[test]
fn send_cmd_demuxes_stale_async_stop_ahead_of_data_reply() {
    let gdb = StaleStopGdb {
        stale: Some("T05".into()),
        reply: "OK".into(),
    };
    let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());
    let resp = bridge
        .send_cmd("qEmucap,setinput,656e746572")
        .expect("send_cmd returns the real reply");
    assert_eq!(resp, "OK");
    assert_eq!(bridge.events.len(), 1);
    assert_eq!(bridge.events[0]["type"], "stop");
}

// F1: m 읽기(read_abs_hex → read_memory/dump_memory/save_state/find_pattern/probe/call_stack)가
// send_cmd demux를 경유해, 응답 앞에 낀 stale async stop을 이벤트 큐로 걷어내고 진짜 hex
// 응답을 반환하는지 검증한다. raw send면 stop이 hex 자리에 오배달돼 디코드 실패 + off-by-one.
struct StaleStopReadGdb {
    stale: Option<String>,
    hex: String,
    reads: Vec<String>,
}

impl GdbTransport for StaleStopReadGdb {
    fn send_with_timeout(
        &mut self,
        payload: &str,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.send(payload)
    }

    fn recv_reply_with_timeout(&mut self, budget: Duration) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.recv_reply()
    }

    fn recv_nonblocking_with_timeout(
        &mut self,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<Option<String>> {
        assert!(!budget.is_zero());
        self.recv_nonblocking()
    }

    fn send(&mut self, payload: &str) -> GdbResult<String> {
        if payload == "?" {
            return Ok("S05".into());
        }
        self.reads.push(payload.into());
        Ok(self.stale.take().unwrap_or_else(|| self.hex.clone()))
    }

    fn recv_reply(&mut self) -> GdbResult<String> {
        Ok(self.hex.clone())
    }

    fn send_no_reply(&mut self, _payload: &str) -> GdbResult<()> {
        Ok(())
    }

    fn interrupt(&mut self) -> GdbResult<String> {
        Ok("S05".into())
    }
}

#[test]
fn read_abs_hex_demuxes_stale_stop_ahead_of_memory_reply() {
    let gdb = StaleStopReadGdb {
        stale: Some("T05hwbreak:00100000;idx:1".into()),
        hex: "deadbeef".into(),
        reads: Vec::new(),
    };
    let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());
    let hex = bridge
        .read_abs_hex(0x1234, 4)
        .expect("read_abs_hex returns the real hex reply");
    assert_eq!(hex, "deadbeef");
    // stale stop이 hex 응답 자리에 오배달되지 않고 이벤트 큐로 걷혔다.
    assert_eq!(bridge.events.len(), 1);
    assert_eq!(bridge.events[0]["raw"], "T05hwbreak:00100000;idx:1");
    // 데이터 명령이 실제 m 읽기였는지(demux는 m 자체는 건드리지 않는다).
    assert!(
        bridge.gdb.reads.iter().any(|c| c.starts_with('m')),
        "issued an m read: {:?}",
        bridge.gdb.reads
    );
}

#[test]
fn send_cmd_drains_stale_ok_ahead_of_register_read() {
    // 트레이싱 중 runframes가 frame-target에 도달한 순간 BP도 히트하면, frame notifier의 완료 "OK"와
    // note_breakpoint의 BP stop이 하나의 runframes에 이중 응답한다. 브리지가 그중 하나를 소비하면 나머지
    // stale "OK"가 다음 데이터 명령(g=레지스터)의 응답 자리에 오배달돼 off-by-one desync된다
    // (get_state가 raw_register_bytes로 깨지고 이후 traceflush가 register 패킷을 받음). send_cmd는 데이터
    // 읽기 앞의 stale "OK"를 걷어내고 진짜 hex를 재읽기해야 한다.
    let gdb = StaleStopReadGdb {
        stale: Some("OK".into()),
        hex: "00ff0000160000008080".into(), // i386 레지스터 hex(축약)
        reads: Vec::new(),
    };
    let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());
    let resp = bridge.send_cmd_data("g").expect("g returns register hex");
    assert_eq!(
        resp, "00ff0000160000008080",
        "g는 stale OK가 아니라 레지스터 hex를 받아야(desync 없음)"
    );
}

#[test]
fn send_cmd_data_drains_stale_ok_ahead_of_frame_read() {
    // run_frames/step은 frames_op 직후 qEmucap,frame(current_frame)을 필수로 부른다. 이 경로도
    // send_cmd_data를 타야 stale bare "OK"가 frame 응답 자리에 오배달(→ 이후 g가 프레임 숫자를 레지스터로
    // 오소비)되는 것을 막는다. g/m 하드코딩이 아닌 명령-의도 기반이라 frame도 커버된다.
    let gdb = StaleStopReadGdb {
        stale: Some("OK".into()),
        hex: "2028".into(), // qEmucap,frame의 10진 프레임 번호
        reads: Vec::new(),
    };
    let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());
    let resp = bridge
        .send_cmd_data("qEmucap,frame")
        .expect("frame returns the decimal frame number");
    assert_eq!(
        resp, "2028",
        "frame은 stale OK가 아니라 프레임 번호를 받아야"
    );
}

#[test]
fn state_item_exchange_respects_an_expired_recording_deadline() {
    let gdb = StaleStopReadGdb {
        stale: None,
        hex: "OK|3|0".into(),
        reads: Vec::new(),
    };
    let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());
    bridge.recording_deadline = Some(std::time::Instant::now());
    let err = bridge
        .lua_data_cmd_reply("saveitems", Some("/tmp"))
        .unwrap_err();
    assert!(err.to_string().contains("deadline expired"), "{err}");
    assert!(bridge.gdb.reads.is_empty());
}

#[test]
fn send_cmd_data_keeps_ok_pipe_data_reply() {
    // 회귀 가드: saveitems/loaditems/regload은 성공 시 "OK|<data>"를 반환한다 — bare "OK"가 아니므로
    // send_cmd_data가 이를 stale로 오인해 드레인하면 안 된다(그러면 hang). "OK|..."는 그대로 반환.
    let gdb = StaleStopReadGdb {
        stale: None,
        hex: "OK|3|0".into(),
        reads: Vec::new(),
    };
    let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());
    let resp = bridge
        .send_cmd_data("qEmucap,saveitems,2f74")
        .expect("saveitems returns OK|data");
    assert_eq!(resp, "OK|3|0", "\"OK|...\"는 유효 데이터라 드레인 금지");
}

// F3: s(instruction step)는 응답 자체가 stop이라 send_cmd demux가 스킵된다. 스텝 직전에
// 버퍼의 stale async stop을 걷어내(note_stop) s의 응답 자리 오배달을 막고, 진짜 스텝 완료
// stop을 응답으로 받아(re-read) instruction step이 유지되는지 검증한다.
struct StepStaleGdb {
    buffered: VecDeque<String>,
    step_reply: String,
    steps: usize,
}

impl GdbTransport for StepStaleGdb {
    fn send_with_timeout(
        &mut self,
        payload: &str,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.send(payload)
    }

    fn recv_reply_with_timeout(&mut self, budget: Duration) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.recv_reply()
    }

    fn recv_nonblocking_with_timeout(
        &mut self,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<Option<String>> {
        assert!(!budget.is_zero());
        self.recv_nonblocking()
    }

    fn send(&mut self, payload: &str) -> GdbResult<String> {
        if payload == "?" {
            return Ok("S05".into());
        }
        if payload == "s" {
            self.steps += 1;
            return Ok(self.step_reply.clone());
        }
        Err(GdbError::Emulator(format!("unexpected call: {payload}")))
    }

    fn send_no_reply(&mut self, _payload: &str) -> GdbResult<()> {
        Ok(())
    }

    fn interrupt(&mut self) -> GdbResult<String> {
        Ok("S05".into())
    }

    fn recv_nonblocking(&mut self) -> GdbResult<Option<String>> {
        Ok(self.buffered.pop_front())
    }
}

#[test]
fn step_instruction_drains_pre_command_stale_stop() {
    let gdb = StepStaleGdb {
        buffered: VecDeque::from(vec!["T05hwbreak:00100000;idx:2".to_string()]),
        step_reply: "S05".into(),
        steps: 0,
    };
    let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());
    let response =
        bridge.handle_request(Request::new(40, "step_instructions", json!({"count": 1})));
    assert!(response.ok, "instruction step still completes");
    let result = response.result.unwrap();
    assert_eq!(result["unit"], "instructions");
    assert_eq!(result["count"], 1);
    // The stale stop is queued as an event instead of being mistaken for the step reply.
    assert_eq!(bridge.events.len(), 1);
    assert_eq!(bridge.events[0]["raw"], "T05hwbreak:00100000;idx:2");
    // The bridge executed one real step instead of treating the stale stop as completion.
    assert_eq!(bridge.gdb.steps, 1);
}

// An unavailable machine key must name both the rejected key and callable alternatives;
// a bare backend E08 is not an actionable public error.
#[test]
fn set_input_names_unavailable_button_and_lists_machine_fields() {
    let fake = FakeGdb::from_pairs(vec![
        ("?".into(), "S05".into()),
        (
            format!("qEmucap,setinput,{}", hex::encode("help")),
            "E08:help".into(),
        ),
        ("qEmucap,inputfields".into(), "a,b,enter,esc,space".into()),
    ]);
    let mut bridge = Bridge::new(fake, GdbBridgeEnv::default());
    let response =
        bridge.handle_request(Request::new(30, "set_input", json!({"buttons": ["help"]})));
    assert!(!response.ok);
    let msg = response.error.unwrap().message;
    assert!(msg.contains("help"), "names the unavailable button: {msg}");
    assert!(
        msg.contains("enter") && msg.contains("space"),
        "lists the machine-registered fields: {msg}"
    );
}

// P3: 트레이스 없이 정지 상태의 BP(EBP) 체인을 걸어 호출 스택을 복원하고, 어느 방법을
// 썼는지 method 필드로 알리는지 검증한다.
struct CallStackFpGdb {
    regs_hex: String,
    mem: BTreeMap<u64, u64>,
}

impl GdbTransport for CallStackFpGdb {
    fn send_with_timeout(
        &mut self,
        payload: &str,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.send(payload)
    }

    fn recv_reply_with_timeout(&mut self, budget: Duration) -> crate::gdb_rsp::GdbResult<String> {
        assert!(!budget.is_zero());
        self.recv_reply()
    }

    fn recv_nonblocking_with_timeout(
        &mut self,
        budget: Duration,
    ) -> crate::gdb_rsp::GdbResult<Option<String>> {
        assert!(!budget.is_zero());
        self.recv_nonblocking()
    }

    fn send(&mut self, payload: &str) -> GdbResult<String> {
        if payload == "?" {
            return Ok("S05".into());
        }
        if payload == "g" {
            return Ok(self.regs_hex.clone());
        }
        if let Some(rest) = payload.strip_prefix('m') {
            let (addr_hex, len_hex) = rest
                .split_once(',')
                .ok_or_else(|| GdbError::Emulator(format!("bad read: {payload}")))?;
            let addr = u64::from_str_radix(addr_hex, 16)
                .map_err(|_| GdbError::Emulator(format!("bad addr: {payload}")))?;
            let len = usize::from_str_radix(len_hex, 16)
                .map_err(|_| GdbError::Emulator(format!("bad len: {payload}")))?;
            let value = self.mem.get(&addr).copied().unwrap_or(0);
            return Ok(hex::encode(&value.to_le_bytes()[..len]));
        }
        Err(GdbError::Emulator(format!("unexpected call: {payload}")))
    }

    fn send_no_reply(&mut self, _payload: &str) -> GdbResult<()> {
        Ok(())
    }

    fn interrupt(&mut self) -> GdbResult<String> {
        Ok("S05".into())
    }
}

#[test]
fn call_stack_walks_frame_pointer_chain_without_trace() {
    // eip를 16비트를 넘겨 protected32(포인터 4바이트, 평면 SS)로 판정되게 한다.
    let regs = i386_regs_hex(&[("eip", 0x0010_0000), ("ebp", 0x1000), ("esp", 0x0FF0)]);
    let mem = BTreeMap::from([
        (0x1000u64, 0x1100u64), // saved_bp
        (0x1004u64, 0xAAAAu64), // ret addr, frame 1
        (0x1100u64, 0x0000u64), // saved_bp = 0 → 체인 종료
        (0x1104u64, 0xBBBBu64), // ret addr, frame 2
    ]);
    let mut bridge = Bridge::new(
        CallStackFpGdb {
            regs_hex: regs,
            mem,
        },
        GdbBridgeEnv::default(),
    );
    let response = bridge.handle_request(Request::new(31, "call_stack", json!({})));
    let result = response.result.unwrap();
    assert_eq!(result["method"], "frame_pointer");
    assert_eq!(result["call_stack"], json!([0xAAAA, 0xBBBB]));
    assert_eq!(result["depth"], 2);
}

#[test]
fn gdb_backend_and_stream_errors_keep_distinct_protocol_kinds() {
    let mut bridge = Bridge::new(FakeGdb::with(&[("?", "S05")]), GdbBridgeEnv::default());
    let response = bridge.handle_request(Request::new(32, "get_state", json!({})));
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().kind, "emulator_error");

    let stream_error = BridgeError::Gdb(GdbError::Io(std::io::Error::new(
        std::io::ErrorKind::ConnectionReset,
        "fake reset",
    )));
    assert_eq!(error_kind(&stream_error), "bridge_error");
}

#[test]
fn memory_only_load_and_probe_do_not_finalize_unrestored_devices() {
    for method in ["load_state", "probe"] {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("memory-only.zip");
        let regs = i386_regs_hex(&[("eip", 0x8000), ("cs", 0x1234)]);
        write_test_state_with_items(&state, &regs, false);
        let mut bridge = Bridge::new(StateLoadGdb::new(regs), GdbBridgeEnv::default());
        let params = if method == "load_state" {
            json!({"path": state})
        } else {
            json!({"state": state, "frame": 3, "memory_type": "tvram", "address": 0, "length": 2})
        };
        let response = bridge.handle_request(Request::new(1, method, params));
        let result = response
            .result
            .expect("memory/register restoration succeeds");
        assert_eq!(
            bridge.gdb.completed_state_loads, 0,
            "{method} changed unrestored devices"
        );
        assert!(bridge.gdb.load_items_dirs.is_empty());
        assert_eq!(bridge.gdb.writes, vec!["Ma0000,2:aabb"]);
        assert_eq!(result["postload"]["status"], "skipped");
        assert!(bridge.frozen);
    }
}

#[test]
fn failed_restore_phase_never_reaches_register_restore_or_probe_execution() {
    for method in ["load_state", "probe"] {
        for phase in ["qEmucap,loaditems,", "M", "qEmucap,finishload"] {
            let tmp = tempfile::tempdir().unwrap();
            let state = tmp.path().join("state.zip");
            let regs = i386_regs_hex(&[("eip", 0x8000)]);
            write_test_state(&state, &regs);
            let mut gdb = StateLoadGdb::new(regs);
            gdb.fail_at = Some(phase);
            let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());
            let params = if method == "load_state" {
                json!({"path": state})
            } else {
                json!({"state": state, "frame": 3, "memory_type": "tvram", "address": 0, "length": 2})
            };
            let response = bridge.handle_request(Request::new(1, method, params));
            assert!(response.error.is_some(), "{method} hid failure in {phase}");
            assert_eq!(bridge.gdb.completed_state_loads, 0);
            assert!(bridge.gdb.loaded_framebuffers.is_empty());
            assert!(bridge.gdb.regprobe_specs.is_empty());
            assert!(bridge.frozen);
        }
    }
}

#[test]
fn empty_device_payload_does_not_finalize_unrestored_devices() {
    for method in ["load_state", "probe"] {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state.zip");
        let regs = i386_regs_hex(&[("eip", 0x8000)]);
        write_test_state(&state, &regs);
        let mut gdb = StateLoadGdb::new(regs);
        gdb.restored_item_count = 0;
        let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());
        let params = if method == "load_state" {
            json!({"path": state})
        } else {
            json!({"state": state, "frame": 3, "memory_type": "tvram", "address": 0, "length": 2})
        };
        let result = bridge
            .handle_request(Request::new(1, method, params))
            .result
            .unwrap();
        assert_eq!(bridge.gdb.completed_state_loads, 0);
        assert_eq!(result["postload"]["status"], "skipped");
    }
}

#[path = "pc98_bridge/observation_tests.rs"]
mod observation;

#[test]
fn native_batch_rejection_publishes_no_partial_result() {
    let command = format!("qEmucap,peekbatch,{}", hex::encode("10:2,0:1"));
    for bad in [
        "OK|2@1.5|30|0102",
        "OK|2@1.5|30|0102,zz",
        "OK|2@1.5|30|0102,ff,00",
    ] {
        let mut bridge = Bridge::new(
            FakeGdb::from_pairs(vec![
                ("?".into(), "S05".into()),
                (command.clone(), bad.into()),
                (command.clone(), "OK|2@1.5|30|aabb,cc".into()),
            ]),
            GdbBridgeEnv::default(),
        );
        let params = json!({"ranges":[
            {"memory_type":"ram","address":16,"length":2},
            {"memory_type":"ram","address":0,"length":1}
        ]});
        let rejected =
            bridge.handle_request(Request::new(901, "read_memory_batch", params.clone()));
        assert!(!rejected.ok && rejected.result.is_none(), "{bad}");
        let next = bridge.handle_request(Request::new(902, "read_memory_batch", params));
        assert!(next.ok, "{:?}", next.error);
        let value = next.result.unwrap();
        assert_eq!(value["reads"][0]["hex"], "aabb");
        assert_eq!(value["reads"][1]["hex"], "cc");
        assert!(bridge.gdb.replies.is_empty());
    }
}

#[cfg(unix)]
#[test]
fn state_staging_directory_is_private_at_creation() {
    // Isolate umask changes from the parallel test runner, and ensure this test fails
    // for ambient-permission directory creation even on a restrictive host.
    const CHILD: &str = "EMUCAP_TEST_PC98_PRIVATE_STAGING";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "pc98_bridge::tests::state_staging_directory_is_private_at_creation",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    unsafe {
        libc::umask(0);
    }
    use std::os::unix::fs::PermissionsExt;
    let path = unique_temp_dir("emucap-private-test-").unwrap();
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
    fs::remove_dir(path).unwrap();
}

#[cfg(unix)]
#[test]
fn extracted_and_native_save_items_remain_private() {
    use std::os::unix::fs::PermissionsExt;

    let output = tempfile::tempdir().unwrap();
    let mut archive = save_items_archive(b"0|1|1|1|item.bin\n", &[("item.bin", &[7])]);
    let extracted = extract_save_items(
        &mut archive,
        &json!({"save_items":{"dir":SAVE_ITEMS_DIR}}),
        output.path(),
        false,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        fs::metadata(&extracted).unwrap().permissions().mode() & 0o077,
        0
    );
    assert_eq!(
        fs::metadata(extracted.join("item.bin"))
            .unwrap()
            .permissions()
            .mode()
            & 0o077,
        0
    );

    let native = unique_temp_dir("emucap-private-native-test-").unwrap();
    let nested = native.join("nested");
    fs::create_dir(&nested).unwrap();
    let item = nested.join("item.bin");
    fs::write(&item, b"native").unwrap();
    fs::set_permissions(&nested, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&item, fs::Permissions::from_mode(0o644)).unwrap();
    let members = save_item_members(&native).unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(
        fs::metadata(&nested).unwrap().permissions().mode() & 0o077,
        0
    );
    assert_eq!(fs::metadata(&item).unwrap().permissions().mode() & 0o077, 0);
    fs::remove_dir_all(native).unwrap();
}

#[test]
fn state_register_admission_precedes_all_emulator_calls() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("invalid.zip");
    let cases = vec![
        None,
        Some(Value::Null),
        Some(json!(7)),
        Some(json!("")),
        Some(json!("00".repeat(4))),
        Some(json!("0".repeat(120))),
        Some(json!("0".repeat(127))),
        Some(json!("0".repeat(129))),
        Some(json!("0".repeat(136))),
        Some(json!("z".repeat(128))),
        Some(json!("가".repeat(43))),
    ];
    for format in [STATE_FORMAT, LEGACY_STATE_FORMAT] {
        for regs in &cases {
            write_state_manifest_fixture(&path, regs.clone(), format, false);
            for method in ["load_state", "probe"] {
                if format == LEGACY_STATE_FORMAT
                    && method == "load_state"
                    && (regs.is_none() || regs.as_ref() == Some(&json!("")))
                {
                    continue;
                }
                let mut bridge =
                    Bridge::new(FakeGdb::with(&[("?", "S05")]), GdbBridgeEnv::default());
                bridge.gdb.calls.clear();
                bridge.gdb.interrupts = 0;
                let reply = bridge.handle_request(Request::new(
                    1,
                    method,
                    json!({
                        "path": path, "state": path, "frame": 0,
                        "memory_type": "tvram", "address": 0, "length": 2
                    }),
                ));
                assert!(!reply.ok, "{format} {method} {regs:?}");
                assert_eq!(reply.error.unwrap().kind, "bad_params");
                assert!(bridge.gdb.calls.is_empty());
                assert!(bridge.gdb.no_reply.is_empty());
                assert_eq!(bridge.gdb.interrupts, 0);
            }
        }
    }
}

#[test]
fn legacy_memory_only_restore_reports_non_exact_boundary() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("legacy.zip");
    for regs in [None, Some(json!(""))] {
        write_state_manifest_fixture(&path, regs, LEGACY_STATE_FORMAT, false);
        let mut bridge = Bridge::new(
            StateLoadGdb::new(i386_regs_hex(&[])),
            GdbBridgeEnv::default(),
        );
        let reply = bridge.handle_request(Request::new(1, "load_state", json!({"path": path})));
        assert!(reply.ok, "{:?}", reply.error);
        let result = reply.result.unwrap();
        assert_eq!(result["post_restore_instruction_exact"], false);
        assert_eq!(
            result["state_restore"]["post_restore_instruction_exact"],
            false
        );
    }
}

#[test]
fn register_restore_requires_full_matching_readback() {
    let target = i386_regs_hex(&[("eax", 0xaabb), ("eip", 0x123456)]);
    let mut replies = vec![
        String::new(),
        "00".into(),
        "z".repeat(128),
        format!("{target}00"),
        i386_regs_hex(&[("eax", 0xaabc), ("eip", 0x123456)]),
    ];
    replies.push(target.to_uppercase());
    for (index, observed) in replies.into_iter().enumerate() {
        let command = format!("qEmucap,regload,{}", hex::encode(&target));
        let gdb = FakeGdb::from_pairs(vec![
            ("?".into(), "S05".into()),
            (command, format!("OK|{observed}")),
        ]);
        let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());
        let result = bridge.restore_regs_after_state_load(&target);
        if index == 5 {
            assert_eq!(
                result.unwrap()["observed_register_packet_matches_target"],
                true
            );
        } else {
            assert!(result.is_err(), "{observed}");
        }
    }
}

#[test]
fn probe_reply_requires_complete_registers() {
    for response in [
        "HEX:cafe|FRAME:0".to_string(),
        "HEX:cafe|FRAME:0|REGS:00".into(),
        format!("HEX:cafe|FRAME:0|REGS:{}", "가".repeat(43)),
        format!("HEX:cafe|FRAME:0|REGS:{}", "z".repeat(128)),
    ] {
        assert!(parse_register_probe_response(&response).is_err());
    }
    let regs = i386_regs_hex(&[]);
    assert!(parse_register_probe_response(&format!("HEX:cafe|FRAME:0|REGS:{regs}")).is_ok());
}
#[test]
fn demultiplexing_flood_quarantines_stops_and_stale_ok() {
    for (packet, polling, delayed) in [
        ("S05", false, false),
        ("OK", false, false),
        ("S05", true, false),
        ("S05", false, true),
    ] {
        let gdb = crate::gdb_rsp::tests::DemuxFlood::new(packet, polling, delayed);
        let mut bridge = Bridge::new(gdb, GdbBridgeEnv::default());
        let result = if polling {
            bridge.drain_buffered_stops().map(|_| String::new())
        } else if packet == "OK" {
            bridge.send_cmd_data("g")
        } else {
            bridge.send_cmd("g")
        };
        assert!(result.is_err());
        assert!(bridge.backend_terminal());
        assert!(bridge.gdb.budgets.len() <= 1025);
        assert!(bridge.send_cmd("g").is_err());
    }
}
