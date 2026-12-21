//! Generate strict, row-free native windows with a dense input movie and a
//! terminal WRAM range. Exercise the whole file API without a live adapter.
use super::*;
use crate::bundle::event::ClockPoint;
use crate::bundle::publish::RecordingStaging;
use crate::bundle::publish_tests::complete_input;
use crate::bundle::recording_manifest::{InputMovieIdentity, TerminalSnapshotRequest};
use std::{fs, path::PathBuf};

#[derive(Clone, Copy, Default)]
struct Variation {
    byte: u8,
    broken_seam: bool,
    press: bool,
}

fn fixture(root: &Path, name: &str, windows: &[u64], variation: Variation) -> (PathBuf, String) {
    let registry = EventContractRegistry::builtin().unwrap();
    let folder = root.join(name);
    fs::create_dir(&folder).unwrap();
    let path = folder.join("campaign.jsonl");
    let mut start = 10;
    let mut index = format!(
        "{}\n",
        json!({"origin":"next_frame_boundary","f_start":start,"f_end":start+windows.iter().sum::<u64>()})
    );
    let mut chain = [0; 32];
    let rom = vec![0u8; 0x8000];
    fs::write(folder.join("media.sfc"), &rom).unwrap();
    for (i, &frames) in windows.iter().enumerate() {
        let id = format!("capture-{name}-{i}");
        let mut stage = RecordingStaging::prepare(&folder, &id).unwrap();
        let mut input = complete_input(&id, frames, 0);
        input.runtime.adapter_id = "mesen2-live".into();
        input.runtime.launch_id = format!("launch-{name}");
        input.runtime.runtime_components_sha256 = Some("aa".repeat(32));
        input.runtime.content.sha1 = None;
        input.runtime.content.sha256 = Some(hex::encode(Sha256::digest(&rom)));
        input.runtime.content.bytes = rom.len() as u64;
        input.event_order = Some(EventOrder::GuestEmission);
        let val = &mut input.validation;
        val.f_start = start;
        val.f_end = start + frames;
        val.terminal.final_frame = val.f_end;
        let req = &mut val.request;
        req.event_classes = registry
            .identities(["frame_boundary", FENCE, BLOCK, "frame_completed"])
            .unwrap();
        let mut movie = String::new();
        let mut writer = stage.open_event_writer(1000, 1024 * 1024, 4096).unwrap();
        let mut seq = 0;
        for frame in start..start + frames {
            let press = if frame == 10 && variation.press {
                "a"
            } else {
                ""
            };
            movie.push_str(&format!("{}:{press}\n", frame - start));
            for (k, idx) in [0, 1, 1, 3].into_iter().enumerate() {
                let class = &req.event_classes[idx];
                let (domain, tick, payload) = if idx == 1 {
                    let time = frame + u64::from(k == 2);
                    let wrong = variation.broken_seam && i == 1 && frame == start && k == 1;
                    (
                        CLOCK,
                        0,
                        json!({"ordinal":0,"epoch":1,"host_write_generation":0,
                        "master":10*time+u64::from(wrong),"cpu":time,"writes":0,"commits":0,"samples":0,
                        "rows_sha256":hex::encode(Sha256::digest([])),"closing":k==2}),
                    )
                } else {
                    ("frame", frame + u64::from(k == 3), json!({}))
                };
                let event = EventEnvelope {
                    sequence: seq,
                    class: class.id.clone(),
                    contract_sha256: class.contract_sha256.clone(),
                    clock: ClockPoint {
                        domain: domain.into(),
                        tick,
                    },
                    frame,
                    payload,
                };
                let mut row = serde_json::to_vec(&event).unwrap();
                row.push(b'\n');
                writer.write_record(&row).unwrap();
                seq += 1;
            }
        }
        val.terminal.counters.events = seq;
        val.terminal.counters.bytes = writer.bytes();
        writer.finish().unwrap();
        let identity = InputMovieIdentity {
            format: crate::input_movie::INPUT_MOVIE_FORMAT.into(),
            port: 0,
            frames,
            bytes: movie.len() as u64,
            sha256: hex::encode(Sha256::digest(movie.as_bytes())),
        };
        stage
            .write_input_movie(movie.as_bytes(), &identity)
            .unwrap();
        req.input_movie = Some(identity);
        let snapshot = TerminalSnapshotRequest {
            label: format!("wram-{name}"),
            memory_type: "snesWorkRam".into(),
            address: 34,
            length: 2,
        };
        stage
            .write_terminal_snapshot(&snapshot, &[7, variation.byte])
            .unwrap();
        req.terminal_snapshots.push(snapshot);
        let window = stage.publish(&registry, input).unwrap();
        chain = campaign::extend_chain(chain, &window.manifest_sha256).unwrap();
        index.push_str(&format!(
            "{}\n",
            json!({"bundle_path":id,"manifest_sha256":window.manifest_sha256})
        ));
        start += frames;
    }
    fs::write(&path, index).unwrap();
    (path, hex::encode(chain))
}

fn run<'a>(data: &'a (PathBuf, String), rom: &'a Path) -> Campaign<'a> {
    Campaign {
        index: &data.0,
        rom,
        copier_header: false,
        chain_sha256: Some(&data.1),
    }
}

#[test]
fn compare_real_publications_with_disjoint_stops_and_distinct_memory_labels() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let left = fixture(root, "first", &[1, 2, 1], Variation::default());
    let right = fixture(root, "second", &[2, 2], Variation::default());
    let rom = root.join("first/media.sfc");
    let a = run(&left, &rom);
    let result = compare_campaigns(a, run(&right, &rom), None).unwrap();
    assert_eq!(result["matches_on_shared_observations"], true);
    assert_eq!(result["independent_launches"], true);
    let c = &result["comparison"];
    assert_eq!(c["frames"]["compared"], 4);
    assert_eq!(c["submitted_output"]["compared"], 0);
    assert_eq!(c["shared_halts"]["compared"], 1);
    assert_eq!(c["shared_halts"]["last_frame"], 13);
    let changed = fixture(
        root,
        "changed",
        &[2, 2],
        Variation {
            byte: 9,
            ..Variation::default()
        },
    );
    let result = compare_campaigns(a, run(&changed, &rom), None).unwrap();
    assert_eq!(result["matches_on_shared_observations"], false);
    let range = &result["comparison"]["shared_halts"]["memory_ranges"]["first_difference"];
    assert_eq!(
        range["first_byte"],
        json!({"address":35,"first":0,"second":9})
    );
    assert_eq!(range["frame"], 13);
    let movie = fixture(
        root,
        "movie",
        &[4],
        Variation {
            press: true,
            ..Variation::default()
        },
    );
    assert!(compare_campaigns(a, run(&movie, &rom), None)
        .unwrap_err()
        .to_string()
        .contains("same complete input movie"));
}

#[test]
fn a_rehashed_break_at_the_last_halt_never_publishes_an_archive_or_a_comparison() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let good = fixture(root, "good", &[4], Variation::default());
    let bad = fixture(
        root,
        "bad",
        &[3, 1],
        Variation {
            broken_seam: true,
            ..Variation::default()
        },
    );
    let rom = root.join("good/media.sfc");
    let a = run(&good, &rom);
    let b = run(&bad, &rom);
    let archive = root.join("broken.tar.zst");
    for res in [
        compare_campaigns(a, b, None),
        compare_campaigns(b, a, None),
        pack_campaign(&bad.0, &bad.1, &rom, false, &archive),
    ] {
        let err = res.unwrap_err();
        assert!(
            format!("{err:#}").contains("lineage window seam differs"),
            "{err:#}"
        );
    }
    assert!(!archive.exists());
    assert_eq!(fs::read_dir(root).unwrap().count(), 2);
}

#[test]
fn whole_archive_replays_after_relocation_and_rejects_partial_publication() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (index, chain) = fixture(root, "original", &[1, 2], Variation::default());
    let rom = root.join("cartridge.bin");
    fs::rename(root.join("original/media.sfc"), &rom).unwrap();
    fs::write(root.join("original/ignore.txt"), b"unlisted").unwrap();
    let before = lookup_campaign(&index, &rom, false, Query::default(), None).unwrap();
    let archive = root.join("private.data");
    let packed = pack_campaign(&index, &chain, &rom, false, &archive).unwrap();
    assert_eq!(packed["windows"], 2);
    assert_eq!(packed["files"], 9);
    let sha = packed["archive_sha256"].as_str().unwrap();
    let bytes = fs::read(&archive).unwrap();
    assert_eq!(hex::encode(Sha256::digest(&bytes)), sha);
    assert!(pack_campaign(&index, &chain, &rom, false, &archive).is_err());
    fs::rename(root.join("original"), root.join("moved")).unwrap();
    // Only the archive and cartridge paths are known to the reader.
    let direct = Campaign {
        index: &archive,
        rom: &rom,
        copier_header: false,
        chain_sha256: Some(&chain),
    };
    assert_eq!(direct.lookup(Query::default(), None).unwrap(), before);
    assert_eq!(
        direct
            .lookup_checked(
                Query::default(),
                before["input_movie_sha256"].as_str(),
                Some(sha)
            )
            .unwrap(),
        before
    );
    let restored = root.join("new");
    let broken = root.join("damaged");
    let mut extended = bytes.clone();
    extended.push(0);
    for bad in [&bytes[..bytes.len() - 1], extended.as_slice()] {
        fs::write(&broken, bad).unwrap();
        assert!(Campaign {
            index: &broken,
            ..direct
        }
        .lookup(Query::default(), None)
        .is_err());
        assert!(restore_campaign(&broken, &chain, &rom, false, &restored, None).is_err());
        assert!(!restored.exists());
    }
    let wrong = "ff".repeat(32);
    let bad_digest = direct
        .lookup_checked(Query::default(), None, Some(&wrong))
        .unwrap_err();
    assert!(bad_digest.to_string().contains("archive digest mismatch"));
    for pin in [None, Some(wrong.as_str())] {
        assert!(Campaign {
            chain_sha256: pin,
            ..direct
        }
        .lookup(Query::default(), None)
        .is_err());
    }
    assert!(direct.lookup(Query::default(), Some(&wrong)).is_err());
    assert!(Campaign {
        rom: &broken,
        ..direct
    }
    .lookup(Query::default(), None)
    .is_err());
    assert!(restore_campaign(&archive, &wrong, &rom, false, &restored, None).is_err());
    assert!(restore_campaign(&archive, &chain, &rom, false, &restored, Some(&wrong)).is_err());
    assert!(restore_campaign(&archive, &chain, &broken, false, &restored, Some(sha)).is_err());
    assert_eq!(fs::read_dir(root).unwrap().count(), 4);
    let result = restore_campaign(&archive, &chain, &rom, false, &restored, Some(sha)).unwrap();
    assert_eq!(result["expanded_bytes"], packed["expanded_bytes"]);
    assert_eq!(fs::read_dir(&restored).unwrap().count(), 3);
    assert!(restore_campaign(&archive, &chain, &rom, false, &restored, Some(sha)).is_err());
    let portable = restored.join("campaign.jsonl");
    let after = lookup_campaign(&portable, &rom, false, Query::default(), None).unwrap();
    assert_eq!(before, after);
    let plain = Campaign {
        index: &portable,
        ..direct
    };
    assert!(plain
        .lookup_checked(Query::default(), None, Some(sha))
        .is_err());
    let second = root.join("again.tar.zst");
    let repacked = pack_campaign(&portable, &chain, &rom, false, &second).unwrap();
    assert_eq!(repacked["archive_sha256"], sha);
    assert_eq!(fs::read(second).unwrap(), bytes);
}

#[test]
fn a_second_pass_checks_the_same_compressed_bytes_even_without_a_receipt() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let data = fixture(root, "source", &[1, 2], Variation::default());
    let rom = root.join("source/media.sfc");
    let archive = root.join("campaign.tar.zst");
    pack_campaign(&data.0, &data.1, &rom, false, &archive).unwrap();
    let campaign = Campaign {
        index: &archive,
        ..run(&data, &rom)
    };
    let mut source = campaign.open(None).unwrap();
    let before = source.replay(Query::default(), None, &mut ()).unwrap();

    // Recompress in place. The manifest chain and every member remain valid.
    let bytes = fs::read(&archive).unwrap();
    let tar = zstd::decode_all(bytes.as_slice()).unwrap();
    let other = zstd::encode_all(tar.as_slice(), 1).unwrap();
    assert_ne!(bytes, other);
    fs::write(&archive, other).unwrap();
    assert_eq!(campaign.lookup(Query::default(), None).unwrap(), before);
    let error = source.replay(Query::default(), None, &mut ()).unwrap_err();
    assert!(error.to_string().contains("archive digest mismatch"));
}

#[test]
fn archive_and_directory_comparisons_return_the_same_terminal_byte() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let left = fixture(root, "left", &[1, 2, 1], Variation::default());
    let right = fixture(
        root,
        "right",
        &[2, 1, 1],
        Variation {
            byte: 9,
            ..Variation::default()
        },
    );
    let rom = root.join("left/media.sfc");
    let (a, b) = (run(&left, &rom), run(&right, &rom));
    let expected = compare_campaigns(a, b, None).unwrap();
    let difference = &expected["comparison"]["shared_halts"]["memory_ranges"]["first_difference"];
    assert_eq!(difference["frame"], 12);
    assert_eq!(
        difference["first_byte"],
        json!({"address":35,"first":0,"second":9})
    );
    let files = [root.join("a.tar.zst"), root.join("b.tar.zst")];
    let packed = [(a, &files[0]), (b, &files[1])].map(|(side, file)| {
        pack_campaign(side.index, side.chain_sha256.unwrap(), &rom, false, file).unwrap()
    });
    let x = Campaign {
        index: &files[0],
        ..a
    };
    let y = Campaign {
        index: &files[1],
        ..b
    };
    for (first, second) in [(a, y), (x, b), (x, y)] {
        assert_eq!(compare_campaigns(first, second, None).unwrap(), expected);
    }
    let pins = packed
        .each_ref()
        .map(|report| report["archive_sha256"].as_str());
    assert_eq!(
        compare_campaigns_checked(x, y, None, pins).unwrap(),
        expected
    );
    for (side, which) in [(0, "first"), (1, "second")] {
        let mut wrong = pins;
        wrong[side] = pins[1 - side];
        let error = compare_campaigns_checked(x, y, None, wrong).unwrap_err();
        assert!(error.to_string().contains(which));
        assert!(format!("{error:#}").contains("archive digest mismatch"));
    }
}

#[test]
fn a_resealed_archive_must_pass_the_publication_checks_after_the_selected_frame() {
    // Alter just the last recording's declared row count. Cover the change
    // with new digest pins while preserving all member and header bytes.
    use std::io::Cursor;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let data = fixture(root, "last", &[2, 1], Variation::default());
    let rom = root.join("last/media.sfc");
    let valid = root.join("valid.tar.zst");
    pack_campaign(&data.0, &data.1, &rom, false, &valid).unwrap();
    let mut tar = zstd::decode_all(fs::File::open(&valid).unwrap()).unwrap();
    let mut archive = tar::Archive::new(Cursor::new(&tar));
    let entries: std::collections::BTreeMap<_, _> = archive
        .entries()
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            let offset = e.raw_file_position() as usize;
            (
                e.path().unwrap().into_owned(),
                offset..offset + e.size() as usize,
            )
        })
        .collect();
    let first = entries[Path::new("window-00000/manifest.json")].clone();
    let last = entries[Path::new("window-00001/manifest.json")].clone();
    let index = entries[Path::new("campaign.jsonl")].clone();
    let mut m: RecordingManifest = serde_json::from_slice(&tar[last.clone()]).unwrap();
    let events = m
        .members
        .iter_mut()
        .find(|m| m.role == MemberRole::Events)
        .unwrap();
    assert_eq!(events.records, Some(4));
    events.records = Some(5);
    let mut bytes = serde_json::to_vec_pretty(&m).unwrap();
    bytes.push(b'\n');
    let old = hex::encode(Sha256::digest(&tar[last.clone()]));
    let new = hex::encode(Sha256::digest(&bytes));
    let rewritten = std::str::from_utf8(&tar[index.clone()])
        .unwrap()
        .replace(&old, &new);
    tar[last].copy_from_slice(&bytes);
    tar[index].copy_from_slice(rewritten.as_bytes());
    let chain = campaign::extend_chain([0; 32], &hex::encode(Sha256::digest(&tar[first]))).unwrap();
    let chain = campaign::extend_chain(chain, &new).unwrap();
    let broken = root.join("broken.tar.zst");
    let bytes = zstd::encode_all(tar.as_slice(), 3).unwrap();
    let digest = hex::encode(Sha256::digest(&bytes));
    fs::write(&broken, bytes).unwrap();
    let chain = hex::encode(chain);
    let source = Campaign {
        index: &broken,
        rom: &rom,
        copier_header: false,
        chain_sha256: Some(&chain),
    };
    let query = Query {
        frame: Some(10),
        ..Query::default()
    };
    let err = source
        .lookup_checked(query, None, Some(&digest))
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("recording member hash, counters, or integrity mismatch"),
        "{err:#}"
    );
}
