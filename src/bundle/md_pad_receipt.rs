//! Native six-button handshake and returned low-six-bit verification.
use super::*;

pub(super) fn decoded_md(e: &EventEnvelope) -> Result<ControllerPollWord> {
    let number = |key| get(e, key);
    let th = bit(e, "th")?;
    let prev_th = bit(e, "before_th")?;
    let compat = bit(e, "compat")?;
    let mut count = number("before_count")?;
    let before_timeout = number("before_timeout")?;
    let elapsed = number("elapsed")?;
    ensure!(
        count <= 5
            && before_timeout < 57344
            && elapsed <= i32::MAX as u64
            && bit(e, "before_compat")? == compat,
        "invalid MD six-button protocol times"
    );
    let mut timeout = before_timeout + elapsed;
    if timeout >= 57344 {
        count = 0;
        timeout = 0;
    }
    if prev_th != th {
        timeout = 0;
        if !th && !compat {
            count = (count + 1).min(5);
        }
    }
    let phase = (u64::from(compat) << 4) | (count << 1) | u64::from(th);
    ensure!(
        count == number("count")?
            && timeout == number("timeout")?
            && number("selector")? == phase
            && (!compat || count == 0),
        "MD native TH/count/timeout transition differs from decoder"
    );
    let w = number("applied_word")?;
    ensure!(
        w <= 4095 && number("native_word")? <= 4095,
        "invalid MD pad word"
    );
    let low = match (count, th) {
        (3, true) => (0x30 & !w) | (0xf & !(w >> 8)),
        (3, false) => 0x30 & !((w >> 2) & 0x30),
        (4, false) => 0x3f & !((w >> 2) & 0x30),
        (_, false) => 0x33 & !(w & 3) & !((w >> 2) & 0x30),
        (_, true) => 0x3f & !w,
    };
    let data = number("data")?;
    let ctrl = number("control")?;
    let bus = low | (u64::from(th) << 6) | (ctrl & 0x80);
    let addr = number("address")?;
    let width = number("width")?;
    let kind = number("kind")?;
    let value = number("value")?;
    ensure!(
        data <= 255
            && ctrl <= 255
            && bus == number("bus")?
            && (ctrl & 0x40 == 0 || th == (data & 0x40 != 0))
            && matches!(width, 1 | 2)
            && (width == 1 || addr & 1 == 0)
            && match kind {
                0 => addr & !1 == 0xa10002 && value == bus,
                1 => addr & !1 == 0xa10002 && value == data,
                2 => addr & !1 == 0xa10008 && value == ctrl,
                _ => false,
            },
        "MD port A address, write latch or returned bus byte differs from native decode"
    );
    Ok(ControllerPollWord {
        xid_controls: None,
        selector: phase as u16,
        controller_word: w as u32,
    })
}
