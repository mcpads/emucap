use super::*;
use crate::bundle::nds_irq::{CLOCK, FIELDS};
pub(super) use crate::bundle::nds_irq::{EVENT, FENCE};
use crate::live::dispatch_recording::{self as archive, DispatchSideEvent, ResponsePosition};
use std::collections::VecDeque;

impl<G: GdbTransport> NdsBridge<G> {
    pub(super) fn archive_irq_frame(
        &mut self,
        first: ResponsePosition,
        last: ResponsePosition,
    ) -> archive::Result<VecDeque<DispatchSideEvent>> {
        let [epoch, retained, end] = self.irq_cursor().map_err(archive::protocol)?;
        if epoch != first.epoch || epoch != last.epoch || end != last.count || end < first.count {
            return Err(archive::protocol("IRQ history changed while parked"));
        }
        if self.irq_frame_archive {
            let reply = self
                .owned_exchange("qEmucap,irqArchiveFinish")
                .map_err(archive::protocol)?;
            if reply == "TRACE_LOST" {
                return Err(archive::Error::Loss("native IRQ buffer incomplete".into()));
            }
            if super::irq::values(&reply).map_err(archive::protocol)? != [epoch, first.count, end] {
                return Err(archive::protocol(
                    "IRQ buffer and independent cursor disagree",
                ));
            }
        } else if retained > first.count {
            return Err(archive::Error::Loss(
                "native IRQ ring overwrote opening sequence".into(),
            ));
        }
        let fence = |p: ResponsePosition, closing| DispatchSideEvent {
            next_ordinal: p.tick,
            class: FENCE,
            domain: CLOCK,
            tick: p.tick,
            payload: json!({"epoch":epoch,"native_count":p.count,"dispatch_ordinal":p.tick,"closing":closing}),
        };
        let mut events = VecDeque::from([fence(first, false)]);
        let mut seq = first.count;
        let page_size: u64 = if self.irq_frame_archive { 256 } else { 32 };
        while seq < end {
            if self
                .request_cancellation
                .as_ref()
                .is_some_and(|c| c.is_cancelled())
            {
                return Err(archive::Error::Cancelled);
            }
            if self
                .recording_deadline
                .is_some_and(|d| std::time::Instant::now() >= d)
            {
                return Err(archive::Error::Deadline);
            }
            let rows = self
                .irq_page(epoch, seq, page_size.min(end - seq), self.irq_frame_archive)
                .map_err(archive::protocol)?;
            for row in rows.as_chunks::<16>().0 {
                super::irq::transition(row, seq).map_err(archive::protocol)?;
                let ordinal = row[3]
                    .checked_add(row[2])
                    .ok_or_else(|| archive::protocol("IRQ dispatch coordinate overflow"))?;
                if ordinal < first.tick
                    || ordinal > last.tick
                    || (row[2] == 1 && row[3] < first.tick)
                {
                    return Err(archive::protocol("IRQ outside parked interval"));
                }
                let mut payload = json!({"epoch":epoch});
                for (key, value) in FIELDS.iter().zip(row) {
                    payload[*key] = json!(value);
                }
                events.push_back(DispatchSideEvent {
                    class: EVENT,
                    domain: CLOCK,
                    tick: ordinal,
                    next_ordinal: ordinal,
                    payload,
                });
                seq += 1;
            }
        }
        events.push_back(fence(last, true));
        Ok(events)
    }
}
