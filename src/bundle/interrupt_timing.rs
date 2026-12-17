use serde::Serialize;

#[derive(Serialize)]
pub(super) struct DurationRange {
    pairs: u64,
    min: u64,
    max: u64,
}

impl DurationRange {
    pub(super) fn record(range: &mut Option<Self>, delta: u64) {
        let stats = range.get_or_insert(Self {
            pairs: 0,
            min: delta,
            max: delta,
        });
        stats.pairs += 1;
        stats.min = stats.min.min(delta);
        stats.max = stats.max.max(delta);
    }
}
