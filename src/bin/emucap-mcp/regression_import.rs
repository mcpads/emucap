use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use emucap::analysis::regression::{self, Case, Repro};
use emucap::mcp_files::{MemoryImportDirectory, MemoryImportRoot};

pub(super) const MAX_SUITE_STATE_BYTES: u64 =
    emucap::live::recording_capability::CORE_MAX_RECORDING_STATE_BYTES * 4;

/// Private, immutable-by-caller copy of the authorized files used by one analysis request.
pub(super) struct StagedRegression {
    _temporary: tempfile::TempDir,
    root: PathBuf,
}

impl StagedRegression {
    pub(super) fn path(&self) -> &Path {
        &self.root
    }
}

pub(super) fn stage_case(
    root: Option<&MemoryImportRoot>,
    requested: &Path,
) -> Result<StagedRegression, String> {
    let root = require_root(root)?;
    let source = root
        .open_directory(requested)
        .map_err(|error| format!("regression case import rejected: {error}"))?;
    let temporary = private_staging()?;
    let staging_root = temporary.path().join("case");
    std::fs::create_dir(&staging_root).map_err(|error| error.to_string())?;
    let mut state_bytes = 0;
    let mut case_bytes = 0;
    let mut movie_bytes = 0;
    let staged = stage_case_directory(
        &source,
        &staging_root,
        &mut case_bytes,
        &mut movie_bytes,
        &mut state_bytes,
        false,
    )?
    .ok_or_else(|| "regression case is missing case.json".to_string())?;
    Ok(StagedRegression {
        _temporary: temporary,
        root: staged,
    })
}

pub(super) fn stage_suite(
    root: Option<&MemoryImportRoot>,
    requested: &Path,
) -> Result<StagedRegression, String> {
    let root = require_root(root)?;
    let source = root
        .open_directory(requested)
        .map_err(|error| format!("regression suite import rejected: {error}"))?;
    let children = source
        .child_directories(regression::MAX_SUITE_ENTRIES)
        .map_err(|error| format!("regression suite import rejected: {error}"))?;
    let temporary = private_staging()?;
    let staging_root = temporary.path().join("suite");
    std::fs::create_dir(&staging_root).map_err(|error| error.to_string())?;
    let mut state_bytes = 0;
    let mut case_bytes = 0;
    let mut movie_bytes = 0;
    let mut cases = 0usize;
    for child in children {
        if stage_case_directory(
            &child,
            &staging_root,
            &mut case_bytes,
            &mut movie_bytes,
            &mut state_bytes,
            true,
        )?
        .is_some()
        {
            cases += 1;
            if cases > regression::MAX_SUITE_CASES {
                return Err(format!(
                    "regression suite exceeds {} cases",
                    regression::MAX_SUITE_CASES
                ));
            }
        }
    }
    Ok(StagedRegression {
        _temporary: temporary,
        root: staging_root,
    })
}

fn require_root(root: Option<&MemoryImportRoot>) -> Result<&MemoryImportRoot, String> {
    root.ok_or_else(|| {
        format!(
            "regression file import is disabled; set {} to an existing directory and restart Control MCP",
            emucap::mcp_files::EMUCAP_MEMORY_IMPORT_ROOT
        )
    })
}

fn private_staging() -> Result<tempfile::TempDir, String> {
    tempfile::Builder::new()
        .prefix("emucap-regression-")
        .tempdir()
        .map_err(|error| format!("failed to create private regression staging: {error}"))
}

fn stage_case_directory(
    source: &MemoryImportDirectory,
    staging_root: &Path,
    aggregate_case_bytes: &mut u64,
    aggregate_movie_bytes: &mut u64,
    aggregate_state_bytes: &mut u64,
    missing_is_none: bool,
) -> Result<Option<PathBuf>, String> {
    let case_bytes = match source.read_bounded_member("case.json", regression::MAX_CASE_JSON_BYTES)
    {
        Ok(bytes) => bytes,
        Err(error) if missing_is_none && error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None)
        }
        Err(error) => return Err(format!("regression case import rejected: {error}")),
    };
    let case: Case = serde_json::from_slice(&case_bytes)
        .map_err(|error| format!("invalid authorized case.json: {error}"))?;
    regression::validate_case_file_references(&case)?;
    add_bounded_total(
        aggregate_case_bytes,
        case_bytes.len(),
        regression::MAX_SUITE_CASE_JSON_BYTES,
        "case JSON",
    )?;

    let source_name = source
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "regression case directory name must be UTF-8".to_string())?;
    if source_name != case.id {
        return Err(format!(
            "case id ({}) does not match directory name ({source_name})",
            case.id
        ));
    }
    let staged = staging_root.join(source_name);
    std::fs::create_dir(&staged).map_err(|error| error.to_string())?;
    write_new(&staged.join("case.json"), &case_bytes)?;

    match &case.repro {
        Repro::Savestate { state_sha1, .. } => {
            stage_state(source, &staged, state_sha1, aggregate_state_bytes)?;
        }
        Repro::InputReplay { start, movie, .. } => {
            let movie_bytes = source
                .read_bounded_member(movie, regression::MAX_REGRESSION_MOVIE_BYTES)
                .map_err(|error| format!("regression movie import rejected: {error}"))?;
            add_bounded_total(
                aggregate_movie_bytes,
                movie_bytes.len(),
                regression::MAX_SUITE_MOVIE_BYTES,
                "movies",
            )?;
            write_new(&staged.join(movie), &movie_bytes)?;
            if start != "reset" {
                stage_state(source, &staged, start, aggregate_state_bytes)?;
            }
        }
    }
    Ok(Some(staged))
}

pub(super) fn add_bounded_total(
    total: &mut u64,
    added: usize,
    limit: u64,
    kind: &str,
) -> Result<(), String> {
    *total = total
        .checked_add(added as u64)
        .ok_or_else(|| format!("regression suite {kind} byte count overflow"))?;
    if *total > limit {
        Err(format!(
            "regression suite {kind} exceeds {limit} aggregate bytes"
        ))
    } else {
        Ok(())
    }
}

fn stage_state(
    source: &MemoryImportDirectory,
    staged: &Path,
    state_id: &str,
    aggregate_state_bytes: &mut u64,
) -> Result<(), String> {
    let name = format!("{state_id}.mss");
    let bytes = source
        .read_bounded_member(
            &name,
            emucap::live::recording_capability::CORE_MAX_RECORDING_STATE_BYTES,
        )
        .map_err(|error| format!("regression state import rejected: {error}"))?;
    add_bounded_total(
        aggregate_state_bytes,
        bytes.len(),
        MAX_SUITE_STATE_BYTES,
        "states",
    )?;
    // Derive the sibling from the validated state ID. Read it via the same
    // retained import directory and count it against the same suite budget.
    let companion = format!("{name}.emucap.json");
    match source.read_bounded_member(&companion, emucap::np2kai_adapter::MAX_STATE_SIDECAR_BYTES) {
        Ok(sidecar) => {
            add_bounded_total(
                aggregate_state_bytes,
                sidecar.len(),
                MAX_SUITE_STATE_BYTES,
                "states",
            )?;
            emucap::np2kai_adapter::validate_state_sidecar(&sidecar, &bytes)
                .map_err(|error| format!("regression state sidecar rejected: {error}"))?;
            write_new(&staged.join(companion), &sidecar)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("regression state sidecar import rejected: {error}")),
    }
    write_new(&staged.join(name), &bytes)
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| format!("failed to stage regression member: {error}"))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("failed to stage regression member: {error}"))
}
