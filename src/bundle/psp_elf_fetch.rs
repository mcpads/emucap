//! Compare an Allegrex dispatch with the initial load bytes of the primary PSP executable.
use super::{
    dispatch_samples::Samples,
    instruction_trace::{number, verify_checked_window_observing},
    psp_launch_module::{self, LoadSegment, Module},
    psp_save_boundary::CPU,
    publish::verify_published_recording,
};
use crate::{event_contracts::EventContractRegistry, path_safety};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn ram_address(pc: u32) -> Option<u32> {
    let physical = pc & 0x3fff_ffff;
    (0x0800_0000..0x0c00_0000)
        .contains(&physical)
        .then_some(physical)
}

#[derive(Clone, Copy, Serialize)]
#[serde(tag = "source", rename_all = "snake_case")]
enum LoadByte {
    Outside,
    ZeroFill { segment: usize },
    File { segment: usize, offset: u64 },
}

#[derive(Clone, Copy)]
struct Segment {
    index: usize,
    start: u32,
    file: u64,
    file_size: u32,
}

struct LoadImage {
    elf: Vec<u8>,
    base: u64,
    // Each key changes the winning load segment starting at this physical byte.
    regions: BTreeMap<u32, Option<Segment>>,
}

impl LoadImage {
    fn parse(elf: Vec<u8>, base: u64, module: Option<&Module>) -> Result<Self> {
        ensure!(
            elf.len() >= 52 && elf.starts_with(b"\x7fELF\x01\x01\x01") && elf[18..20] == [8, 0],
            "expected a little-endian MIPS ELF32 executable"
        );
        ensure!(
            elf[42..44] == [32, 0],
            "unexpected ELF program header stride"
        );
        let kind = u16::from_le_bytes(elf[16..18].try_into()?);
        ensure!(
            kind == 2 || (module.is_some() && matches!(kind, 3 | 0xffa0)),
            "relocatable PSP ELF requires a native primary module fence"
        );
        let bias = module.map_or(0, |m| m.load_bias);
        if let Some(m) = module {
            ensure!(
                m.elf_offset == base
                    && m.elf_bytes == elf.len() as u64
                    && (kind != 2 || bias == 0)
                    && word(&elf, 24).checked_add(bias) == Some(m.entry_pc),
                "PSP loaded entry or ELF member differs from the primary image"
            );
        }
        let offset = word(&elf, 28) as usize;
        let count = u16::from_le_bytes(elf[44..46].try_into()?) as usize;
        let table = elf
            .get(
                offset
                    ..offset
                        .checked_add(count * 32)
                        .context("program table overflow")?,
            )
            .context("truncated ELF program headers")?;
        let mut regions: BTreeMap<u32, Option<Segment>> = BTreeMap::new();
        let mut loads = 0;
        for (index, header) in table.as_chunks::<32>().0.iter().enumerate() {
            if word(header, 0) != 1 {
                continue;
            }
            let file = u64::from(word(header, 4));
            let vaddr = word(header, 8);
            let size = word(header, 16);
            let mem = word(header, 20);
            ensure!(
                size <= mem && file + u64::from(size) <= elf.len() as u64,
                "invalid ELF file-backed load range"
            );
            let loaded_addr = vaddr
                .checked_add(bias)
                .context("PSP loaded address overflow")?;
            if let Some(m) = module {
                let expected = LoadSegment {
                    index: index as u32,
                    address: loaded_addr,
                    file_offset: file as u32,
                    file_size: size,
                    memory_size: mem,
                };
                ensure!(
                    m.segments.get(loads) == Some(&expected),
                    "PSP native load segment differs from the ELF program header"
                );
            }
            loads += 1;
            if mem == 0 {
                continue;
            }
            let start =
                ram_address(loaded_addr).context("ELF load segment outside PSP main RAM")?;
            ensure!(
                start.checked_add(mem).is_some_and(|end| end <= 0x0c00_0000),
                "ELF load segment crosses PSP main RAM boundary"
            );
            let end = start + mem;
            let successor = regions.range(..=end).next_back().and_then(|(_, s)| *s);
            // The loader applies segments in table order, replacing any overlapping bytes.
            let covered: Vec<_> = regions.range(start..end).map(|(&k, _)| k).collect();
            for k in covered {
                regions.remove(&k);
            }
            regions.insert(
                start,
                Some(Segment {
                    index,
                    start,
                    file,
                    file_size: size,
                }),
            );
            regions.insert(end, successor);
        }
        ensure!(
            loads != 0 && module.is_none_or(|m| m.segments.len() == loads),
            "PSP load segment count differs from image"
        );
        Ok(Self { elf, base, regions })
    }

    fn word_at(&self, pc: u32) -> ([LoadByte; 4], Option<u32>) {
        let mut sources = [LoadByte::Outside; 4];
        let mut bytes = [0; 4];
        let mut complete = true;
        if let Some(start) = ram_address(pc) {
            for i in 0..4 {
                let addr = start + i as u32;
                let Some(seg) = self
                    .regions
                    .range(..=addr)
                    .next_back()
                    .and_then(|(_, s)| *s)
                else {
                    complete = false;
                    continue;
                };
                let delta = addr - seg.start;
                if delta >= seg.file_size {
                    sources[i] = LoadByte::ZeroFill { segment: seg.index };
                } else {
                    let pos = seg.file + u64::from(delta);
                    sources[i] = LoadByte::File {
                        segment: seg.index,
                        offset: self.base + pos,
                    };
                    bytes[i] = self.elf[pos as usize];
                }
            }
        } else {
            complete = false;
        }
        (sources, complete.then(|| u32::from_le_bytes(bytes)))
    }
}

fn hash_bytes(mut stream: impl Read, hash: &mut Sha256) -> Result<u64> {
    let mut buffer = [0; 64 * 1024];
    let mut bytes = 0;
    loop {
        let n = stream.read(&mut buffer)?;
        if n == 0 {
            return Ok(bytes);
        }
        hash.update(&buffer[..n]);
        bytes += n as u64;
    }
}

fn image(path: &Path, expected: u64, sha: &str, module: Option<&Module>) -> Result<LoadImage> {
    let mut file = path_safety::open_regular_file_no_follow(path)?;
    ensure!(
        file.metadata()?.len() == expected,
        "primary launch image size mismatch"
    );
    let mut header = [0u8; 40];
    file.read_exact(&mut header)?;
    let mut hash = Sha256::new();
    hash.update(header);
    let packed = header.starts_with(b"\0PBP");
    let (start, end) = if packed {
        let offsets: Vec<_> = (8..40)
            .step_by(4)
            .map(|i| u64::from(word(&header, i)))
            .collect();
        ensure!(
            offsets[0] >= 40 && offsets.windows(2).all(|w| w[0] <= w[1]) && offsets[7] <= expected,
            "bad PBP member boundaries"
        );
        (offsets[6], offsets[7])
    } else {
        (0, expected)
    };
    ensure!(
        end - start <= 256 * 1024 * 1024,
        "ELF member exceeds 256 MiB reader bound"
    );
    let mut elf = Vec::new();
    let remaining = if packed {
        ensure!(
            hash_bytes(file.by_ref().take(start - 40), &mut hash)? == start - 40,
            "truncated PBP prefix"
        );
        end - start
    } else {
        elf.extend(header);
        end - 40
    };
    let first = elf.len();
    ensure!(
        file.by_ref().take(remaining).read_to_end(&mut elf)? as u64 == remaining,
        "truncated ELF member"
    );
    hash.update(&elf[first..]);
    ensure!(
        hash_bytes(file.by_ref().take(expected - end + 1), &mut hash)? == expected - end,
        "primary image length changed"
    );
    ensure!(
        hex::encode(hash.finalize()) == sha,
        "PSP file differs from the primary launch image"
    );
    LoadImage::parse(elf, start, module)
}

#[derive(Serialize)]
pub struct Receipt {
    #[serde(skip_serializing_if = "Option::is_none")]
    typed_dispatch: Option<super::mips_decode::Dispatch>,
    manifest_sha256: String,
    image_sha256: String,
    pc: u32,
    executable_offset: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    primary_module: Option<Module>,
    load_bytes: [LoadByte; 4],
    initial_word: Option<u32>,
    instruction_records: u64,
    matching_dispatches: u64,
    differing_dispatches: u64,
    unmapped_dispatches: u64,
    matched: Samples,
    differed: Samples,
    unmapped: Samples,
}

pub fn lookup(dir: &Path, digest: &str, input: &Path, address: u64) -> Result<Receipt> {
    lookup_dispatch(dir, digest, input, address, None)
}

pub fn lookup_dispatch(
    dir: &Path,
    digest: &str,
    input: &Path,
    address: u64,
    typed_ordinal: Option<u64>,
) -> Result<Receipt> {
    let pc = u32::try_from(address)?;
    ensure!(pc & 3 == 0, "expected a word-aligned Allegrex PC");
    let registry = EventContractRegistry::builtin()?;
    let checked = verify_published_recording(dir, &registry)?;
    let m = &checked.manifest;
    ensure!(
        checked.manifest_sha256.eq_ignore_ascii_case(digest)
            && m.runtime.system == "psp"
            && m.runtime.adapter_id == "ppsspp-rust-ws"
            && m.request.event_classes.iter().any(|e| e.id == CPU),
        "expected a digest-bound PPSSPP Allegrex instruction interval"
    );
    let sha = m
        .runtime
        .content
        .sha256
        .as_deref()
        .context("missing primary image SHA-256")?;
    let module = psp_launch_module::opening(&checked)?;
    let load = image(input, m.runtime.content.bytes, sha, module.as_ref())?;
    let (load_bytes, initial_word) = load.word_at(pc);
    let mut selection = super::mips_decode::Selection::new(typed_ordinal, address);
    let mut r = Receipt {
        typed_dispatch: None,
        manifest_sha256: checked.manifest_sha256.clone(),
        image_sha256: sha.into(),
        pc,
        executable_offset: load.base,
        primary_module: module,
        load_bytes,
        initial_word,
        instruction_records: 0,
        matching_dispatches: 0,
        differing_dispatches: 0,
        unmapped_dispatches: 0,
        matched: Samples::default(),
        differed: Samples::default(),
        unmapped: Samples::default(),
    };
    let trace = verify_checked_window_observing(checked, digest, &registry, None, |e| {
        let observed_pc = u32::try_from(number(e, "pc")?)?;
        let opcode = u32::try_from(number(e, "opcode")?)?;
        let expected = load.word_at(observed_pc).1;
        selection.observe(e, observed_pc, || {
            let relation = match expected {
                Some(word) if word == opcode => "matches_load_image",
                Some(_) => "differs_from_load_image",
                None => "outside_load_image",
            };
            super::mips_decode::allegrex_dispatch(observed_pc, opcode, relation, e)
        })?;
        let group = match expected {
            Some(w) if w == opcode => {
                r.matching_dispatches += 1;
                &mut r.matched
            }
            Some(_) => {
                r.differing_dispatches += 1;
                &mut r.differed
            }
            None => {
                r.unmapped_dispatches += 1;
                &mut r.unmapped
            }
        };
        if observed_pc == pc {
            group.record(number(e, "ordinal")?, e.clock.tick, opcode);
        }
        Ok(())
    })?
    .receipt;
    ensure!(
        trace.producer_coverage.verified()
            && trace.psp_primary_module == r.primary_module
            && trace.instruction_records
                == r.matching_dispatches + r.differing_dispatches + r.unmapped_dispatches,
        "missing native Allegrex dispatch coverage"
    );
    r.instruction_records = trace.instruction_records;
    r.typed_dispatch = selection.finish()?;
    Ok(r)
}

#[cfg(test)]
#[path = "psp_elf_fetch_tests.rs"]
mod tests;
