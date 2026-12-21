use std::io::{Read, Seek, SeekFrom};

const MAX_BYTES: u64 = 2048;
const MAX_LINES: usize = 12;

/// Last non-empty lines the adapter process logged, for a launch that ended before it connected.
pub(super) fn read(outcome: &serde_json::Value) -> Option<Vec<String>> {
    let path = outcome.get("log")?.as_str()?;
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(MAX_BYTES)))
        .ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .collect();
    if length > MAX_BYTES && !lines.is_empty() {
        lines.remove(0);
    }
    let start = lines.len().saturating_sub(MAX_LINES);
    let tail: Vec<String> = lines[start..]
        .iter()
        .map(|line| (*line).to_owned())
        .collect();
    (!tail.is_empty()).then_some(tail)
}

#[cfg(test)]
#[path = "log_tail_tests.rs"]
mod tests;
