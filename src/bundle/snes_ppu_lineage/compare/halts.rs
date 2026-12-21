//! Only a matching end-of-frame halt exposes two terminal observations.
//! Snapshot labels are local names. Pair the physical ranges instead.
use super::{Differences, Window};
use crate::bundle::publish_members::Members;
use crate::bundle::recording_manifest::{MemberDescriptor, MemberRole, TerminalStateRequest};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, collections::BTreeMap};

#[derive(Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
struct Region {
    memory_type: String,
    address: u64,
    length: u64,
}

pub(super) struct Halt {
    source: Members,
    state: Option<(TerminalStateRequest, MemberDescriptor)>,
    regions: BTreeMap<Region, MemberDescriptor>,
}

impl Halt {
    pub fn new(window: &Window) -> Result<Self> {
        let m = &window.manifest;
        let state = if let Some(request) = &m.request.terminal_state {
            let member = m
                .members
                .iter()
                .find(|x| x.role == MemberRole::TerminalState)
                .context("missing terminal state")?;
            Some((request.clone(), member.clone()))
        } else {
            None
        };
        let mut regions = BTreeMap::new();
        for snapshot in &m.request.terminal_snapshots {
            let name = format!("snapshots/{}.bin", snapshot.label);
            let member = m
                .members
                .iter()
                .find(|x| x.role == MemberRole::TerminalSnapshot && x.path == name)
                .context("missing terminal memory")?;
            let key = Region {
                memory_type: snapshot.memory_type.clone(),
                address: snapshot.address,
                length: snapshot.length,
            };
            ensure!(
                member.bytes == snapshot.length
                    && snapshot.address.checked_add(snapshot.length).is_some()
                    && regions.insert(key, member.clone()).is_none(),
                "invalid or duplicate terminal memory range"
            );
        }
        Ok(Self {
            source: window.source.terminal(),
            state,
            regions,
        })
    }

    // Only the first discrepancy needs a second read for byte-level details.
    fn read(&self, member: &MemberDescriptor) -> Result<Cow<'_, [u8]>> {
        let bytes = self.source.read(&member.path, member.bytes)?;
        ensure!(
            bytes.len() as u64 == member.bytes
                && hex::encode(Sha256::digest(&bytes)) == member.sha256,
            "terminal observation changed during SNES comparison"
        );
        Ok(bytes)
    }
}

#[derive(Default, Serialize)]
pub(super) struct SharedHalts {
    compared: u64,
    different: u64,
    first_frame: Option<u64>,
    pub last_frame: Option<u64>,
    terminal_state: Differences,
    memory_ranges: Differences,
}

impl SharedHalts {
    pub fn compare(&mut self, frame: u64, a: Halt, b: Halt) -> Result<bool> {
        self.compared += 1;
        self.first_frame.get_or_insert(frame);
        self.last_frame = Some(frame);
        ensure!(
            a.regions.keys().eq(b.regions.keys()),
            "terminal memory ranges differ at shared frame {frame}"
        );
        ensure!(
            a.state.as_ref().map(|t| &t.0) == b.state.as_ref().map(|t| &t.0),
            "terminal state contracts differ at shared frame {frame}"
        );
        let mut changed = false;
        if let (Some((contract, x)), Some((_, y))) = (&a.state, &b.state) {
            let differs = x.sha256 != y.sha256;
            let mut key = None;
            if differs && self.terminal_state.first_difference.is_none() {
                let left: BTreeMap<String, Value> = serde_json::from_slice(&a.read(x)?)?;
                let right: BTreeMap<String, Value> = serde_json::from_slice(&b.read(y)?)?;
                key = left
                    .keys()
                    .chain(right.keys())
                    .filter(|k| left.get(*k) != right.get(*k))
                    .min()
                    .cloned();
            }
            changed |= self.terminal_state.record(frame, differs, || {
                json!({
                    "profile":contract.profile,"first_sha256":x.sha256,"second_sha256":y.sha256,
                    "first_changed_key":key
                })
            });
        }
        for (region, x) in &a.regions {
            let y = &b.regions[region];
            let differs = x.sha256 != y.sha256;
            let mut byte = None;
            if differs && self.memory_ranges.first_difference.is_none() {
                let left = a.read(x)?;
                let right = b.read(y)?;
                let offset = left
                    .iter()
                    .zip(right.iter())
                    .position(|(l, r)| l != r)
                    .context("terminal byte mismatch absent")?;
                byte = Some(
                    json!({"address":region.address+offset as u64,"first":left[offset],"second":right[offset]}),
                );
            }
            changed |= self.memory_ranges.record(frame, differs, || {
                json!({
                    "range":region,"first_sha256":x.sha256,"second_sha256":y.sha256,
                    "first_byte":byte
                })
            });
        }
        self.different += u64::from(changed);
        Ok(changed)
    }
}
