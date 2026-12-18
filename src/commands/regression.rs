use std::path::Path;

use emucap::analysis::bisect::{CmpOp, Predicate};
use emucap::analysis::regression::{save_case, Case, Expect, Repro, RomRef, CASE_FORMAT_VERSION};

/// memory_type:address:length:op:value 파싱.
fn parse_predicate(s: &str) -> Result<Predicate, String> {
    let p: Vec<&str> = s.split(':').collect();
    if p.len() != 5 {
        return Err("predicate는 memory_type:address:length:op:value".into());
    }
    // MCP와 같은 파서(0x/$ 16진 수용) — CLI만 10진을 강요하던 불일치 해소(#45).
    let length = emucap::numparse::parse_num_str(p[2]).map_err(|e| format!("length: {e}"))?;
    if length == 0 || length > 8 {
        return Err(format!("length는 1~8: {length}"));
    }
    Ok(Predicate {
        memory_type: p[0].into(),
        address: emucap::numparse::parse_num_str(p[1]).map_err(|e| format!("address: {e}"))?,
        length,
        op: CmpOp::parse(p[3])?,
        value: emucap::numparse::parse_num_str(p[4]).map_err(|e| format!("value: {e}"))?,
    })
}

fn rom_identity(rom: &Path, content_id: Option<&str>) -> anyhow::Result<String> {
    let Some(id) = content_id else {
        return Ok(emucap::rom::sha1_of_file(rom)?);
    };
    if !id.strip_prefix("sha256-").is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    }) {
        anyhow::bail!("--content-id requires the sha256-… identifier from managed get_rom_info");
    }
    let extension = rom
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(extension.as_str(), "cue" | "ccd" | "toc" | "m3u" | "gdi") {
        anyhow::bail!("--content-id is only valid for multi-file media descriptors");
    }
    // The CLI has no approval to traverse descriptor members. The live runner
    // compares this explicit pin with the exact managed launch identity.
    emucap::path_safety::open_regular_file_no_follow(rom)?;
    Ok(id.to_owned())
}

fn copy_state(path: &Path, dir: &Path) -> anyhow::Result<String> {
    use emucap::np2kai_adapter::{state_sidecar, validate_state_sidecar, MAX_STATE_SIDECAR_BYTES};
    use emucap::path_safety::{
        atomic_copy_file, atomic_write_file, read_bounded_regular_file_no_follow,
    };
    let state_id = emucap::rom::sha1_of_file(path)?;
    let destination = dir.join(format!("{state_id}.mss"));
    let companion =
        match read_bounded_regular_file_no_follow(&state_sidecar(path), MAX_STATE_SIDECAR_BYTES) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
    atomic_copy_file(path, &destination)?;
    if let Some(bytes) = companion {
        let state = read_bounded_regular_file_no_follow(
            &destination,
            emucap::live::recording_capability::CORE_MAX_RECORDING_STATE_BYTES,
        )?;
        validate_state_sidecar(&bytes, &state)?;
        atomic_write_file(&state_sidecar(&destination), &bytes)?;
    }
    Ok(state_id)
}

#[allow(clippy::too_many_arguments)]
pub fn add(
    suite_dir: &Path,
    id: &str,
    desc: &str,
    from_savestate: Option<&Path>,
    advance: u64,
    from_input: Option<&Path>,
    start: Option<&Path>,
    anchor: Option<&str>,
    predicate: &str,
    rom: &Path,
    content_id: Option<&str>,
    expect: &str,
) -> anyhow::Result<()> {
    if !emucap::path_safety::is_hyphenated_ascii_id(id, 96) {
        anyhow::bail!("id must use ASCII alphanumeric segments separated by single hyphens");
    }
    let dir = suite_dir.join(id);
    if std::fs::symlink_metadata(&dir)
        .ok()
        .is_some_and(|metadata| metadata.file_type().is_symlink())
    {
        anyhow::bail!("case directory is a symlink: {}", dir.display());
    }
    if dir.join("case.json").exists() {
        anyhow::bail!("id 충돌: {id} 이미 존재");
    }
    let pred = parse_predicate(predicate).map_err(|e| anyhow::anyhow!("{e}"))?;
    let expect = match expect {
        "absent" => Expect::Absent,
        "present" => Expect::Present,
        _ => anyhow::bail!("expect는 absent|present"),
    };
    let sha1 = rom_identity(rom, content_id)?;
    std::fs::create_dir_all(&dir)?;

    let repro = match (from_savestate, from_input) {
        (Some(mss), None) => {
            let state_sha1 = copy_state(mss, &dir)?;
            Repro::Savestate {
                state_sha1,
                advance_frames: advance,
            }
        }
        (None, Some(movie)) => {
            emucap::path_safety::atomic_copy_file(movie, &dir.join("inputs.movie"))?;
            let start = match start {
                None => "reset".to_string(),
                Some(s) => copy_state(s, &dir)?,
            };
            let anchor_pred = match anchor {
                Some(s) => Some(parse_predicate(s).map_err(|e| anyhow::anyhow!("{e}"))?),
                None => None,
            };
            Repro::InputReplay {
                start,
                movie: "inputs.movie".into(),
                anchor: anchor_pred,
            }
        }
        _ => anyhow::bail!("--from-savestate 또는 --from-input 중 하나만"),
    };

    let case = Case {
        format_version: CASE_FORMAT_VERSION,
        id: id.into(),
        description: desc.into(),
        rom: RomRef {
            sha1,
            path_hint: rom.display().to_string(),
        },
        repro,
        predicate: pred,
        expect,
    };
    save_case(&dir, &case)?;
    println!("케이스 추가: {}", dir.display());
    Ok(())
}

#[cfg(test)]
#[path = "regression_tests.rs"]
mod tests;
