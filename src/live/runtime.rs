use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(all(unix, not(target_os = "linux")))]
use std::process::Command;

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};

mod lookup;
mod termination;
pub use termination::{
    GenerationTermination, ProcessTermination, TerminationRecord, TerminationState,
};

const SCHEMA_VERSION: u32 = 1;
pub const MAX_CAPSULE_FILE_BYTES: u64 = 128 * 1024;

pub(super) enum LinkEdit<T> {
    Publish(T),
    /// Return a local view without replacing the record on disk.
    Retain(T),
}

#[derive(Debug, Clone)]
pub struct RuntimeStore {
    root: PathBuf,
    #[cfg(test)]
    pub(crate) link_writes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(test)]
    pub(crate) capture_writes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[derive(Debug, Clone)]
pub struct PreparedGeneration {
    store: RuntimeStore,
    port: u16,
    launch_id: String,
    reclaim_token: String,
    expected_current_launch_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_identity: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CurrentManifest {
    pub schema_version: u32,
    pub launch_id: String,
    pub port: u16,
    pub adapter: String,
    pub system: String,
    pub content: String,
    /// Exact launch input identity when the entry file refers to other media files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_identity: Option<crate::content_identity::ContentIdentity>,
    /// Source bytes verified against a writable private mount before starting its emulator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_file_identity: Option<crate::bundle::recording_manifest::ContentIdentity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    pub emulator: ProcessIdentity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bridge: Option<ProcessIdentity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_profile: Option<ExecutionProfileIdentity>,
    /// Cartridge battery file the launcher placed before the first load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_input: Option<BatteryIdentity>,
    /// Private controller and broker generation bindings. Omitted from public projections.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broker_binding: Option<super::broker_link::BrokerBinding>,
    /// Committed only after the live adapter proves a frozen launch-entry boundary.
    #[serde(default)]
    pub start_frozen: bool,
    pub created_at_unix_ms: u64,
}

pub use crate::bundle::recording_manifest::{BatteryIdentity, ExecutionProfileIdentity};

#[derive(Debug, Clone)]
pub struct ManifestSpec {
    pub adapter: String,
    pub system: String,
    pub content: String,
    pub emulator_pid: u32,
    pub bridge_pid: Option<u32>,
    pub backend_endpoint: Option<String>,
    pub build: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProcessState {
    Alive,
    Exited,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LeaseRecord {
    /// Stable, one-way key for the control session. The raw runtime session id is never persisted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_session_key: Option<String>,
    pub holder: ProcessIdentity,
    pub acquired_at_unix_ms: u64,
    pub refreshed_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LeaseState {
    Held,
    Available,
    Occupied,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LeaseView {
    pub state: LeaseState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub holder_pid: Option<u32>,
}

impl LeaseView {
    pub fn unknown() -> Self {
        Self {
            state: LeaseState::Unknown,
            holder_pid: None,
        }
    }
}

impl Default for LeaseView {
    fn default() -> Self {
        Self::unknown()
    }
}

impl RuntimeStore {
    pub fn discover() -> io::Result<Self> {
        Ok(Self::new(crate::launch::emu_home_base()?.join("sessions")))
    }

    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            #[cfg(test)]
            link_writes: Default::default(),
            #[cfg(test)]
            capture_writes: Default::default(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn session_dir(&self, port: u16) -> PathBuf {
        self.root.join(port.to_string())
    }

    pub fn current_path(&self, port: u16) -> PathBuf {
        self.session_dir(port).join("current.json")
    }

    pub fn generation_dir(&self, port: u16, launch_id: &str) -> PathBuf {
        self.session_dir(port).join("generations").join(launch_id)
    }

    pub fn auth_path(&self, port: u16, launch_id: &str) -> PathBuf {
        self.generation_dir(port, launch_id).join("auth")
    }

    pub fn link_path(&self, port: u16, launch_id: &str) -> PathBuf {
        self.generation_dir(port, launch_id).join("link.json")
    }

    pub fn adapter_failure_path(&self, port: u16, launch_id: &str) -> PathBuf {
        self.generation_dir(port, launch_id)
            .join("adapter-failure.json")
    }

    pub fn termination_path(&self, port: u16, launch_id: &str) -> PathBuf {
        self.generation_dir(port, launch_id)
            .join("termination.json")
    }

    pub fn capture_path(&self, port: u16, launch_id: &str) -> PathBuf {
        self.generation_dir(port, launch_id).join("capture.json")
    }

    pub fn generation_capture_blocker(
        &self,
        port: u16,
        launch_id: &str,
    ) -> io::Result<Option<String>> {
        let capture: Option<super::capture_capsule::CaptureCapsule> =
            self.read_capture_json(port, launch_id)?;
        let Some(capture) = capture else {
            return Ok(None);
        };
        let Some(reason) = capture.generation_mutation_blocker() else {
            return Ok(None);
        };
        // Unverifiable callback cleanup blocks every further mutation while the exact generation
        // may still execute. Once every generation-owned process is provably gone, those hooks and
        // input overrides cannot survive, so replacement is safe without rewriting historical
        // terminal evidence into a cleanup claim it did not observe.
        let generation_terminated = self.read_current(port)?.is_some_and(|current| {
            current.launch_id == launch_id
                && current.process_state() == ProcessState::Exited
                && current
                    .bridge_process_state()
                    .is_none_or(|state| state == ProcessState::Exited)
        });
        Ok((!generation_terminated).then_some(reason))
    }

    pub fn compatibility_token_path(&self, port: u16) -> PathBuf {
        self.root
            .join("compatibility")
            .join(format!("session-token-{port}"))
    }

    pub fn broker_controller_token_path(&self, port: u16) -> PathBuf {
        self.root
            .join("compatibility")
            .join(format!("broker-controller-token-{port}"))
    }

    pub fn write_broker_controller_token(&self, port: u16, token: &str) -> io::Result<()> {
        self.write_private_token(&self.broker_controller_token_path(port), token)
    }

    pub fn read_broker_controller_token(&self, port: u16) -> io::Result<Option<String>> {
        Self::read_private_token(&self.broker_controller_token_path(port))
    }

    pub fn persisted_port_path(&self, identity: &str, base: u16) -> io::Result<PathBuf> {
        validate_compatibility_identity(identity)?;
        if base == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot persist an ephemeral base port",
            ));
        }
        Ok(self
            .root
            .join("compatibility")
            .join(format!("listener-port-{identity}-{base}")))
    }

    pub fn write_compatibility_token(&self, port: u16, token: &str) -> io::Result<()> {
        self.write_private_token(&self.compatibility_token_path(port), token)
    }

    fn prepare_private_file_parent(&self, path: &Path) -> io::Result<()> {
        let parent = path.parent().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "runtime file has no parent")
        })?;
        self.create_managed_dir(parent)
    }

    fn write_private_token(&self, path: &Path, token: &str) -> io::Result<()> {
        if token.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to write an empty runtime token",
            ));
        }
        validate_existing_private_file(path)?;
        self.prepare_private_file_parent(path)?;
        validate_existing_private_file(path)?;
        write_atomic_bytes(path, token.as_bytes())
    }

    pub fn read_compatibility_token(&self, port: u16) -> io::Result<Option<String>> {
        Self::read_private_token(&self.compatibility_token_path(port))
    }

    fn read_private_token(path: &Path) -> io::Result<Option<String>> {
        validate_existing_private_file(path)?;
        let Some(bytes) = read_bounded_if_exists(path)? else {
            return Ok(None);
        };
        let token = String::from_utf8(bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let token = token.trim();
        if token.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("empty runtime token file: {}", path.display()),
            ));
        }
        Ok(Some(token.to_string()))
    }

    pub fn write_persisted_port(&self, identity: &str, base: u16, port: u16) -> io::Result<()> {
        let path = self.persisted_port_path(identity, base)?;
        validate_existing_private_file(&path)?;
        self.prepare_private_file_parent(&path)?;
        validate_existing_private_file(&path)?;
        write_atomic_bytes(&path, port.to_string().as_bytes())
    }

    pub fn read_persisted_port(&self, identity: &str, base: u16) -> io::Result<Option<u16>> {
        let path = self.persisted_port_path(identity, base)?;
        validate_existing_private_file(&path)?;
        let Some(bytes) = read_bounded_if_exists(&path)? else {
            return Ok(None);
        };
        let text = String::from_utf8(bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        text.trim().parse::<u16>().map(Some).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "invalid persisted listener port in {}: {error}",
                    path.display()
                ),
            )
        })
    }

    pub fn prepare(&self, port: u16) -> io::Result<PreparedGeneration> {
        let expected_current_launch_id = self.read_current(port)?.map(|current| current.launch_id);
        let launch_id = format!(
            "launch-{}",
            ulid::Ulid::generate().to_string().to_lowercase()
        );
        let reclaim_token = format!(
            "reclaim-{}{}",
            ulid::Ulid::generate().to_string().to_lowercase(),
            ulid::Ulid::generate().to_string().to_lowercase()
        );
        let generation = self.generation_dir(port, &launch_id);
        self.create_managed_dir(&generation)?;
        write_atomic_bytes(&self.auth_path(port, &launch_id), reclaim_token.as_bytes())?;
        Ok(PreparedGeneration {
            store: self.clone(),
            port,
            launch_id,
            reclaim_token,
            expected_current_launch_id,
        })
    }

    pub fn read_current(&self, port: u16) -> io::Result<Option<CurrentManifest>> {
        let current: Option<CurrentManifest> = read_json_if_exists(&self.current_path(port))?;
        if let Some(current) = current.as_ref() {
            validate_launch_id(&current.launch_id)?;
            if current.schema_version != SCHEMA_VERSION || current.port != port {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "runtime current manifest schema/port mismatch",
                ));
            }
        }
        Ok(current)
    }

    pub fn read_auth(&self, port: u16, launch_id: &str) -> io::Result<Option<String>> {
        validate_launch_id(launch_id)?;
        let path = self.auth_path(port, launch_id);
        let Some(bytes) = read_bounded_if_exists(&path)? else {
            return Ok(None);
        };
        let token =
            String::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let token = token.trim();
        if token.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("empty runtime auth file: {}", path.display()),
            ));
        }
        Ok(Some(token.to_string()))
    }

    pub fn read_link_json<T: DeserializeOwned>(
        &self,
        port: u16,
        launch_id: &str,
    ) -> io::Result<Option<T>> {
        validate_launch_id(launch_id)?;
        read_json_if_exists(&self.link_path(port, launch_id))
    }

    pub fn update_link_json<T, F>(&self, port: u16, launch_id: &str, update: F) -> io::Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce(Option<T>) -> io::Result<T>,
    {
        self.edit_link_json(port, launch_id, |record| {
            update(record).map(LinkEdit::Publish)
        })
    }

    fn edit_link_json<T, F>(&self, port: u16, launch_id: &str, update: F) -> io::Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce(Option<T>) -> io::Result<LinkEdit<T>>,
    {
        validate_launch_id(launch_id)?;
        let generation = self.generation_dir(port, launch_id);
        self.create_managed_dir(&generation)?;
        self.with_link_lock(port, launch_id, || {
            let current = read_json_if_exists(&self.link_path(port, launch_id))?;
            let next = match update(current)? {
                LinkEdit::Retain(value) => return Ok(value),
                LinkEdit::Publish(value) => value,
            };
            write_atomic_json(&self.link_path(port, launch_id), &next)?;
            #[cfg(test)]
            self.link_writes
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(next)
        })
    }

    fn with_link_lock<T>(
        &self,
        port: u16,
        launch_id: &str,
        operation: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        let lock = open_private_lock(&self.generation_dir(port, launch_id).join(".link.lock"))?;
        lock_with_deadline(&lock, std::time::Duration::from_millis(250))?;
        let result = operation();
        let _ = fs2::FileExt::unlock(&lock);
        result
    }

    /// A child of an admitted operation checks the same generation and link locks as a
    /// lease transition. An unchanged owner needs no publication before each wire request.
    pub(super) fn read_current_link_json<T: DeserializeOwned>(
        &self,
        port: u16,
        launch_id: &str,
    ) -> io::Result<Option<T>> {
        self.with_current_generation(port, launch_id, || {
            self.with_link_lock(port, launch_id, || self.read_link_json(port, launch_id))
        })
    }

    /// Decide whether to publish while both the current and link locks are held.
    pub(super) fn edit_current_link_json<T, F>(
        &self,
        port: u16,
        launch_id: &str,
        update: F,
    ) -> io::Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce(Option<T>) -> io::Result<LinkEdit<T>>,
    {
        self.with_current_generation(port, launch_id, || {
            self.edit_link_json(port, launch_id, update)
        })
    }

    /// Update the exact current generation's link record while holding the port's current writer
    /// lock. This is the ownership transition boundary used by lease acquisition: a generation
    /// replacement cannot race between checking `current.json` and publishing the new lease.
    pub fn update_current_link_json<T, F>(
        &self,
        port: u16,
        expected_launch_id: &str,
        update: F,
    ) -> io::Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce(Option<T>) -> io::Result<T>,
    {
        self.with_current_generation(port, expected_launch_id, || {
            self.update_link_json(port, expected_launch_id, update)
        })
    }

    fn with_current_generation<T>(
        &self,
        port: u16,
        expected_launch_id: &str,
        operation: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        validate_launch_id(expected_launch_id)?;
        let current_lock = self.session_dir(port).join(".current.lock");
        let lock = open_private_lock(&current_lock)?;
        lock_with_deadline(&lock, std::time::Duration::from_millis(250))?;
        let result = (|| {
            let current = self.read_current(port)?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "runtime current generation disappeared before lease acquisition",
                )
            })?;
            if current.launch_id != expected_launch_id {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "runtime current generation changed before lease acquisition",
                ));
            }
            operation()
        })();
        let _ = fs2::FileExt::unlock(&lock);
        result
    }

    pub fn read_capture_json<T: DeserializeOwned>(
        &self,
        port: u16,
        launch_id: &str,
    ) -> io::Result<Option<T>> {
        validate_launch_id(launch_id)?;
        read_json_if_exists(&self.capture_path(port, launch_id))
    }

    pub fn update_capture_json<T, F>(&self, port: u16, launch_id: &str, update: F) -> io::Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce(Option<T>) -> io::Result<T>,
    {
        validate_launch_id(launch_id)?;
        let generation = self.generation_dir(port, launch_id);
        self.create_managed_dir(&generation)?;
        let lock_path = generation.join(".capture.lock");
        let lock = open_private_lock(&lock_path)?;
        lock_with_deadline(&lock, std::time::Duration::from_millis(250))?;
        let result = (|| {
            let current = read_json_if_exists(&self.capture_path(port, launch_id))?;
            let next = update(current)?;
            write_atomic_json(&self.capture_path(port, launch_id), &next)?;
            #[cfg(test)]
            self.capture_writes
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(next)
        })();
        let _ = fs2::FileExt::unlock(&lock);
        result
    }

    pub fn read_adapter_failure(
        &self,
        port: u16,
        launch_id: &str,
    ) -> io::Result<Option<serde_json::Value>> {
        validate_launch_id(launch_id)?;
        read_json_if_exists(&self.adapter_failure_path(port, launch_id))
    }

    pub fn live_current_with_auth(
        &self,
        port: u16,
    ) -> io::Result<Option<(CurrentManifest, String)>> {
        let Some(current) = self.read_current(port)? else {
            return Ok(None);
        };
        if current.broker_binding.is_some() || current.process_state() != ProcessState::Alive {
            return Ok(None);
        }
        let Some(token) = self.read_auth(port, &current.launch_id)? else {
            return Ok(None);
        };
        Ok(Some((current, token)))
    }

    fn cleanup_other_generations(&self, port: u16, keep: &str) -> io::Result<()> {
        validate_launch_id(keep)?;
        let generations = self.session_dir(port).join("generations");
        let entries = match fs::read_dir(&generations) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            if entry.file_name() != keep {
                remove_path(&entry.path())?;
            }
        }
        Ok(())
    }

    pub(crate) fn create_managed_dir(&self, path: &Path) -> io::Result<()> {
        if !path.starts_with(&self.root) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "runtime managed path escapes store root",
            ));
        }
        create_private_dir(&self.root)?;
        reject_symlink(&self.root)?;
        let relative = path.strip_prefix(&self.root).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "runtime path is outside store root",
            )
        })?;
        let mut current = self.root.clone();
        for component in relative.components() {
            use std::path::Component;
            let Component::Normal(component) = component else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "runtime managed path contains a non-normal component",
                ));
            };
            current.push(component);
            match fs::symlink_metadata(&current) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("runtime managed path is a symlink: {}", current.display()),
                    ));
                }
                Ok(metadata) if !metadata.is_dir() => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "runtime managed path is not a directory: {}",
                            current.display()
                        ),
                    ));
                }
                Ok(_) => crate::private_fs::verify_private_dir(&current)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    create_private_dir(&current)?;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

impl PreparedGeneration {
    pub fn launch_id(&self) -> &str {
        &self.launch_id
    }

    pub fn reclaim_token(&self) -> &str {
        &self.reclaim_token
    }

    pub fn adapter_failure_path(&self) -> PathBuf {
        self.store.adapter_failure_path(self.port, &self.launch_id)
    }

    pub fn generation_dir(&self) -> PathBuf {
        self.store.generation_dir(self.port, &self.launch_id)
    }

    pub fn manifest(&self, spec: ManifestSpec) -> CurrentManifest {
        CurrentManifest {
            schema_version: SCHEMA_VERSION,
            launch_id: self.launch_id.clone(),
            port: self.port,
            adapter: spec.adapter,
            system: spec.system,
            content: spec.content,
            content_identity: None,
            initial_file_identity: None,
            build: spec.build,
            emulator: capture_process(spec.emulator_pid),
            bridge: spec.bridge_pid.map(capture_process),
            backend_endpoint: spec.backend_endpoint,
            execution_profile: None,
            battery_input: None,
            broker_binding: None,
            start_frozen: false,
            created_at_unix_ms: now_unix_ms(),
        }
    }

    pub fn commit(&self, manifest: &CurrentManifest) -> io::Result<()> {
        validate_launch_id(&manifest.launch_id)?;
        if manifest.launch_id != self.launch_id || manifest.port != self.port {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "runtime manifest does not match prepared generation",
            ));
        }
        let current_lock = self.store.session_dir(self.port).join(".current.lock");
        let lock = open_private_lock(&current_lock)?;
        lock_with_deadline(&lock, std::time::Duration::from_millis(250))?;
        let result = (|| {
            let observed_current = self
                .store
                .read_current(self.port)?
                .map(|current| current.launch_id);
            if observed_current != self.expected_current_launch_id {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "runtime current generation changed after launch preparation",
                ));
            }
            if let Some(previous_launch_id) = self.expected_current_launch_id.as_deref() {
                if let Some(reason) = self
                    .store
                    .generation_capture_blocker(self.port, previous_launch_id)?
                {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        format!(
                            "runtime generation is blocked by recording capture safety: {reason}"
                        ),
                    ));
                }
            }
            write_atomic_json(&self.store.current_path(self.port), manifest)?;
            let _ = self
                .store
                .cleanup_other_generations(self.port, &self.launch_id);
            Ok(())
        })();
        let _ = fs2::FileExt::unlock(&lock);
        result
    }

    pub fn abort(&self) -> io::Result<()> {
        if self
            .store
            .read_current(self.port)?
            .is_some_and(|m| m.launch_id == self.launch_id)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot abort the current runtime generation",
            ));
        }
        remove_path(&self.store.generation_dir(self.port, &self.launch_id))
    }
}

impl CurrentManifest {
    pub fn process_state(&self) -> ProcessState {
        process_state(&self.emulator)
    }

    pub fn bridge_process_state(&self) -> Option<ProcessState> {
        self.bridge.as_ref().map(process_state)
    }

    pub fn public_value(&self) -> serde_json::Value {
        self.public_value_with_lease(&LeaseView::unknown())
    }

    pub fn public_value_with_lease(&self, lease: &LeaseView) -> serde_json::Value {
        let emulator_state = self.process_state();
        let bridge_state = self.bridge_process_state();
        let mut value = serde_json::json!({
            "launch_id": self.launch_id,
            "port": self.port,
            "adapter": self.adapter,
            "system": self.system,
            "content": self.content,
            "build": self.build,
            "process_state": emulator_state,
            "emulator_pid": self.emulator.pid,
            "bridge_pid": self.bridge.as_ref().map(|p| p.pid),
            "bridge_process_state": bridge_state,
            "backend_endpoint": self.backend_endpoint,
            "execution_profile": self.execution_profile,
            "battery_input": self.battery_input,
            "start_frozen": self.start_frozen,
            "lease": lease,
            "next_safe_action": next_safe_action(emulator_state, bridge_state, lease.state),
        });
        if let Some(identity) = &self.content_identity {
            value["content_identity"] = identity.summary_value();
            value["content_identity_binding"] = serde_json::json!("prelaunch");
        }
        value
    }
}

fn next_safe_action(
    emulator_state: ProcessState,
    bridge_state: Option<ProcessState>,
    lease_state: LeaseState,
) -> &'static str {
    if lease_state == LeaseState::Occupied {
        return "coordinate_with_current_controller";
    }
    if emulator_state == ProcessState::Exited && lease_state == LeaseState::Unknown {
        return "inspect_lease_before_generation_transition";
    }
    match (emulator_state, bridge_state) {
        (ProcessState::Alive, Some(ProcessState::Exited)) => "recover_bridge_or_replace",
        (ProcessState::Alive, Some(ProcessState::Unknown)) => {
            "inspect_bridge_identity_before_recovery"
        }
        (ProcessState::Alive, _) => "reattach_or_inspect",
        (ProcessState::Exited, Some(ProcessState::Alive)) => "cleanup_owned_bridge_then_launch",
        (ProcessState::Exited, Some(ProcessState::Unknown)) => {
            "inspect_bridge_identity_before_launch"
        }
        (ProcessState::Exited, _) => "launch_allowed",
        (ProcessState::Unknown, _) => "inspect_process_identity_before_replace",
    }
}

pub fn capture_process(pid: u32) -> ProcessIdentity {
    ProcessIdentity {
        pid,
        start_identity: process_start_identity(pid),
    }
}

pub fn process_state(process: &ProcessIdentity) -> ProcessState {
    if !crate::launch::process_alive(process.pid) {
        return ProcessState::Exited;
    }
    let Some(expected) = process.start_identity.as_deref() else {
        return ProcessState::Unknown;
    };
    match process_start_identity_matches(process.pid, expected) {
        Some(true) => ProcessState::Alive,
        Some(false) => ProcessState::Exited,
        None => ProcessState::Unknown,
    }
}

fn process_start_identity_matches(pid: u32, expected: &str) -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        if !expected.starts_with("macos-bsdinfo:") {
            return legacy_macos_process_start_identity(pid).map(|actual| actual == expected);
        }
        // ESRCH also identifies an exited, unreaped child on macOS, even while
        // kill(pid, 0) succeeds. Other observation failures remain unknown.
        match macos_process_start_identity(pid) {
            Ok(Some(actual)) => Some(actual == expected),
            Ok(None) => Some(false),
            Err(_) => None,
        }
    }
    #[cfg(not(target_os = "macos"))]
    process_start_identity(pid).map(|actual| actual == expected)
}

#[cfg(target_os = "linux")]
fn process_start_identity(pid: u32) -> Option<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let close = stat.rfind(')')?;
    let start_ticks = stat[close + 1..].split_whitespace().nth(19)?;
    let boot_id = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(format!("{}:{start_ticks}", boot_id.trim()))
}

#[cfg(target_os = "macos")]
fn process_start_identity(pid: u32) -> Option<String> {
    macos_process_start_identity(pid).ok().flatten()
}

#[cfg(target_os = "macos")]
fn macos_process_info(pid: u32) -> io::Result<Option<libc::proc_bsdinfo>> {
    let pid = libc::pid_t::try_from(pid)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "pid outside platform range"))?;
    let size = std::mem::size_of::<libc::proc_bsdinfo>();
    let buffer_size = libc::c_int::try_from(size).expect("proc_bsdinfo fits c_int");
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            buffer_size,
        )
    };
    if read != buffer_size {
        let error = io::Error::last_os_error();
        return if read == 0 && error.raw_os_error() == Some(libc::ESRCH) {
            Ok(None)
        } else if read == 0 {
            Err(error)
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "incomplete proc_bsdinfo",
            ))
        };
    }
    let info = unsafe { info.assume_init() };
    if info.pbi_pid != pid as u32 || info.pbi_start_tvsec == 0 || info.pbi_start_tvusec >= 1_000_000
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid process start identity",
        ));
    }
    Ok(Some(info))
}

#[cfg(target_os = "macos")]
fn macos_process_start_identity(pid: u32) -> io::Result<Option<String>> {
    Ok(macos_process_info(pid)?.map(|info| {
        format!(
            "macos-bsdinfo:{}:{:06}",
            info.pbi_start_tvsec, info.pbi_start_tvusec
        )
    }))
}

/// The flag permits more observation time. The process may still own resources.
#[cfg(target_os = "macos")]
pub(crate) fn macos_exit_in_progress(pid: u32) -> bool {
    const PROC_FLAG_INEXIT: u32 = 4; // sys/proc_info.h
    matches!(macos_process_info(pid), Ok(Some(info)) if info.pbi_flags & PROC_FLAG_INEXIT != 0)
}

#[cfg(target_os = "macos")]
fn legacy_macos_process_start_identity(pid: u32) -> Option<String> {
    let output = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn process_start_identity(pid: u32) -> Option<String> {
    let output = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

#[cfg(windows)]
fn process_start_identity(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut created = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exited = created;
    let mut kernel = created;
    let mut user = created;
    let ok = unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) };
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        None
    } else {
        let ticks = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        Some(format!("windows-filetime:{ticks}"))
    }
}

#[cfg(not(any(unix, windows)))]
fn process_start_identity(_pid: u32) -> Option<String> {
    None
}

pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Stable opaque control-session key. The selected environment value is hashed before it reaches
/// disk so capsule files never expose product-specific raw session ids.
pub fn control_session_key() -> Option<String> {
    for key in [
        "EMUCAP_SESSION_ID",
        "CODEX_THREAD_ID",
        "CLAUDE_CODE_SESSION_ID",
        "CLAUDE_SESSION_ID",
    ] {
        if let Ok(value) = std::env::var(key) {
            let value = value.trim();
            if !value.is_empty() {
                let mut digest = Sha256::new();
                digest.update(b"emucap-control-session-v1\0");
                digest.update(value.as_bytes());
                let hex = hex::encode(digest.finalize());
                return Some(format!("control-{}", &hex[..24]));
            }
        }
    }
    None
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    crate::private_fs::ensure_private_dir(path)
}

fn validate_compatibility_identity(identity: &str) -> io::Result<()> {
    if identity.is_empty()
        || identity.len() > 128
        || !identity
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid compatibility session identity",
        ));
    }
    Ok(())
}

fn validate_existing_private_file(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("refusing symlink runtime file: {}", path.display()),
        ));
    }
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("runtime path is not a regular file: {}", path.display()),
        ));
    }
    crate::private_fs::verify_private_file(path)
}

pub(crate) fn write_atomic_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let bytes =
        serde_json::to_vec(value).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_atomic_bytes(path, &bytes)
}

fn write_atomic_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_CAPSULE_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("runtime capsule file exceeds {MAX_CAPSULE_FILE_BYTES} bytes"),
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "runtime path has no parent"))?;
    create_private_dir(parent)?;
    crate::private_fs::write_private_file(path, bytes)?;
    sync_parent(parent)
}

fn open_private_lock(path: &Path) -> io::Result<File> {
    reject_symlink(path)?;
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

fn lock_with_deadline(file: &File, timeout: std::time::Duration) -> io::Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match fs2::FileExt::try_lock_exclusive(file) {
            Ok(()) => return Ok(()),
            Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                if std::time::Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "runtime link capsule writer is busy",
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(e) => return Err(e),
        }
    }
}

fn read_json_if_exists<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    let Some(bytes) = read_bounded_if_exists(path)? else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn read_bounded_if_exists(path: &Path) -> io::Result<Option<Vec<u8>>> {
    reject_symlink(path)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let len = file.metadata()?.len();
    if len > MAX_CAPSULE_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("runtime capsule file exceeds {MAX_CAPSULE_FILE_BYTES} bytes"),
        ));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(MAX_CAPSULE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_CAPSULE_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("runtime capsule file exceeds {MAX_CAPSULE_FILE_BYTES} bytes"),
        ));
    }
    Ok(Some(bytes))
}

fn reject_symlink(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("refusing symlink runtime path: {}", path.display()),
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn validate_launch_id(launch_id: &str) -> io::Result<()> {
    let valid = launch_id.starts_with("launch-")
        && crate::path_safety::is_hyphenated_ascii_id(launch_id, 128);
    if valid {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid runtime launch_id",
        ))
    }
}

#[cfg(unix)]
pub(crate) fn sync_parent(parent: &Path) -> io::Result<()> {
    File::open(parent)?.sync_all()
}

#[cfg(not(unix))]
pub(crate) fn sync_parent(_parent: &Path) -> io::Result<()> {
    Ok(())
}

fn remove_path(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;
