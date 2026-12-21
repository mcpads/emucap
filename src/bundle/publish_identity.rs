use super::*;

pub(super) fn ensure_identity(input: &RecordingBundleInput) -> Result<(), PublishError> {
    if super::super::wii_acl::selected(&input.validation.request) {
        let runtime = &input.runtime;
        let profile = crate::launch::dolphin::wii_acl_recording_profile();
        if input.event_order != Some(EventOrder::GuestEmission)
            || !super::super::wii_acl::valid_scope(
                &input.validation.request,
                input.validation.origin,
            )
            || runtime.system != "wii"
            || runtime.adapter_id != "dolphin-native"
            || runtime.execution_profile.as_ref() != Some(&profile)
            || runtime.content.sha256.is_none()
            || runtime.firmware_manifest_sha256.is_none()
            || runtime.runtime_components_sha256.is_none()
        {
            return Err(PublishError::InvalidIdentity("Wii ACL requires native guest emission order and a qualified Remote1 interpreter profile".into()));
        }
    }
    if (super::super::gc_si::selected(&input.validation.request)
        || super::super::pcsx2_sio2::selected(&input.validation.request)
        || super::super::xbox_xid::selected(&input.validation.request)
        || super::super::np2kai_opna::selected(&input.validation.request)
        || super::super::dc_maple::selected(&input.validation.request))
        && input.event_order != Some(EventOrder::GuestEmission)
    {
        return Err(PublishError::InvalidIdentity(
            "controller publication proof requires native guest emission order".into(),
        ));
    }
    super::super::pcsx2_sio2::validate_request(
        &input.runtime,
        &input.validation.request,
        input.validation.origin,
    )
    .map_err(|e| PublishError::InvalidIdentity(e.to_string()))?;
    super::super::xbox_xid::validate_request(
        &input.runtime,
        &input.validation.request,
        input.validation.origin,
    )
    .map_err(|e| PublishError::InvalidIdentity(e.to_string()))?;
    super::super::np2kai_opna::validate_request(
        &input.runtime,
        &input.validation.request,
        input.validation.origin,
    )
    .map_err(|e| PublishError::InvalidIdentity(e.to_string()))?;
    super::super::dc_maple::validate_request(
        &input.runtime,
        &input.validation.request,
        input.validation.origin,
    )
    .map_err(|e| PublishError::InvalidIdentity(e.to_string()))?;
    super::super::gc_si::validate_request(
        &input.runtime,
        &input.validation.request,
        input.validation.origin,
    )
    .map_err(|e| PublishError::InvalidIdentity(e.to_string()))?;
    crate::live::recording_capability::validate_recording_class_limits(
        &input.validation.request.limits,
        input
            .validation
            .request
            .event_classes
            .iter()
            .map(|class| class.id.as_str()),
    )
    .map_err(|error| PublishError::InvalidIdentity(error.to_string()))?;
    if !valid_capture_id(&input.capture_id) {
        return Err(PublishError::InvalidCaptureId(input.capture_id.clone()));
    }
    if !valid_hex_digest(&input.request_digest_sha256, 32) {
        return Err(PublishError::InvalidIdentity(
            "request_digest_sha256 must be 64 hexadecimal characters".into(),
        ));
    }
    let runtime = &input.runtime;
    for (name, value) in [
        ("system", runtime.system.as_str()),
        ("adapter_id", runtime.adapter_id.as_str()),
        ("server_build", runtime.server_build.as_str()),
        ("adapter_build", runtime.adapter_build.as_str()),
        ("emulator_id", runtime.emulator_id.as_str()),
        ("emulator_build", runtime.emulator_build.as_str()),
        (
            "emulator_upstream_revision",
            runtime.emulator_upstream_revision.as_str(),
        ),
        ("launch_id", runtime.launch_id.as_str()),
    ] {
        if value.is_empty() {
            return Err(PublishError::InvalidIdentity(format!(
                "{name} must not be empty"
            )));
        }
    }
    if !valid_hex_digest(&runtime.emulator_patchset_sha256, 32) {
        return Err(PublishError::InvalidIdentity(
            "emulator_patchset_sha256 must be a SHA-256".into(),
        ));
    }
    for (name, digest) in [
        (
            "firmware_manifest_sha256",
            &runtime.firmware_manifest_sha256,
        ),
        (
            "loaded_rom_regions_sha256",
            &runtime.loaded_rom_regions_sha256,
        ),
        (
            "runtime_components_sha256",
            &runtime.runtime_components_sha256,
        ),
    ] {
        if digest
            .as_ref()
            .is_some_and(|value| !valid_hex_digest(value, 32))
        {
            return Err(PublishError::InvalidIdentity(format!(
                "{name} must be a SHA-256"
            )));
        }
    }
    if runtime
        .execution_profile
        .as_ref()
        .is_some_and(|p| !valid_profile_id(&p.id) || !valid_hex_digest(&p.conditions_sha256, 32))
    {
        return Err(PublishError::InvalidIdentity(
            "invalid execution profile identity".into(),
        ));
    }
    if !valid_hex_digest(&runtime.capability_revision, 32) {
        return Err(PublishError::InvalidIdentity(
            "capability_revision must be a SHA-256".into(),
        ));
    }
    let content = &runtime.content;
    if content.sha1.is_none() && content.sha256.is_none() {
        return Err(PublishError::InvalidIdentity(
            "content requires sha1 or sha256".into(),
        ));
    }
    if content
        .sha1
        .as_deref()
        .is_some_and(|value| !valid_hex_digest(value, 20))
        || content
            .sha256
            .as_deref()
            .is_some_and(|value| !valid_hex_digest(value, 32))
    {
        return Err(PublishError::InvalidIdentity(
            "content digest has an invalid shape".into(),
        ));
    }
    Ok(())
}
