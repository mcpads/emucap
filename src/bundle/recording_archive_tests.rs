use std::fs;
use std::io::Read;
use std::path::Path;

use super::publish::{PublishedRecording, RecordingStaging};
use super::publish_tests::{
    complete_input, publish_initial_snapshot, publish_partial, write_exact,
};
use super::recording_archive::{pack, restore, ArchiveFile, RestoreStage};
use super::recording_manifest::{
    ExecutionOutcome, InputMovieIdentity, Integrity, OperationOutcome,
};
use crate::event_contracts::EventContractRegistry;
use sha2::{Digest, Sha256};

fn fixture(root: &Path) -> PublishedRecording {
    let id = "capture-archive";
    let mut stage = RecordingStaging::prepare(root, id).unwrap();
    let movie = b"0:right\n1:a,b\n";
    let input = InputMovieIdentity {
        format: crate::input_movie::INPUT_MOVIE_FORMAT.into(),
        port: 0,
        frames: 2,
        bytes: movie.len() as u64,
        sha256: hex::encode(Sha256::digest(movie)),
    };
    stage.write_input_movie(movie, &input).unwrap();
    let mut data = complete_input(id, 2, write_exact(&mut stage, 2));
    data.validation.request.input_movie = Some(input);
    stage
        .publish(&EventContractRegistry::builtin().unwrap(), data)
        .unwrap()
}

#[test]
fn archive_staging_is_private_and_cannot_replace_a_late_destination() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let output = root.join("existing");
    let file = ArchiveFile::new(root).unwrap();
    let staged = fs::read_dir(root).unwrap().next().unwrap().unwrap().path();
    crate::private_fs::verify_private_file(&staged).unwrap();
    fs::write(&output, b"keep").unwrap();
    assert!(file.publish(&output).is_err());
    assert!(!staged.exists());
    assert_eq!(fs::read(&output).unwrap(), b"keep");

    let stage = RestoreStage::new(root).unwrap();
    let staging = stage.path().to_owned();
    crate::private_fs::verify_private_dir(&staging).unwrap();
    crate::private_fs::write_private_file(&staging.join("member"), b"private").unwrap();
    let destination = root.join("capture");
    fs::create_dir(&destination).unwrap();
    assert!(stage.publish(&destination).is_err());
    assert!(!staging.exists());
    assert_eq!(fs::read_dir(destination).unwrap().count(), 0);
}

#[test]
fn independent_tar_reader_and_verified_restore_reproduce_every_byte() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let bundle = fixture(tmp.path());
    let pin = &bundle.manifest_sha256;
    let path = tmp.path().join("recording.tar.zst");
    let packed = pack(&bundle.bundle_path, pin, &path).unwrap();
    crate::private_fs::verify_private_file(&path).unwrap();
    assert_eq!(packed.integrity, Integrity::Complete);
    assert_eq!(packed.members, 2);
    let unpacked = restore(&path, pin, dest.path()).unwrap();
    assert_eq!(packed.expanded_bytes, unpacked.expanded_bytes);
    assert_eq!(packed.archive_bytes, fs::metadata(&path).unwrap().len());
    assert_eq!(packed.archive_bytes, unpacked.archive_bytes);
    assert_eq!(
        unpacked.path,
        dest.path().join("capture-archive").canonicalize().unwrap()
    );
    let mut archive =
        tar::Archive::new(zstd::Decoder::new(fs::File::open(&path).unwrap()).unwrap());
    let mut n = 0;
    let mut total = 0;
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        assert!(entry.header().entry_type().is_file());
        let key = entry.path().unwrap().into_owned();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        assert_eq!(fs::read(bundle.bundle_path.join(&key)).unwrap(), data);
        assert_eq!(fs::read(unpacked.path.join(&key)).unwrap(), data);
        n += 1;
        total += data.len() as u64;
    }
    assert_eq!((n, total), (3, packed.expanded_bytes));
}

#[test]
fn preserves_initial_state_and_both_snapshot_directories() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let bundle = publish_initial_snapshot(tmp.path(), true);
    let pin = &bundle.manifest_sha256;
    let archive = tmp.path().join("all.tar.zst");
    assert_eq!(pack(&bundle.bundle_path, pin, &archive).unwrap().members, 6);
    let restored = restore(&archive, pin, dest.path()).unwrap();
    assert_eq!(restored.members, 6);
    for member in &bundle.manifest.members {
        assert_eq!(
            fs::read(restored.path.join(&member.path)).unwrap(),
            fs::read(bundle.bundle_path.join(&member.path)).unwrap()
        );
    }
}

#[test]
fn loss_and_a_partial_final_line_survive_without_an_integrity_upgrade() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let (partial, raw) = publish_partial(tmp.path());
    let id = "capture-dropped";
    let mut stage = RecordingStaging::prepare(tmp.path(), id).unwrap();
    let mut input = complete_input(id, 2, write_exact(&mut stage, 2));
    let report = &mut input.validation.terminal;
    report.operation_outcome = OperationOutcome::Failed;
    report.execution_outcome = ExecutionOutcome::LossDetected;
    report.claimed_integrity = Integrity::Lossy;
    report.counters.dropped = 1;
    report.loss.dropped = 1;
    let lossy = stage
        .publish(&EventContractRegistry::builtin().unwrap(), input)
        .unwrap();
    for (bundle, expected) in [
        (partial, Integrity::Unverifiable),
        (lossy, Integrity::Lossy),
    ] {
        let pin = &bundle.manifest_sha256;
        let path = tmp
            .path()
            .join(format!("{}.tar.zst", bundle.manifest.capture_id));
        assert_eq!(
            pack(&bundle.bundle_path, pin, &path).unwrap().integrity,
            expected
        );
        let restored = restore(&path, pin, dest.path()).unwrap();
        assert_eq!(restored.integrity, expected);
        assert_eq!(
            fs::read(restored.path.join("manifest.json")).unwrap(),
            fs::read(bundle.bundle_path.join("manifest.json")).unwrap()
        );
        if expected == Integrity::Unverifiable {
            assert_eq!(
                fs::read(restored.path.join("events/segment-000.ndjson")).unwrap(),
                raw
            );
        }
    }
}

#[test]
fn refuses_clobber_wrong_pin_and_source_mutation() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let bundle = fixture(tmp.path());
    let pin = &bundle.manifest_sha256;
    let wrong = "ff".repeat(32);
    let path = tmp.path().join("recording.tar.zst");
    assert!(pack(&bundle.bundle_path, pin, &bundle.bundle_path.join("bad")).is_err());
    assert!(pack(&bundle.bundle_path, &wrong, &path).is_err());
    assert!(!path.exists());
    pack(&bundle.bundle_path, pin, &path).unwrap();
    let before = fs::read(&path).unwrap();
    assert!(pack(&bundle.bundle_path, pin, &path).is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(restore(&path, &wrong, dest.path()).is_err());
    assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 0);
    let target = dest.path().join("capture-archive");
    fs::create_dir(&target).unwrap();
    assert!(restore(&path, pin, dest.path()).is_err());
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    fs::write(target.join("user-file"), b"keep").unwrap();
    assert!(restore(&path, pin, dest.path()).is_err());
    assert_eq!(fs::read(target.join("user-file")).unwrap(), b"keep");
    fs::write(
        bundle.bundle_path.join("events/segment-000.ndjson"),
        b"corrupt\n",
    )
    .unwrap();
    let output = tmp.path().join("invalid.tar.zst");
    assert!(pack(&bundle.bundle_path, pin, &output).is_err());
    assert!(!output.exists());
}

#[test]
fn corrupt_or_extended_streams_do_not_publish_partial_captures() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let bundle = fixture(tmp.path());
    let pin = &bundle.manifest_sha256;
    let path = tmp.path().join("recording.tar.zst");
    pack(&bundle.bundle_path, pin, &path).unwrap();
    let compressed = fs::read(&path).unwrap();
    let raw = zstd::decode_all(compressed.as_slice()).unwrap();
    let first = 512
        + fs::metadata(bundle.bundle_path.join("manifest.json"))
            .unwrap()
            .len()
            .next_multiple_of(512) as usize;
    let corrupt = tmp.path().join("corrupt.tar.zst");
    let reject = |bytes: &[u8]| {
        fs::write(&corrupt, bytes).unwrap();
        assert!(restore(&corrupt, pin, dest.path()).is_err());
        assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 0);
    };
    reject(&compressed[..compressed.len() - 1]);
    reject(&[compressed.as_slice(), compressed.as_slice()].concat());
    reject(&[compressed.as_slice(), b"extra"].concat());
    let mutate = |index| {
        let mut changed = raw.clone();
        changed[index] ^= 1;
        reject(&zstd::encode_all(changed.as_slice(), 1).unwrap());
    };
    for index in [0, 512, first, first + 512, first + 1023, raw.len() - 1] {
        mutate(index);
    }
    let mut extra = raw.clone();
    extra.extend_from_slice(&[0; 512]);
    reject(&zstd::encode_all(extra.as_slice(), 1).unwrap());
    // Even a well-formed tar symlink with a fresh checksum is outside the profile.
    let mut link = tar::Header::new_ustar();
    link.set_entry_type(tar::EntryType::Symlink);
    link.set_path("events/segment-000.ndjson").unwrap();
    link.set_link_name("../elsewhere").unwrap();
    link.set_size(0);
    link.set_cksum();
    let mut changed = raw;
    changed[first..first + 512].copy_from_slice(link.as_bytes());
    reject(&zstd::encode_all(changed.as_slice(), 1).unwrap());
}

#[test]
fn a_pinned_manifest_alone_cannot_authorize_a_path_or_upgrade_bad_counters() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let bundle = fixture(tmp.path());
    let path = tmp.path().join("tampered.tar.zst");
    for case in ["path", "count", "bound", "capture"] {
        let mut m = bundle.manifest.clone();
        match case {
            "path" => m.members[0].path = "../escape".into(),
            "count" => m.counters.events += 1,
            "bound" => m.members[0].bytes = u64::MAX,
            "capture" => m.capture_id = "../escape".into(),
            _ => unreachable!(),
        }
        let data = serde_json::to_vec(&m).unwrap();
        let pin = hex::encode(Sha256::digest(&data));
        let mut tar = tar::Builder::new(Vec::new());
        tar.append(
            &super::recording_archive::header("manifest.json", data.len() as u64).unwrap(),
            data.as_slice(),
        )
        .unwrap();
        for member in &bundle.manifest.members {
            let file = fs::File::open(bundle.bundle_path.join(&member.path)).unwrap();
            tar.append(
                &super::recording_archive::header(&member.path, member.bytes).unwrap(),
                file,
            )
            .unwrap();
        }
        fs::write(
            &path,
            zstd::encode_all(tar.into_inner().unwrap().as_slice(), 1).unwrap(),
        )
        .unwrap();
        let error = restore(&path, &pin, dest.path()).unwrap_err();
        assert_eq!(
            fs::read_dir(dest.path()).unwrap().count(),
            0,
            "{case}: {error}"
        );
        assert!(!tmp.path().join("escape").exists());
    }
}
