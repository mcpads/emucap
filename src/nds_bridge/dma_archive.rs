use super::*;
use crate::bundle::nds_dma::{CLOCK, FIELDS};
pub(super) use crate::bundle::nds_dma::{EVENT, FENCE};
use crate::live::dispatch_recording::{self as archive, DispatchSideEvent, ResponsePosition};
use std::collections::VecDeque;

pub(super) use crate::bundle::nds_dma_irq::{EVENT as IRQ_EVENT, FENCE as IRQ_FENCE};
fn command(lifecycle: bool, op: &str) -> String {
    format!("qEmucap,{}{op}", if lifecycle { "dmaIrq" } else { "dma" })
}
impl<G: GdbTransport> NdsBridge<G> {
    pub(super) fn dma_cursor(&mut self, lifecycle: bool) -> archive::Result<(u64, u64)> {
        let reply = self
            .owned_exchange(&command(lifecycle, "Cursor"))
            .map_err(archive::protocol)?;
        let fields = irq::values(&reply).map_err(archive::protocol)?;
        let &[epoch, count] = fields.as_slice() else {
            return Err(archive::protocol("invalid NDS DMA cursor"));
        };
        Ok((epoch, count))
    }
    pub(super) fn archive_dma_frame(
        &mut self,
        first: ResponsePosition,
        last: ResponsePosition,
        lifecycle: bool,
    ) -> archive::Result<VecDeque<DispatchSideEvent>> {
        let epoch = first.epoch;
        let (event_class, fence_class, fields) = if lifecycle {
            (
                IRQ_EVENT,
                IRQ_FENCE,
                crate::bundle::nds_dma_irq::FIELDS.as_slice(),
            )
        } else {
            (EVENT, FENCE, FIELDS.as_slice())
        };
        let reply = self
            .owned_exchange(&command(lifecycle, "Finish"))
            .map_err(archive::protocol)?;
        if reply == "TRACE_LOST" {
            return Err(archive::Error::Loss("native main RAM DMA rows lost".into()));
        }
        if last.epoch != epoch
            || !last
                .count
                .checked_sub(first.count)
                .is_some_and(|n| n <= 65_536)
            || irq::values(&reply).map_err(archive::protocol)? != [epoch, first.count, last.count]
        {
            return Err(archive::protocol(
                "DMA frame disagrees with independent parked cursor",
            ));
        }
        let fence = |pos: ResponsePosition, closing| DispatchSideEvent {
            next_ordinal: pos.tick,
            class: fence_class,
            domain: CLOCK,
            tick: pos.tick,
            payload: json!({"epoch":epoch,"native_count":pos.count,"dispatch_ordinal":pos.tick,"closing":closing}),
        };
        let mut events = VecDeque::from([fence(first, false)]);
        let mut seq = first.count;
        while seq < last.count {
            if self
                .request_cancellation
                .as_ref()
                .is_some_and(|t| t.is_cancelled())
            {
                return Err(archive::Error::Cancelled);
            }
            if self.recording_deadline.is_some_and(|t| Instant::now() >= t) {
                return Err(archive::Error::Deadline);
            }
            let n = (last.count - seq).min(128);
            let reply = self
                .owned_exchange(&command(lifecycle, &format!("Read:{epoch},{seq},{n}")))
                .map_err(archive::protocol)?;
            let data = irq::values(&reply).map_err(archive::protocol)?;
            if data.len() != n as usize * fields.len() {
                return Err(archive::protocol("short DMA archive page"));
            }
            for row in data.chunks_exact(fields.len()) {
                if row[0] != seq
                    || row[1] < first.tick
                    || row[1] > last.tick
                    || !(if lifecycle {
                        crate::bundle::nds_dma_irq::valid_row(row.try_into().unwrap())
                    } else {
                        crate::bundle::nds_dma::valid_beat(row.try_into().unwrap())
                    })
                {
                    return Err(archive::protocol("invalid NDS DMA beat"));
                }
                let mut payload = json!({"epoch":epoch});
                for (key, value) in fields.iter().zip(row) {
                    payload[*key] = json!(value);
                }
                events.push_back(DispatchSideEvent {
                    class: event_class,
                    domain: CLOCK,
                    next_ordinal: row[1],
                    tick: row[1],
                    payload,
                });
                seq += 1;
            }
        }
        events.push_back(fence(last, true));
        Ok(events)
    }
}
