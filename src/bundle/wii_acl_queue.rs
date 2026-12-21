//! Saved Wii Remote reports waiting in Dolphin's IOS Bluetooth bulk-IN queue.
use anyhow::{ensure, Context, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const PACKET_BYTES: usize = 344;
const TAG_BYTES: usize = 28;
const MAX_PACKETS: usize = 100;

pub(super) fn report_data_bytes(report: u8) -> Option<usize> {
    match report {
        0x30 => Some(2),
        0x31 => Some(5),
        0x32 => Some(10),
        0x33 => Some(17),
        0x34..=0x37 | 0x3e..=0x3f => Some(21),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SavedQueue {
    pub version: u32,
    pub offset: u64,
    pub count: usize,
    pub raw_sha256: String,
    pub next_source_ordinal: u64,
    pub tags_le: String,
    pub reports_le: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SavedReport {
    pub id: u8,
    pub cid: u16,
    pub ordinal: u64,
    pub tick: u64,
    pub epoch: u64,
    pub native_hex: String,
}

impl SavedQueue {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 2
                && self.reports_le.len() <= self.count.saturating_mul(46)
                && self.reports_le.len().is_multiple_of(2)
                && super::dolphin_save_boundary::lower_hex(
                    &self.reports_le,
                    self.reports_le.len() / 2
                )
                && self.count <= MAX_PACKETS
                && super::dolphin_save_boundary::lower_hex(&self.raw_sha256, 32)
                && super::dolphin_save_boundary::lower_hex(&self.tags_le, self.count * TAG_BYTES),
            "invalid Wii ACL queue declaration"
        );
        ensure!(
            self.offset.checked_add(self.byte_len() as u64).is_some(),
            "Wii ACL span overflow"
        );
        Ok(())
    }

    pub(super) fn reports(&self) -> Result<std::collections::VecDeque<SavedReport>> {
        self.validate()?;
        let bytes = hex::decode(&self.reports_le)?;
        let mut remaining = bytes.as_slice();
        let tags = hex::decode(&self.tags_le)?;
        let mut reports = std::collections::VecDeque::new();
        for tag in tags.as_chunks::<TAG_BYTES>().0 {
            if tag[0] == 0 {
                ensure!(tag.iter().all(|v| *v == 0), "invalid unrelated Wii tag");
                continue;
            }
            let id = tag[1];
            let len = 2 + report_data_bytes(id).context("invalid saved report ID")?;
            let (native, rest) = remaining
                .split_at_checked(len)
                .context("missing saved report bytes")?;
            remaining = rest;
            let source = SavedReport {
                id,
                cid: u16::from_le_bytes(tag[2..4].try_into()?),
                ordinal: u64::from_le_bytes(tag[4..12].try_into()?),
                tick: u64::from_le_bytes(tag[12..20].try_into()?),
                epoch: u64::from_le_bytes(tag[20..28].try_into()?),
                native_hex: hex::encode(native),
            };
            ensure!(
                tag[0] == 1
                    && native[..2] == [0xa1, id]
                    && source.cid >= 0x40
                    && source.epoch > 0
                    && source.ordinal < self.next_source_ordinal
                    && reports
                        .back()
                        .is_none_or(|last: &SavedReport| last.ordinal < source.ordinal),
                "invalid saved Wii Remote source"
            );
            reports.push_back(source);
        }
        ensure!(remaining.is_empty(), "trailing saved Wii Remote bytes");
        Ok(reports)
    }

    pub(super) fn byte_len(&self) -> usize {
        4 + PACKET_BYTES * self.count
    }

    pub(super) fn check_bytes(&self, bytes: &[u8]) -> Result<()> {
        self.validate()?;
        ensure!(
            bytes.len() == self.byte_len()
                && bytes[..4] == (self.count as u32).to_le_bytes()
                && hex::encode(Sha256::digest(bytes)) == self.raw_sha256,
            "marked Wii ACL queue differs from the serialized native queue"
        );
        let tags = hex::decode(&self.tags_le)?;
        let mut last_ordinal = None;
        let mut reports = Vec::new();
        for (packet, tag) in bytes[4..]
            .as_chunks::<PACKET_BYTES>()
            .0
            .iter()
            .zip(tags.as_chunks::<TAG_BYTES>().0)
        {
            let size = usize::from(u16::from_le_bytes(packet[340..342].try_into()?));
            ensure!(size <= 339, "invalid saved ACL packet length");
            if tag[0] == 0 {
                let remote_core = size >= 8
                    && packet[342..344] == 0x100u16.to_le_bytes()
                    && packet[4] == 0xa1
                    && matches!(packet[5], 0x30..=0x37 | 0x3e..=0x3f);
                ensure!(
                    !remote_core,
                    "ambiguous Remote1 report lacks saved source provenance"
                );
                ensure!(
                    tag[1..].iter().all(|v| *v == 0),
                    "unrelated Wii ACL packet carries provenance"
                );
                continue;
            }
            let report = tag[1];
            let data_bytes =
                report_data_bytes(report).context("unsupported Wii Remote core report")?;
            let cid = u16::from_le_bytes(tag[2..4].try_into()?);
            let ordinal = u64::from_le_bytes(tag[4..12].try_into()?);
            let epoch = u64::from_le_bytes(tag[20..28].try_into()?);
            ensure!(
                tag[0] == 1
                    && size == data_bytes + 6
                    && packet[342..344] == 0x100u16.to_le_bytes()
                    && packet[..2] == ((data_bytes + 2) as u16).to_le_bytes()
                    && cid >= 0x40
                    && packet[2..4] == cid.to_le_bytes()
                    && packet[4] == 0xa1
                    && packet[5] == report
                    && epoch > 0
                    && ordinal < self.next_source_ordinal
                    && last_ordinal.is_none_or(|last| ordinal > last),
                "saved Wii Remote report provenance differs from its packet or queue order"
            );
            reports.extend_from_slice(&packet[4..size]);
            last_ordinal = Some(ordinal);
        }
        ensure!(
            hex::encode(reports) == self.reports_le,
            "declared Wii HID bytes differ from serialized ACL queue"
        );
        Ok(())
    }
}

// Keep one LZ4 reference window and just the requested bytes of the expanded native state.
pub(super) struct QueueReadout {
    window: Vec<u8>,
    repeated: Vec<u8>,
    data: Vec<u8>,
    start: u64,
    end: u64,
    pos: u64,
}

impl QueueReadout {
    pub(super) fn new(queue: &SavedQueue, expanded: u64) -> Result<Self> {
        queue.validate()?;
        let end = queue
            .offset
            .checked_add(queue.byte_len() as u64)
            .context("Wii ACL range overflow")?;
        ensure!(end <= expanded, "Wii ACL queue outside compressed state");
        Ok(Self {
            window: vec![0; 65536],
            repeated: vec![0; 65536],
            data: Vec::with_capacity(queue.byte_len()),
            start: queue.offset,
            end,
            pos: 0,
        })
    }

    pub(super) fn literals(&mut self, bytes: &[u8]) {
        let needed = self.end - self.pos;
        let bytes = &bytes[..bytes.len().min(needed as usize)];
        copy_literals(
            &mut self.window,
            &mut self.data,
            self.start,
            self.pos,
            bytes,
        );
        self.pos += bytes.len() as u64;
    }

    pub(super) fn back_reference(&mut self, distance: usize, length: usize) {
        let mut left = length.min((self.end - self.pos) as usize);
        if left == 0 {
            return;
        }
        // The decoder validates the distance against the total output before calling here.
        let period = distance.min(left);
        let first = (self.pos as usize - distance) & 0xffff;
        let head = period.min(65536 - first);
        self.repeated[..head].copy_from_slice(&self.window[first..first + head]);
        self.repeated[head..period].copy_from_slice(&self.window[..period - head]);
        // Whole periods can be reused for every subsequent chunk.
        let chunk = (65536 / period * period).min(left);
        let mut initialized = period;
        while initialized < chunk {
            let n = initialized.min(chunk - initialized);
            self.repeated.copy_within(..n, initialized);
            initialized += n;
        }
        while left > 0 {
            let n = chunk.min(left);
            copy_literals(
                &mut self.window,
                &mut self.data,
                self.start,
                self.pos,
                &self.repeated[..n],
            );
            self.pos += n as u64;
            left -= n;
        }
    }

    pub(super) fn verify(self, queue: &SavedQueue) -> Result<()> {
        queue.check_bytes(&self.data)
    }
}

fn copy_literals(window: &mut [u8], data: &mut Vec<u8>, start: u64, pos: u64, bytes: &[u8]) {
    let skip = start.saturating_sub(pos).min(bytes.len() as u64) as usize;
    data.extend_from_slice(&bytes[skip..]);
    let tail = bytes.len().saturating_sub(window.len());
    let offset = (pos as usize + tail) & 0xffff;
    let bytes = &bytes[tail..];
    let first = bytes.len().min(window.len() - offset);
    window[offset..offset + first].copy_from_slice(&bytes[..first]);
    window[..bytes.len() - first].copy_from_slice(&bytes[first..]);
}

#[cfg(test)]
#[path = "wii_acl_queue_tests.rs"]
mod tests;
