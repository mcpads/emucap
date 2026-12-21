//! Coordinates common to the two Dolphin controller receipt formats.
#[derive(Debug, Clone)]
pub(crate) struct Coordinates {
    pub start: u64,
    pub end: u64,
    pub open_tick: u64,
    pub close_tick: u64,
    pub first_cpu: u64,
    pub end_cpu: u64,
    pub epoch: u64,
    pub replayed: u64,
    pub fields: Vec<[u8; 32]>,
}
