//! Compare two independent replay streams. Keep the rendezvous bounded even
//! for a long movie, and publish no observations until both replays finish.
use super::{
    block, campaign::Observer, output, Campaign, Position, Query, Window, DISPLAY_BLOCK,
    FIELD_BLOCK,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{sync::mpsc::sync_channel, thread};

mod halts;
use halts::{Halt, SharedHalts};

#[derive(Default, Serialize)]
struct Differences {
    compared: u64,
    different: u64,
    first_difference: Option<Value>,
}

impl Differences {
    fn record(&mut self, frame: u64, changed: bool, detail: impl FnOnce() -> Value) -> bool {
        self.compared += 1;
        if changed {
            self.different += 1;
            self.first_difference.get_or_insert_with(|| {
                let mut v = detail();
                v["frame"] = json!(frame);
                v
            });
        }
        changed
    }
}

struct Frame {
    frame: u64,
    profile: &'static str,
    opening: Position,
    fence: Value,
    pixels: [u8; 32],
    display: [u8; 32],
    buffer: Vec<u8>,
    halt: Option<Halt>,
}

struct Frames<F>(F);

impl<F: FnMut(Frame) -> Result<()>> Observer for Frames<F> {
    fn frame(
        &mut self,
        window: &Window,
        frame: u64,
        opening: Position,
        fence: &Value,
        buffers: super::pixels::FrameBuffers<'_>,
    ) -> Result<()> {
        (self.0)(Frame {
            frame,
            profile: block(&window.manifest),
            opening,
            fence: fence.clone(),
            pixels: Sha256::digest(buffers.pixels).into(),
            display: Sha256::digest(buffers.display).into(),
            buffer: buffers.submitted.to_vec(),
            halt: (frame + 1 == window.manifest.scope.f_end)
                .then(|| Halt::new(window))
                .transpose()?,
        })
    }
}

fn projected(fence: &Value, keys: &[&str]) -> Value {
    keys.iter()
        .map(|&key| (key.to_owned(), fence[key].clone()))
        .collect()
}

fn compare_keys(counter: &mut Differences, a: &Frame, b: &Frame, keys: &[&str]) -> bool {
    let different = keys.iter().any(|&k| a.fence[k] != b.fence[k]);
    counter.record(a.frame, different, || {
        json!({
            "first":projected(&a.fence,keys),"second":projected(&b.fence,keys)
        })
    })
}

// The physical submitted raster includes the blank margins and any carried
// rows. A width change is a geometry difference, not a flat index match.
fn output_difference(a: &Frame, b: &Frame) -> Value {
    let keys = ["output_width", "output_overscan", "output_sha256"];
    let mut result = json!({"first":projected(&a.fence,&keys),"second":projected(&b.fence,&keys)});
    if let Some(width) = a.fence["output_width"]
        .as_u64()
        .filter(|&w| w > 0 && b.fence["output_width"] == w)
    {
        if let Some((i, (left, right))) = a
            .buffer
            .as_chunks::<2>()
            .0
            .iter()
            .zip(b.buffer.as_chunks::<2>().0)
            .enumerate()
            .find(|(_, (x, y))| x != y)
        {
            result["first_pixel"] = json!({"x":i as u64%width,"y":i as u64/width,
                "first_bgr555":u16::from_le_bytes(*left),"second_bgr555":u16::from_le_bytes(*right)});
        }
    }
    result
}

// Two encoders can emit different valid zlib streams for the same records.
// Replay already checked both packed digests and the exact decoded lengths.
#[derive(Default, Serialize)]
struct RecordDifferences {
    #[serde(flatten)]
    decoded: Differences,
    packed: Differences,
}

impl RecordDifferences {
    fn compare(
        &mut self,
        a: &Frame,
        b: &Frame,
        digest: fn(&Frame) -> &[u8; 32],
        packed: &[&str],
        state: &[&str],
    ) -> bool {
        compare_keys(&mut self.packed, a, b, packed);
        let changed = digest(a) != digest(b) || state.iter().any(|&k| a.fence[k] != b.fence[k]);
        self.decoded.record(a.frame, changed, || {
            let keys = [packed, state].concat();
            let detail = |frame: &Frame| {
                let mut result = projected(&frame.fence, &keys);
                result["decoded_sha256"] = hex::encode(digest(frame)).into();
                result
            };
            json!({"first":detail(a),"second":detail(b)})
        })
    }
}

#[derive(Default, Serialize)]
struct Comparison {
    frames: Differences,
    native_rows: Differences,
    native_fences: Differences,
    pixel_records: RecordDifferences,
    submitted_output: Differences,
    display_writers: RecordDifferences,
    fields: Differences,
    shared_halts: SharedHalts,
}

fn writers(profile: &str) -> bool {
    matches!(profile, DISPLAY_BLOCK | FIELD_BLOCK)
}

impl Comparison {
    fn observe(&mut self, a: Frame, b: Frame) -> Result<()> {
        ensure!(a.frame == b.frame, "SNES campaign frame intervals differ");
        ensure!(
            a.profile == b.profile || (writers(a.profile) && writers(b.profile)),
            "incompatible SNES campaign observation profiles"
        );
        let frame = a.frame;
        let mut changes = Vec::new();
        if compare_keys(&mut self.native_rows, &a, &b, &["rows_sha256"]) {
            changes.push("native_rows");
        }
        // Both profiles use the same counters, mapping and initial PPU image.
        let native = [
            "ordinal",
            "master",
            "cpu",
            "epoch",
            "host_write_generation",
            "samples",
            "writes",
            "commits",
            "sram_reads",
            "sram_writes",
            "sram_header",
            "sram_size",
            "sram_pages_sha256",
            "alu_begins",
            "alu_ends",
            "alu_reads",
            "power_seed",
            "power_draw_start",
            "power_draw_vram_end",
            "power_draw_oam_end",
            "power_draw_cgram_end",
            "power_vram_sha256",
            "power_cgram_raw_sha256",
            "power_cgram_sha256",
            "power_commits",
            "power_host_writes",
            "power_resets",
        ];
        let fence_diff = a.opening != b.opening || native.iter().any(|&k| a.fence[k] != b.fence[k]);
        if self.native_fences.record(frame, fence_diff, || {
            json!({
                "first":{"opening":a.opening,"closing":projected(&a.fence,&native)},
                "second":{"opening":b.opening,"closing":projected(&b.fence,&native)}
            })
        }) {
            changes.push("native_fences");
        }
        if output(a.profile).is_some() {
            if self.pixel_records.compare(
                &a,
                &b,
                |f| &f.pixels,
                &["pixels_sha256", "pixel_bytes"],
                &[],
            ) {
                changes.push("pixel_records");
            }
            let changed = ["output_width", "output_overscan", "output_sha256"]
                .iter()
                .any(|&k| a.fence[k] != b.fence[k]);
            if self
                .submitted_output
                .record(frame, changed, || output_difference(&a, &b))
            {
                changes.push("submitted_output");
            }
        }
        if writers(a.profile)
            && self.display_writers.compare(
                &a,
                &b,
                |f| &f.display,
                &["display_sha256", "display_bytes"],
                &[
                    "display_rows",
                    "display_writes",
                    "display_links",
                    "display_startup_rows",
                    "oam_sha256",
                    "oam_commits",
                ],
            )
        {
            changes.push("display_writers");
        }
        if a.profile == FIELD_BLOCK
            && b.profile == FIELD_BLOCK
            && compare_keys(
                &mut self.fields,
                &a,
                &b,
                &[
                    "field_odd",
                    "field_copy",
                    "field_start",
                    "field_latch_rows",
                    "field_base_sha256",
                ],
            )
        {
            changes.push("fields");
        }
        if let (Some(left), Some(right)) = (a.halt, b.halt) {
            if self.shared_halts.compare(frame, left, right)? {
                changes.push("terminal");
            }
        }
        self.frames.record(
            frame,
            !changes.is_empty(),
            || json!({"observations":changes}),
        );
        Ok(())
    }

    fn finish(self, left: Value, right: Value) -> Result<Value> {
        ensure!(
            left["origin"] == right["origin"]
                && left["f_start"] == right["f_start"]
                && left["f_end"] == right["f_end"],
            "SNES campaign origins or frame intervals differ"
        );
        ensure!(
            left["input_movie_sha256"].is_string()
                && left["input_movie_sha256"] == right["input_movie_sha256"],
            "SNES comparison requires the same complete input movie"
        );
        let end = left["f_end"].as_u64().context("missing campaign end")?;
        ensure!(
            self.frames.compared
                == end - left["f_start"].as_u64().context("missing campaign start")?
                && self.shared_halts.last_frame == Some(end - 1),
            "incomplete comparison"
        );
        let keys = [
            "manifest_chain_sha256",
            "media_sha256",
            "declared_copier_header_bytes",
            "runtime_components_sha256",
            "launch_id",
            "event_block",
            "windows",
            "native_rows",
            "native_rows_sha256",
            "renderer_reads",
        ];
        Ok(json!({
            "format":"emucap-snes-ppu-campaign-comparison-1",
            "origin":left["origin"],"f_start":left["f_start"],"f_end":left["f_end"],
            "input_movie_sha256":left["input_movie_sha256"],
            "independent_launches":left["launch_id"]!=right["launch_id"],
            "same_profile":left["event_block"]==right["event_block"],
            "same_media":left["media_sha256"]==right["media_sha256"],
            "same_runtime_components":left["runtime_components_sha256"]==right["runtime_components_sha256"],
            "first":projected(&left,&keys),"second":projected(&right,&keys),
            "matches_on_shared_observations":self.frames.different==0,
            "comparison":self
        }))
    }
}

/// Different observations are a successful comparison. Invalid evidence,
/// mismatched scopes and incomparable recordings produce an error instead.
pub fn compare_campaigns(
    first: Campaign<'_>,
    second: Campaign<'_>,
    movie_sha256: Option<&str>,
) -> Result<Value> {
    compare_campaigns_checked(first, second, movie_sha256, [None, None])
}

/// Require the corresponding compressed digest on either or both sides.
pub fn compare_campaigns_checked(
    first: Campaign<'_>,
    second: Campaign<'_>,
    movie_sha256: Option<&str>,
    archive_sha256: [Option<&str>; 2],
) -> Result<Value> {
    let mut first = first
        .open(archive_sha256[0])
        .context("first SNES campaign")?;
    let mut second = second
        .open(archive_sha256[1])
        .context("second SNES campaign")?;
    let query = Query {
        examples: 0,
        ..Query::default()
    };
    thread::scope(|scope| {
        let (tx, rx) = sync_channel(1);
        let producer = thread::Builder::new().spawn_scoped(scope, move || {
            let mut cancelled = false;
            let left = first.replay(
                query,
                movie_sha256,
                &mut Frames(|frame| {
                    if tx.send(frame).is_err() {
                        cancelled = true;
                        anyhow::bail!("second campaign ended before the first");
                    }
                    Ok(())
                }),
            );
            (left, cancelled)
        })?;
        let mut comparison = Comparison::default();
        let right = second.replay(
            query,
            movie_sha256,
            &mut Frames(|frame| {
                let left = rx
                    .recv()
                    .context("first campaign ended before the second")?;
                comparison.observe(left, frame)
            }),
        );
        // Release a producer blocked on a later frame before joining it.
        drop(rx);
        let (left, cancelled) = producer
            .join()
            .map_err(|_| anyhow::anyhow!("SNES comparison worker failed"))?;
        if cancelled && right.is_err() {
            return right.context("second SNES campaign");
        }
        comparison.finish(
            left.context("first SNES campaign")?,
            right.context("second SNES campaign")?,
        )
    })
}

#[cfg(test)]
#[path = "compare_tests.rs"]
mod tests;
