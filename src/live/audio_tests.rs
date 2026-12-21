use super::*;
use crate::live::{
    link::{Capabilities, ProgressCallControl, ProgressObserver},
    reconnect::cancellation::OperationKey,
    temporal::CancellationCapability,
    tools::{record_audio_with_cancellation, ToolOutput},
};

struct Producer {
    caps: Capabilities,
    parent: Option<Value>,
    active: bool,
    cleaned: bool,
    fault: &'static str,
    cancellation: RequestCancellation,
}
impl Producer {
    fn new(fault: &'static str) -> Self {
        let mut caps = Capabilities::empty();
        caps.methods = vec!["capture_audio".into(), "step".into()];
        caps.identity.launch_id = Some("audio-runtime".into());
        caps.identity.session_token = Some("secret-must-not-be-published".into());
        caps.features.temporal_cancellation = Some(CancellationCapability {
            methods: vec!["step".into()],
            control_service_ms: 50,
            stop_host_ms: 5000,
        });
        Self {
            caps,
            parent: None,
            active: false,
            cleaned: false,
            fault,
            cancellation: Default::default(),
        }
    }
}
impl EmulatorLink for Producer {
    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }
    fn begin_temporal_control(&mut self, _: &OperationKey) -> Result<(), LinkError> {
        Ok(())
    }
    fn finish_temporal_control(
        &mut self,
        _: &OperationKey,
        verified: bool,
    ) -> Result<(), LinkError> {
        self.cleaned = verified;
        Ok(())
    }
    fn call_with_progress(
        &mut self,
        method: &str,
        params: Value,
        _: &mut ProgressObserver<'_>,
        _: &ProgressCallControl,
    ) -> Result<Value, LinkError> {
        self.call(method, params)
    }
    fn call(&mut self, method: &str, p: Value) -> Result<Value, LinkError> {
        if method == "begin_temporal_operation" {
            self.parent = Some(p["parent"].clone());
            return Ok(json!({"status":"admitted","parent":p["parent"]}));
        }
        assert_eq!(Some(&p["_temporal_owner"]), self.parent.as_ref());
        match method {
            "finish_temporal_operation" => {
                self.active = false;
                if self.fault == "cleanup" {
                    return Err(invalid("failed discard"));
                }
                Ok(
                    json!({"status":"completed","parent":p["parent"],"cleanup_verified":true,
                    "effects_started":true,"state":"frozen","released_ports":[]}),
                )
            }
            "status" | "pause" => Ok(json!({"state":"frozen"})),
            "get_rom_info" => Ok(json!({"sha1":"fixture"})),
            "step" => {
                if self.fault == "cancel" {
                    self.cancellation.cancel();
                }
                if self.fault == "generation" {
                    self.caps.identity.launch_id = Some("other".into());
                }
                let interrupted = self.fault == "interrupt" || self.fault == "cancel";
                Ok(
                    json!({"status":if interrupted{"interrupted"}else{"completed"},"state":"frozen",
                    "unit":"frames","reason":"breakpoint","count":if interrupted{0}else{p["frames"].as_u64().unwrap()}}),
                )
            }
            "capture_audio" => {
                if p["action"] == "begin" {
                    self.active = true;
                }
                assert!(self.active);
                if self.fault == "begin" && p["action"] == "begin" {
                    return Err(invalid("lost begin"));
                }
                let begin = p["action"] == "begin";
                let outcome = if begin {
                    "active"
                } else if self.fault == "budget" {
                    "budget_exhausted"
                } else {
                    "stopped"
                };
                let mut r = json!({"outcome":outcome,"epoch":7,"start_cursor":10,"end_cursor":if begin{10}else{12},
                    "generation":1,"start_generation":1,"sample_rate":32000,"sample_frames":if begin{0}else{2}});
                if p["action"] == "read" {
                    r["hex"] = json!(if self.fault == "short" {
                        "0000"
                    } else {
                        "ffff341200000000"
                    });
                    if self.fault == "epoch" {
                        r["epoch"] = json!(8);
                    }
                    if self.fault == "changed" {
                        r["generation"] = json!(2);
                    }
                }
                Ok(r)
            }
            _ => panic!("unexpected {method}"),
        }
    }
}

#[test]
fn owned_audio_publishes_exact_pcm_after_cleanup() {
    for (fault, status) in [
        ("", "completed"),
        ("interrupt", "interrupted"),
        ("budget", "interrupted"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut producer = Producer::new(fault);
        let request = RecordAudioRequest {
            output_root: root.path().into(),
            frames: 1,
            max_sample_frames: 2,
        };
        let exports = crate::mcp_files::McpExportRoot::open(root.path()).unwrap();
        let output = exports.admit_existing_directory(root.path()).unwrap();
        let result = crate::live::tools::record_audio_into(
            &mut producer,
            &request,
            Default::default(),
            "test-owner",
            Some(output),
        )
        .unwrap();
        assert!(producer.cleaned && !producer.active);
        let ToolOutput::Json(result) = result else {
            panic!()
        };
        assert_eq!(result["status"], status);
        let path = PathBuf::from(result["output_path"].as_str().unwrap());
        let wav = fs::read(path.join("audio.wav")).unwrap();
        assert_eq!(&wav[44..], &[255, 255, 52, 18, 0, 0, 0, 0]);
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 8);
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 32000);
        let manifest = fs::read_to_string(path.join("manifest.json")).unwrap();
        assert!(!manifest.contains("secret-must-not-be-published"));
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }
}

#[test]
fn failed_capture_never_publishes_and_keeps_cleanup_authority() {
    for fault in [
        "begin",
        "short",
        "changed",
        "epoch",
        "cleanup",
        "cancel",
        "generation",
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut producer = Producer::new(fault);
        let request = RecordAudioRequest {
            output_root: root.path().into(),
            frames: 1,
            max_sample_frames: 2,
        };
        let cancellation = producer.cancellation.clone();
        assert!(
            record_audio_with_cancellation(&mut producer, &request, cancellation, "test-owner")
                .is_err(),
            "{fault}"
        );
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0, "{fault}");
        if fault != "generation" {
            assert!(!producer.active, "{fault}");
        }
        assert_eq!(
            producer.cleaned,
            !matches!(fault, "cleanup" | "generation"),
            "{fault}"
        );
    }
}

#[test]
fn publication_failure_removes_staging_without_replacing_destination() {
    let root = tempfile::tempdir().unwrap();
    let request = RecordAudioRequest {
        output_root: root.path().into(),
        frames: 1,
        max_sample_frames: 2,
    };
    let staging = AudioStaging::prepare(&request, None).unwrap();
    fs::create_dir(&staging.destination).unwrap();
    fs::write(staging.destination.join("sentinel"), b"retained").unwrap();
    assert!(staging.publish(json!({"status":"completed"})).is_err());
    let entries: Vec<_> = fs::read_dir(root.path()).unwrap().collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        fs::read(entries[0].as_ref().unwrap().path().join("sentinel")).unwrap(),
        b"retained"
    );
}

#[cfg(unix)]
#[test]
fn audio_rechecks_the_admitted_directory_before_staging_publication_and_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("audio");
    let moved = root.path().join("previous");
    fs::create_dir(&path).unwrap();
    let exports = crate::mcp_files::McpExportRoot::open(root.path()).unwrap();
    let first = exports.admit_existing_directory(&path).unwrap();
    let second = exports.admit_existing_directory(&path).unwrap();
    let request = RecordAudioRequest {
        output_root: first.path().to_owned(),
        frames: 1,
        max_sample_frames: 2,
    };
    let staging = AudioStaging::prepare(&request, Some(first)).unwrap();
    fs::rename(&path, &moved).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(AudioStaging::prepare(&request, Some(second)).is_err());
    assert_eq!(fs::read_dir(&path).unwrap().count(), 0);

    // A later cleanup must leave the replacement directory alone.
    let replacement = staging.directory.clone();
    fs::create_dir(&replacement).unwrap();
    fs::write(replacement.join("keep"), b"unrelated").unwrap();
    assert!(staging.publish(json!({"status":"completed"})).is_err());
    assert_eq!(fs::read(replacement.join("keep")).unwrap(), b"unrelated");
    assert!(!replacement.join("manifest.json").exists());
}
