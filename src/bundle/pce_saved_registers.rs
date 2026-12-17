//! Decode the small set of state fields required for an immediate HuCard dispatch.
use super::HuC6280Boundary;
use crate::bundle::mednafen_saved_fields::NativeFields;
use anyhow::{ensure, Result};
use sha2::{Digest, Sha256};

pub(in crate::bundle) fn check(bytes: &[u8], a: &HuC6280Boundary) -> Result<()> {
    let native = NativeFields::read(bytes, &[b"CPU", b"MAIN", b"VCE", b"INP0"])?;
    let wrapper = native.wrapper;
    ensure!(
        wrapper.len() >= 104 + 32
            && wrapper.starts_with(b"ECHPCFRMpce\0")
            && wrapper[12..24].iter().all(|x| *x == 0)
            && hex::encode(&wrapper[24..40]) == a.content_md5
            && hex::encode(&wrapper[72..104]) == a.content_sha256,
        "HuCard save lacks matching completed-frame and cartridge identity"
    );
    ensure!(
        Sha256::digest(&bytes[..bytes.len() - 32])[..] == bytes[bytes.len() - 32..],
        "HuCard state output-history seal differs"
    );
    let local = native.scalar(b"CPU", b"timestamp", 4)?;
    ensure!(
        local < 12
            && native
                .scalar(b"MAIN", b"PCE_TimestampBase", 8)?
                .checked_add(local)
                == Some(a.clock_tick)
            && native.scalar(b"VCE", b"FrameDone", 1)? == 1
            && native.scalar(b"CPU", b"IBM", 4)? == 0
            && native.scalar(b"INP0", b"buttons", 2)? & 0x1000 == 0
            && native.scalar(b"CPU", b"PC", 2)? == u64::from(a.pc)
            && native.field(b"CPU", b"MPR")? == a.mpr
            && [
                (b"A".as_slice(), a.a),
                (b"X", a.x),
                (b"Y", a.y),
                (b"S", a.s),
                (b"P", a.p),
                (b"speed", a.speed)
            ]
            .into_iter()
            .all(|(key, w)| native.field(b"CPU", key).is_ok_and(|v| v == [w])),
        "saved HuC6280 registers or frame clock differ from the first declared instruction"
    );
    Ok(())
}
