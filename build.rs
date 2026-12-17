// 빌드 시점의 emucap git hash를 바이너리에 임베드한다 — status.server_build로 노출해, 실행 중인 MCP가
// 어느 커밋에서 빌드됐는지 확인 가능하게(재빌드 안 하면 옛 hash 그대로라 stale 감지). launch-time env가
// 아니라 build-time 임베드여야 옳다: 소스 재빌드 없이 재실행하면 바이너리는 옛 것이므로 옛 hash가 맞다.
use std::process::Command;

fn git(manifest_dir: &str, args: &[&str]) -> Option<String> {
    Command::new("git")
        .arg("-C")
        .arg(manifest_dir)
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Revision of the Git work tree whose top level is this package. A source tree unpacked inside
/// another repository has no revision of its own, so that repository's HEAD is not reported.
fn git_revision(manifest_dir: &str) -> Option<String> {
    let top_level = git(manifest_dir, &["rev-parse", "--show-toplevel"])?;
    let same_tree =
        std::fs::canonicalize(top_level).ok()? == std::fs::canonicalize(manifest_dir).ok()?;
    let hash = git(manifest_dir, &["rev-parse", "--short", "HEAD"]).filter(|hash| !hash.is_empty());
    let hash = hash.filter(|_| same_tree)?;
    // dirty: tracked edits, staged changes, and untracked production files all invalidate a
    // release/runtime-proof identity. `git diff` alone misses untracked source modules.
    let dirty = git(
        manifest_dir,
        &[
            "status",
            "--porcelain",
            "--untracked-files=normal",
            "--ignore-submodules",
        ],
    )
    .is_none_or(|status| !status.is_empty());
    Some(if dirty { format!("{hash}-dirty") } else { hash })
}

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    // EMUCAP_BUILD_REVISION names the revision of a source tree that carries no Git metadata.
    println!("cargo:rerun-if-env-changed=EMUCAP_BUILD_REVISION");
    let build = std::env::var("EMUCAP_BUILD_REVISION")
        .ok()
        .map(|revision| revision.trim().to_string())
        .filter(|revision| !revision.is_empty())
        .or_else(|| git_revision(&manifest_dir))
        .unwrap_or_else(|| "unknown".to_string());
    // OUT_DIR에 hash 파일을 쓰고 소스에서 include_str!로 읽는다 — env!(cargo:rustc-env)는 build-script env
    // 변경을 소스 재컴파일에 반영 못 하는 함정이 있어 갱신된 hash가 바이너리에 안 실렸다. include_str!은 cargo가
    // 파일 의존성을 추적하므로 hash 파일이 바뀌면 그 소스가 확실히 재컴파일된다.
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
    std::fs::write(format!("{out_dir}/emucap_build_hash"), &build).expect("write build hash");
    // 커밋·체크아웃·reset마다 갱신해야 hash가 최신이 된다. `.git/HEAD`는 symref라 커밋 시 내용이 안 바뀌어
    // 트리거가 안 된다 — `.git/logs/HEAD`(HEAD 이동마다 append)를 쓴다. `.git/index`는 스테이징(=-dirty 근거)
    // 변화를 잡는다. (working-tree만 바뀌면 cargo가 패키지 파일 변화로 build.rs를 재실행하니 -dirty가 갱신된다.)
    println!("cargo:rerun-if-changed=.git/logs/HEAD");
    println!("cargo:rerun-if-changed=.git/index");
}
