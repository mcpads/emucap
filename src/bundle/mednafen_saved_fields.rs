//! Named fields inside Mednafen's native save prefix. Framing is always little-endian.
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

fn take<'a>(data: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (value, tail) = data.split_at_checked(n).context("truncated native state")?;
    *data = tail;
    Ok(value)
}
fn word(data: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_le_bytes(take(data, 4)?.try_into()?))
}

pub(super) struct NativeFields<'a> {
    fields: BTreeMap<(&'a [u8], &'a [u8]), &'a [u8]>,
    pub wrapper: &'a [u8],
    pub big_endian: bool,
}

pub(super) struct BoundOrigin {
    pub tick: u64,
    pub frame: u64,
    pub content_sha256: String,
    pub content_md5: String,
}

impl<'a> NativeFields<'a> {
    pub fn read(bytes: &'a [u8], wanted: &[&[u8]]) -> Result<Self> {
        ensure!(
            bytes.starts_with(b"MDFNSVST") && bytes.len() >= 32,
            "invalid native save header"
        );
        let mut header = &bytes[16..32];
        ensure!(
            (0x900..=0x7fff_ffff).contains(&word(&mut header)?),
            "unsupported native state version"
        );
        let flags = word(&mut header)?;
        let (native, wrapper) = bytes
            .split_at_checked((flags & 0x7fff_ffff) as usize)
            .context("invalid native state length")?;
        ensure!(native.len() <= 128 << 20, "oversize native state");
        let preview = u64::from(word(&mut header)?)
            .checked_mul(u64::from(word(&mut header)?))
            .and_then(|n| n.checked_mul(3))
            .context("invalid native preview length")?;
        let mut sections = native.get(32..).context("short native state")?;
        take(&mut sections, usize::try_from(preview)?)?;
        let mut fields = BTreeMap::new();
        let mut names = BTreeSet::new();
        let mut total = 0;
        while !sections.is_empty() {
            let section = take(&mut sections, 32)?
                .split(|&b| b == 0)
                .next()
                .unwrap_or_default();
            ensure!(
                !section.is_empty() && names.len() < 4096 && names.insert(section),
                "invalid or duplicate native state section"
            );
            let mut keys = BTreeSet::new();
            let size = word(&mut sections)? as usize;
            let mut items = take(&mut sections, size)?;
            while !items.is_empty() {
                total += 1;
                ensure!(total <= 65536, "too many native state fields");
                let len = take(&mut items, 1)?[0] as usize;
                let key = take(&mut items, len)?
                    .split(|&b| b == 0)
                    .next()
                    .unwrap_or_default();
                ensure!(
                    !key.is_empty() && keys.insert(key),
                    "invalid or duplicate native state field"
                );
                let len = word(&mut items)? as usize;
                let value = take(&mut items, len)?;
                if wanted.contains(&section) {
                    fields.insert((section, key), value);
                }
            }
        }
        Ok(Self {
            fields,
            wrapper,
            big_endian: flags >> 31 != 0,
        })
    }
    pub(super) fn verify_history(&self, save: &[u8], overhead: u64, system: &str) -> Result<()> {
        let w = self.wrapper;
        ensure!(w.len() as u64 >= overhead, "short {system} save origin");
        let u64_at =
            |i: usize| u64::from_le_bytes(w[i..i + 8].try_into().expect("checked wrapper header"));
        let mut total = overhead;
        for (i, limit) in [
            256u64 * 1024 * 1024 + 128,
            128 * 1024 * 1024 + 40,
            128 * 1024 * 1024 + 48,
            4 * 1024 * 1024 + 84,
        ]
        .into_iter()
        .enumerate()
        {
            let len = u64_at(40 + i * 8);
            ensure!(
                len <= limit && (i == 3 || len > 0),
                "invalid {system} history block"
            );
            total += len;
        }
        ensure!(
            total == w.len() as u64
                && Sha256::digest(&save[..save.len() - 32])[..] == w[w.len() - 32..],
            "invalid {system} history length or seal"
        );
        Ok(())
    }
    pub fn generic_history(&self, save: &[u8], identity: &[u8; 16]) -> Result<()> {
        let w = self.wrapper;
        ensure!(
            w.starts_with(b"ECHSTATE") && w.get(8..24) == Some(identity.as_slice()),
            "unexpected native state history identity"
        );
        self.verify_history(save, 104, "native")
    }
    pub fn bound_origin(
        &self,
        save: &[u8],
        rom: Option<&[u8]>,
        system: &str,
    ) -> Result<BoundOrigin> {
        self.verify_history(save, 152, system)?;
        let w = self.wrapper;
        let u64_at =
            |i: usize| u64::from_le_bytes(w[i..i + 8].try_into().expect("checked wrapper header"));
        let content = &w[72..104];
        ensure!(
            rom.is_none_or(|bytes| Sha256::digest(bytes)[..] == *content),
            "{system} cartridge digest differs"
        );
        Ok(BoundOrigin {
            tick: u64_at(104),
            frame: u64_at(112),
            content_sha256: hex::encode(content),
            content_md5: hex::encode(&w[24..40]),
        })
    }
    pub fn optional_field(&self, section: &[u8], key: &[u8]) -> Option<&'a [u8]> {
        self.fields.get(&(section, key)).copied()
    }
    pub fn field(&self, section: &[u8], key: &[u8]) -> Result<&'a [u8]> {
        self.optional_field(section, key)
            .context("missing native state field")
    }
    pub fn words<const N: usize>(&self, section: &[u8], key: &[u8]) -> Result<[u32; N]> {
        let bytes = self.field(section, key)?;
        ensure!(bytes.len() == 4 * N, "invalid native word array length");
        Ok(std::array::from_fn(|i| {
            let word = bytes[4 * i..4 * i + 4]
                .try_into()
                .expect("checked array length");
            if self.big_endian {
                u32::from_be_bytes(word)
            } else {
                u32::from_le_bytes(word)
            }
        }))
    }
    pub fn scalar(&self, section: &[u8], key: &[u8], width: usize) -> Result<u64> {
        let bytes = self.field(section, key)?;
        ensure!(
            bytes.len() == width && width <= 8,
            "invalid native scalar width"
        );
        let mut value = 0;
        for i in 0..width {
            value |= u64::from(bytes[if self.big_endian { width - i - 1 } else { i }]) << (8 * i);
        }
        Ok(value)
    }
}
