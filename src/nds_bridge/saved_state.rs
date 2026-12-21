//! Serialize and restore both interpreters under one verified scheduler park.
use super::*;
use crate::bundle::nds_saved_state::{SavedCpu, SchedulerBoundary, MAX_BYTES};
use sha2::{Digest, Sha256};
use std::path::Path;

fn invalid(msg: impl ToString) -> NdsBridgeError {
    NdsBridgeError::BadState(msg.to_string())
}

#[derive(PartialEq, Eq)]
struct Park {
    frame: u64,
    epoch: u64,
    master: u64,
    ticks: [u64; 2],
    registers: [[u32; 17]; 2],
}
impl Park {
    fn check_cpu(&self, i: usize, cpu: &SavedCpu, tick: u64) -> NdsResult<()> {
        let regs = &self.registers[i];
        // The GDB accessor returns instruct_adr for r15. The file separately stores the architectural R[15].
        if self.ticks[i] != tick
            || regs[..15] != cpu.registers[..15]
            || regs[15] != cpu.pc
            || regs[16] != cpu.cpsr
        {
            return Err(invalid(
                "parked ARM registers or tick differ from the saved CPU",
            ));
        }
        Ok(())
    }
    fn check(&self, saved: &SchedulerBoundary) -> NdsResult<()> {
        if self.master != saved.scheduler_tick {
            return Err(invalid("parked scheduler tick differs from the save"));
        }
        self.check_cpu(0, &saved.arm9, saved.arm9_tick)?;
        self.check_cpu(1, &saved.arm7, saved.arm7_tick)
    }
}

impl<G: GdbTransport> NdsBridge<G> {
    pub(super) fn supports_saved_scheduler(&self) -> bool {
        self.recording.as_ref().is_some_and(|r| r.saved_scheduler)
    }
    fn park_for_save(&mut self) -> NdsResult<Park> {
        let (parked, frame) = self.native_halt()?;
        if !parked {
            return Err(invalid("NDS save operation requires both CPUs parked"));
        }
        let mut regs = [[0u32; 17]; 2];
        let mut clocks = [[0u64; 3]; 2];
        for (i, cpu) in [CpuId::Arm9, CpuId::Arm7].into_iter().enumerate() {
            let packet = self.cpu_mut(cpu)?.send_cmd("qEmucap,clockRegs")?;
            let sample = parked_cpu_sample(&packet, cpu, self.env.launch_id.as_deref())?;
            let obs = &sample["processor_observation"];
            let number = |v: &Value| {
                v.as_u64()
                    .ok_or_else(|| invalid("missing NDS parked coordinate"))
            };
            clocks[i] = [
                number(&obs["clock_epoch"])?,
                number(&obs["scheduler_tick"])?,
                number(&obs["clock"]["value"])?,
            ];
            for (j, reg) in regs[i].iter_mut().enumerate() {
                let field = if j == 16 {
                    "cpu.cpsr".into()
                } else {
                    format!("cpu.r{j}")
                };
                *reg = number(&sample["state"][field])?
                    .try_into()
                    .map_err(invalid)?;
            }
        }
        if clocks[0][..2] != clocks[1][..2] {
            return Err(invalid(
                "NDS CPUs do not share a parked scheduler coordinate",
            ));
        }
        Ok(Park {
            frame,
            epoch: clocks[0][0],
            master: clocks[0][1],
            ticks: [clocks[0][2], clocks[1][2]],
            registers: regs,
        })
    }
    fn native_state_file(&mut self, path: &Path, load: bool) -> NdsResult<()> {
        self.arm9.savestate(
            path.to_str()
                .ok_or_else(|| invalid("invalid NDS native state path"))?,
            load,
        )
    }
    fn checked_boundary(&self, bytes: &[u8]) -> NdsResult<SchedulerBoundary> {
        let rec = self
            .recording
            .as_ref()
            .ok_or_else(|| invalid("missing NDS recording identity"))?;
        let boundary = SchedulerBoundary::from_save(bytes).map_err(invalid)?;
        if Some(boundary.content_sha256.as_str()) != rec.content.sha256.as_deref()
            || u64::from(boundary.cartridge_bytes) != rec.content.bytes
            || rec.host["firmware_manifest_sha256"] != boundary.firmware_manifest_sha256
        {
            return Err(invalid(
                "NDS save cartridge or firmware differs from the running machine",
            ));
        }
        Ok(boundary)
    }
    pub(super) fn save_parked(&mut self, path: &Path) -> NdsResult<Value> {
        let tmp = tempfile::tempdir()?;
        let staged = tmp.path().join("snapshot.dst");
        let before = self.park_for_save()?;
        self.native_state_file(&staged, false)?;
        let after = self.park_for_save()?;
        if before != after {
            return Err(invalid("NDS scheduler moved during serialization"));
        }
        let bytes =
            crate::path_safety::read_bounded_regular_file_no_follow(&staged, MAX_BYTES as u64)?;
        let boundary = self.checked_boundary(&bytes)?;
        before.check(&boundary)?;
        let sha256 = hex::encode(Sha256::digest(&bytes));
        crate::path_safety::atomic_write_file(path, &bytes)?;
        Ok(
            json!({"path":path,"status":"completed","state":"frozen","frame":before.frame,"clock_epoch":before.epoch,
            "sha256":sha256,"bytes":bytes.len(),"saved_scheduler":boundary}),
        )
    }
    pub(super) fn load_state_verified(&mut self, params: &Value) -> NdsResult<Value> {
        if !self.supports_saved_scheduler() {
            return Err(invalid("managed NDS saved scheduler unavailable"));
        }
        let path = Path::new(required_str(params, "path")?);
        let expected = required_str(params, "expected_sha256")?;
        let bytes =
            crate::path_safety::read_bounded_regular_file_no_follow(path, MAX_BYTES as u64)?;
        let sha256 = hex::encode(Sha256::digest(&bytes));
        if expected != sha256 {
            return Err(invalid("NDS save file SHA-256 differs"));
        }
        let boundary = self.checked_boundary(&bytes)?;
        let (position, keys) = self.restore_scheduler(&bytes, &boundary)?;
        Ok(
            json!({"path":path,"status":"completed","state":"frozen","frame":position.frame,
            "clock_epoch":position.epoch,"global_ordinal":position.global,"arm9_ordinal":position.ordinal[0],
            "arm7_ordinal":position.ordinal[1],"key_read_count":keys,"sha256":sha256,"bytes":bytes.len(),"saved_scheduler":boundary}),
        )
    }
    pub(super) fn restore_scheduler(
        &mut self,
        bytes: &[u8],
        boundary: &SchedulerBoundary,
    ) -> NdsResult<(dispatch::Position, u64)> {
        let tmp = tempfile::tempdir()?;
        let candidate = tmp.path().join("restore.dst");
        let rollback = tmp.path().join("before.dst");
        std::fs::write(&candidate, bytes)?;
        let before = self.park_for_save()?;
        self.native_state_file(&rollback, false)?;
        if self.park_for_save()? != before {
            return Err(invalid("NDS scheduler moved while preparing restore"));
        }
        let result = (|| {
            self.native_state_file(&candidate, true)?;
            let restored = self.park_for_save()?;
            if restored.epoch == before.epoch || restored.frame != before.frame {
                return Err(invalid(
                    "NDS restore did not preserve the public frame in a new epoch",
                ));
            }
            restored.check(boundary)?;
            let reply = self.owned_exchange("qEmucap,savedPosition")?;
            let fields = reply
                .split_ascii_whitespace()
                .map(str::parse::<u64>)
                .collect::<Result<Vec<_>, _>>()
                .map_err(invalid)?;
            if fields.len() != 15 {
                return Err(invalid("missing restored NDS pipelines"));
            }
            let position = dispatch::Position::from_words(&fields[..7]).map_err(invalid)?;
            if position.frame != restored.frame
                || position.epoch != restored.epoch
                || position.tick != restored.ticks
                || fields[7] != restored.master
            {
                return Err(invalid("NDS restored cursor differs from the parked CPUs"));
            }
            for (cpu, fetch) in [&boundary.arm9, &boundary.arm7]
                .into_iter()
                .zip(fields[9..].as_chunks::<3>().0)
            {
                if *fetch
                    != [
                        u64::from(cpu.pc),
                        u64::from(cpu.opcode),
                        u64::from(cpu.width()),
                    ]
                {
                    return Err(invalid(
                        "NDS restored prefetch differs from the saved pipeline",
                    ));
                }
            }
            // GDB exposes r0-r14 and the prefetched PC. Re-serialize without running either
            // core to independently check architectural r15, the inactive banks and wait flags.
            let observed = tmp.path().join("restored.dst");
            self.native_state_file(&observed, false)?;
            let actual = crate::path_safety::read_bounded_regular_file_no_follow(
                &observed,
                MAX_BYTES as u64,
            )?;
            if self.checked_boundary(&actual)? != *boundary || self.park_for_save()? != restored {
                return Err(invalid(
                    "re-serialized DS CPU banks or scheduler differ after restore",
                ));
            }
            Ok((position, fields[8]))
        })();
        if result.is_err() {
            let restored = self
                .native_state_file(&rollback, true)
                .and_then(|_| self.park_for_save());
            if !restored.is_ok_and(|mut state| {
                state.epoch = before.epoch;
                state == before
            }) {
                self.control_unverified = true;
                return Err(invalid(
                    "NDS restore failed and prior scheduler state could not be verified",
                ));
            }
        }
        result
    }
}
