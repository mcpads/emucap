//! Strict root-only ISO9660 lookup of a Neo Geo CD IPL.TXT and its PRG declarations.
use super::cue_image::mode1_track;
use crate::{cue, path_safety};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

fn hash(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}
fn dual(b: &[u8], i: usize) -> Result<u32> {
    let le = u32::from_le_bytes(b[i..i + 4].try_into()?);
    ensure!(
        le == u32::from_be_bytes(b[i + 4..i + 8].try_into()?),
        "inconsistent ISO9660 extent"
    );
    Ok(le)
}

struct Track {
    raw: Vec<u8>,
    stride: usize,
    index01: u32,
}
impl Track {
    fn offset(&self, lba: u32, within: u32) -> u64 {
        let logical = u64::from(self.index01) + u64::from(lba) + u64::from(within / 2048);
        logical * self.stride as u64
            + if self.stride == 2352 { 16 } else { 0 }
            + u64::from(within % 2048)
    }
    fn read(&self, lba: u32, size: usize) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(size);
        while out.len() < size {
            let offset = usize::try_from(self.offset(lba, out.len() as u32))?;
            if self.stride == 2352 {
                let h = self
                    .raw
                    .get(offset - 16..offset)
                    .context("missing raw data sector")?;
                ensure!(
                    h[0] == 0 && h[1..11] == [255; 10] && h[11] == 0 && h[15] == 1,
                    "invalid MODE1 raw sector header"
                );
            }
            let n = (size - out.len()).min(2048);
            out.extend_from_slice(
                self.raw
                    .get(offset..offset + n)
                    .context("ISO9660 extent exceeds track")?,
            );
        }
        Ok(out)
    }
}
#[derive(Clone, Copy)]
struct Extent {
    lba: u32,
    size: u32,
}
fn record(h: &[u8], volume: u32) -> Result<Extent> {
    ensure!(
        h.len() >= 34 && h[1] == 0 && h[26..28] == [0; 2] && h[28..32] == [1, 0, 0, 1],
        "unsupported ISO9660 directory record"
    );
    let e = Extent {
        lba: dual(h, 2)?,
        size: dual(h, 10)?,
    };
    ensure!(
        u64::from(e.lba) + u64::from(e.size.div_ceil(2048)) <= u64::from(volume),
        "extent exceeds ISO9660 volume"
    );
    Ok(e)
}
fn directory(track: &Track) -> Result<BTreeMap<String, Extent>> {
    let p = track.read(16, 2048)?;
    ensure!(
        &p[..7] == b"\x01CD001\x01" && p[128..132] == [0, 8, 8, 0],
        "expected ISO9660 primary volume with 2048-byte logical blocks"
    );
    let volume = dual(&p, 80)?;
    ensure!(
        volume > 16
            && (u64::from(track.index01) + u64::from(volume)) * track.stride as u64
                <= track.raw.len() as u64,
        "truncated ISO9660 volume"
    );
    let h = &p[156..156 + usize::from(p[156])];
    let root = record(h, volume)?;
    ensure!(
        h[25] & !1 == 2 && root.size <= 1 << 20,
        "invalid ISO9660 root directory"
    );
    let data = track.read(root.lba, root.size as usize)?;
    let mut files = BTreeMap::new();
    let mut i = 0;
    while i < data.len() {
        let n = data[i] as usize;
        if n == 0 {
            let end = ((i / 2048 + 1) * 2048).min(data.len());
            ensure!(
                data[i..end].iter().all(|&x| x == 0),
                "invalid ISO9660 sector padding"
            );
            i = end;
            continue;
        }
        ensure!(
            n >= 34 && i % 2048 + n <= 2048,
            "invalid ISO9660 directory record length"
        );
        let h = data
            .get(i..i + n)
            .context("truncated ISO9660 directory record")?;
        i += n;
        let name = h
            .get(33..33 + usize::from(h[32]))
            .context("truncated ISO9660 name")?;
        if h[25] & 2 != 0 {
            continue;
        }
        let name = std::str::from_utf8(name)?.to_ascii_uppercase();
        let name = name.strip_suffix(";1").unwrap_or(&name);
        if name == "IPL.TXT" || name.ends_with(".PRG") {
            ensure!(h[25] & !1 == 0, "unsupported flags on ISO9660 IPL or PRG");
            let extent = record(h, volume)?;
            ensure!(
                files.insert(name.to_owned(), extent).is_none(),
                "duplicate IPL or PRG directory name"
            );
        }
    }
    Ok(files)
}
#[derive(Serialize)]
pub(super) struct Decl {
    name: String,
    ram_start: u32,
    lba: u32,
    size: u32,
    sha256: String,
    #[serde(skip)]
    bytes: Vec<u8>,
}
#[derive(Serialize)]
pub(super) struct Image {
    cue_sha256: String,
    track: String,
    track_sha256: String,
    sector_bytes: usize,
    index01_sector: u32,
    ipl_lba: u32,
    ipl_sha256: String,
    programs: Vec<Decl>,
}
#[derive(Serialize)]
pub(super) struct Candidate {
    program: usize,
    file_offset: u32,
    track_offset: u64,
    byte: u8,
}
impl Image {
    pub fn load(path: &Path, expected: &str, size: u64) -> Result<Self> {
        let graph = cue::graph_identity(path)?;
        ensure!(
            graph.sha256 == expected && graph.size == size,
            "disc graph differs from recording"
        );
        let descriptor = path_safety::read_bounded_regular_file_no_follow(path, 65535)?;
        let cue_sha256 = hash(&descriptor);
        ensure!(
            cue_sha256 == graph.files[0].sha256,
            "CUE changed since graph verification"
        );
        let text = crate::media_graph::descriptor_text(&descriptor, "CUE")?;
        let first_track = text
            .trim_start_matches('\u{feff}')
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                fields
                    .next()?
                    .eq_ignore_ascii_case("TRACK")
                    .then(|| fields.collect::<Vec<_>>())
            })
            .next()
            .context("missing initial data track")?;
        ensure!(
            matches!(first_track.as_slice(), [number, mode] if *number == "01" && (mode.eq_ignore_ascii_case("MODE1/2048") || mode.eq_ignore_ascii_case("MODE1/2352"))),
            "expected MODE1 track 01"
        );
        let t = mode1_track(path, &descriptor)?;
        let member = graph.files[1..]
            .iter()
            .find(|m| m.declared_name == t.name)
            .context("missing selected data track")?;
        ensure!(
            member.size <= 256 << 20,
            "data track exceeds supported 256 MiB"
        );
        let file = path_safety::open_regular_member_no_follow(
            path.parent().unwrap_or(Path::new(".")),
            &t.name,
        )?;
        use std::io::Read;
        let mut raw = Vec::new();
        file.take(member.size + 1).read_to_end(&mut raw)?;
        ensure!(
            raw.len() as u64 == member.size && hash(&raw) == member.sha256,
            "data track changed since graph verification"
        );
        let track = Track {
            raw,
            stride: t.stride as usize,
            index01: t.index01,
        };
        let files = directory(&track)?;
        let ipl = files.get("IPL.TXT").context("no IPL.TXT in ISO9660 root")?;
        ensure!(
            (1..=65536).contains(&ipl.size),
            "unsupported IPL.TXT length"
        );
        let text = track.read(ipl.lba, ipl.size as usize)?;
        let mut programs = Vec::new();
        let mut total = 0u64;
        for line in std::str::from_utf8(&text)?
            .trim_end_matches(['\0', '\u{1a}'])
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let fields: Vec<_> = line.split(',').map(str::trim).collect();
            ensure!(fields.len() == 3, "unsupported IPL.TXT line");
            let name = fields[0].to_ascii_uppercase();
            if !name.ends_with(".PRG") {
                continue;
            }
            ensure!(
                fields[1] == "0"
                    && !fields[2].is_empty()
                    && fields[2].bytes().all(|b| b.is_ascii_hexdigit()),
                "unsupported PRG load area or address"
            );
            let ram_start = u32::from_str_radix(fields[2], 16)?;
            let e = files
                .get(&name)
                .context("declared PRG missing from ISO9660 root")?;
            total += u64::from(e.size);
            ensure!(
                ram_start.is_multiple_of(2)
                    && e.size > 0
                    && u64::from(ram_start) + u64::from(e.size) <= 0x200000
                    && total <= 32 << 20
                    && programs.len() < 256,
                "unsupported PRG load extent"
            );
            let bytes = track.read(e.lba, e.size as usize)?;
            programs.push(Decl {
                name,
                ram_start,
                lba: e.lba,
                size: e.size,
                sha256: hash(&bytes),
                bytes,
            });
        }
        ensure!(!programs.is_empty(), "no IPL program declarations");
        Ok(Self {
            cue_sha256,
            track: t.name,
            track_sha256: member.sha256.clone(),
            sector_bytes: track.stride,
            index01_sector: t.index01,
            ipl_lba: ipl.lba,
            ipl_sha256: hash(&text),
            programs,
        })
    }
    pub fn candidates(&self, pc: u32) -> Vec<Candidate> {
        self.programs
            .iter()
            .enumerate()
            .filter_map(|(program, p)| {
                let file_offset = pc.checked_sub(p.ram_start)?;
                let byte = *p.bytes.get(file_offset as usize)?;
                let sector = u64::from(self.index01_sector)
                    + u64::from(p.lba)
                    + u64::from(file_offset / 2048);
                let track_offset = sector * self.sector_bytes as u64
                    + if self.sector_bytes == 2352 { 16 } else { 0 }
                    + u64::from(file_offset % 2048);
                Some(Candidate {
                    program,
                    file_offset,
                    track_offset,
                    byte,
                })
            })
            .collect()
    }
}
pub(super) fn word(pc: u32, bytes: &[Vec<Candidate>; 2]) -> Option<u16> {
    if pc < 0x80 {
        return None;
    }
    match (bytes[0].as_slice(), bytes[1].as_slice()) {
        ([a], [b]) if a.program == b.program => Some(u16::from_be_bytes([a.byte, b.byte])),
        _ => None,
    }
}

#[cfg(test)]
#[path = "neogeo_cd_ipl_tests.rs"]
mod tests;
