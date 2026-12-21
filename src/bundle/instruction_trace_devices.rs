use super::{DispatchInterval, EventEnvelope, Result, Sha256, TraceScope};

impl DispatchInterval {
    pub(super) fn observe_devices(
        &mut self,
        event: &EventEnvelope,
        scope: &TraceScope,
        mut guest_stream: Option<&mut Sha256>,
    ) -> Result<()> {
        if scope.rsp_joint {
            self.rsp_joint.observe(
                event,
                scope.origin == super::RecordingOrigin::LaunchFirstInstruction,
                guest_stream.as_deref_mut(),
            )?;
        }
        if scope.rsp_tasks {
            self.rsp_tasks.observe(
                event,
                scope.origin == super::RecordingOrigin::LaunchFirstInstruction,
                self.next,
                guest_stream.as_deref_mut(),
            )?;
        }
        self.pce_irq
            .observe_selected(scope.pce_irq, event, guest_stream.as_deref_mut())?;
        if scope.md_irq {
            self.md_irq.observe(event, guest_stream.as_deref_mut())?;
        }
        if scope.psx_exceptions {
            self.psx_exceptions
                .observe(event, guest_stream.as_deref_mut())?;
        }
        if scope.ngp_port {
            self.ngp_port.observe(
                event,
                scope.ngp_port_plan.as_ref(),
                guest_stream.as_deref_mut(),
            )?;
        }
        if let Some(input) = &scope.ngp_input {
            self.ngp_input
                .observe(event, scope.start, input, guest_stream.as_deref_mut())?;
        }
        if scope.gba_irq {
            self.gba_irq.observe(event, guest_stream.as_deref_mut())?;
        }
        if scope.dma || scope.dma_irq {
            self.dma.observe(event, guest_stream.as_deref_mut())?;
        }
        if scope.irq {
            self.irq.observe(event, guest_stream.as_deref_mut())?;
        }
        if let Some(p) = &scope.pcfx_pad {
            self.pcfx_pad
                .observe(event, p, guest_stream.as_deref_mut())?;
        }
        if let Some(p) = &scope.saturn_pad {
            self.saturn_pad
                .observe(event, p, guest_stream.as_deref_mut())?;
        }
        if let Some(profile) = &scope.psx_serial {
            self.psx_serial.observe(event, profile, guest_stream)?;
        }
        Ok(())
    }
}

pub(super) fn saturn_profile(
    manifest: &super::RecordingManifest,
    selected: impl Fn(&str) -> bool,
) -> Result<super::InstructionProfile> {
    use super::{InstructionProfile, RecordingOrigin};
    use anyhow::ensure;
    Ok(match () {
        () if {
            use crate::bundle::saturn_shared_interval::{BUS, BUS_FENCE, FENCE, OP};
            [
                OP,
                FENCE,
                BUS,
                BUS_FENCE,
                crate::bundle::saturn_scu_words::SERVICE,
                crate::bundle::saturn_scu_words::FENCE,
            ]
            .into_iter()
            .any(&selected)
        } =>
        {
            use crate::bundle::saturn_shared_interval::{validate_request, FENCE, OP};
            validate_request(&manifest.runtime, &manifest.request, manifest.scope.origin)?;
            InstructionProfile {
                cpu: "sh2_scheduler",
                class: OP,
                fence: Some(FENCE),
            }
        }
        () if selected(crate::bundle::saturn_sound::OP)
            || selected(crate::bundle::saturn_sound::FENCE) =>
        {
            use crate::bundle::saturn_sound::{validate_request, FENCE, OP};
            validate_request(&manifest.runtime, &manifest.request, manifest.scope.origin)?;
            InstructionProfile {
                cpu: "sound_m68000",
                class: OP,
                fence: Some(FENCE),
            }
        }
        () if selected("saturn_slave_instruction")
            || selected("saturn_slave_instruction_fence") =>
        {
            ensure!(
                manifest.runtime.adapter_id == "mednafen"
                    && manifest.scope.origin == RecordingOrigin::NextFrameBoundary
                    && selected("saturn_slave_instruction")
                    && selected("saturn_slave_instruction_fence")
                    && !selected("saturn_master_instruction")
                    && !selected("saturn_master_instruction_fence"),
                "Saturn slave requires separate native frame-bounded dispatch and fence"
            );
            InstructionProfile {
                cpu: "sh2_slave",
                class: "saturn_slave_instruction",
                fence: Some("saturn_slave_instruction_fence"),
            }
        }
        _ => InstructionProfile {
            cpu: "sh2_master",
            class: crate::bundle::saturn_save_boundary::CPU,
            fence: Some(crate::bundle::saturn_save_boundary::master_fence(
                manifest.scope.origin,
                selected(crate::bundle::saturn_save_boundary::FENCE),
            )?),
        },
    })
}
