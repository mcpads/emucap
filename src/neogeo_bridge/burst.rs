//! A single cancellable owned MAME advance with an independent sealed native buffer at every field.
use crate::live::dispatch_recording::{self as archive, Fence, Profile, Source};
use crate::neogeo_bridge::*;
use std::io::{BufRead, BufReader, Read};
use std::time::Instant;

pub(in crate::neogeo_bridge) struct Burst<'a, G: GdbTransport> {
    host: &'a mut NeoGeoBridge<G>,
    width: u64,
    processed: u64,
    expected: Option<Fence>,
    current: Option<(Fence, u64)>,
    physical_close: Option<Fence>,
    // The reservation stays live until the spool is consumed and native capture is released.
    reservation: Option<blocks::FrameTransfer>,
    reader: Option<BufReader<std::fs::File>>,
}

impl<'a, G: GdbTransport> Burst<'a, G> {
    pub(in crate::neogeo_bridge) fn new(host: &'a mut NeoGeoBridge<G>, width: u64) -> Self {
        Self {
            host,
            width,
            processed: 0,
            expected: None,
            current: None,
            physical_close: None,
            reservation: None,
            reader: None,
        }
    }

    fn capture(&mut self, opening: Fence) -> archive::Result<()> {
        let transfer = blocks::FrameTransfer::reserve()?;
        let marker = transfer.ready_marker()?;
        let ready = marker.reader()?;
        let stream = transfer.reader()?;
        self.reservation = Some(transfer);
        let armed = self
            .host
            .recording_packet("m68kburstarm", &self.width.to_string())
            .map_err(archive::protocol)?;
        if archive::position(&armed, false)?.0 != opening {
            return Err(archive::protocol("MAME burst native opening moved"));
        }
        let control = self.host.request_cancellation.clone().unwrap_or_default();
        let done = self
            .host
            .owned_frame_step_ready(self.width, control, Some(&ready))
            .map_err(archive::protocol)?;
        if done["status"] != "completed" {
            return Err(archive::protocol("MAME burst owned advance interrupted"));
        }
        let finish = self
            .host
            .recording_packet("m68kburstfinish", "")
            .map_err(archive::protocol)?;
        if finish == "TRACE_LOST" {
            return Err(archive::Error::Loss(
                "incomplete native MAME field spool".into(),
            ));
        }
        let physical = archive::position(&finish, true)?.0;
        if opening.frame.checked_add(self.width) != Some(physical.frame)
            || physical.epoch != opening.epoch
            || self.host.position()? != Some(physical)
            || self.host.frame()? != physical.frame
        {
            return Err(archive::protocol("MAME burst physical endpoint differs"));
        }
        self.physical_close = Some(physical);
        self.reader = Some(BufReader::new(stream));
        Ok(())
    }
}

fn header(reader: &mut impl BufRead, closing: bool) -> archive::Result<(Fence, u64)> {
    let mut line = String::new();
    reader.take(128).read_line(&mut line)?;
    if !line.ends_with('\n') {
        return Err(archive::protocol("invalid bounded MAME field spool header"));
    }
    archive::position(&line, closing)
}

fn read_field(reader: &mut impl BufRead, opening: Fence) -> archive::Result<(Fence, u64, Vec<u8>)> {
    let (native_open, _) = header(reader, false)?;
    let (close, count) = header(reader, true)?;
    if native_open != opening
        || opening.frame.checked_add(1) != Some(close.frame)
        || opening.ordinal.checked_add(count) != Some(close.ordinal)
        || close.epoch != opening.epoch
        || close.tick < opening.tick
        || count > 131072
    {
        return Err(archive::protocol("noncontiguous native MAME field spool"));
    }
    let mut encoded = vec![0; count as usize * 192];
    reader.read_exact(&mut encoded)?;
    let bytes = hex::decode(encoded).map_err(archive::protocol)?;
    Ok((close, count, bytes))
}

impl<G: GdbTransport> Source<96> for Burst<'_, G> {
    fn profile() -> &'static Profile {
        NeoGeoBridge::<G>::profile()
    }
    fn selected_profile(&self) -> &'static Profile {
        self.host.selected_profile()
    }
    fn fence_payload(&self, f: Fence, closing: bool) -> archive::Result<Value> {
        self.host.fence_payload(f, closing)
    }
    fn launch_position(&mut self) -> archive::Result<Fence> {
        self.host.launch_position()
    }
    fn position(&mut self) -> archive::Result<Option<Fence>> {
        if let Some((f, _)) = self.current {
            Ok(Some(f))
        } else {
            self.host.position()
        }
    }
    fn frame(&mut self) -> archive::Result<u64> {
        if let Some((f, _)) = self.current {
            Ok(f.frame)
        } else {
            self.host.frame()
        }
    }
    fn start(&mut self, f: Fence) -> archive::Result<Fence> {
        self.expected = Some(f);
        if self.reader.is_none() {
            self.host.start(f)
        } else {
            Ok(f)
        }
    }
    fn step(&mut self) -> archive::Result<()> {
        let Some(opening) = self.expected.take() else {
            return <NeoGeoBridge<G> as Source<96>>::step(self.host);
        };
        if self.reader.is_none() {
            self.capture(opening)?;
        }
        let reader = self
            .reader
            .as_mut()
            .ok_or_else(|| archive::protocol("missing MAME spool"))?;
        let (close, count, bytes) = read_field(reader, opening)?;
        self.host.packed_frame = bytes;
        self.host.packed = Some((opening.ordinal, count));
        self.processed += 1;
        if self.processed == self.width
            && (Some(close) != self.physical_close || !reader.fill_buf()?.is_empty())
        {
            return Err(archive::protocol(
                "MAME spool extends beyond its physical endpoint",
            ));
        }
        self.current = Some((close, count));
        Ok(())
    }
    fn finish(&mut self) -> archive::Result<(Fence, u64)> {
        self.current
            .ok_or_else(|| archive::protocol("no sealed MAME field"))
    }
    fn block_count(&self) -> Option<u64> {
        self.host.block_count()
    }
    fn block(&mut self, index: u64) -> archive::Result<Vec<u8>> {
        self.host.block(index)
    }
    fn page(&mut self, _offset: u64, _count: u64) -> archive::Result<Vec<u8>> {
        Err(archive::protocol(
            "scalar MAME page requested from packed batch",
        ))
    }
    fn decode(_: &[u8; 96], _: u64, _: u64) -> archive::Result<(u64, Value)> {
        Err(archive::protocol(
            "scalar MAME decoder requested from packed batch",
        ))
    }
    fn clear(&mut self) -> archive::Result<()> {
        self.host.packed_frame.clear();
        Ok(())
    }
    fn set_deadline(&mut self, deadline: Instant) {
        self.host.set_deadline(deadline)
    }
    fn cleanup(&mut self) -> archive::Result<u64> {
        self.host
            .set_deadline(Instant::now() + std::time::Duration::from_secs(2));
        let release = self.host.release_native_trace("m68kburstrelease");
        self.reader = None;
        self.reservation = None;
        self.current = None;
        let end = self.host.cleanup();
        release.and(end)
    }
}

#[cfg(test)]
#[path = "burst_tests.rs"]
mod tests;
