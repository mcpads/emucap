use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LoadStateArgs {
    pub(crate) path: String,
    /// Require a producer-verified SHA-256 of the exact native state file bytes.
    pub(crate) expected_sha256: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveStateArgs {
    /// Fresh absolute destination below `EMUCAP_EXPORT_ROOT`.
    pub(crate) path: String,
    /// Mark the frozen recording origin. status.marked_external_save describes how the first dispatch is observed.
    #[serde(default)]
    pub(crate) mark_external_origin: bool,
    /// Preserve a producer-managed receipt for a later state-backed recording window.
    /// This requires an absolute path and an advertised state_load capability.
    #[serde(default)]
    pub(crate) preserve_for_recording: bool,
    /// Required by instruction_snapshot_capture profiles. Select a fresh 1..64 character
    /// lowercase ASCII key before saving; repeating it never serializes again.
    #[serde(default)]
    pub(crate) snapshot_key: Option<String>,
}

#[derive(Deserialize, serde::Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CalibrateSavedDispatchArgs {
    /// Absolute path to the pending marker created by save_state in a separate launch.
    pub(crate) path: String,
    /// Fresh absolute destination below `EMUCAP_EXPORT_ROOT` for the finalized origin.
    pub(crate) output_path: String,
}
