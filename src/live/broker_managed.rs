//! Dedicated broker lifecycle authority. Relay attachment never grants a host port.
use super::{lazy, probe_session_with_token_until, LazyBrokerLink, LinkError};
use crate::live::broker::hmac_sha256;
use crate::live::runtime::{control_session_key, CurrentManifest, ProcessState, RuntimeStore};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BrokerBinding {
    owner: String,
    instance: String,
}

fn tag(key: &str, purpose: &[u8], port: u16, launch: &str) -> String {
    hex::encode(hmac_sha256(
        key.as_bytes(),
        &[
            b"emucap-managed-broker-v1",
            purpose,
            &port.to_be_bytes(),
            launch.as_bytes(),
        ],
    ))
}

/// Separate the dedicated controller from all shared relay and other session
/// credentials before the first attach, even while the slot is still empty.
pub fn controller_key(root: String, port: u16) -> std::io::Result<String> {
    if std::env::var("EMUCAP_BROKER_MANAGED").as_deref() != Ok("1") {
        return Ok(root);
    }
    let owner = control_session_key().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "a dedicated broker requires a stable control session (EMUCAP_SESSION_ID)",
        )
    })?;
    Ok(tag(&root, b"controller", port, &owner))
}

fn mismatch() -> LinkError {
    LinkError::Protocol("dedicated broker runtime, owner or generation changed".into())
}

pub(super) struct Managed {
    store: RuntimeStore,
    port: u16,
    owner: String,
    pub(super) ready: bool,
    staged: Option<(String, BrokerBinding)>,
}

/// A dedicated server manages one producer under a stable controller identity.
/// It starts with a non-attaching probe and can only attach to an exact launch.
pub fn managed(
    session_addr: &str,
    port: u16,
    store: RuntimeStore,
    timeout: Duration,
) -> Result<LazyBrokerLink, LinkError> {
    let mut link = lazy(session_addr, None, timeout);
    let owner = control_session_key().ok_or_else(|| {
        LinkError::Protocol(
            "a dedicated broker requires a stable control session (EMUCAP_SESSION_ID)".into(),
        )
    })?;
    link.managed = Some(Managed {
        store,
        port,
        owner,
        ready: false,
        staged: None,
    });
    Ok(link)
}

fn potentially_live(value: &CurrentManifest) -> bool {
    value.process_state() != ProcessState::Exited
        || value
            .bridge_process_state()
            .is_some_and(|state| state != ProcessState::Exited)
}

impl Managed {
    fn binding(&self, token: &str, launch: &str) -> BrokerBinding {
        BrokerBinding {
            owner: tag(&self.owner, b"owner", self.port, launch),
            instance: tag(token, b"instance", self.port, launch),
        }
    }

    fn current(&self) -> Result<Option<CurrentManifest>, LinkError> {
        let current = self
            .store
            .read_current(self.port)
            .map_err(|e| LinkError::Protocol(format!("dedicated runtime metadata: {e}")))?;
        if let Some(value) = &current {
            let proof = value.broker_binding.as_ref().ok_or_else(mismatch)?;
            if value.port != self.port
                || proof.owner != tag(&self.owner, b"owner", self.port, &value.launch_id)
            {
                return Err(mismatch());
            }
        }
        Ok(current)
    }

    pub(super) fn endpoint(&self) -> Option<u16> {
        // A rotated or missing broker cannot vouch for a new producer. The
        // original controller can still stop its own current local processes.
        let current = self.current().ok()?;
        (current.is_some() || self.ready).then_some(self.port)
    }

    pub(super) fn target(
        &mut self,
        token: &str,
        address: &str,
        timeout: Duration,
    ) -> Result<String, LinkError> {
        self.ready = false;
        let current = self.current()?;
        if let Some((id, binding)) = &self.staged {
            if self.binding(token, id) != *binding {
                return Err(mismatch());
            }
            return Ok(id.clone());
        }
        if let Some(manifest) = current.filter(potentially_live) {
            if manifest.broker_binding.as_ref() != Some(&self.binding(token, &manifest.launch_id)) {
                return Err(mismatch());
            }
            return Ok(manifest.launch_id);
        }
        probe_session_with_token_until(address, token, Instant::now() + timeout)?;
        self.ready = true;
        Err(LinkError::NotConnected)
    }
}

impl LazyBrokerLink {
    pub(super) fn stage_managed(
        &mut self,
        launch: &str,
    ) -> Result<Option<BrokerBinding>, LinkError> {
        let Some(manager) = self.managed.as_mut() else {
            return Ok(None);
        };
        let current = manager.current()?;
        let token = self.controller_token.as_deref().ok_or_else(mismatch)?;
        if current.is_some_and(|manifest| {
            potentially_live(&manifest)
                && manifest.broker_binding.as_ref()
                    != Some(&manager.binding(token, &manifest.launch_id))
        }) {
            return Err(mismatch());
        }
        if launch.is_empty() || manager.staged.is_some() || self.producer_token.is_none() {
            return Err(mismatch());
        }
        probe_session_with_token_until(&self.addr, token, Instant::now() + self.timeout)?;
        let binding = manager.binding(token, launch);
        manager.staged = Some((launch.to_owned(), binding.clone()));
        self.inner = None;
        self.name = None;
        self.expected_registration_id = None;
        self.expected_launch_id = Some(launch.to_owned());
        Ok(Some(binding))
    }

    pub(super) fn finish_managed(&mut self, committed: bool) {
        if let Some(manager) = &mut self.managed {
            if manager.staged.take().is_some() && !committed {
                self.inner = None;
                self.name = None;
                self.expected_registration_id = None;
                self.expected_launch_id = None;
                manager.ready = false;
            }
        }
    }
}

#[cfg(test)]
#[path = "broker_managed_tests.rs"]
mod tests;
