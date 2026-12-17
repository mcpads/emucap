use serde::Serialize;

#[derive(Serialize)]
struct Dispatch {
    ordinal: u64,
    tick: u64,
    opcode: u32,
}

#[derive(Default, Serialize)]
pub(super) struct Samples {
    pub(super) count: u64,
    first: Option<Dispatch>,
    last: Option<Dispatch>,
}

impl Samples {
    pub(super) fn record(&mut self, ordinal: u64, tick: u64, opcode: u32) {
        if self.first.is_none() {
            self.first = Some(Dispatch {
                ordinal,
                tick,
                opcode,
            });
        }
        self.last = Some(Dispatch {
            ordinal,
            tick,
            opcode,
        });
        self.count += 1;
    }
}
